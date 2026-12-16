//! An opt-in phone is an additional writer, never an additional desktop.
//! The hub only moves already sealed, individually addressed messages. The
//! transport key is independent of all login-decryption keys.
use super::{COUNT, Device, Error, Group, Replica, Result, slot, vault};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub const PORT: u16 = 22153;
const MAX_FRAME: usize = 64 * 1024;
const SLOTS: usize = COUNT * COUNT;
const PHONE_FILE: &str = "paired-phone.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pairing {
    pub(super) version: u8,
    pub(super) phone_key: String,
    pub(super) relay_key: String,
    pub(super) phone_node: String,
    pub(super) phone_ip: Ipv4Addr,
    pub(super) hub_ip: Ipv4Addr,
}

fn tailnet(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

impl Pairing {
    pub(super) fn read(root: &Path) -> Result<Option<Self>> {
        vault::read(&root.join(PHONE_FILE), true)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| Error::Group))
            .transpose()
    }

    pub(super) fn validate(&self, group: &Group) -> Result<vault::Public> {
        let keys = group.keys()?;
        let phone = vault::parse_public(&self.phone_key)?;
        let relay = vault::parse_public(&self.relay_key)?;
        if self.version != 2
            || phone == relay
            || keys.contains(&phone)
            || keys.contains(&relay)
            || !tailnet(self.phone_ip)
            || !tailnet(self.hub_ip)
            || self.phone_ip == self.hub_ip
            || self.phone_node.is_empty()
            || self.phone_node.len() > 128
            || !self
                .phone_node
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || group.members.iter().any(|m| m.node_id == self.phone_node)
        {
            return Err(Error::Group);
        }
        Ok(phone)
    }

    pub(super) fn fingerprint(&self, group: &Group) -> Result<String> {
        Ok(hex::encode(Sha256::digest(format!(
            "v2:{}:{}:{}:{}:{}:{}",
            group.fingerprint()?,
            self.phone_key,
            self.relay_key,
            self.phone_node,
            self.phone_ip,
            self.hub_ip
        ))))
    }
}

fn private_dir(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    vault::check_dir(path)
}

fn keep(path: &Path, bytes: &[u8]) -> Result<()> {
    match vault::read(path, true)? {
        None => vault::atomic(path, bytes),
        Some(saved) if saved == bytes => Ok(()),
        _ => Err(Error::Identity),
    }
}

/// One-time marker inside the paired development app's private container.
/// Never use a server-provided group or a remotely supplied private key.
pub fn prepare_phone(root: &Path) -> Result<()> {
    private_dir(root)?;
    private_dir(&root.join("exchange"))?;
    if !root.join("group.json").try_exists()? {
        keep(&root.join("enroll"), b"phone-v2")?;
    }
    Ok(())
}

#[derive(Serialize)]
struct PublicIdentity<'a> {
    public_key: String,
    node_id: &'a str,
    ip: Ipv4Addr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    group: Group,
    phone: Pairing,
}

/// Public verification data available to the paired Mac. A lost or replaced
/// embedded Tailscale identity needs explicit re-enrollment.
pub fn identify(root: &Path, device: &Device, node: &str, ip: Ipv4Addr) -> Result<()> {
    if !tailnet(ip) || node.is_empty() {
        return Err(Error::Identity);
    }
    device.enroll(root)?;
    let info = PublicIdentity {
        public_key: device.public_key(),
        node_id: node,
        ip,
    };
    keep(
        &root.join("phone-public.json"),
        &serde_json::to_vec(&info).map_err(|_| Error::Invalid)?,
    )
}

pub fn accept(root: &Path, device: &Device, node: &str, ip: Ipv4Addr) -> Result<()> {
    let path = root.join("invite.json");
    let Some(raw) = vault::read(&path, false)? else {
        return Ok(());
    };
    let Invitation { group, phone } = serde_json::from_slice(&raw).map_err(|_| Error::Group)?;
    phone.validate(&group)?;
    if phone.phone_key != device.public_key() || phone.phone_ip != ip || phone.phone_node != node {
        return Err(Error::Identity);
    }
    let _lock = vault::lock(root)?;
    keep(
        &root.join(PHONE_FILE),
        &serde_json::to_vec(&phone).map_err(|_| Error::Group)?,
    )?;
    keep(
        &root.join("group.json"),
        &serde_json::to_vec(&group).map_err(|_| Error::Group)?,
    )?;
    fs::remove_file(path)?;
    if root.join("enroll").try_exists()? {
        fs::remove_file(root.join("enroll"))?;
    }
    Ok(())
}

/// Neither party can supply paths, file counts or deletion instructions.
/// A round is exactly one slot per desktop per other writer in each direction.
struct Channel {
    base: PathBuf,
    fingerprint: String,
    other: vault::Public,
    device: Device,
    scopes: Vec<String>,
}

impl Channel {
    fn paths(&self, upload: bool) -> Vec<PathBuf> {
        self.scopes
            .iter()
            .flat_map(|scope| {
                (0..COUNT).map(move |i| {
                    let (from, to) = if upload { (COUNT, i) } else { (i, COUNT) };
                    slot(&self.base, &self.fingerprint, scope, from, to).0
                })
            })
            .collect()
    }

    fn send(&self, io: &mut impl Write, aad: &[u8], upload: bool) -> Result<usize> {
        let mut hash = Sha256::new();
        let mut count = 0;
        for path in self.paths(upload) {
            let data = vault::read(&path, false)?.unwrap_or_default();
            if data.len() > MAX_FRAME || (!data.is_empty() && data.len() < 48) {
                return Err(Error::Invalid);
            }
            if !data.is_empty() {
                count += 1;
            }
            let size = (data.len() as u32).to_be_bytes();
            hash.update(size);
            hash.update(&data);
            io.write_all(&size)?;
            io.write_all(&data)?;
        }
        let digest: [u8; 32] = hash.finalize().into();
        let proof = self.device.seal(&self.other, aad, &digest)?;
        io.write_all(&(proof.len() as u32).to_be_bytes())?;
        io.write_all(&proof)?;
        io.flush()?;
        Ok(count)
    }

    fn receive(&self, io: &mut impl Read, aad: &[u8], upload: bool) -> Result<usize> {
        fn frame(io: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
            let mut len = [0; 4];
            io.read_exact(&mut len)?;
            let n = u32::from_be_bytes(len) as usize;
            if n > limit || (n != 0 && n < 48) {
                return Err(Error::Invalid);
            }
            let mut bytes = vec![0; n];
            io.read_exact(&mut bytes)?;
            Ok(bytes)
        }
        let mut hash = Sha256::new();
        let mut files = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let data = frame(io, MAX_FRAME)?;
            hash.update((data.len() as u32).to_be_bytes());
            hash.update(&data);
            files.push(data);
        }
        let proof = frame(io, 512)?;
        let expected: [u8; 32] = self.device.open(&self.other, aad, &proof)?;
        let actual: [u8; 32] = hash.finalize().into();
        if expected != actual {
            return Err(Error::Crypto);
        }
        // Do not write even a single file before verifying the complete batch.
        let mut count = 0;
        for (path, bytes) in self.paths(upload).iter().zip(files) {
            if bytes.is_empty() {
                continue;
            }
            count += 1;
            if vault::read(path, false)?.as_ref() != Some(&bytes) {
                vault::atomic(path, &bytes)?;
            }
        }
        Ok(count)
    }

    fn transfer(&self, io: &mut (impl Read + Write), phone: bool) -> Result<Counts> {
        let mut nonce = [0; 64];
        let local = if phone { 0..32 } else { 32..64 };
        let peer = if phone { 32..64 } else { 0..32 };
        nonce[local.clone()].copy_from_slice(&rand::random::<[u8; 32]>());
        io.write_all(&nonce[local])?;
        io.flush()?;
        io.read_exact(&mut nonce[peer])?;
        let context = format!("Mobilzoom/2/{}/{}", self.fingerprint, hex::encode(nonce));
        let up = format!("{context}/upload");
        let down = format!("{context}/download");
        let (sent, received) = if phone {
            let sent = self.send(io, up.as_bytes(), true)?;
            (sent, self.receive(io, down.as_bytes(), false)?)
        } else {
            let received = self.receive(io, up.as_bytes(), true)?;
            (self.send(io, down.as_bytes(), false)?, received)
        };
        Ok(Counts { sent, received })
    }
}

#[derive(Serialize, Default)]
pub struct Counts {
    pub sent: usize,
    pub received: usize,
}

pub fn record(root: &Path, result: Option<&Counts>) -> Result<()> {
    let status = serde_json::json!({"connected":result.is_some(), "counts":result});
    let data = serde_json::to_vec(&status).map_err(|_| Error::Invalid)?;
    let path = root.join("phone-status.json");
    if vault::read(&path, true)?.as_ref() != Some(&data) {
        vault::atomic(&path, &data)?;
    }
    Ok(())
}

/// Created under the replica lock. No lock or access to OS login values
/// is needed during a network call.
pub struct Client {
    pub hub_ip: Ipv4Addr,
    pub hub_node: String,
    pub hub_dns: String,
    channel: Channel,
}

impl Client {
    pub fn open(root: &Path, device: Device, node_id: &str, ip: Ipv4Addr) -> Result<Self> {
        let replica = Replica::open(root, device)?;
        let p = replica.companion.as_ref().ok_or(Error::Group)?;
        if replica.me != COUNT || p.phone_node != node_id || p.phone_ip != ip {
            return Err(Error::Identity);
        }
        let hub = &replica.group.members[0];
        Ok(Self {
            hub_ip: p.hub_ip,
            hub_node: hub.node_id.clone(),
            hub_dns: hub.dns.clone(),
            channel: Channel {
                base: root.to_owned(),
                fingerprint: replica.fingerprint,
                other: vault::parse_public(&p.relay_key)?,
                device: replica.device,
                scopes: replica.group.members.iter().map(|m| m.scope()).collect(),
            },
        })
    }

    pub fn exchange(&self, io: &mut (impl Read + Write)) -> Result<Counts> {
        self.channel.transfer(io, true)
    }
}

/// Independent transport-only identity. This process does not link a keyring
/// API and cannot open any of the login envelopes it carries.
pub struct Relay {
    pub address: SocketAddrV4,
    pub phone_ip: Ipv4Addr,
    channel: Channel,
}

pub fn init_relay(dir: &Path) -> Result<()> {
    private_dir(dir)?;
    let _lock = vault::lock(dir)?;
    let key = dir.join("transport.key");
    let public = dir.join("transport.pub");
    let device = match vault::read(&key, true)?.map(zeroize::Zeroizing::new) {
        Some(bytes) => Device::load(&bytes)?,
        None if !public.try_exists()? => {
            let bytes = Device::generate();
            vault::atomic(&key, &bytes)?;
            Device::load(&bytes)?
        }
        None => return Err(Error::Identity),
    };
    keep(&public, device.public_key().as_bytes())
}

impl Relay {
    pub fn open(root: &Path, dir: &Path) -> Result<Self> {
        vault::check_dir(root)?;
        vault::check_dir(&root.join("exchange"))?;
        vault::check_dir(dir)?;
        let raw = vault::read(&root.join("group.json"), true)?.ok_or(Error::Group)?;
        let group: Group = serde_json::from_slice(&raw).map_err(|_| Error::Group)?;
        let config = Pairing::read(root)?.ok_or(Error::Group)?;
        let other = config.validate(&group)?;
        let key = zeroize::Zeroizing::new(
            vault::read(&dir.join("transport.key"), true)?.ok_or(Error::Identity)?,
        );
        let device = Device::load(&key)?;
        if device.public_key() != config.relay_key
            || vault::read(&root.join("device.pub"), true)?.as_deref()
                != Some(group.members[0].public_key.as_bytes())
        {
            return Err(Error::Identity);
        }
        let fingerprint = config.fingerprint(&group)?;
        keep(&dir.join("paired.sha256"), fingerprint.as_bytes())?;
        Ok(Self {
            address: SocketAddrV4::new(config.hub_ip, PORT),
            phone_ip: config.phone_ip,
            channel: Channel {
                base: root.to_owned(),
                fingerprint,
                other,
                device,
                scopes: group.members.iter().map(|m| m.scope()).collect(),
            },
        })
    }

    pub fn exchange(&self, io: &mut (impl Read + Write), source: Ipv4Addr) -> Result<Counts> {
        if source != self.phone_ip {
            return Err(Error::Identity);
        }
        self.channel.transfer(io, false)
    }
}

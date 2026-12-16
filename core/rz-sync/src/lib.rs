//! Authenticated replication between five desktops and one optional phone.
//! Callers supply scoped VNC logins. No keyring enumeration.
pub mod phone;
mod replica;
mod vault;

use replica::{State, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
pub use vault::Device;
use zeroize::{Zeroize, ZeroizeOnDrop};

const COUNT: usize = 5;
pub type Result<T> = std::result::Result<T, Error>;

/// Never propagate platform, parser or cryptographic details to telemetry.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Io,
    Group,
    Identity,
    Invalid,
    Crypto,
    Permissions,
    Busy,
    History,
    Stale,
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, Zeroize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    Apple,
    TlsPlain,
    TlsVnc,
}

#[derive(Clone, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub username: String,
    pub password: String,
    pub method: Method,
}

impl PartialEq for Login {
    fn eq(&self, other: &Self) -> bool {
        use subtle::ConstantTimeEq;
        self.method == other.method
            && self.username == other.username
            && bool::from(self.password.as_bytes().ct_eq(other.password.as_bytes()))
    }
}

impl Login {
    fn validate(&self, target: &Member) -> Result<()> {
        if self.method != target.method
            || self.password.is_empty()
            || self.password.len() > 4096
            || self.username.len() > 512
            || self.username.contains('\0')
            || self.password.contains('\0')
            || (self.method != Method::TlsVnc && self.username.is_empty())
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub name: String,
    pub dns: String,
    pub node_id: String,
    pub public_key: String,
    pub method: Method,
}

impl Member {
    pub fn scope(&self) -> String {
        scope(&self.node_id, 5900)
    }
}

pub fn scope(node_id: &str, port: u16) -> String {
    format!("{:x}", Sha256::digest(format!("node:{node_id}:{port}")))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    version: u8,
    members: [Member; COUNT],
}

/// Query routing without unlocking the keyring or publishing anything.
/// A successful match still requires Replica::open and live node identity.
pub fn configured_for(root: &Path, dns: &str) -> Result<bool> {
    vault::check_dir(root)?;
    let raw = vault::read(&root.join("group.json"), true)?.ok_or(Error::Group)?;
    let group: Group = serde_json::from_slice(&raw).map_err(|_| Error::Group)?;
    Ok(group
        .members
        .iter()
        .any(|member| member.dns.eq_ignore_ascii_case(dns)))
}

pub enum Action {
    Refresh,
    Saved,
    /// Forget on this computer. Peer copies are independent.
    Pause,
    Choose(String),
}

#[derive(Clone)]
pub struct Choice {
    pub source: String,
    pub token: String,
}

pub struct Report {
    pub apply: Option<Login>,
    pub choices: Vec<Choice>,
    pub paused: bool,
}

/// Local diagnostics for first-run setup. Counts only, never device names,
/// usernames, versions, keys, login details or network addresses.
#[derive(Default, Serialize)]
pub struct Health {
    pub checked: usize,
    pub ready: usize,
    pub conflicts: usize,
    pub paused: usize,
    pub errors: usize,
}

impl Health {
    pub fn record(&self, root: &Path) -> Result<()> {
        let path = root.join("status.json");
        let data = serde_json::to_vec(self).map_err(|_| Error::Invalid)?;
        if vault::read(&path, true)?.as_deref() != Some(data.as_slice()) {
            vault::atomic(&path, &data)?;
        }
        Ok(())
    }
}

pub struct Replica {
    root: PathBuf,
    group: Group,
    keys: Vec<vault::Public>,
    fingerprint: String,
    previous: Option<String>,
    companion: Option<phone::Pairing>,
    device: Device,
    me: usize,
    _lock: File,
}

impl Group {
    fn keys(&self) -> Result<Vec<vault::Public>> {
        if self.version != 1 {
            return Err(Error::Group);
        }
        let mut keys = Vec::new();
        for (i, member) in self.members.iter().enumerate() {
            let key = vault::parse_public(&member.public_key)?;
            if member.node_id.is_empty()
                || member.node_id.len() > 128
                || !member
                    .node_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                || member.name.is_empty()
                || member.name.len() > 64
                || !member
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !member.dns.starts_with(&format!("{}.", member.name))
                || !member.dns.ends_with(".ts.net")
                || member.dns.len() > 253
                || !member
                    .dns
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
                || keys.contains(&key)
                || self.members[..i]
                    .iter()
                    .any(|x| x.node_id == member.node_id || x.name == member.name)
            {
                return Err(Error::Group);
            }
            keys.push(key);
        }
        Ok(keys)
    }

    fn fingerprint(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(
            serde_json::to_vec(self).map_err(|_| Error::Group)?,
        )))
    }
}

fn slot(root: &Path, fingerprint: &str, scope: &str, from: usize, to: usize) -> (PathBuf, String) {
    let local = from == to;
    let domain = if local { "local" } else { "exchange" };
    let aad = format!("v1:{fingerprint}:{domain}:{scope}:{from}:{to}");
    let name = format!("{:x}.rz", Sha256::digest(aad.as_bytes()));
    let dir = if local {
        root.to_owned()
    } else {
        root.join("exchange")
    };
    (dir.join(name), aad)
}

impl Replica {
    pub fn open(root: &Path, device: Device) -> Result<Self> {
        let lock = vault::lock(root)?;
        vault::check_dir(&root.join("exchange"))?;
        let bytes = vault::read(&root.join("group.json"), true)?.ok_or(Error::Group)?;
        let group: Group = serde_json::from_slice(&bytes).map_err(|_| Error::Group)?;
        let mut keys = group.keys()?;
        let mut fingerprint = group.fingerprint()?;
        let companion = phone::Pairing::read(root)?;
        let mut previous = None;
        if let Some(pair) = &companion {
            keys.push(pair.validate(&group)?);
            previous = Some(fingerprint);
            fingerprint = pair.fingerprint(&group)?;
        }
        let public = device.public_key();
        let key = vault::parse_public(&public)?;
        let me = keys.iter().position(|k| k == &key).ok_or(Error::Identity)?;
        if vault::read(&root.join("device.pub"), true)?.as_deref() != Some(public.as_bytes()) {
            return Err(Error::Identity);
        }
        let pin = root.join("paired.sha256");
        match vault::read(&pin, true)? {
            Some(bytes) if companion.is_none() || bytes != fingerprint.as_bytes() => {
                return Err(Error::Identity);
            }
            None if companion.is_some() => vault::atomic(&pin, fingerprint.as_bytes())?,
            _ => {}
        }
        Ok(Self {
            root: root.to_owned(),
            group,
            keys,
            fingerprint,
            previous,
            companion,
            device,
            me,
            _lock: lock,
        })
    }

    pub fn members(&self) -> &[Member] {
        &self.group.members
    }

    pub fn member(&self, scope: &str) -> Option<&Member> {
        self.members().iter().find(|m| m.scope() == scope)
    }

    // The roster, protocol, desktop, direction and storage domain are bound
    // to every message. No filenames or destinations come from the network.
    fn path(&self, scope: &str, from: usize, to: usize) -> (PathBuf, String) {
        slot(&self.root, &self.fingerprint, scope, from, to)
    }

    /// A new group gets independent slots. Keep the desktop-only snapshots
    /// intact and preserve any local opt-out before receiving peer logins.
    fn bootstrap(&self, scope: &str, has_login: bool) -> Result<State> {
        let mut state = State::default();
        if self.me < COUNT
            && let Some(previous) = &self.previous
        {
            let (path, aad) = slot(&self.root, previous, scope, self.me, self.me);
            if let Some(bytes) = vault::read(&path, true)? {
                let old: State = self
                    .device
                    .open(&self.keys[self.me], aad.as_bytes(), &bytes)?;
                if old.dirty || old.conflict() {
                    return Err(Error::History);
                }
                state.paused = old.paused || (!has_login && old.had_login());
            }
        }
        Ok(state)
    }

    fn store(&self, scope: &str, state: &State) -> Result<()> {
        let (path, aad) = self.path(scope, self.me, self.me);
        let sealed = self
            .device
            .seal(&self.keys[self.me], aad.as_bytes(), state)?;
        vault::atomic(&path, &sealed)
    }

    fn flush(&self, scope: &str, state: &mut State) -> Result<()> {
        if !state.dirty {
            return Ok(());
        }
        let own = state
            .heads
            .iter()
            .find(|v| v.author == self.me)
            .ok_or(Error::History)?;
        for (to, key) in self.keys.iter().enumerate() {
            if to == self.me {
                continue;
            }
            let (path, aad) = self.path(scope, self.me, to);
            vault::atomic(&path, &self.device.seal(key, aad.as_bytes(), own)?)?;
        }
        state.dirty = false;
        self.store(scope, state)
    }

    pub fn sync(&self, scope: &str, local: Option<Login>, action: Action) -> Result<Report> {
        let member = self.member(scope).ok_or(Error::Group)?;
        if let Some(login) = &local {
            login.validate(member)?;
        }
        let (path, aad) = self.path(scope, self.me, self.me);
        let mut state: State = match vault::read(&path, true)? {
            Some(bytes) => self
                .device
                .open(&self.keys[self.me], aad.as_bytes(), &bytes)?,
            None => {
                // Never restart this writer's clock if its snapshot was lost.
                for i in 0..self.keys.len() {
                    if i != self.me && self.path(scope, self.me, i).0.try_exists()? {
                        return Err(Error::History);
                    }
                }
                self.bootstrap(scope, local.is_some())?
            }
        };
        self.flush(scope, &mut state)?;
        let original = state.clone();
        state.observe(self.me, local, &action)?;
        if !state.paused {
            for (from, author) in self.keys.iter().enumerate() {
                if from == self.me {
                    continue;
                }
                let (path, aad) = self.path(scope, from, self.me);
                if let Some(bytes) = vault::read(&path, false)? {
                    let incoming: Version = self.device.open(author, aad.as_bytes(), &bytes)?;
                    if incoming.author != from
                        || incoming.clock[from] == 0
                        || (self.companion.is_none() && incoming.clock[COUNT] != 0)
                    {
                        return Err(Error::Invalid);
                    }
                    incoming.login.validate(member)?;
                    state.merge(self.me, incoming)?;
                }
            }
        }
        if let Action::Choose(token) = &action {
            state.choose(self.me, scope, token)?;
        }
        if state != original {
            // Journal first. A crash partway through fan-out can safely retry.
            self.store(scope, &state)?;
            self.flush(scope, &mut state)?;
        }
        Ok(Report {
            apply: state.desired(),
            choices: state.choices(scope, self.members()),
            paused: state.paused,
        })
    }
}

#[cfg(test)]
mod tests;

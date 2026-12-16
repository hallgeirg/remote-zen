//! Local keys come from the OS vault. The replicated directory contains
//! only individually addressed Auth-mode HPKE messages (RFC 9180).
use super::{Error, Result};
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::X25519HkdfSha256, single_shot_open, single_shot_seal,
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use zeroize::{Zeroize, Zeroizing};

type Suite = X25519HkdfSha256;
pub(crate) type Public = <Suite as Kem>::PublicKey;
pub struct Device(<Suite as Kem>::PrivateKey);

const INFO: &[u8] = b"Remote Zen / desktop sync / v1";
const LIMIT: u64 = 256 * 1024;

pub(crate) fn parse_public(hex_key: &str) -> Result<Public> {
    let bytes = hex::decode(hex_key).map_err(|_| Error::Group)?;
    if bytes == [0; 32] {
        return Err(Error::Group);
    }
    Public::from_bytes(&bytes).map_err(|_| Error::Group)
}

impl Device {
    /// For initial enrollment only. Persist in the device's keyring before
    /// advertising the public key. Never replace a lost key automatically.
    pub fn generate() -> Zeroizing<Vec<u8>> {
        let (key, _) = Suite::gen_keypair(&mut rand::rng());
        let mut bytes = key.to_bytes();
        let result = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        result
    }

    pub fn load(bytes: &[u8]) -> Result<Self> {
        if bytes == [0; 32] {
            return Err(Error::Identity);
        }
        <Suite as Kem>::PrivateKey::from_bytes(bytes)
            .map(Self)
            .map_err(|_| Error::Identity)
    }

    pub fn public_key(&self) -> String {
        hex::encode(Suite::sk_to_pk(&self.0).to_bytes())
    }

    pub fn enroll(&self, root: &Path) -> Result<()> {
        check_dir(root)?;
        let path = root.join("device.pub");
        let key = self.public_key();
        match read(&path, true)? {
            None if !root.join("group.json").try_exists()? => atomic(&path, key.as_bytes()),
            Some(bytes) if bytes == key.as_bytes() => Ok(()),
            _ => Err(Error::Identity),
        }
    }

    pub(crate) fn seal(
        &self,
        recipient: &Public,
        context: &[u8],
        value: &impl Serialize,
    ) -> Result<Vec<u8>> {
        let clear = Zeroizing::new(serde_json::to_vec(value).map_err(|_| Error::Invalid)?);
        let sender = OpModeS::Auth((self.0.clone(), Suite::sk_to_pk(&self.0)));
        let (enc, ciphertext) = single_shot_seal::<ChaCha20Poly1305, HkdfSha256, Suite, _>(
            &sender,
            recipient,
            INFO,
            &clear,
            context,
            &mut rand::rng(),
        )
        .map_err(|_| Error::Crypto)?;
        let mut bytes = enc.to_bytes().to_vec();
        bytes.extend_from_slice(&ciphertext);
        if bytes.len() as u64 > LIMIT {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }

    pub(crate) fn open<T: DeserializeOwned>(
        &self,
        author: &Public,
        context: &[u8],
        message: &[u8],
    ) -> Result<T> {
        let (enc, ciphertext) = message.split_at_checked(32).ok_or(Error::Invalid)?;
        let enc = <Suite as Kem>::EncappedKey::from_bytes(enc).map_err(|_| Error::Crypto)?;
        let clear = Zeroizing::new(
            single_shot_open::<ChaCha20Poly1305, HkdfSha256, Suite>(
                &OpModeR::Auth(author.clone()),
                &self.0,
                &enc,
                INFO,
                ciphertext,
                context,
            )
            .map_err(|_| Error::Crypto)?,
        );
        serde_json::from_slice(&clear).map_err(|_| Error::Invalid)
    }
}

fn private(meta: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no pointers and has no preconditions.
    meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0
}

pub(crate) fn check_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && private(&meta) {
        Ok(())
    } else {
        Err(Error::Permissions)
    }
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    options
}

pub(crate) fn lock(root: &Path) -> Result<File> {
    check_dir(root)?;
    let lock = options()
        .write(true)
        .create(true)
        .open(root.join(".lock"))?;
    let meta = lock.metadata()?;
    if !meta.is_file() || !private(&meta) || meta.nlink() != 1 {
        return Err(Error::Permissions);
    }
    lock.try_lock().map_err(|_| Error::Busy)?;
    Ok(lock)
}

/// Only a missing file means "no update". A broken link, a partial record,
/// a protected file or an invalid envelope must never mean deletion.
pub(crate) fn read(path: &Path, local: bool) -> Result<Option<Vec<u8>>> {
    let file = match options().read(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || (local && !private(&meta)) {
        return Err(Error::Permissions);
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(Error::Invalid);
    }
    Ok(Some(data))
}

/// The temporary file is itself ciphertext, or public enrollment data.
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(Error::Permissions)?;
    check_dir(parent)?;
    let tmp = parent.join(format!(".rz-{:032x}.tmp", rand::random::<u128>()));
    let mut file = options().create_new(true).write(true).open(&tmp)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

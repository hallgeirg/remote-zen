//! Atomic persistence for the saved host list (`hosts.json`).

use crate::{CoreError, DesktopKind, Host, conn};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const HOSTS_FILE: &str = "hosts.json";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A host as it is stored. Apps from before TailRemote give up on the whole list over
/// a desktop kind they don't know, and then save over it. So TailRemote is written as
/// no desktop, plus a field those apps skip.
#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    host: Host,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tailremote: bool,
}

impl From<Host> for Stored {
    fn from(mut host: Host) -> Self {
        let tailremote = host.desktop == DesktopKind::TailRemote;
        if tailremote {
            host.desktop = DesktopKind::None;
        }
        Stored { host, tailremote }
    }
}

impl From<Stored> for Host {
    fn from(Stored { mut host, tailremote }: Stored) -> Self {
        if tailremote {
            host.desktop = DesktopKind::TailRemote;
        }
        host
    }
}

pub(crate) struct HostStore {
    dir: PathBuf,
    hosts: Mutex<Vec<Host>>,
}

impl HostStore {
    pub(crate) fn open(dir: PathBuf) -> Self {
        let hosts = load(&dir);
        Self { dir, hosts: Mutex::new(hosts) }
    }

    pub(crate) fn list(&self) -> Vec<Host> {
        self.hosts.lock().unwrap().clone()
    }

    pub(crate) fn save(&self, host: Host) -> Result<(), CoreError> {
        let mut hs = self.hosts.lock().unwrap();
        let mut next = hs.clone();
        match next.iter_mut().find(|h| h.id == host.id) {
            Some(h) => *h = host,
            None => next.push(host),
        }
        write_atomic(&self.dir, &next)?;
        *hs = next;
        Ok(())
    }

    pub(crate) fn set_login(
        &self,
        id: &str,
        ssh_user: Option<String>,
        desktop_user: Option<String>,
    ) -> Result<Host, CoreError> {
        let mut hs = self.hosts.lock().unwrap();
        let mut next = hs.clone();
        let h = next
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or_else(|| conn("this host was removed"))?;
        if let Some(u) = ssh_user {
            h.ssh_user = u;
        }
        if let Some(u) = desktop_user {
            h.desktop_user = u;
        }
        let updated = h.clone();
        write_atomic(&self.dir, &next)?;
        *hs = next;
        Ok(updated)
    }

    pub(crate) fn delete(&self, id: &str) -> Result<(), CoreError> {
        let mut hs = self.hosts.lock().unwrap();
        let mut next = hs.clone();
        next.retain(|h| h.id != id);
        write_atomic(&self.dir, &next)?;
        *hs = next;
        Ok(())
    }
}

pub(crate) fn load(dir: &Path) -> Vec<Host> {
    std::fs::read(dir.join(HOSTS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Stored>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .map(Host::from)
        .collect()
}

/// Writes `hosts.json` atomically via a unique temporary file in the same
/// directory, syncing and closing it before renaming over the target.
pub(crate) fn write_atomic(dir: &Path, hosts: &[Host]) -> Result<(), CoreError> {
    let stored: Vec<Stored> = hosts.iter().cloned().map(Stored::from).collect();
    let json = serde_json::to_vec_pretty(&stored).map_err(conn)?;
    std::fs::create_dir_all(dir).map_err(conn)?;

    let target = dir.join(HOSTS_FILE);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{HOSTS_FILE}.{}.{seq}.tmp", std::process::id()));

    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &target)?;
        Ok(())
    })();

    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(conn(e));
    }

    Ok(())
}

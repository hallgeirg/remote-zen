//! UniFFI `Terminal` session handle and SSH command/upload/unlock helpers.

use crate::dialer::Dialer;
use crate::{CoreError, Host, UploadProgress, conn, remote};
use rz_common::TrustStore;
use std::sync::Arc;
use std::time::Duration;

#[derive(uniffi::Object)]
pub struct Terminal {
    s: rz_ssh::SshSession,
}

impl Terminal {
    pub(crate) fn new(s: rz_ssh::SshSession) -> Self {
        Self { s }
    }
}

#[uniffi::export]
impl Terminal {
    pub fn write(&self, data: Vec<u8>) {
        self.s.write(data)
    }

    pub fn resize(&self, cols: u32, rows: u32) {
        self.s.resize(cols, rows)
    }

    pub fn close(&self) {
        self.s.close()
    }

    /// Copies files and folders (local paths) into the folder the shell is in, over
    /// this session's connection, keeping names unique there. Returns that folder.
    /// Blocking: call from a background task.
    pub fn upload_files(&self, paths: Vec<String>, progress: Arc<dyn UploadProgress>) -> Result<String, CoreError> {
        let items = paths
            .iter()
            .map(|p| upload_item(std::path::Path::new(p)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(conn)?;
        let (folder, _) = self.s.upload(items, &|sent, total| progress.progress(sent, total))?;
        Ok(folder)
    }
}

pub(crate) struct SshSideChannel {
    pub(crate) rt: Arc<tokio::runtime::Runtime>,
    pub(crate) dialer: Arc<dyn Dialer>,
    pub(crate) trust: Arc<TrustStore>,
    pub(crate) host: Host,
    pub(crate) password: String,
}

impl remote::SideChannel for SshSideChannel {
    fn run(&self, command: &str) -> Result<String, CoreError> {
        exec_ssh_command(&self.rt, self.dialer.as_ref(), &self.trust, &self.host, &self.password, command)
    }
}

pub(crate) fn exec_ssh_command(
    rt: &tokio::runtime::Runtime,
    dialer: &dyn Dialer,
    trust: &Arc<TrustStore>,
    host: &Host,
    ssh_password: &str,
    command: &str,
) -> Result<String, CoreError> {
    let (socket, policy) = dialer.dial(host, host.ssh_port)?;
    let (status, out) = rz_ssh::exec(
        rt,
        socket,
        &format!("{}:{}", host.address, host.ssh_port),
        &host.ssh_user,
        &rz_ssh::SshAuth::Password(ssh_password.to_string()),
        policy,
        trust.clone(),
        command,
        Duration::from_secs(10),
    )?;
    if status != 0 {
        return Err(conn(format!("`{command}` failed: {}", out.trim())));
    }
    Ok(out)
}

pub(crate) fn run_unlock(
    rt: &tokio::runtime::Runtime,
    dialer: &dyn Dialer,
    trust: &Arc<TrustStore>,
    host: &Host,
    password: String,
) -> Result<(), CoreError> {
    let (socket, policy) = dialer.dial(host, host.ssh_port)?;
    let (status, out) = rz_ssh::exec(
        rt,
        socket,
        &format!("{}:{}", host.address, host.ssh_port),
        &host.ssh_user,
        &rz_ssh::SshAuth::Password(password),
        policy,
        trust.clone(),
        rz_ssh::unlock::SCRIPT,
        Duration::from_secs(10),
    )?;
    // GNOME Shell drops the lock screen asynchronously; give it a moment.
    if rz_ssh::unlock::outcome(status, &out).map_err(conn)? > 0 {
        std::thread::sleep(Duration::from_millis(1500));
    }
    Ok(())
}

/// A dropped file, or a folder with everything in it (symbolic links are skipped).
pub(crate) fn upload_item(path: &std::path::Path) -> std::io::Result<rz_ssh::UploadItem> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "upload".into());
    let meta = std::fs::metadata(path)?;
    if !meta.is_dir() {
        let file = rz_ssh::UploadFile { local: path.to_path_buf(), remote: String::new(), size: meta.len() };
        return Ok(rz_ssh::UploadItem { name, is_dir: false, files: vec![file] });
    }
    let mut files = Vec::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                todo.push(e.path());
            } else if t.is_file() {
                let rel = e
                    .path()
                    .strip_prefix(path)
                    .map(|r| r.to_string_lossy().into_owned())
                    .unwrap_or_default();
                files.push(rz_ssh::UploadFile { local: e.path(), remote: rel, size: e.metadata()?.len() });
            }
        }
    }
    Ok(rz_ssh::UploadItem { name, is_dir: true, files })
}

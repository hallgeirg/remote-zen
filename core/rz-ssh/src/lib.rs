//! Terminal control: an interactive SSH shell over a `Socket` (direct or via
//! the tailnet), with host keys checked against the shared trust store.

use rz_common::{NewKeyPolicy, Socket, TrustError, TrustOutcome, TrustStore};
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use russh::keys::{PrivateKey, ssh_key::private::Ed25519Keypair};
use russh::{ChannelMsg, Disconnect};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

#[cfg(test)]
mod tailnet_tests;

/// Receives terminal output. Called from a background thread.
pub trait TerminalSink: Send + Sync {
    fn on_data(&self, data: Vec<u8>);
    fn on_closed(&self, reason: Option<String>);
}

/// A platform-held Ed25519 identity. Only its public half can be exported.
#[derive(Clone)]
pub struct DeviceKey(Arc<PrivateKey>);

impl DeviceKey {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(Arc::new(Ed25519Keypair::from_seed(seed).into()))
    }

    pub fn public(&self) -> Result<String, SshError> {
        self.0.public_key().to_openssh()
            .map_err(|_| SshError::Other("Cannot encode the public SSH key.".into()))
    }
}

/// The mobile enrollment profile accepts only a bare public Ed25519 host key.
pub fn valid_device_host_key(s: &str) -> bool {
    s.len() <= 128 && s.starts_with("ssh-ed25519 ") && s.split_whitespace().count() == 2
        && russh::keys::PublicKey::from_openssh(s).is_ok_and(|key| {
            key.algorithm().is_ed25519() && key.to_openssh().is_ok_and(|canonical| canonical == s)
        })
}

#[derive(Clone)]
pub enum SshAuth {
    Password(String),
    /// OpenSSH private key text (Ed25519 or ECDSA).
    Key { pem: String, passphrase: Option<String> },
    /// Standard OpenSSH, bound to separately verified server keys.
    DeviceKey { key: DeviceKey, host_keys: Vec<String> },
    /// Only for the embedded tailnet transport with a control-plane verified host key.
    Tailscale {
        host_keys: Vec<String>,
        approval: Arc<dyn Fn(String) + Send + Sync>,
    },
}

pub struct SshOptions {
    /// Trust-store key for this server, e.g. `host:22`.
    pub endpoint: String,
    pub user: String,
    pub auth: SshAuth,
    pub cols: u32,
    pub rows: u32,
    pub policy: NewKeyPolicy,
}

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error("authentication failed for {0}")]
    AuthFailed(String),
    #[error("{0}")]
    Other(String),
}

impl From<russh::Error> for SshError {
    fn from(e: russh::Error) -> Self {
        SshError::Other(e.to_string())
    }
}

enum Cmd {
    Data(Vec<u8>),
    Resize(u32, u32),
    Close,
}

/// A running shell. Dropping it closes the connection.
pub struct SshSession {
    tx: mpsc::UnboundedSender<Cmd>,
    pub trust: TrustOutcome,
    handle: Arc<client::Handle<Handler>>,
    rt: tokio::runtime::Handle,
    /// Names the file where the shell left its process id (None: plain shell, no helper).
    token: Option<String>,
}

impl SshSession {
    pub fn write(&self, data: Vec<u8>) {
        let _ = self.tx.send(Cmd::Data(data));
    }
    pub fn resize(&self, cols: u32, rows: u32) {
        let _ = self.tx.send(Cmd::Resize(cols, rows));
    }
    pub fn close(&self) {
        let _ = self.tx.send(Cmd::Close);
    }

    /// Uploads files and folders into the folder the shell is in right now (the
    /// current tmux pane's folder when tmux runs in it), over this session's own
    /// connection. Falls back to the home folder where that can't be found.
    /// Returns the folder and each item's remote path.
    pub fn upload(&self, items: Vec<UploadItem>, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<(String, Vec<String>), SshError> {
        let dir = match &self.token {
            Some(t) => format!(
                r#"p=$(cat "$HOME/{CACHE_DIR}/pid-{t}" 2>/dev/null); d=
if [ -n "$p" ]; then
  t=$(ps -o tty= -p "$p" 2>/dev/null | tr -d ' ')
  case "$t" in ''|'?'|'??') ;; *) d=$(tmux display-message -p -c "/dev/$t" '#{{pane_current_path}}' 2>/dev/null) ;; esac
  [ -n "$d" ] || d=$(readlink "/proc/$p/cwd" 2>/dev/null)
  [ -n "$d" ] || d=$(lsof -a -p "$p" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p' | head -n 1)
fi
[ -d "$d" ] || d="$HOME"
"#
            ),
            None => r#"d="$HOME"; "#.to_string(),
        };
        self.rt.block_on(async {
            let (status, out) = run(&self.handle, &format!("{dir}printf %s \"$d\""), None, &mut 0, 0, progress).await?;
            let folder = if status == 0 && !out.is_empty() { out } else { "~".into() };
            let placed = send_items(&self.handle, &format!("d={}; ", sh(&folder)), &items, progress).await?;
            Ok((folder, placed))
        })
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

struct Handler {
    endpoint: String,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
    result: Arc<Mutex<Option<Result<TrustOutcome, TrustError>>>>,
    expected_keys: Option<Vec<String>>,
    approval: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

/// The SSH banner is remote input. Never open it directly or include it in logs.
fn approval_url(banner: &str) -> Option<&str> {
    banner.split_ascii_whitespace().find(|s| {
        let Some(path) = s.strip_prefix("https://login.tailscale.com/a/") else { return false };
        (1..=512).contains(&path.len()) && path.split('/').all(|part| {
            !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
    })
}

fn tailnet_fingerprints(keys: &[String]) -> Result<Vec<String>, SshError> {
    let pins: Vec<_> = keys.iter()
        .filter_map(|k| russh::keys::PublicKey::from_openssh(k).ok())
        .map(|k| k.fingerprint(HashAlg::Sha256).to_string())
        .collect();
    if pins.is_empty() {
        return Err(SshError::Other("No verified SSH host keys.".into()));
    }
    Ok(pins)
}

/// OpenSSH-style fingerprint (`SHA256:base64`), so people can compare it with `ssh-keygen -lf`.
pub fn host_key_fingerprint(k: &PublicKeyOrCertificate) -> String {
    let key = match k {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
        PublicKeyOrCertificate::Certificate(c) => russh::keys::PublicKey::from(c.public_key().clone()),
    };
    key.fingerprint(HashAlg::Sha256).to_string()
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn auth_banner(&mut self, banner: &str, _: &mut client::Session) -> Result<(), Self::Error> {
        if let (Some(show), Some(url)) = (&self.approval, approval_url(banner)) {
            show(url.to_owned());
        }
        Ok(())
    }

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = host_key_fingerprint(key);
        if self.expected_keys.as_ref().is_some_and(|keys| !keys.contains(&fp)) {
            // Do not add a mismatched key to local trust or offer a trust override.
            return Ok(false);
        }
        let r = self.store.check(&format!("ssh:{}", self.endpoint), &fp, self.policy);
        let ok = r.is_ok();
        *self.result.lock().unwrap() = Some(r);
        Ok(ok)
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

fn into_async(s: Socket) -> std::io::Result<Box<dyn Stream>> {
    Ok(match s {
        Socket::Tcp(t) => {
            t.set_nonblocking(true)?;
            Box::new(tokio::net::TcpStream::from_std(t)?)
        }
        Socket::Unix(u) => {
            u.set_nonblocking(true)?;
            Box::new(tokio::net::UnixStream::from_std(u)?)
        }
    })
}

/// Connects, checks the host key, authenticates and starts a shell. Errors
/// (unknown/changed host key, bad password) come back here; after that, output
/// and the end of the session arrive through `sink`.
pub fn connect(
    rt: &Runtime,
    socket: Socket,
    o: SshOptions,
    store: Arc<TrustStore>,
    sink: Arc<dyn TerminalSink>,
) -> Result<SshSession, SshError> {
    let token = format!(
        "{:x}{:x}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
        std::process::id()
    );
    let (handle, channel, trust, token) = rt.block_on(async {
        let (handle, trust) = login(socket, &o.endpoint, &o.user, &o.auth, o.policy, store).await?;
        let channel = handle.channel_open_session().await?;
        let browser = install_browser(&handle).await;
        channel.request_pty(false, "xterm-256color", o.cols, o.rows, 0, 0, &[]).await?;
        let token = if browser {
            channel.exec(false, shell_with_browser(&token)).await?;
            Some(token)
        } else {
            channel.request_shell(false).await?;
            None
        };
        Ok::<_, SshError>((Arc::new(handle), channel, trust, token))
    })?;
    let keep = handle.clone();

    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    rt.spawn(async move {
        let (mut read, write) = channel.split();
        let reason = loop {
            tokio::select! {
                msg = read.wait() => match msg {
                    Some(ChannelMsg::Data { data }) => sink.on_data(data.to_vec()),
                    Some(ChannelMsg::ExtendedData { data, .. }) => sink.on_data(data.to_vec()),
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        if exit_status != 0 { break Some(format!("shell exited with status {exit_status}")) }
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break None,
                    Some(_) => {}
                },
                cmd = rx.recv() => match cmd {
                    Some(Cmd::Data(d)) => { if let Err(e) = write.data(&d[..]).await { break Some(e.to_string()) } }
                    Some(Cmd::Resize(c, r)) => { let _ = write.window_change(c, r, 0, 0).await; }
                    Some(Cmd::Close) | None => break None,
                },
            }
        };
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        sink.on_closed(reason);
    });

    Ok(SshSession { tx, trust, handle: keep, rt: rt.handle().clone(), token })
}

/// Remote Zen's folder on the remote side, under `$HOME`.
const CACHE_DIR: &str = ".cache/remote-zen";
/// Where the browser helper lives on the remote side, under `$HOME`.
const BROWSER_PATH: &str = ".cache/remote-zen/browser";

/// The browser helper: programs that "open a browser" (`gh auth login`, `gcloud auth
/// login`, Python's `webbrowser`) run `$BROWSER <url>`. On a remote machine there is
/// no browser to open, so this hands the link to Remote Zen in an escape sequence
/// (OSC 7701), and Remote Zen offers to open it on this device.
const BROWSER_SCRIPT: &str = r#"#!/bin/sh
# Remote Zen: opens links in the browser on the device you're connecting from.
# Remote Zen's terminal sessions set BROWSER to this file.
( : > /dev/tty ) 2>/dev/null && exec > /dev/tty
for u in "$@"; do
  if [ -n "$TMUX" ]; then
    printf '\033Ptmux;\033\033]7701;%s\007\033\\' "$u"
  else
    printf '\033]7701;%s\007' "$u"
  fi
done
"#;

/// Starts the login shell with BROWSER set to the helper. sshd hands this to the
/// person's own shell (bash, zsh, fish, csh all read it the same way), which hands it to `sh`.
/// It also leaves the shell's process id in `pid-<token>` (`exec` keeps it), so an upload
/// can find the folder the shell is in; files left by shells that are gone are removed.
fn shell_with_browser(token: &str) -> String {
    format!(
        r#"exec sh -c 'c="$HOME/{CACHE_DIR}"; for f in "$c"/pid-*; do [ -f "$f" ] && {{ kill -0 "$(cat "$f")" 2>/dev/null || rm -f "$f"; }}; done; echo $$ > "$c/pid-{token}"; BROWSER="$c/browser"; export BROWSER; exec "${{SHELL:-/bin/sh}}" -l'"#
    )
}

/// Writes the browser helper on the remote side. False where that can't be done
/// (no `sh`, e.g. Windows): the session then gets a plain shell.
async fn install_browser(handle: &client::Handle<Handler>) -> bool {
    let cmd = format!(
        r#"sh -c 'f="$HOME/{BROWSER_PATH}"; mkdir -p "$(dirname "$f")" && cat > "$f.tmp" && chmod 755 "$f.tmp" && mv -f "$f.tmp" "$f" && printf rz-ok'"#
    );
    let work = async {
        let mut channel = handle.channel_open_session().await.ok()?;
        channel.exec(true, cmd.as_str()).await.ok()?;
        channel.data(BROWSER_SCRIPT.as_bytes()).await.ok()?;
        channel.eof().await.ok()?;
        let (mut out, mut status) = (Vec::new(), None);
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Eof | ChannelMsg::Close if status.is_some() => break,
                _ => {}
            }
        }
        Some(status == Some(0) && out.ends_with(b"rz-ok"))
    };
    matches!(tokio::time::timeout(Duration::from_secs(4), work).await, Ok(Some(true)))
}

/// Connects, checks the host key against the trust store and logs in.
async fn login(
    socket: Socket,
    endpoint: &str,
    user: &str,
    auth: &SshAuth,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
) -> Result<(client::Handle<Handler>, TrustOutcome), SshError> {
    let result = Arc::new(Mutex::new(None));
    let (expected_keys, approval) = match auth {
        SshAuth::Tailscale { host_keys, approval } => (Some(tailnet_fingerprints(host_keys)?), Some(approval.clone())),
        SshAuth::DeviceKey { host_keys, .. } => (Some(tailnet_fingerprints(host_keys)?), None),
        _ => (None, None),
    };
    let handler = Handler { endpoint: endpoint.to_string(), policy, store, result: result.clone(), expected_keys, approval };
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let stream = into_async(socket).map_err(|e| SshError::Other(e.to_string()))?;
    let mut handle = match tokio::time::timeout(Duration::from_secs(20), client::connect_stream(config, stream, handler))
        .await.map_err(|_| SshError::Other("SSH handshake timed out.".into()))? {
        Ok(h) => h,
        Err(e) => {
            // A refused host key surfaces as a generic error; report the real reason.
            if let Some(Err(t)) = result.lock().unwrap().take() {
                return Err(SshError::Trust(t));
            }
            if matches!(e, russh::Error::UnknownKey) {
                return Err(SshError::Other("The SSH server key does not match the verified device.".into()));
            }
            return Err(e.into());
        }
    };
    let trust = match result.lock().unwrap().take() {
        Some(Ok(t)) => t,
        Some(Err(t)) => return Err(SshError::Trust(t)),
        None => return Err(SshError::Other("server key was never checked".into())),
    };
    authenticate(&mut handle, user, auth).await?;
    Ok((handle, trust))
}

/// Runs one command (no terminal) and returns its exit status and output
/// (stdout and stderr together). Gives up after `timeout`.
#[allow(clippy::too_many_arguments)]
pub fn exec(
    rt: &Runtime,
    socket: Socket,
    endpoint: &str,
    user: &str,
    auth: &SshAuth,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
    command: &str,
    timeout: Duration,
) -> Result<(u32, String), SshError> {
    rt.block_on(async {
        tokio::time::timeout(timeout, async {
            let (handle, _) = login(socket, endpoint, user, auth, policy, store).await?;
            let mut channel = handle.channel_open_session().await?;
            channel.exec(true, command).await?;
            let (mut out, mut status) = (Vec::new(), None);
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => out.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                    ChannelMsg::Eof | ChannelMsg::Close => {
                        if status.is_some() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            Ok((status.unwrap_or(255), String::from_utf8_lossy(&out).into_owned()))
        })
        .await
        .map_err(|_| SshError::Other(format!("`{command}` took longer than {timeout:?}")))?
    })
}

async fn authenticate(handle: &mut client::Handle<Handler>, user: &str, auth: &SshAuth) -> Result<(), SshError> {
    match auth {
        SshAuth::Tailscale { .. } => {
            // Tailscale authenticates the peer over WireGuard and evaluates its SSH policy.
            let reply = tokio::time::timeout(Duration::from_secs(180), handle.authenticate_none(user))
                .await.map_err(|_| SshError::Other("Tailscale SSH approval timed out.".into()))??;
            if reply.success() { Ok(()) } else { Err(SshError::AuthFailed(user.into())) }
        }
        SshAuth::DeviceKey { key, .. } => {
            let signer = PrivateKeyWithHashAlg::new(key.0.clone(), None);
            let reply = tokio::time::timeout(Duration::from_secs(20), handle.authenticate_publickey(user, signer))
                .await.map_err(|_| SshError::Other("SSH key authentication timed out.".into()))??;
            if reply.success() { Ok(()) } else { Err(SshError::AuthFailed(user.into())) }
        }
        SshAuth::Key { pem, passphrase } => {
            let key = decode_secret_key(pem, passphrase.as_deref()).map_err(|e| SshError::Other(format!("private key: {e}")))?;
            let r = handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), None)).await?;
            if r.success() { Ok(()) } else { Err(SshError::AuthFailed(user.into())) }
        }
        SshAuth::Password(pw) => {
            if handle.authenticate_password(user, pw.as_str()).await?.success() {
                return Ok(());
            }
            // Many servers (macOS, PAM setups) only accept the password through
            // keyboard-interactive. Answer every prompt with it.
            let mut r = handle.authenticate_keyboard_interactive_start(user, None).await?;
            for _ in 0..4 {
                match r {
                    KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        r = handle
                            .authenticate_keyboard_interactive_respond(prompts.iter().map(|_| pw.clone()).collect())
                            .await?;
                    }
                }
            }
            Err(SshError::AuthFailed(user.into()))
        }
    }
}

// ---------------------------------------------------------------- uploads

/// One file to upload: read from `local`, written to `remote` (a path relative to
/// the remote home directory, or to the folder chosen for its batch).
pub struct UploadFile {
    pub local: std::path::PathBuf,
    pub remote: String,
    pub size: u64,
}

/// One dropped item: a file, or a folder with the files inside it.
pub struct UploadItem {
    /// The name it gets on the remote side (made unique there: "a (1).txt").
    pub name: String,
    pub is_dir: bool,
    /// For a file: one entry with `remote` empty. For a folder: its files,
    /// `remote` relative to the folder.
    pub files: Vec<UploadFile>,
}

/// Quotes `s` for a POSIX shell.
fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Shell that picks a free name for `name` in `$d` and leaves it in `$f`.
fn free_name(name: &str, is_dir: bool) -> String {
    let (base, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    format!(
        r#"f="$d/"{n}; i=1; while [ -e "$f" ]; do f="$d/"{b}" ($i)"{e}; i=$((i+1)); done"#,
        n = sh(name),
        b = sh(base),
        e = sh(ext)
    )
}

/// Uploads dropped files and folders into `folder` (relative to the remote home,
/// e.g. "Downloads") over one SSH login. Plain `sh`, `mkdir` and `cat` on the
/// remote side, so it works on Linux and macOS without SFTP. `progress(sent, total)`
/// is called as bytes go out. Returns each item's remote path.
#[allow(clippy::too_many_arguments)]
pub fn upload(
    rt: &Runtime,
    socket: Socket,
    endpoint: &str,
    user: &str,
    auth: &SshAuth,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
    folder: &str,
    items: Vec<UploadItem>,
    progress: &(dyn Fn(u64, u64) + Sync),
) -> Result<Vec<String>, SshError> {
    rt.block_on(async {
        let (handle, _) = login(socket, endpoint, user, auth, policy, store).await?;
        let d = format!(r#"d="$HOME"/{}; mkdir -p "$d" || exit 1; "#, sh(folder));
        let placed = send_items(&handle, &d, &items, progress).await?;
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        Ok(placed)
    })
}

/// Sends `items` into the folder `$d` that the shell snippet `d` sets.
async fn send_items(
    handle: &client::Handle<Handler>,
    d: &str,
    items: &[UploadItem],
    progress: &(dyn Fn(u64, u64) + Sync),
) -> Result<Vec<String>, SshError> {
    let total: u64 = items.iter().flat_map(|i| &i.files).map(|f| f.size).sum();
    let mut sent = 0u64;
    let mut placed = Vec::new();
    progress(0, total);
    for item in items {
        let pick = free_name(&item.name, item.is_dir);
        if item.is_dir {
            let (status, out) = run(handle, &format!(r#"{d}{pick}; mkdir "$f" && printf %s "$f""#), None, &mut sent, total, progress).await?;
            if status != 0 {
                return Err(SshError::Other(format!("couldn't make the folder {}: {}", item.name, out.trim())));
            }
            for file in &item.files {
                let target = format!("{}/{}", out, file.remote);
                let cmd = format!(r#"t={}; mkdir -p "$(dirname "$t")" && cat > "$t""#, sh(&target));
                let (status, err) = run(handle, &cmd, Some(&file.local), &mut sent, total, progress).await?;
                if status != 0 {
                    return Err(SshError::Other(format!("couldn't write {}: {}", target, err.trim())));
                }
            }
            placed.push(out);
        } else {
            let Some(file) = item.files.first() else { continue };
            let cmd = format!(r#"{d}{pick}; cat > "$f" && printf %s "$f""#);
            let (status, out) = run(handle, &cmd, Some(&file.local), &mut sent, total, progress).await?;
            if status != 0 {
                return Err(SshError::Other(format!("couldn't write {}: {}", item.name, out.trim())));
            }
            placed.push(out);
        }
    }
    Ok(placed)
}

/// Runs `command` with the file at `input` (if any) as its standard input.
/// Returns the exit status and what it printed.
async fn run(
    handle: &client::Handle<Handler>,
    command: &str,
    input: Option<&std::path::Path>,
    sent: &mut u64,
    total: u64,
    progress: &(dyn Fn(u64, u64) + Sync),
) -> Result<(u32, String), SshError> {
    use tokio::io::AsyncReadExt as _;
    let mut channel = handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    if let Some(path) = input {
        let mut file = tokio::fs::File::open(path).await.map_err(|e| SshError::Other(format!("{}: {e}", path.display())))?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = file.read(&mut buf).await.map_err(|e| SshError::Other(format!("{}: {e}", path.display())))?;
            if n == 0 {
                break;
            }
            channel.data(&buf[..n]).await?;
            *sent += n as u64;
            progress(*sent, total);
        }
    }
    channel.eof().await?;
    let (mut out, mut status) = (Vec::new(), None);
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => out.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Eof | ChannelMsg::Close => {
                if status.is_some() {
                    break;
                }
            }
            _ => {}
        }
    }
    Ok((status.unwrap_or(255), String::from_utf8_lossy(&out).into_owned()))
}

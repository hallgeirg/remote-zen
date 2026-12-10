//! Terminal control: an interactive SSH shell over a `Socket` (direct or via
//! the tailnet), with host keys checked against the shared trust store.

use rz_common::{NewKeyPolicy, Socket, TrustError, TrustOutcome, TrustStore};
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use russh::{ChannelMsg, Disconnect};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

/// Receives terminal output. Called from a background thread.
pub trait TerminalSink: Send + Sync {
    fn on_data(&self, data: Vec<u8>);
    fn on_closed(&self, reason: Option<String>);
}

#[derive(Clone, Debug)]
pub enum SshAuth {
    Password(String),
    /// OpenSSH private key text (Ed25519 or ECDSA).
    Key { pem: String, passphrase: Option<String> },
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

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = host_key_fingerprint(key);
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
    let (handle, channel, trust) = rt.block_on(async {
        let (handle, trust) = login(socket, &o.endpoint, &o.user, &o.auth, o.policy, store).await?;
        let channel = handle.channel_open_session().await?;
        channel.request_pty(false, "xterm-256color", o.cols, o.rows, 0, 0, &[]).await?;
        channel.request_shell(false).await?;
        Ok::<_, SshError>((handle, channel, trust))
    })?;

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

    Ok(SshSession { tx, trust })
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
    let handler = Handler { endpoint: endpoint.to_string(), policy, store, result: result.clone() };
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let stream = into_async(socket).map_err(|e| SshError::Other(e.to_string()))?;
    let mut handle = match client::connect_stream(config, stream, handler).await {
        Ok(h) => h,
        Err(e) => {
            // A refused host key surfaces as a generic error; report the real reason.
            if let Some(Err(t)) = result.lock().unwrap().take() {
                return Err(SshError::Trust(t));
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

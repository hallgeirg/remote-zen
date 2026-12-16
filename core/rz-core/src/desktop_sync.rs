//! Only the signed macOS app uses the legacy .desktop item. No password or
//! device key is exposed by the synchronization API. iOS remains local.
use super::{Core, CoreError, DesktopKind, Host, conn};
use std::path::Path;

#[derive(uniffi::Record)]
pub struct DesktopChoice {
    pub source: String,
    pub token: String,
}

#[derive(uniffi::Record)]
pub struct DesktopSyncStatus {
    pub host_id: String,
    pub notice: String,
    pub choices: Vec<DesktopChoice>,
}

#[uniffi::export]
impl Core {
    /// Called on launch and as the embedded tailnet refreshes. Only a
    /// separately provisioned local opt-in directory enables enrollment.
    pub fn refresh_desktop_sync(
        &self,
        host_id: Option<String>,
        choice: Option<String>,
    ) -> Result<Vec<DesktopSyncStatus>, CoreError> {
        #[cfg(target_os = "macos")]
        {
            self.reconcile_desktops(host_id, choice)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (host_id, choice);
            Ok(Vec::new())
        }
    }

    /// Only typed credentials cross this boundary. A recalled login is read
    /// and used inside the core after checking the enrolled Tailscale node.
    pub fn open_synced_desktop(
        &self,
        host: Host,
        typed: Option<String>,
        remember: bool,
        quality: super::PictureQuality,
        view: std::sync::Arc<dyn super::DesktopOutput>,
    ) -> Result<std::sync::Arc<super::Desktop>, CoreError> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (host, typed, remember, quality, view);
            Err(conn("Desktop sync is not configured on this device."))
        }
        #[cfg(target_os = "macos")]
        {
            use super::{DeskAdapter, Desktop, DesktopInner};
            use std::sync::Arc;
            use zeroize::Zeroize;
            let (socket, policy, login, scope) = self.prepare_synced(&host, typed.as_deref())?;
            let pin = rz_vnc::TlsPin {
                host: host.address,
                port: host.desktop_port,
                policy,
                store: self.trust.clone(),
            };
            let mut creds = rz_vnc::Credentials {
                username: login.username.clone(),
                password: login.password.clone(),
            };
            let expected = method(login.method);
            let session = rz_vnc::VncSession::connect_with_method(
                socket,
                &creds,
                Some(&pin),
                quality.into(),
                Arc::new(DeskAdapter(view)),
                Some(expected),
            );
            creds.password.zeroize();
            let session = session.map_err(|e| match e {
                rz_vnc::VncError::AuthFailed(message) => CoreError::AuthFailed { message },
                rz_vnc::VncError::Trust(t) => t.into(),
                e => conn(e),
            })?;
            let sync_warning =
                if typed.is_some() && remember && session.info.password_method == Some(expected) {
                    self.save_synced(&scope, login).err().map(|e| e.to_string())
                } else {
                    None
                };
            Ok(Arc::new(Desktop {
                inner: DesktopInner::Vnc(session),
                sync_warning,
            }))
        }
    }

    pub fn uses_desktop_sync(&self, host: Host) -> bool {
        cfg!(target_os = "macos") && is_enrolled(&self.dir.join("sync-v1"), &host)
    }
}

fn is_enrolled(root: &Path, host: &Host) -> bool {
    host.tailnet
        && host.desktop == DesktopKind::Vnc
        && host.desktop_port == 5900
        && root.join("group.json").is_file()
        && rz_sync::configured_for(root, &host.address).unwrap_or(true)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use rz_common::{NewKeyPolicy, Socket};
    use rz_sync::{Action, Device, Login, Member, Method, Replica};
    use security_framework::passwords::{get_generic_password, set_generic_password};
    use zeroize::Zeroizing;

    const SERVICE: &str = "app.remotezen.desktop-sync.v1";
    const KEY: &str = "device-key";
    const ERR_ITEM_NOT_FOUND: i32 = -25300;

    fn unavailable() -> CoreError {
        conn("Desktop sync unavailable. Check Keychain access and the desktop sync setup.")
    }

    fn read(service: &str, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>, CoreError> {
        match get_generic_password(service, key) {
            Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
            Err(e) if e.code() == ERR_ITEM_NOT_FOUND => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    fn device(root: &Path) -> Result<Device, CoreError> {
        let key = match read(SERVICE, KEY)? {
            Some(key) => key,
            None if root.join("enroll").is_file()
                && !root.join("device.pub").exists()
                && !root.join("group.json").exists() =>
            {
                let bytes = Device::generate();
                set_generic_password(SERVICE, KEY, &bytes).map_err(|_| unavailable())?;
                bytes
            }
            None => return Err(unavailable()),
        };
        Device::load(&key).map_err(|_| unavailable())
    }

    fn put(scope: &str, login: &Login) -> Result<(), CoreError> {
        let bytes = Zeroizing::new(serde_json::to_vec(login).map_err(|_| unavailable())?);
        set_generic_password(SERVICE, scope, &bytes).map_err(|_| unavailable())
    }

    fn existing(member: &Member, host: &Host) -> Result<Option<Login>, CoreError> {
        let scope = member.scope();
        if let Some(data) = read(SERVICE, &scope)? {
            let login: Login = serde_json::from_slice(&data).map_err(|_| unavailable())?;
            if login.method != member.method {
                return Err(unavailable());
            }
            return Ok(Some(login));
        }
        // Only the existing account for this exact saved, verified VNC host.
        // An inaccessible item isn't an empty slot. Leave it untouched.
        if uuid::Uuid::parse_str(&host.id).is_err() {
            return Err(unavailable());
        }
        let key = format!("{}.desktop", host.id);
        let Some(bytes) = read("app.remotezen.passwords", &key)? else {
            return Ok(None);
        };
        let login = Login {
            username: host.desktop_user.clone(),
            password: std::str::from_utf8(&bytes)
                .map_err(|_| unavailable())?
                .to_owned(),
            method: member.method,
        };
        if login.username.is_empty() || login.password.is_empty() {
            return Err(unavailable());
        }
        put(&scope, &login)?;
        Ok(Some(login))
    }

    fn match_peer<'a>(peers: &'a [rz_net::Peer], member: &Member) -> Option<&'a rz_net::Peer> {
        peers
            .iter()
            .find(|p| p.node_id == member.node_id && p.dns.eq_ignore_ascii_case(&member.dns))
    }

    impl Core {
        pub(super) fn reconcile_desktops(
            &self,
            host_id: Option<String>,
            choice: Option<String>,
        ) -> Result<Vec<DesktopSyncStatus>, CoreError> {
            let root = self.dir.join("sync-v1");
            if !root.join("group.json").is_file() {
                if root.join("enroll").is_file() {
                    device(&root)?.enroll(&root).map_err(|_| unavailable())?;
                }
                return Ok(vec![]);
            }
            let Some(node) = self.tailnet.lock().unwrap().clone() else {
                return Ok(vec![]);
            };
            if self.tailnet_status().state != "Running" {
                return Ok(vec![]);
            }
            let peers = node.peers().map_err(|_| unavailable())?;
            let hosts = self.hosts();
            let replica = Replica::open(&root, device(&root)?).map_err(|_| unavailable())?;
            let mut results = Vec::new();
            let mut health = rz_sync::Health::default();
            for member in replica.members() {
                if match_peer(&peers, member).is_none() {
                    continue;
                }
                let matching: Vec<_> = hosts
                    .iter()
                    .filter(|h| {
                        h.tailnet
                            && h.desktop == DesktopKind::Vnc
                            && h.desktop_port == 5900
                            && h.address.eq_ignore_ascii_case(&member.dns)
                    })
                    .collect();
                let [host] = matching.as_slice() else {
                    continue;
                };
                let action = match (&host_id, &choice) {
                    (Some(id), Some(token)) if *id == host.id => Action::Choose(token.clone()),
                    _ => Action::Refresh,
                };
                health.checked += 1;
                let status = (|| {
                    let local = existing(member, host)?;
                    let present = local.is_some();
                    let result = replica.sync(&member.scope(), local, action).map_err(|_| unavailable())?;
                    let ready = present || result.apply.is_some();
                    if let Some(login) = result.apply { put(&member.scope(), &login)?; }
                    if !result.choices.is_empty() { health.conflicts += 1; }
                    else if result.paused { health.paused += 1; }
                    else if ready { health.ready += 1; }
                    Ok::<_, CoreError>(DesktopSyncStatus {
                        host_id: host.id.clone(),
                        notice: if result.choices.is_empty() { "Desktop sync on" } else {
                            "Different logins saved. Choose which one all five computers should use."
                        }.into(),
                        choices: result.choices.into_iter().map(|c| DesktopChoice {source:c.source,token:c.token}).collect(),
                    })
                })().unwrap_or_else(|_| { health.errors += 1; DesktopSyncStatus {
                    host_id: host.id.clone(),
                    notice: "Sync paused for this desktop. Check Keychain access or refresh the choices.".into(),
                    choices: vec![],
                }});
                results.push(status);
            }
            let _ = health.record(&root);
            Ok(results)
        }

        /// An enrolled desktop is bound to the current stable ID and the
        /// embedded node's IP. Never fall back to a DNS or direct connection.
        pub(crate) fn prepare_synced(
            &self,
            host: &Host,
            typed: Option<&str>,
        ) -> Result<(Socket, NewKeyPolicy, Login, String), CoreError> {
            let root = self.dir.join("sync-v1");
            if !is_enrolled(&root, host) {
                return Err(unavailable());
            }
            let replica = Replica::open(&root, device(&root)?).map_err(|_| unavailable())?;
            let member = replica
                .members()
                .iter()
                .find(|m| m.dns.eq_ignore_ascii_case(&host.address))
                .ok_or_else(unavailable)?;
            let node = self
                .tailnet
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(unavailable)?;
            let peers = node.peers().map_err(|_| unavailable())?;
            let peer = match_peer(&peers, member)
                .ok_or_else(|| conn("Verify this computer in Tailscale before signing in."))?;
            let ip = peer
                .ips
                .iter()
                .find_map(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
                .ok_or_else(unavailable)?;
            let login = match typed {
                Some(pw) => Login {
                    username: host.desktop_user.clone(),
                    password: pw.to_owned(),
                    method: member.method,
                },
                None => {
                    let local = existing(member, host)?;
                    let result = replica
                        .sync(&member.scope(), local.clone(), Action::Refresh)
                        .map_err(|_| unavailable())?;
                    if let Some(update) = result.apply {
                        put(&member.scope(), &update)?;
                        update
                    } else {
                        local.ok_or_else(|| CoreError::AuthFailed {
                            message: "Enter a desktop login for this computer.".into(),
                        })?
                    }
                }
            };
            let scope = member.scope();
            drop(replica);
            let socket = node.dial(&format!("{ip}:5900")).map_err(conn)?;
            Ok((
                Socket::Unix(socket),
                NewKeyPolicy::PinSilently,
                login,
                scope,
            ))
        }

        pub(crate) fn save_synced(&self, scope: &str, login: Login) -> Result<(), CoreError> {
            let root = self.dir.join("sync-v1");
            let replica = Replica::open(&root, device(&root)?).map_err(|_| unavailable())?;
            let member = replica.member(scope).ok_or_else(unavailable)?;
            if login.method != member.method || login.password.is_empty() {
                return Err(unavailable());
            }
            let previous = read(SERVICE, scope)?
                .map(|v| serde_json::from_slice(&v).map_err(|_| unavailable()))
                .transpose()?;
            let check = replica
                .sync(scope, previous, Action::Refresh)
                .map_err(|_| unavailable())?;
            if !check.choices.is_empty() || check.apply.is_some() {
                return Err(conn(
                    "Login changed on another computer. Review desktop sync before saving.",
                ));
            }
            put(scope, &login)?;
            replica
                .sync(scope, Some(login), Action::Saved)
                .map_err(|_| unavailable())?;
            Ok(())
        }
    }

    pub(crate) fn method(method: Method) -> rz_vnc::PasswordMethod {
        match method {
            Method::Apple => rz_vnc::PasswordMethod::Apple,
            Method::TlsPlain => rz_vnc::PasswordMethod::TlsPlain,
            Method::TlsVnc => rz_vnc::PasswordMethod::TlsVnc,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::method;

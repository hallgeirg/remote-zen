//! Bridge between the local VNC item and the explicitly enrolled replica.
//! The transport can only see ciphertext and has no keyring access here.
use super::{Action, Login, PasswordMethod, Scope, keyring};
use dbus_secret_service::{EncryptionType, Error, SecretService};
use rz_sync::{Choice, Device, Method, Replica};
use std::{collections::HashMap, fs, os::unix::fs::DirBuilderExt, path::PathBuf};
use zeroize::Zeroizing;

fn root() -> PathBuf {
    rz_linux::session::default_trust_path().with_file_name("sync-v1")
}

pub(super) fn enabled() -> bool {
    root().join("group.json").is_file()
}

fn device(create: bool) -> Result<Device, Error> {
    let service = SecretService::connect_with_max_prompt_timeout(EncryptionType::Dh, 0)?;
    let collection = service.get_default_collection()?;
    if collection.is_locked()? {
        return Err(Error::Locked);
    }
    let attributes = HashMap::from([
        ("application", "remote-zen-desktop-sync"),
        ("slot", "device-key-v1"),
    ]);
    let key = match collection.search_items(attributes.clone())?.as_slice() {
        [item] => Zeroizing::new(item.get_secret()?),
        [] if create && !enabled() && !root().join("device.pub").exists() => {
            let bytes = Device::generate();
            collection.create_item(
                "Remote Zen desktop sync key",
                attributes,
                &bytes,
                false,
                "application/octet-stream",
            )?;
            bytes
        }
        _ => return Err(Error::Unavailable),
    };
    Device::load(&key).map_err(|_| Error::Parse)
}

/// Explicit enrollment creates a device identity only. It does not inspect
/// or export logins, create a group, or enroll any other computer.
pub(crate) fn enroll() -> bool {
    let root = root();
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .is_err()
    {
        return false;
    }
    device(true).is_ok_and(|d| d.enroll(&root).is_ok())
}

impl TryFrom<&Login> for rz_sync::Login {
    type Error = ();
    fn try_from(value: &Login) -> Result<Self, ()> {
        let method = match value.method {
            PasswordMethod::Apple => Method::Apple,
            PasswordMethod::TlsVnc => Method::TlsVnc,
            PasswordMethod::TlsPlain => Method::TlsPlain,
            PasswordMethod::Vnc => return Err(()),
        };
        Ok(Self {
            username: value.username.clone(),
            password: value.password.to_string(),
            method,
        })
    }
}

impl From<rz_sync::Login> for Login {
    fn from(mut value: rz_sync::Login) -> Self {
        let method = match value.method {
            Method::Apple => PasswordMethod::Apple,
            Method::TlsVnc => PasswordMethod::TlsVnc,
            Method::TlsPlain => PasswordMethod::TlsPlain,
        };
        Self {
            username: std::mem::take(&mut value.username),
            password: Zeroizing::new(std::mem::take(&mut value.password)),
            method,
        }
    }
}

#[derive(Default)]
pub(crate) struct Status {
    pub choices: Vec<Choice>,
    pub label: Option<&'static str>,
    pub enrolled: bool,
    pub paused: bool,
}

impl Status {
    fn unavailable() -> Self {
        Self {
            label: Some("Sync unavailable · Check the keyring and device setup"),
            ..Self::default()
        }
    }
}

fn open() -> Result<Replica, ()> {
    Replica::open(&root(), device(false).map_err(|_| ())?).map_err(|_| ())
}

fn reconcile(
    replica: &Replica,
    scope: &Scope,
    entry: &mut Option<Login>,
    action: rz_sync::Action,
) -> Result<Status, ()> {
    if replica.member(&scope.0).is_none() {
        return Ok(Status::default());
    }
    let login = entry.as_ref().map(rz_sync::Login::try_from).transpose()?;
    let result = replica.sync(&scope.0, login, action).map_err(|_| ())?;
    if let Some(login) = result.apply {
        let login = Login::from(login);
        keyring(scope, Action::Save(login.clone())).map_err(|_| ())?;
        *entry = Some(login);
    }
    let label = if result.paused {
        "Sync paused here · Save a new login to resume"
    } else if result.choices.is_empty() {
        "Desktop sync on"
    } else {
        "Different logins saved · Choose which one all five computers should use"
    };
    Ok(Status {
        choices: result.choices,
        label: Some(label),
        enrolled: true,
        paused: result.paused,
    })
}

pub(super) fn refresh_all() {
    if !enabled() {
        return;
    }
    let Ok(replica) = open() else {
        return;
    };
    let mut health = rz_sync::Health::default();
    for member in replica.members() {
        health.checked += 1;
        let scope = Scope(member.scope());
        let Ok(mut entry) = keyring(&scope, Action::Read) else {
            health.errors += 1;
            continue;
        };
        match reconcile(&replica, &scope, &mut entry, rz_sync::Action::Refresh) {
            Err(()) => health.errors += 1,
            Ok(status) if !status.choices.is_empty() => health.conflicts += 1,
            Ok(status) if status.paused => health.paused += 1,
            Ok(_) if entry.is_some() => health.ready += 1,
            Ok(_) => {}
        }
    }
    let _ = health.record(&root());
}

pub(super) fn run(scope: &Scope, action: Action, allow_sync: bool) -> super::Reply {
    let sync_action = match &action {
        Action::Read => rz_sync::Action::Refresh,
        Action::Save(_) => rz_sync::Action::Saved,
        Action::Forget => rz_sync::Action::Pause,
        Action::Choose(token) => rz_sync::Action::Choose(token.clone()),
    };
    let mut entry = keyring(scope, action)?;
    if !allow_sync || !enabled() {
        return Ok((entry, Status::default()));
    }
    let status = open()
        .and_then(|replica| reconcile(&replica, scope, &mut entry, sync_action))
        .unwrap_or_else(|_| Status::unavailable());
    Ok((entry, status))
}

#[cfg(test)]
mod integration {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    fn copy_envelopes(from: &Path, to: &Path) {
        for file in fs::read_dir(from.join("exchange")).unwrap().flatten() {
            let name = file.file_name();
            if file.path().extension().is_some_and(|ext| ext == "rz") {
                fs::copy(file.path(), to.join("exchange").join(name)).unwrap();
            }
        }
    }

    fn fixture(password: &str) -> Login {
        Login {
            username: "fixture-account".into(),
            password: Zeroizing::new(password.into()),
            method: PasswordMethod::TlsPlain,
        }
    }

    #[test]
    #[ignore = "requires scripts/desktop-sync-smoke.sh and a disposable D-Bus session"]
    fn isolated_secret_service() {
        // Require an isolated home and prove that the session bus is owned by
        // the test child before touching even the fake desktop's account.
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(
            home.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rz-private-")
        );
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        assert!(address.starts_with(&format!("unix:path={}/bus", home.display())));
        let owner = Command::new("busctl")
            .args([
                &format!("--address={address}"),
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetConnectionUnixProcessID",
                "s",
                "org.freedesktop.secrets",
            ])
            .output()
            .unwrap();
        assert!(owner.status.success());
        assert_eq!(
            String::from_utf8(owner.stdout).unwrap().trim(),
            format!("u {}", std::env::var("RZ_TEST_KEYRING_PID").unwrap())
        );
        assert_eq!(root(), home.join("data/remote-zen/sync-v1"));
        assert!(!root().exists() && enroll());
        let local = root();
        let remote = home.join("peer");
        let peers: Vec<_> = (1..5).map(|_| Device::generate()).collect();
        let peer = Device::load(&peers[0]).unwrap();
        let mut keys = vec![fs::read_to_string(local.join("device.pub")).unwrap()];
        keys.extend(peers.iter().map(|k| Device::load(k).unwrap().public_key()));
        let group = serde_json::json!({"version":1,"members": keys.iter().enumerate().map(|(i,key)| {
            serde_json::json!({"name":format!("test-{i}"),"dns":format!("test-{i}.sandbox.ts.net"),
                "node_id":format!("test-{i}"), "method":"tls-plain", "public_key":key})
        }).collect::<Vec<_>>()});
        for dir in [&local, &remote] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir.join("exchange"))
                .unwrap();
            if *dir == remote {
                peer.enroll(dir).unwrap();
            }
            fs::write(dir.join("group.json"), serde_json::to_vec(&group).unwrap()).unwrap();
            fs::set_permissions(dir.join("group.json"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let scope = Scope(rz_sync::scope("test-1", 5900));
        let other = Scope(rz_sync::scope("unlisted", 5900));
        keyring(&scope, Action::Save(fixture("initial"))).unwrap();
        keyring(&other, Action::Save(fixture("excluded"))).unwrap();
        refresh_all();
        let r = Replica::open(&remote, peer).unwrap();
        copy_envelopes(&local, &remote);
        assert_eq!(fs::read_dir(local.join("exchange")).unwrap().count(), 4);
        let first = r
            .sync(&scope.0, None, rz_sync::Action::Refresh)
            .unwrap()
            .apply
            .unwrap();
        assert!(first.password == "initial");
        r.sync(&scope.0, Some(first), rz_sync::Action::Refresh)
            .unwrap();
        let update = rz_sync::Login::try_from(&fixture("rotated")).unwrap();
        r.sync(&scope.0, Some(update), rz_sync::Action::Saved)
            .unwrap();
        copy_envelopes(&remote, &local);
        let (entry, status) = run(&scope, Action::Read, true).unwrap();
        assert!(status.enrolled && entry.unwrap().password.as_str() == "rotated");
        assert!(
            keyring(&scope, Action::Read)
                .unwrap()
                .unwrap()
                .password
                .as_str()
                == "rotated"
        );
        run(&scope, Action::Forget, true).unwrap();
        refresh_all();
        assert!(keyring(&scope, Action::Read).unwrap().is_none());
        assert!(
            keyring(&other, Action::Read)
                .unwrap()
                .unwrap()
                .password
                .as_str()
                == "excluded"
        );
        run(&scope, Action::Save(fixture("resumed")), true).unwrap();
        copy_envelopes(&local, &remote);
        let rotated = rz_sync::Login::try_from(&fixture("rotated")).unwrap();
        let updated = r
            .sync(&scope.0, Some(rotated), rz_sync::Action::Refresh)
            .unwrap()
            .apply
            .unwrap();
        assert!(updated.password == "resumed");
    }
}

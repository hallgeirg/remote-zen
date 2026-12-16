use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::TempDir;

struct Fleet {
    roots: Vec<TempDir>,
    keys: Vec<zeroize::Zeroizing<Vec<u8>>>,
    scope: String,
}

fn login(value: &str) -> Login {
    Login {
        username: "synthetic-account".into(),
        password: value.into(),
        method: Method::TlsPlain,
    }
}

impl Fleet {
    fn new() -> Self {
        let keys: Vec<_> = (0..COUNT).map(|_| Device::generate()).collect();
        let members = std::array::from_fn(|i| Member {
            name: format!("device-{i}"),
            dns: format!("device-{i}.test.ts.net"),
            node_id: format!("node-{i}"),
            method: Method::TlsPlain,
            public_key: Device::load(&keys[i]).unwrap().public_key(),
        });
        let group = Group {
            version: 1,
            members,
        };
        let roots = keys
            .iter()
            .map(|key| {
                let dir = tempfile::tempdir().unwrap();
                fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
                let exchange = dir.path().join("exchange");
                fs::create_dir(&exchange).unwrap();
                fs::set_permissions(&exchange, fs::Permissions::from_mode(0o700)).unwrap();
                Device::load(key).unwrap().enroll(dir.path()).unwrap();
                vault::atomic(
                    &dir.path().join("group.json"),
                    &serde_json::to_vec(&group).unwrap(),
                )
                .unwrap();
                dir
            })
            .collect();
        Self {
            roots,
            keys,
            scope: group.members[0].scope(),
        }
    }

    fn open(&self, i: usize) -> Replica {
        Replica::open(self.roots[i].path(), Device::load(&self.keys[i]).unwrap()).unwrap()
    }

    fn refresh(&self, i: usize, value: Option<&str>) -> Report {
        self.open(i)
            .sync(&self.scope, value.map(login), Action::Refresh)
            .unwrap()
    }

    fn deliver(&self, source: usize, destination: usize) -> PathBuf {
        let file = self.open(source).path(&self.scope, source, destination).0;
        let target = self
            .open(destination)
            .path(&self.scope, source, destination)
            .0;
        fs::copy(file, &target).unwrap();
        target
    }
}

#[test]
fn enroll_and_rotate_on_five_devices_without_plaintext_or_echo() {
    let f = Fleet::new();
    let pw = "synthetic-only-🦀\n\\";
    f.refresh(0, Some(pw));
    for i in 1..COUNT {
        f.deliver(0, i);
        let first = f.refresh(i, None);
        assert!(first.apply == Some(login(pw)));
        // A failed OS write is retried, never mistaken for a removal.
        assert!(f.refresh(i, None).apply == Some(login(pw)));
        assert!(f.refresh(i, Some(pw)).apply.is_none());
        assert!(!f.open(i).path(&f.scope, i, 0).0.exists());
    }
    for dir in [
        &f.roots[0].path().to_owned(),
        &f.roots[0].path().join("exchange"),
    ] {
        for file in fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "rz"))
        {
            let bytes = fs::read(file.path()).unwrap();
            for clear in ["synthetic-account", "synthetic-only"] {
                assert!(!bytes.windows(clear.len()).any(|w| w == clear.as_bytes()));
            }
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    f.open(1)
        .sync(&f.scope, Some(login("rotated")), Action::Saved)
        .unwrap();
    for i in [0, 2, 3, 4] {
        f.deliver(1, i);
        assert!(f.refresh(i, Some(pw)).apply == Some(login("rotated")));
    }
}

#[test]
fn different_saved_logins_survive_bootstrap_then_converge_on_explicit_choice() {
    let f = Fleet::new();
    f.refresh(0, Some("north"));
    f.deliver(0, 1);
    let result = f.refresh(1, Some("south"));
    assert!(result.apply.is_none());
    assert_eq!(result.choices.len(), 2);
    f.deliver(1, 0);
    assert!(f.refresh(0, Some("north")).apply.is_none());
    f.deliver(0, 2);
    f.deliver(1, 2);
    assert!(f.refresh(2, None).apply.is_none());
    let token = result
        .choices
        .iter()
        .find(|v| v.source == "device-0")
        .unwrap()
        .token
        .clone();
    let resolved = f
        .open(1)
        .sync(
            &f.scope,
            Some(login("south")),
            Action::Choose(token.clone()),
        )
        .unwrap();
    assert!(resolved.apply == Some(login("north")));
    assert!(resolved.choices.is_empty());
    f.deliver(1, 0);
    f.deliver(1, 2);
    assert!(f.refresh(0, Some("north")).choices.is_empty());
    assert!(f.refresh(2, None).apply == Some(login("north")));
    assert!(matches!(
        f.open(1)
            .sync(&f.scope, Some(login("north")), Action::Choose(token)),
        Err(Error::Stale)
    ));
}

#[test]
fn concurrent_edits_and_stale_choices_never_discard_an_unseen_copy() {
    let f = Fleet::new();
    f.refresh(0, Some("old"));
    for i in 1..4 {
        f.deliver(0, i);
        f.refresh(i, None);
        f.refresh(i, Some("old"));
        f.refresh(i, Some(&format!("candidate-{i}")));
    }
    f.deliver(1, 0);
    f.deliver(2, 0);
    let result = f.refresh(0, Some("old"));
    assert!(result.apply.is_none());
    assert_eq!(result.choices.len(), 2);
    f.deliver(3, 0);
    assert!(matches!(
        f.open(0).sync(
            &f.scope,
            Some(login("old")),
            Action::Choose(result.choices[0].token.clone())
        ),
        Err(Error::Stale)
    ));
    assert_eq!(f.refresh(0, Some("old")).choices.len(), 3);
}

#[test]
fn same_logins_coalesce_and_replayed_messages_do_not_undo_rotation() {
    let f = Fleet::new();
    f.refresh(0, Some("same"));
    let path = f.deliver(0, 1);
    let stale = fs::read(&path).unwrap();
    assert!(f.refresh(1, Some("same")).choices.is_empty());
    f.deliver(1, 0);
    f.refresh(0, Some("same"));
    f.refresh(0, Some("new"));
    f.deliver(0, 1);
    assert!(f.refresh(1, Some("same")).apply == Some(login("new")));
    fs::write(path, stale).unwrap();
    let latest = f.refresh(1, Some("new"));
    assert!(latest.apply.is_none() && latest.choices.is_empty());
}

#[test]
fn forget_pauses_on_one_device_until_a_new_successful_save() {
    let f = Fleet::new();
    f.refresh(0, Some("old"));
    f.deliver(0, 1);
    f.refresh(1, None);
    f.refresh(1, Some("old"));
    f.open(1).sync(&f.scope, None, Action::Pause).unwrap();
    f.refresh(0, Some("new"));
    f.deliver(0, 1);
    let paused = f.refresh(1, None);
    assert!(paused.paused && paused.apply.is_none());
    let result = f
        .open(1)
        .sync(&f.scope, Some(login("manual")), Action::Saved)
        .unwrap();
    assert!(!result.paused && result.apply.is_none());
    assert_eq!(result.choices.len(), 2);
}

#[test]
fn tampering_wrong_sender_destination_or_desktop_fails_closed() {
    let f = Fleet::new();
    f.refresh(0, Some("synthetic"));
    let path = f.deliver(0, 1);
    let mut bytes = fs::read(&path).unwrap();
    for (from, to, scope) in [
        (0, 1, scope("node-2", 5900)),
        (0, 2, f.scope.clone()),
        (2, 1, f.scope.clone()),
    ] {
        let target = f.open(to).path(&scope, from, to).0;
        fs::write(&target, &bytes).unwrap();
        assert!(matches!(
            f.open(to).sync(&scope, None, Action::Refresh),
            Err(Error::Crypto)
        ));
        fs::remove_file(target).unwrap();
    }
    bytes[48] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        f.open(1).sync(&f.scope, None, Action::Refresh),
        Err(Error::Crypto)
    ));
    fs::remove_file(&path).unwrap();
    symlink(f.roots[0].path().join("device.pub"), &path).unwrap();
    assert!(f.open(1).sync(&f.scope, None, Action::Refresh).is_err());
}

#[test]
fn refuse_unlisted_identity_port_method_and_insecure_configuration() {
    let f = Fleet::new();
    let r = f.open(0);
    let mut wrong = login("test");
    wrong.method = Method::Apple;
    assert!(matches!(
        r.sync(&f.scope, Some(wrong), Action::Refresh),
        Err(Error::Invalid)
    ));
    for id in [
        scope("node-0", 5901),
        scope("other", 5900),
        "host:example.com:5900".into(),
    ] {
        assert!(matches!(
            r.sync(&id, None, Action::Refresh),
            Err(Error::Group)
        ));
    }
    let root = f.roots[0].path();
    assert!(matches!(
        Replica::open(root, Device::load(&f.keys[0]).unwrap()),
        Err(Error::Busy)
    ));
    drop(r);
    assert!(matches!(
        Replica::open(root, Device::load(&Device::generate()).unwrap()),
        Err(Error::Identity)
    ));
    fs::set_permissions(root.join("group.json"), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        Replica::open(root, Device::load(&f.keys[0]).unwrap()),
        Err(Error::Permissions)
    ));
}

#[test]
fn failed_delivery_resumes_the_original_version_and_detects_lost_history() {
    let f = Fleet::new();
    let target = f.open(0).path(&f.scope, 0, 2).0;
    fs::create_dir(&target).unwrap();
    assert!(
        f.open(0)
            .sync(&f.scope, Some(login("save")), Action::Saved)
            .is_err()
    );
    fs::remove_dir(&target).unwrap();
    assert!(f.refresh(0, Some("save")).choices.is_empty());
    for i in 1..COUNT {
        f.deliver(0, i);
        assert!(f.refresh(i, None).apply == Some(login("save")));
    }
    fs::remove_file(f.open(0).path(&f.scope, 0, 0).0).unwrap();
    assert!(matches!(
        f.open(0)
            .sync(&f.scope, Some(login("another")), Action::Saved),
        Err(Error::History)
    ));
}

#[test]
fn an_envelope_is_bound_to_the_enrolled_roster() {
    let f = Fleet::new();
    f.refresh(0, Some("original"));
    let path = f.deliver(0, 1);
    let root = f.roots[1].path();
    let mut group: Group =
        serde_json::from_slice(&fs::read(root.join("group.json")).unwrap()).unwrap();
    group.members.swap(3, 4);
    vault::atomic(
        &root.join("group.json"),
        &serde_json::to_vec(&group).unwrap(),
    )
    .unwrap();
    let other = f.open(1);
    fs::rename(path, other.path(&f.scope, 0, 1).0).unwrap();
    assert!(matches!(
        other.sync(&f.scope, None, Action::Refresh),
        Err(Error::Crypto)
    ));
    assert!(configured_for(root, "DEVICE-0.test.ts.net").unwrap());
    assert!(!configured_for(root, "device-0.test.ts.net.other").unwrap());
}

#[test]
fn transport_fixture_uses_the_same_authenticated_slots() {
    // Same public fixture as scripts/test-desktop-sync.py.
    let members = std::array::from_fn(|i| Member {
        name: format!("device-{i}"),
        dns: format!("device-{i}.demo.ts.net"),
        node_id: format!("node-{i}"),
        method: Method::TlsPlain,
        public_key: hex::encode(Sha256::digest(format!("fake-{i}"))),
    });
    let group = Group {
        version: 1,
        members,
    };
    let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&group).unwrap()));
    let mut r = Fleet::new().open(0);
    r.fingerprint = fingerprint;
    let path = r.path(&group.members[0].scope(), 0, 1).0;
    assert_eq!(
        path.file_name().unwrap(),
        "371be7dc759602c366e8af954a4d686faccdb151f188eed118c2e6a7ba118205.rz"
    );
}

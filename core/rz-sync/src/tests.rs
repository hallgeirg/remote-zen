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
    let pair = phone::Pairing {
        version: 2,
        phone_key: hex::encode(Sha256::digest(b"phone")),
        relay_key: hex::encode(Sha256::digest(b"relay")),
        phone_node: "phone-node".into(),
        phone_ip: "100.100.1.6".parse().unwrap(),
        hub_ip: "100.100.1.1".parse().unwrap(),
    };
    r.fingerprint = pair.fingerprint(&group).unwrap();
    let path = r.path(&group.members[0].scope(), 0, COUNT).0;
    assert_eq!(
        path.file_name().unwrap(),
        "de988cfe6cf478c233f8d2756beca4696f5432454979626f8b38fa160ac69fb5.rz"
    );
}

struct Paired {
    fleet: Fleet,
    relay_dir: TempDir,
    phone_ip: std::net::Ipv4Addr,
}

impl Paired {
    fn new(mut fleet: Fleet) -> Self {
        let relay_dir = tempfile::tempdir().unwrap();
        fs::set_permissions(relay_dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        phone::init_relay(relay_dir.path()).unwrap();
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        phone::prepare_phone(root.path()).unwrap();
        let key = Device::generate();
        let device = Device::load(&key).unwrap();
        let ip = "100.64.1.2".parse().unwrap();
        phone::identify(root.path(), &device, "phone", ip).unwrap();
        let pairing = phone::Pairing {
            version: 2,
            phone_key: device.public_key(),
            relay_key: fs::read_to_string(relay_dir.path().join("transport.pub")).unwrap(),
            phone_node: "phone".into(),
            phone_ip: ip,
            hub_ip: "100.64.1.1".parse().unwrap(),
        };
        for dir in &fleet.roots {
            vault::atomic(
                &dir.path().join("paired-phone.json"),
                &serde_json::to_vec(&pairing).unwrap(),
            )
            .unwrap();
        }
        let invite = serde_json::json!({"group":fleet.open(0).group,"phone":pairing});
        vault::atomic(
            &root.path().join("invite.json"),
            &serde_json::to_vec(&invite).unwrap(),
        )
        .unwrap();
        assert!(phone::accept(root.path(), &device, "other", ip).is_err());
        assert!(!root.path().join("group.json").exists());
        phone::accept(root.path(), &device, "phone", ip).unwrap();
        fleet.keys.push(key);
        fleet.roots.push(root);
        Self {
            fleet,
            relay_dir,
            phone_ip: ip,
        }
    }

    fn client(&self) -> phone::Client {
        phone::Client::open(
            self.fleet.roots[COUNT].path(),
            Device::load(&self.fleet.keys[COUNT]).unwrap(),
            "phone",
            self.phone_ip,
        )
        .unwrap()
    }

    fn relay(&self) -> phone::Relay {
        phone::Relay::open(self.fleet.roots[0].path(), self.relay_dir.path()).unwrap()
    }

    fn exchange(&self) -> phone::Counts {
        let (mut a, mut b) = std::os::unix::net::UnixStream::pair().unwrap();
        let relay = self.relay();
        let ip = self.phone_ip;
        let handle = std::thread::spawn(move || relay.exchange(&mut b, ip).unwrap());
        let client = self.client().exchange(&mut a).unwrap();
        let server = handle.join().unwrap();
        assert_eq!(client.sent, server.received);
        assert_eq!(client.received, server.sent);
        client
    }
}

#[test]
fn five_desktops_and_one_phone_converge_through_a_blind_relay() {
    let mut fleet = Fleet::new();
    // A saved value in v1 must still be usable if the update is rolled back.
    fleet.refresh(0, Some("v1"));
    let previous = fleet.open(0).path(&fleet.scope, 0, 0).0;
    let previous_bytes = fs::read(&previous).unwrap();
    let scopes: Vec<_> = fleet.open(0).members().iter().map(Member::scope).collect();
    for scope in &scopes {
        fleet.scope = scope.clone();
        fleet.refresh(0, Some("v1"));
    }
    let pair = Paired::new(fleet);
    let f = &pair.fleet;
    for scope in &scopes {
        f.open(0)
            .sync(scope, Some(login("v1")), Action::Refresh)
            .unwrap();
    }
    assert_eq!(fs::read(previous).unwrap(), previous_bytes);
    assert_eq!(pair.exchange().received, 5);
    for scope in scopes {
        let applied = f
            .open(COUNT)
            .sync(&scope, None, Action::Refresh)
            .unwrap()
            .apply;
        assert!(applied == Some(login("v1")));
        f.open(COUNT)
            .sync(&scope, applied, Action::Refresh)
            .unwrap();
    }
    f.open(COUNT)
        .sync(&f.scope, Some(login("phone-change")), Action::Saved)
        .unwrap();
    assert_eq!(pair.exchange().sent, 5);
    // Ordinary desktop transport forwards only the file addressed to each recipient.
    for i in 1..COUNT {
        for sender in [0, COUNT] {
            let src = f.open(0).path(&f.scope, sender, i).0;
            let dest = f.open(i).path(&f.scope, sender, i).0;
            fs::copy(src, dest).unwrap();
        }
        assert!(f.refresh(i, None).apply == Some(login("phone-change")));
    }
    assert!(f.refresh(0, Some("v1")).apply == Some(login("phone-change")));
    let phone_scope = scope("phone", 5900);
    assert!(f.open(0).sync(&phone_scope, None, Action::Refresh).is_err());
}

#[test]
fn pairing_keeps_phone_conflicts_and_resolves_only_a_displayed_version() {
    let pair = Paired::new(Fleet::new());
    let f = &pair.fleet;
    f.refresh(0, Some("computer"));
    f.refresh(COUNT, Some("other"));
    pair.exchange();
    let conflict = f.refresh(0, Some("computer"));
    assert_eq!(conflict.choices.len(), 2);
    let theirs = conflict
        .choices
        .iter()
        .find(|c| c.source == "iPhone")
        .unwrap();
    assert!(conflict.apply.is_none());
    let second = f.refresh(COUNT, Some("other"));
    assert_eq!(second.choices.len(), 2);
    assert!(second.apply.is_none());
    let result = f
        .open(0)
        .sync(
            &f.scope,
            Some(login("computer")),
            Action::Choose(theirs.token.clone()),
        )
        .unwrap();
    assert!(result.apply == Some(login("other")));
    pair.exchange();
    assert!(f.refresh(COUNT, Some("other")).choices.is_empty());
}

#[test]
fn paired_group_preserves_a_local_pause_and_rejects_downgrade() {
    let f = Fleet::new();
    f.refresh(0, Some("local"));
    f.open(0).sync(&f.scope, None, Action::Pause).unwrap();
    let pair = Paired::new(f);
    let f = &pair.fleet;
    f.refresh(COUNT, Some("phone"));
    pair.exchange();
    let paused = f.refresh(0, None);
    assert!(paused.paused && paused.apply.is_none());
    assert!(f.refresh(0, None).paused);
    fs::remove_file(f.roots[0].path().join("paired-phone.json")).unwrap();
    assert!(matches!(
        Replica::open(f.roots[0].path(), Device::load(&f.keys[0]).unwrap()),
        Err(Error::Identity)
    ));
}

#[test]
fn relay_refuses_unknown_devices_and_oversized_or_unauthenticated_frames() {
    use std::io::Cursor;
    let pair = Paired::new(Fleet::new());
    let phone = &pair.fleet.roots[COUNT];
    let private = &pair.fleet.keys[COUNT];
    assert!(
        phone::Client::open(
            phone.path(),
            Device::load(private).unwrap(),
            "wrong",
            pair.phone_ip
        )
        .is_err()
    );
    assert!(
        phone::Client::open(
            phone.path(),
            Device::load(private).unwrap(),
            "phone",
            "192.168.0.2".parse().unwrap()
        )
        .is_err()
    );
    let hub = &pair.fleet.roots[0];
    assert!(phone::Relay::open(pair.fleet.roots[1].path(), pair.relay_dir.path()).is_err());
    let rogue = "100.64.1.7".parse().unwrap();
    assert!(
        pair.relay()
            .exchange(&mut Cursor::new(vec![]), rogue)
            .is_err()
    );
    let mut bytes = vec![0; 64];
    bytes.extend_from_slice(&u32::MAX.to_be_bytes());
    assert!(matches!(
        pair.relay()
            .exchange(&mut Cursor::new(bytes), pair.phone_ip),
        Err(Error::Invalid)
    ));
    let mut forged = vec![0; 64];
    for _ in 0..(COUNT * COUNT + 1) {
        forged.extend_from_slice(&64_u32.to_be_bytes());
        forged.extend_from_slice(&[1; 64]);
    }
    assert!(
        pair.relay()
            .exchange(&mut Cursor::new(forged), pair.phone_ip)
            .is_err()
    );
    assert_eq!(
        fs::read_dir(hub.path().join("exchange")).unwrap().count(),
        0
    );
}

#[test]
fn a_valid_upload_cannot_be_replayed_into_a_new_mobile_connection() {
    use std::io::{self, Cursor, Read, Write};
    // Keep the two byte streams independent. Reusing a Cursor for both
    // directions would let the first reply overwrite the incoming nonce.
    struct Transcript {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl Read for Transcript {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for Transcript {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let pair = Paired::new(Fleet::new());
    let f = &pair.fleet;
    f.refresh(COUNT, Some("fixture-only"));
    let mut recording = Transcript {
        input: Cursor::new(vec![42; 32]),
        output: vec![],
    };
    assert!(matches!(
        pair.client().exchange(&mut recording),
        Err(Error::Io)
    ));
    assert!(recording.output.len() > 32 + 4 * (COUNT * COUNT + 1) + COUNT * 48);
    let mut replay = Transcript {
        input: Cursor::new(recording.output),
        output: vec![],
    };
    assert!(matches!(
        pair.relay().exchange(&mut replay, pair.phone_ip),
        Err(Error::Crypto)
    ));
    assert_eq!(replay.output.len(), 32);
    let hub = f.roots[0].path().join("exchange");
    assert_eq!(fs::read_dir(&hub).unwrap().count(), 0);
    assert_eq!(pair.exchange().sent, COUNT);
    assert_eq!(fs::read_dir(hub).unwrap().count(), COUNT);
}

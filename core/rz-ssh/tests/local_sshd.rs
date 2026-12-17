//! End-to-end against a throwaway sshd started by `scripts/test-sshd.sh`.
//! Skipped (passes trivially) when RZ_TEST_SSH_ADDR is not set, unless
//! RZ_REQUIRE_SSH_TEST=1 (as in CI): then a missing server fails the test.

use rz_common::{NewKeyPolicy, Socket, TrustError, TrustOutcome, TrustStore};
use rz_ssh::{SshAuth, SshError, SshOptions, TerminalSink, connect, exec};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

struct Collect(Mutex<Vec<u8>>, mpsc::Sender<()>);
impl TerminalSink for Collect {
    fn on_data(&self, d: Vec<u8>) {
        self.0.lock().unwrap().extend(d);
        let _ = self.1.send(());
    }
    fn on_closed(&self, _: Option<String>) {
        let _ = self.1.send(());
    }
}

/// The server from `scripts/test-sshd.sh`, or None to skip. With RZ_REQUIRE_SSH_TEST=1
/// a missing server is a failure, so CI can't pass without running these tests.
fn env() -> Option<(String, String, String)> {
    let found = server();
    assert!(
        found.is_some() || std::env::var_os("RZ_REQUIRE_SSH_TEST").is_none_or(|v| v != "1"),
        "RZ_REQUIRE_SSH_TEST=1 but RZ_TEST_SSH_ADDR/USER/KEY are not set (start scripts/test-sshd.sh)"
    );
    found
}

fn server() -> Option<(String, String, String)> {
    Some((
        std::env::var("RZ_TEST_SSH_ADDR").ok()?,
        std::env::var("RZ_TEST_SSH_USER").ok()?,
        std::fs::read_to_string(std::env::var("RZ_TEST_SSH_KEY").ok()?).ok()?,
    ))
}

#[test]
fn shell_round_trip_with_host_key_pinning() {
    let Some((addr, user, pem)) = env() else {
        eprintln!("RZ_TEST_SSH_ADDR not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let pins = std::env::temp_dir().join(format!("rz-ssh-pins-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&pins);
    let store = Arc::new(TrustStore::open(pins.clone()));
    let opts = |policy| SshOptions {
        endpoint: addr.clone(),
        user: user.clone(),
        auth: SshAuth::Key { pem: pem.clone(), passphrase: None },
        cols: 100,
        rows: 30,
        policy,
    };
    let sock = || Socket::connect_tcp(&addr, Duration::from_secs(5)).unwrap();
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(Collect(Mutex::new(vec![]), tx));

    // Unknown host, "ask first": refused with the fingerprint for the UI to show.
    let fp = match connect(&rt, sock(), opts(NewKeyPolicy::AskFirst), store.clone(), sink.clone()) {
        Err(SshError::Trust(TrustError::Unknown { fingerprint, .. })) => fingerprint,
        Err(e) => panic!("expected Unknown, got {e}"),
        Ok(_) => panic!("expected Unknown, got a session"),
    };
    assert!(fp.starts_with("SHA256:"), "{fp}");
    // It matches what OpenSSH reports for the server's key.
    if let Ok(pubkey) = std::env::var("RZ_TEST_SSH_HOSTKEY") {
        let out = std::process::Command::new("ssh-keygen").args(["-lf", &pubkey]).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains(&fp), "fingerprint differs from ssh-keygen");
    }

    // Person accepts → connects; the shell runs a command; resize doesn't break anything.
    store.trust(&format!("ssh:{addr}"), &fp).unwrap();
    let s = connect(&rt, sock(), opts(NewKeyPolicy::AskFirst), store.clone(), sink.clone()).unwrap();
    assert_eq!(s.trust, TrustOutcome::Matched);
    s.resize(120, 40);
    s.write(b"stty size; echo rz-$((40+2))\n".to_vec());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let text = String::from_utf8_lossy(&sink.0.lock().unwrap()).to_string();
        if text.contains("rz-42") {
            assert!(text.contains("40 120"), "resize not applied: {text}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no command output: {text}");
        let _ = rx.recv_timeout(Duration::from_millis(200));
    }

    // The shell has BROWSER set to the helper, which hands links back as OSC 7701.
    s.write(b"\"$BROWSER\" https://github.com/login/device\n".to_vec());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let text = String::from_utf8_lossy(&sink.0.lock().unwrap()).to_string();
        if text.contains("\x1b]7701;https://github.com/login/device\x07") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no link from $BROWSER: {text}");
        let _ = rx.recv_timeout(Duration::from_millis(200));
    }

    // An upload lands in the folder the shell is in.
    let here = std::env::temp_dir().canonicalize().unwrap().join(format!("rz-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&here).unwrap();
    let local = std::env::temp_dir().join(format!("rz-cwd-src-{}.txt", std::process::id()));
    std::fs::write(&local, b"hello").unwrap();
    s.write(format!("cd '{}' && echo rz-in-$((1+1))\n", here.display()).into_bytes());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !String::from_utf8_lossy(&sink.0.lock().unwrap()).contains("rz-in-2") {
        assert!(std::time::Instant::now() < deadline, "cd didn't finish");
        let _ = rx.recv_timeout(Duration::from_millis(200));
    }
    let item = rz_ssh::UploadItem {
        name: "note.txt".into(),
        is_dir: false,
        files: vec![rz_ssh::UploadFile { local: local.clone(), remote: String::new(), size: 5 }],
    };
    let (folder, placed) = s.upload(vec![item], &|_, _| {}).unwrap();
    assert_eq!(folder, here.display().to_string());
    assert_eq!(placed, vec![here.join("note.txt").display().to_string()]);
    assert_eq!(std::fs::read(here.join("note.txt")).unwrap(), b"hello");
    let _ = std::fs::remove_dir_all(&here);
    let _ = std::fs::remove_file(&local);
    s.close();
    let _ = std::fs::remove_file(&pins);
}

#[test]
fn exec_runs_one_command() {
    let Some((addr, user, key)) = env() else {
        eprintln!("skipped: run scripts/test-sshd.sh first");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let pins = std::env::temp_dir().join(format!("rz-ssh-exec-pins-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&pins);
    let store = Arc::new(TrustStore::open(pins.clone()));
    let auth = SshAuth::Key { pem: key, passphrase: None };
    let sock = || Socket::connect_tcp(&addr, Duration::from_secs(5)).unwrap();
    let (status, out) =
        exec(&rt, sock(), &addr, &user, &auth, NewKeyPolicy::PinSilently, store.clone(), "echo hi; echo err >&2; exit 3", Duration::from_secs(10))
            .unwrap();
    assert_eq!(status, 3);
    assert!(out.contains("hi") && out.contains("err"), "{out:?}");
    // The key pinned above is accepted next time without asking.
    let (status, _) = exec(&rt, sock(), &addr, &user, &auth, NewKeyPolicy::AskFirst, store, "true", Duration::from_secs(10)).unwrap();
    assert_eq!(status, 0);
    let _ = std::fs::remove_file(&pins);
}

#[test]
fn upload_files_and_folders_with_unique_names() {
    let Some((addr, user, pem)) = env() else {
        eprintln!("RZ_TEST_SSH_ADDR not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let pins = std::env::temp_dir().join(format!("rz-ssh-up-pins-{}.txt", std::process::id()));
    let store = Arc::new(TrustStore::open(pins.clone()));
    let auth = SshAuth::Key { pem, passphrase: None };
    let local = std::env::temp_dir().join(format!("rz-up-{}", std::process::id()));
    std::fs::create_dir_all(local.join("dir/sub")).unwrap();
    std::fs::write(local.join("it's a file.txt"), "hello æøå").unwrap();
    std::fs::write(local.join("dir/sub/deep.bin"), vec![7u8; 600_000]).unwrap();
    let item = |p: &str, rel: Option<&str>| {
        let path = local.join(p);
        let size = std::fs::metadata(&path).unwrap().len();
        rz_ssh::UploadFile { local: path, remote: rel.unwrap_or("").into(), size }
    };
    let items = || {
        vec![
            rz_ssh::UploadItem { name: "it's a file.txt".into(), is_dir: false, files: vec![item("it's a file.txt", None)] },
            rz_ssh::UploadItem { name: "dir".into(), is_dir: true, files: vec![item("dir/sub/deep.bin", Some("sub/deep.bin"))] },
        ]
    };
    let folder = format!("rz-upload-test-{}", std::process::id());
    let sock = || Socket::connect_tcp(&addr, Duration::from_secs(5)).unwrap();
    let last = Mutex::new((0, 0));
    let progress = |s, t| *last.lock().unwrap() = (s, t);
    let up = |items| rz_ssh::upload(&rt, sock(), &addr, &user, &auth, NewKeyPolicy::PinSilently, store.clone(), &folder, items, &progress).unwrap();
    let first = up(items());
    assert!(first[0].ends_with("/it's a file.txt"), "{first:?}");
    assert!(first[1].ends_with("/dir"), "{first:?}");
    assert_eq!(*last.lock().unwrap(), (600_000 + "hello æøå".len() as u64, 600_000 + "hello æøå".len() as u64));
    let second = up(items());
    assert!(second[0].ends_with("/it's a file (1).txt"), "{second:?}");
    assert!(second[1].ends_with("/dir (1)"), "{second:?}");
    let check = format!(
        r#"cd ~/{folder} && cat "it's a file (1).txt" && echo && wc -c < "dir (1)/sub/deep.bin"; cd && rm -rf ~/{folder}"#
    );
    let (status, out) = exec(&rt, sock(), &addr, &user, &auth, NewKeyPolicy::PinSilently, store, &check, Duration::from_secs(10)).unwrap();
    assert_eq!(status, 0, "{out}");
    assert_eq!(out.split_whitespace().collect::<Vec<_>>(), ["hello", "æøå", "600000"]);
    let _ = std::fs::remove_dir_all(&local);
    let _ = std::fs::remove_file(&pins);
}

use super::*;
use russh::server;
use std::os::unix::net::UnixStream;

#[test]
fn approval_links_stay_on_tailscale() {
    let good = "https://login.tailscale.com/a/check_42-test";
    assert_eq!(
        approval_url(&format!("Approve SSH\n\t{good}\r\n")),
        Some(good)
    );
    for link in [
        "http://login.tailscale.com/a/id",
        "https://login.tailscale.com.evil.test/a/id",
        "https://login.tailscale.com@evil.test/a/id",
        "https://login.tailscale.com/a/id?redirect=https://evil.test",
        "https://login.tailscale.com/a/../other",
        "https://login.tailscale.com/a/",
        "https://login.tailscale.com/a/%0atest",
        "https://login.tailscale.com/a/code\x1b[0m",
    ] {
        assert!(approval_url(link).is_none());
    }
}

fn fixture_key(n: u8) -> PrivateKey {
    Ed25519Keypair::from_seed(&[n; 32]).into()
}

/// Optional smoke check from an already signed-in system Tailscale client.
/// The caller supplies the approved device address and current public host keys.
#[test]
#[ignore = "requires a verified Tailscale SSH peer and a logged-in client"]
fn system_tailnet_login() {
    let ip: std::net::Ipv4Addr = std::env::var("RZ_TS_TEST_IP").unwrap().parse().unwrap();
    assert!(ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]));
    let user = std::env::var("RZ_TS_TEST_USER").unwrap();
    let addr = format!("{ip}:22");
    let path = std::env::temp_dir().join(format!("rz-login-{}.pins", std::process::id()));
    let auth = SshAuth::Tailscale {
        host_keys: std::env::var("RZ_TS_TEST_KEYS")
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
        approval: Arc::new(|_| eprintln!("Tailscale requires an interactive approval.")),
    };
    let rt = Runtime::new().unwrap();
    let socket = Socket::connect_tcp(&addr, Duration::from_secs(5)).unwrap();
    let result = exec(
        &rt,
        socket,
        &addr,
        &user,
        &auth,
        NewKeyPolicy::PinSilently,
        Arc::new(TrustStore::open(path.clone())),
        "printf mz-ssh-ok",
        Duration::from_secs(15),
    );
    let _ = std::fs::remove_file(path);
    let (code, stdout) = result.unwrap();
    assert_eq!(code, 0);
    assert!(stdout.ends_with("mz-ssh-ok"));
}

struct LocalSsh;
impl server::Handler for LocalSsh {
    type Error = russh::Error;
    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(Some(
            "Sign in\nhttps://login.tailscale.com/a/check-123\n".into(),
        ))
    }
    async fn auth_none(&mut self, user: &str) -> Result<server::Auth, Self::Error> {
        Ok(if user == "local" {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        Ok(
            if user == "mobile" && key.public_key == fixture_key(5).public_key() {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
}

/// An in-memory server, no network or real user credentials.
async fn test_login(
    user: &str,
    auth: SshAuth,
    store: Arc<TrustStore>,
) -> Result<TrustOutcome, SshError> {
    let (a, b) = UnixStream::pair().unwrap();
    b.set_nonblocking(true).unwrap();
    let server = tokio::net::UnixStream::from_std(b).unwrap();
    let config = Arc::new(server::Config {
        keys: vec![fixture_key(1)],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let task = tokio::spawn(async move {
        if let Ok(session) = server::run_stream(config, server, LocalSsh).await {
            let _ = session.await;
        }
    });
    let result = login(
        Socket::Unix(a),
        "host:22",
        user,
        &auth,
        NewKeyPolicy::PinSilently,
        store,
    )
    .await;
    task.abort();
    result.map(|(_, outcome)| outcome)
}

#[tokio::test]
async fn signed_login_needs_the_correct_device_key_server_key_and_account() {
    let path = std::env::temp_dir().join(format!("test-device-{}.pins", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Arc::new(TrustStore::open(path.clone()));
    let key = |n: u8| DeviceKey::from_seed(&[n; 32]);
    let auth = |device, server| SshAuth::DeviceKey {
        key: key(device),
        host_keys: vec![fixture_key(server).public_key().to_openssh().unwrap()],
    };
    assert_eq!(
        key(5).public().unwrap(),
        fixture_key(5).public_key().to_openssh().unwrap()
    );
    assert!(
        test_login("mobile", auth(5, 2), store.clone())
            .await
            .is_err()
    );
    assert!(!store.is_pinned("ssh:host:22"));
    assert_eq!(
        test_login("mobile", auth(5, 1), store.clone())
            .await
            .unwrap(),
        TrustOutcome::NewlyPinned
    );
    // "local" would succeed with Tailscale. A rejected public key must never fall back.
    for (account, device) in [("local", 5), ("mobile", 6)] {
        assert!(matches!(
            test_login(account, auth(device, 1), store.clone()).await,
            Err(SshError::AuthFailed(_))
        ));
    }
    store.trust("ssh:host:22", "old-pin").unwrap();
    assert!(matches!(
        test_login("mobile", auth(5, 1), store.clone()).await,
        Err(SshError::Trust(TrustError::Changed { .. }))
    ));
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn tailnet_ssh_verifies_the_advertised_key_before_approval() {
    let file = std::env::temp_dir().join(format!("test-netmap-{}.pins", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let store = Arc::new(TrustStore::open(file.clone()));
    let notices = Arc::new(Mutex::new(Vec::new()));
    let auth = |n| {
        let notices = notices.clone();
        SshAuth::Tailscale {
            host_keys: vec![fixture_key(n).public_key().to_openssh().unwrap()],
            approval: Arc::new(move |link| notices.lock().unwrap().push(link)),
        }
    };
    assert!(tailnet_fingerprints(&["invalid".into()]).is_err());
    assert!(test_login("local", auth(2), store.clone()).await.is_err());
    assert!(!store.is_pinned("ssh:host:22"));
    assert!(notices.lock().unwrap().is_empty());
    assert_eq!(
        test_login("local", auth(1), store.clone()).await.unwrap(),
        TrustOutcome::NewlyPinned
    );
    assert_eq!(
        *notices.lock().unwrap(),
        ["https://login.tailscale.com/a/check-123"]
    );
    assert!(matches!(
        test_login("other", auth(1), store.clone()).await,
        Err(SshError::AuthFailed(_))
    ));
    store.trust("ssh:host:22", "old-pin").unwrap();
    assert!(matches!(
        test_login("local", auth(1), store.clone()).await,
        Err(SshError::Trust(TrustError::Changed { .. }))
    ));
    assert_eq!(
        store
            .check("ssh:host:22", "old-pin", NewKeyPolicy::AskFirst)
            .unwrap(),
        TrustOutcome::Matched
    );
    let _ = std::fs::remove_file(file);
}

//! Optional interoperability test with the installed OpenSSH implementation.
//! Feed sshd one already-connected loopback socket. It never listens for peers,
//! reads the user's authorized_keys or opens an interactive shell.
#![cfg(target_os = "linux")]

use rz_common::{NewKeyPolicy, Socket, TrustStore};
use rz_ssh::{DeviceKey, SshAuth, exec};
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires local OpenSSH and a non-root account"]
fn restricted_device_key_with_openssh() {
    let name = Command::new("id").arg("-un").output().unwrap();
    assert!(name.status.success());
    let user = String::from_utf8(name.stdout).unwrap();
    let user = user.trim();
    assert_ne!(user, "root");
    let path = std::env::temp_dir().join(format!("rz-openssh-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let tmp = Scratch(path.canonicalize().unwrap());
    let root = &tmp.0;
    assert!(!root.to_string_lossy().contains(['"', '%', '\r', '\n']));
    let host_key = root.join("server");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&host_key)
            .status()
            .unwrap()
            .success()
    );
    let key = DeviceKey::from_seed(&[17; 32]);
    let allowed = root.join("allowed");
    fs::write(
        &allowed,
        format!(
            "restrict,pty,from=\"127.0.0.1,::1\" {} fixture\n",
            key.public().unwrap()
        ),
    )
    .unwrap();
    let conf = root.join("config");
    fs::write(
        &conf,
        format!(
            "HostKey \"{}\"\nAuthorizedKeysFile \"{}\"\nAuthenticationMethods publickey\n\
         PasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\n\
         DisableForwarding yes\nForceCommand printf mz-local-test\n",
            host_key.display(),
            allowed.display()
        ),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, other) = listener.accept().unwrap();
    drop(listener);
    assert_eq!(other, client.local_addr().unwrap());
    let mut child = Command::new("/usr/sbin/sshd")
        .args(["-i", "-e", "-f"])
        .arg(conf)
        .stdin(Stdio::from(OwnedFd::from(server.try_clone().unwrap())))
        .stdout(Stdio::from(OwnedFd::from(server)))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let public = fs::read_to_string(root.join("server.pub")).unwrap();
    let server_key = public
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(rz_ssh::valid_device_host_key(&server_key));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = exec(
        &rt,
        Socket::Tcp(client),
        "loopback:22",
        user,
        &SshAuth::DeviceKey {
            key,
            host_keys: vec![server_key],
        },
        NewKeyPolicy::PinSilently,
        Arc::new(TrustStore::open(root.join("pins"))),
        "printf mz-local-test",
        Duration::from_secs(10),
    );
    let _ = child.kill();
    let _ = child.wait();
    let (status, out) = result.unwrap();
    assert_eq!(status, 0);
    assert!(out.ends_with("mz-local-test"));
}

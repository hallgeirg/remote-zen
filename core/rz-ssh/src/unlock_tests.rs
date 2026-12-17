//! The SSH unlock script, run with `sh` against a stub `loginctl`, and the
//! reading of what it prints (issue #13).

use super::*;
use std::path::PathBuf;
use std::process::Command;

struct Stub {
    dir: PathBuf,
}

impl Stub {
    /// A directory for `PATH`; with `loginctl` given, it holds that script.
    fn new(name: &str, loginctl: Option<&str>) -> Stub {
        let dir = std::env::temp_dir().join(format!("rz-unlock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(body) = loginctl {
            let p = dir.join("loginctl");
            std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Stub { dir }
    }

    /// Runs the script with the stub first in `PATH` (or alone, with `only`).
    fn run(&self, only: bool) -> (u32, String) {
        let path = if only { self.dir.display().to_string() } else { format!("{}:{}", self.dir.display(), std::env::var("PATH").unwrap()) };
        let o = Command::new("/bin/sh").arg("-c").arg(SCRIPT).env("PATH", path).output().unwrap();
        let mut out = String::from_utf8_lossy(&o.stdout).into_owned();
        out.push_str(&String::from_utf8_lossy(&o.stderr));
        (o.status.code().unwrap_or(-1) as u32, out)
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn me() -> String {
    let o = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A `loginctl` with one locked session of ours (2); `unlock` is the body of
/// `unlock-session`.
fn one_locked_session(unlock: &str) -> String {
    format!(
        r#"case "$1" in
  list-sessions) echo "2 1000 {me} seat0 tty2" ;;
  show-session) echo yes ;;
  unlock-session) {unlock} ;;
esac
"#,
        me = me()
    )
}

#[test]
fn script_reports_a_denied_unlock_and_fails() {
    let stub = Stub::new("denied", Some(&one_locked_session("echo 'Failed to issue method call: Access denied' >&2; exit 1")));
    let (status, out) = stub.run(false);
    assert_ne!(status, 0, "{out}");
    assert!(out.contains("unlocked 0 failed 1"), "{out}");
    assert!(out.contains("Access denied"), "{out}");
}

#[test]
fn script_says_when_loginctl_is_missing() {
    let stub = Stub::new("missing", None);
    let (status, out) = stub.run(true);
    assert_eq!(status, 0, "{out}");
    assert_eq!(out.trim(), "no-loginctl");
}

#[test]
fn script_unlocks_one_locked_session() {
    let stub = Stub::new("ok", Some(&one_locked_session("exit 0")));
    let (status, out) = stub.run(false);
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("unlocked 1 failed 0"), "{out}");
}

#[test]
fn script_mentions_a_screen_locked_by_someone_else() {
    let stub = Stub::new("other", Some("case \"$1\" in\n  list-sessions) echo \"3 1001 someone-else seat0 tty3\" ;;\n  show-session) echo yes ;;\nesac\n"));
    let (status, out) = stub.run(false);
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("unlocked 0 failed 0 others 1"), "{out}");
}


#[test]
fn outcome_counts_unlocked_sessions() {
    assert_eq!(outcome(0, "unlocked 1 failed 0 others 0\n"), Ok(1));
    assert_eq!(outcome(0, "unlocked 0 failed 0 others 0\n"), Ok(0));
}

#[test]
fn outcome_explains_a_denied_unlock() {
    let e = outcome(1, "unlocked 0 failed 1 others 0\nsession 2: Failed to issue method call: Access denied\n").unwrap_err();
    assert!(e.starts_with("The screen is still locked"), "{e}");
    assert!(e.contains("Access denied"), "{e}");
}

#[test]
fn outcome_explains_missing_loginctl() {
    assert!(outcome(0, "no-loginctl\n").unwrap_err().contains("no loginctl"));
}

#[test]
fn outcome_explains_a_screen_locked_by_someone_else() {
    assert!(outcome(0, "unlocked 0 failed 0 others 1\n").unwrap_err().contains("another user"));
    // Our own session unlocked: someone else's lock doesn't matter.
    assert_eq!(outcome(0, "unlocked 1 failed 0 others 1\n"), Ok(1));
}

#[test]
fn outcome_rejects_output_it_does_not_know() {
    assert!(outcome(0, "").is_err());
    assert!(outcome(127, "sh: awk: not found\n").unwrap_err().contains("awk"));
}

#[test]
fn script_and_outcome_agree_on_a_denied_unlock() {
    let stub = Stub::new("agree", Some(&one_locked_session("echo 'Access denied' >&2; exit 1")));
    let (status, out) = stub.run(false);
    assert!(outcome(status, &out).unwrap_err().contains("Access denied"));
}

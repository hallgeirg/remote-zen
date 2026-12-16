use super::*;

fn scope(host: &str, id: Option<&str>) -> Scope {
    Scope::new(&Endpoint::parse(host).unwrap(), id)
}

fn form() -> (Form, Receiver<Job>) {
    let (tx, rx) = mpsc::channel();
    (Form::with_worker(String::new(), tx), rx)
}

fn example(username: &str) -> Login {
    Login {
        username: username.to_owned(),
        password: Zeroizing::new("synth\n☃'\\\"".to_owned()),
        method: PasswordMethod::Apple,
    }
}

fn reply(form: &mut Form, jobs: &Receiver<Job>, result: Local) {
    let job = jobs.try_recv().unwrap();
    assert!(matches!(job.action, Action::Read));
    assert!(
        job.reply
            .send(result.map(|entry| (entry, sync::Status::default())))
            .is_ok()
    );
    form.poll();
}

#[test]
fn scoped_to_node_or_manual_endpoint_and_port() {
    assert!(scope(" A.local ", None) == scope("a.local:5900", None));
    assert!(scope("[::1]:5900", None) == scope("::1", None));
    assert!(scope("a", None) != scope("a:5901", None));
    assert!(scope("a", None) != scope("b", None));
    assert!(scope("a", Some("id")) == scope("100.64.0.2", Some("id")));
    assert!(scope("a", Some("id")) != scope("a:5901", Some("id")));
    assert!(scope("a", Some("id")) != scope("a", Some("new-id")));
    assert!(scope("a", Some("id")) != scope("a", None));
}

#[test]
fn secret_roundtrips_all_methods_and_rejects_invalid_data() {
    for method in [
        PasswordMethod::Apple,
        PasswordMethod::Vnc,
        PasswordMethod::TlsPlain,
        PasswordMethod::TlsVnc,
    ] {
        let mut original = example("ø");
        original.method = method;
        let loaded = Login::decode(&original.encode().unwrap()).unwrap();
        assert!(loaded.username == original.username && loaded.password == original.password);
        assert_eq!(loaded.method, method);
    }
    assert!(Login::decode(b"invalid").is_err());
    assert!(Login::decode(br#"["other","name","value"]"#).is_err());
    assert!(Login::decode(br#"["vnc","name",""]"#).is_err());
}

#[test]
fn only_an_accepted_password_is_saved_and_reuse_does_not_rewrite_it() {
    let (mut f, jobs) = form();
    let a = scope("first", None);
    f.select(Some(a.clone()), true);
    reply(&mut f, &jobs, Ok(None));
    f.username = "alice".into();
    f.password.push_str("wrong");
    f.edited();
    let _ = f.credentials(); // A submitted login alone must never write.
    assert!(jobs.try_recv().is_err());
    f.password.zeroize();
    f.password.push_str("accepted");
    f.connected(Some(PasswordMethod::TlsPlain));
    let job = jobs.try_recv().unwrap();
    assert!(job.scope == a);
    let Action::Save(entry) = job.action else {
        panic!("expected save")
    };
    assert!(entry.username == "alice" && entry.password.as_str() == "accepted");
    assert!(f.password.is_empty());
    assert!(job.reply.send(Ok((None, sync::Status::default()))).is_ok());
    f.poll();
    f.select(Some(a), true);
    reply(&mut f, &jobs, Ok(Some(entry)));
    let (c, expected) = f.credentials();
    assert!(c.username == "alice" && c.password == "accepted");
    assert_eq!(expected, Some(PasswordMethod::TlsPlain));
    assert!(f.password.is_empty()); // a recalled password never goes into the text editor
    f.connected(expected);
    assert!(jobs.try_recv().is_err());
}

#[test]
fn no_password_no_authentication_or_opt_out_never_writes() {
    let (mut f, jobs) = form();
    let a = scope("test", None);
    f.select(Some(a.clone()), true);
    reply(&mut f, &jobs, Ok(None));
    f.connected(Some(PasswordMethod::Vnc));
    f.password.push_str("ignored");
    f.connected(None);
    f.remember = false;
    f.toggle();
    f.select(Some(a), true);
    f.password.push_str("private");
    f.connected(Some(PasswordMethod::Apple));
    assert!(jobs.try_recv().is_err() && f.password.is_empty());
}

#[test]
fn late_read_cannot_follow_a_switch_or_overwrite_manual_input() {
    let (mut f, jobs) = form();
    let a = scope("a", None);
    f.select(Some(a.clone()), true);
    let old = jobs.try_recv().unwrap();
    f.select(Some(scope("b", None)), true);
    reply(&mut f, &jobs, Ok(Some(example("bob"))));
    assert!(f.using_saved());
    f.select(Some(a), true);
    assert!(!f.using_saved() && f.username.is_empty() && f.credentials().0.password.is_empty());
    assert!(
        old.reply
            .send(Ok((Some(example("stale")), sync::Status::default())))
            .is_err()
    );
    f.username = "manual".into();
    f.password.push_str("typed");
    f.edited();
    reply(&mut f, &jobs, Ok(Some(example("alice"))));
    assert!(f.has_entry && !f.using_saved());
    assert!(f.username == "manual" && f.credentials().0.password == "typed");
    f.select(None, false);
    assert!(f.username.is_empty() && f.password.is_empty());
}

#[test]
fn editing_the_account_detaches_the_secret_and_forget_removes_only_its_scope() {
    let (mut f, jobs) = form();
    let a = scope("a", None);
    f.select(Some(a.clone()), true);
    reply(&mut f, &jobs, Ok(Some(example("alice"))));
    f.username = "bob".into();
    f.edited();
    assert!(f.credentials().0.password.is_empty() && f.credentials().1.is_none());
    f.forget();
    let job = jobs.try_recv().unwrap();
    assert!(job.scope == a && matches!(job.action, Action::Forget));
    assert!(job.reply.send(Ok((None, sync::Status::default()))).is_ok());
    f.poll();
    assert!(!f.has_entry && f.username.is_empty() && f.credentials().0.password.is_empty());
}

#[test]
fn locked_keyring_is_visible_and_manual_login_remains_available() {
    let (mut f, jobs) = form();
    f.select(Some(scope("a", None)), true);
    reply(&mut f, &jobs, Err(Error::Locked));
    assert!(f.warning.is_some() && f.progress().is_none());
    f.password.push_str("manual");
    f.edited();
    assert!(f.credentials().0.password == "manual");
    f.connected(Some(PasswordMethod::Vnc));
    let job = jobs.try_recv().unwrap();
    assert!(job.reply.send(Err(Error::Unavailable)).is_ok());
    f.poll();
    assert!(!f.has_entry && f.warning.is_some() && f.password.is_empty());
}

//! One local Secret Service item per desktop. Only an opaque identifier is
//! searchable. The username, password and original login method stay together.
use dbus_secret_service::{EncryptionType, Error, SecretService};
use rz_linux::session::Endpoint;
use rz_vnc::{Credentials, PasswordMethod};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, PartialEq, Eq)]
pub struct Scope(String);

impl Scope {
    pub fn new(endpoint: &Endpoint, node_id: Option<&str>) -> Self {
        // A re-enrolled machine with the same DNS name must not inherit a login.
        let name = match node_id.filter(|id| !id.is_empty()) {
            Some(id) => format!("node:{id}:{}", endpoint.port),
            None => format!("host:{}", endpoint.socket_addr()),
        };
        Self(format!("{:x}", Sha256::digest(name.as_bytes())))
    }
}

struct Login {
    username: String,
    password: Zeroizing<String>,
    method: PasswordMethod,
}

impl Login {
    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        let method = match self.method {
            PasswordMethod::Apple => "apple",
            PasswordMethod::Vnc => "vnc",
            PasswordMethod::TlsVnc => "tls-vnc",
            PasswordMethod::TlsPlain => "tls-plain",
        };
        serde_json::to_vec(&(method, &self.username, self.password.as_str()))
            .map(Zeroizing::new)
            .map_err(|_| Error::Parse)
    }

    fn decode(data: &[u8]) -> Result<Self, Error> {
        let (method, username, password): (String, String, String) =
            serde_json::from_slice(data).map_err(|_| Error::Parse)?;
        let password = Zeroizing::new(password);
        if password.is_empty() {
            return Err(Error::Parse);
        }
        let method = match method.as_str() {
            "apple" => PasswordMethod::Apple,
            "vnc" => PasswordMethod::Vnc,
            "tls-vnc" => PasswordMethod::TlsVnc,
            "tls-plain" => PasswordMethod::TlsPlain,
            _ => return Err(Error::Parse),
        };
        Ok(Self {
            username,
            password,
            method,
        })
    }
}

enum Action {
    Read,
    Save(Login),
    Forget,
}

type Reply = Result<Option<Login>, Error>;

fn keyring(scope: &Scope, action: Action) -> Reply {
    // Never prompt during device browsing, create a collection or fall back
    // to a file. A locked or unavailable keyring still allows manual login.
    let service = SecretService::connect_with_max_prompt_timeout(EncryptionType::Dh, 0)?;
    let collection = service.get_default_collection()?;
    if collection.is_locked()? {
        return Err(Error::Locked);
    }
    let attributes = HashMap::from([
        ("application", "remote-zen-linux-vnc"),
        ("desktop", scope.0.as_str()),
    ]);
    match action {
        Action::Read => match collection.search_items(attributes)?.as_slice() {
            [] => Ok(None),
            [item] => Login::decode(&Zeroizing::new(item.get_secret()?)).map(Some),
            _ => Err(Error::Parse),
        },
        Action::Save(login) => {
            collection.create_item(
                "Remote Zen desktop login",
                attributes,
                &login.encode()?,
                true,
                "application/json",
            )?;
            Ok(None)
        }
        Action::Forget => {
            for item in collection.search_items(attributes)? {
                item.delete()?;
            }
            Ok(None)
        }
    }
}

struct Job {
    scope: Scope,
    action: Action,
    reply: Sender<Reply>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Read,
    Save,
    Forget,
}

/// All keyring calls run in order on one worker. Each request gets its own
/// return channel. Switching targets drops the old receiver, even for A→B→A.
pub struct Form {
    worker: Sender<Job>,
    pending: Option<(Operation, Receiver<Reply>)>,
    scope: Option<Scope>,
    saved: Option<Login>,
    needs_read: bool,
    edited: bool,
    pub username: String,
    pub password: Zeroizing<String>,
    pub remember: bool,
    pub has_entry: bool,
    pub warning: Option<&'static str>,
}

impl Form {
    pub fn new(username: String, endpoint: Option<&Endpoint>) -> Self {
        let (worker, jobs) = mpsc::channel::<Job>();
        // If spawning fails, the disconnected channel reports unavailability.
        let _ = std::thread::Builder::new()
            .name("rz-keyring".into())
            .spawn(move || {
                for job in jobs {
                    let result = keyring(&job.scope, job.action);
                    let _ = job.reply.send(result);
                }
            });
        let mut form = Self::with_worker(username, worker);
        form.scope = endpoint.map(|ep| Scope::new(ep, None));
        form.needs_read = form.scope.is_some();
        form
    }

    fn with_worker(username: String, worker: Sender<Job>) -> Self {
        Self {
            worker,
            pending: None,
            scope: None,
            saved: None,
            needs_read: false,
            edited: !username.is_empty(),
            username,
            password: Zeroizing::new(String::new()),
            remember: true,
            has_entry: false,
            warning: None,
        }
    }

    pub fn select(&mut self, scope: Option<Scope>, read_now: bool) {
        if self.scope != scope {
            self.pending = None;
            self.saved = None;
            self.password.zeroize();
            if self.scope.is_some() {
                self.username.clear();
            }
            self.edited = !self.username.is_empty();
            self.has_entry = false;
            self.warning = None;
            self.scope = scope;
            self.needs_read = self.scope.is_some();
        }
        if self.needs_read && self.remember && read_now && self.pending.is_none() {
            self.needs_read = false;
            self.request(Action::Read);
        }
    }

    fn request(&mut self, action: Action) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let operation = match action {
            Action::Read => Operation::Read,
            Action::Save(_) => Operation::Save,
            Action::Forget => Operation::Forget,
        };
        let (reply, result) = mpsc::channel();
        let _ = self.worker.send(Job {
            scope,
            action,
            reply,
        });
        self.pending = Some((operation, result));
        self.warning = None;
    }

    pub fn poll(&mut self) {
        let Some((op, rx)) = &self.pending else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Error::Unavailable),
        };
        let op = *op;
        self.pending = None;
        match result {
            Ok(entry) => {
                self.has_entry = op == Operation::Save || entry.is_some();
                if let Some(login) = entry
                    && !self.edited
                    && self.remember
                {
                    self.username.clone_from(&login.username);
                    self.saved = Some(login);
                }
            }
            Err(error) => {
                self.warning = Some(match op {
                    Operation::Save => "Could not save login. Check your desktop keyring.",
                    Operation::Forget => "Could not remove login. Check your desktop keyring.",
                    Operation::Read if matches!(error, Error::Parse) => {
                        self.has_entry = true;
                        "Saved login is unreadable. Forget it or enter a new one."
                    }
                    Operation::Read => {
                        "Keyring locked or unavailable. You can still sign in manually."
                    }
                });
            }
        }
    }

    pub fn progress(&self) -> Option<&'static str> {
        self.pending.as_ref().map(|(op, _)| match op {
            Operation::Read => "Checking keyring…",
            Operation::Save => "Saving login…",
            Operation::Forget => "Removing login…",
        })
    }

    pub fn retry(&mut self) {
        self.warning = None;
        self.needs_read = true;
    }

    pub fn edited(&mut self) {
        self.edited = true;
        self.saved = None;
    }

    pub fn toggle(&mut self) {
        if self.saved.take().is_some() {
            self.username.clear();
        }
        self.needs_read = true;
        if !self.remember {
            self.warning = None;
        }
    }

    pub fn forget(&mut self) {
        self.username.clear();
        self.password.zeroize();
        self.saved = None;
        self.edited = false;
        self.needs_read = false;
        self.request(Action::Forget);
    }

    pub fn using_saved(&self) -> bool {
        self.saved.is_some() && self.remember && !self.edited
    }

    pub fn credentials(&self) -> (Credentials, Option<PasswordMethod>) {
        let (password, expected) = match &self.saved {
            Some(saved)
                if self.using_saved()
                    && self.username == saved.username
                    && self.password.is_empty() =>
            {
                (saved.password.to_string(), Some(saved.method))
            }
            _ => (self.password.to_string(), None),
        };
        (
            Credentials {
                username: self.username.clone(),
                password,
            },
            expected,
        )
    }

    /// Called exclusively on a successful handshake, never on submission,
    /// cancellation, a certificate prompt, or a failed login.
    pub fn connected(&mut self, method: Option<PasswordMethod>) {
        if self.remember
            && !self.password.is_empty()
            && let Some(method) = method
        {
            let password = std::mem::take(&mut self.password);
            self.request(Action::Save(Login {
                username: self.username.clone(),
                password,
                method,
            }));
        }
        self.password.zeroize();
        self.saved = None;
        self.edited = false;
        self.needs_read = self.scope.is_some();
    }
}

impl Drop for Form {
    fn drop(&mut self) {
        // Closing the window immediately after login or Forget shouldn't race
        // a pending write. Bound the wait if the service stops responding.
        if let Some((Operation::Save | Operation::Forget, rx)) = &self.pending {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

#[cfg(test)]
mod tests;

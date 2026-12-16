//! A per-desktop multi-value register. A writer advances only its own
//! counter. Offline edits are concurrent and remain separate until chosen.
use super::{Action, COUNT, Choice, Error, Login, Member, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

// Five desktop writers, plus an optional phone. The phone is never a target.
type Clock = [u64; COUNT + 1];

mod clock_codec {
    use super::{COUNT, Clock};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Clock, D::Error> {
        let values = Vec::<u64>::deserialize(d)?;
        if !(COUNT..=COUNT + 1).contains(&values.len()) {
            return Err(D::Error::custom("Unexpected version vector"));
        }
        let mut clock = Clock::default();
        clock[..values.len()].copy_from_slice(&values);
        Ok(clock)
    }

    pub fn serialize<S: Serializer>(clock: &Clock, s: S) -> Result<S::Ok, S::Error> {
        if clock[COUNT] == 0 {
            clock[..COUNT].serialize(s)
        } else {
            clock.serialize(s)
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Version {
    pub author: usize,
    #[serde(with = "clock_codec")]
    pub clock: Clock,
    pub login: Login,
}

fn covers(a: &Clock, b: &Clock) -> bool {
    a.iter().zip(b).all(|(a, b)| a >= b)
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub heads: Vec<Version>,
    // The last actual OS value, *not* the intended write. If applying a
    // remote update fails or the app exits, the next pass retries it.
    observed: Option<Login>,
    pub paused: bool,
    pub dirty: bool,
}

impl State {
    pub fn had_login(&self) -> bool {
        self.observed.is_some()
    }

    fn clock(&self) -> Clock {
        let mut clock = Clock::default();
        for v in &self.heads {
            for (n, seen) in clock.iter_mut().zip(v.clock) {
                *n = (*n).max(seen);
            }
        }
        clock
    }

    pub fn merge(&mut self, me: usize, incoming: Version) -> Result<()> {
        if incoming.clock[me] > self.clock()[me] {
            // This identity has lost its local history. Do not reuse counters.
            return Err(Error::History);
        }
        for v in &self.heads {
            if incoming.clock == v.clock && incoming != *v {
                return Err(Error::History);
            }
            if covers(&v.clock, &incoming.clock) {
                return Ok(());
            }
            if v.author == incoming.author && !covers(&incoming.clock, &v.clock) {
                return Err(Error::History);
            }
        }
        self.heads.retain(|v| !covers(&incoming.clock, &v.clock));
        self.heads.push(incoming);
        self.heads.sort_by_key(|v| v.author);
        Ok(())
    }

    fn publish(&mut self, me: usize, login: Login) -> Result<()> {
        let mut clock = self.clock();
        clock[me] = clock[me].checked_add(1).ok_or(Error::History)?;
        self.heads = vec![Version {
            author: me,
            clock,
            login,
        }];
        self.dirty = true;
        Ok(())
    }

    pub fn conflict(&self) -> bool {
        self.heads
            .windows(2)
            .any(|pair| pair[0].login != pair[1].login)
    }

    /// Record an existing login *before* inspecting other devices. Thus
    /// enrollment order cannot silently decide between two offline copies.
    pub fn observe(&mut self, me: usize, local: Option<Login>, action: &Action) -> Result<()> {
        if matches!(action, Action::Pause) {
            self.paused = true;
            self.observed = None;
            return Ok(());
        }
        if matches!(action, Action::Saved) {
            if local.is_none() {
                return Err(Error::Invalid);
            }
            self.paused = false;
        }
        if self.paused {
            return Ok(());
        }
        if local != self.observed {
            if let Some(login) = &local {
                if !self.heads.iter().any(|v| v.login == *login) && !self.conflict() {
                    self.publish(me, login.clone())?;
                }
            } else if self.observed.is_some() {
                // A local removal outside the app also stays local.
                self.paused = true;
            }
            self.observed = local;
        }
        Ok(())
    }

    // Bind the choice to the exact set displayed. A delayed click must
    // never settle an unseen edit from a different machine.
    fn token(&self, index: usize, scope: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(scope);
        hash.update([index as u8]);
        for v in &self.heads {
            hash.update([v.author as u8]);
            for n in v.clock {
                hash.update(n.to_le_bytes());
            }
        }
        hex::encode(hash.finalize())
    }

    pub fn choose(&mut self, me: usize, scope: &str, token: &str) -> Result<()> {
        if !self.conflict() || self.paused {
            return Err(Error::Stale);
        }
        let v = self
            .heads
            .iter()
            .find(|v| self.token(v.author, scope) == token)
            .ok_or(Error::Stale)?;
        self.publish(me, v.login.clone())
    }

    pub fn choices(&self, scope: &str, members: &[Member]) -> Vec<Choice> {
        if !self.conflict() || self.paused {
            return vec![];
        }
        self.heads
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                if self.heads[..i].iter().any(|other| other.login == v.login) {
                    return None;
                }
                Some(Choice {
                    source: members
                        .get(v.author)
                        .map_or("iPhone", |m| m.name.as_str())
                        .to_owned(),
                    token: self.token(v.author, scope),
                })
            })
            .collect()
    }

    pub fn desired(&self) -> Option<Login> {
        if self.paused || self.conflict() {
            return None;
        }
        self.heads
            .first()
            .map(|v| &v.login)
            .filter(|v| self.observed.as_ref() != Some(*v))
            .cloned()
    }
}

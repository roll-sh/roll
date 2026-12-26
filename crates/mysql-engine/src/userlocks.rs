//! GET_LOCK and its like: names a session locks for the application's own purposes, until it lets go
//! of them or ends.

use crate::api::Killer;
use crate::names::{Held, Mode, Name, Names};
use mysql_types::{Error, Kind, Result, Type, Value};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockCall {
    Get,
    Release,
    ReleaseAll,
    IsFree,
    IsUsed,
    /// SLEEP: no lock, but a wait like theirs.
    Sleep,
}

/// A year.
const FOR_EVER: f64 = 31_536_000.0;

impl LockCall {
    /// By name, with how many arguments it takes.
    pub fn by_name(name: &str) -> Option<(LockCall, usize)> {
        Some(match name.to_ascii_lowercase().as_str() {
            "get_lock" => (LockCall::Get, 2),
            "release_lock" => (LockCall::Release, 1),
            "release_all_locks" => (LockCall::ReleaseAll, 0),
            "is_free_lock" => (LockCall::IsFree, 1),
            "is_used_lock" => (LockCall::IsUsed, 1),
            "sleep" => (LockCall::Sleep, 1),
            _ => return None,
        })
    }

    pub fn ty(self) -> Type {
        let long = |unsigned| Type { length: 21, ..Type::int(Kind::BigInt, unsigned) };
        match self {
            LockCall::Get | LockCall::Release | LockCall::IsFree => crate::typing::int_type(1),
            LockCall::ReleaseAll | LockCall::IsUsed => long(true),
            LockCall::Sleep => long(false),
        }
    }

    pub fn nullable(self, argument: bool) -> bool {
        match self {
            LockCall::ReleaseAll => false,
            LockCall::Sleep => argument,
            _ => true,
        }
    }
}

/// A session's.
pub struct UserLocks {
    all: Arc<Names>,
    owner: u32,
    held: Vec<Held>,
}

impl UserLocks {
    pub fn new(all: Arc<Names>, owner: u32) -> UserLocks {
        UserLocks { all, owner, held: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// `name` is absent for RELEASE_ALL_LOCKS; `seconds` is GET_LOCK's, and less than 0 is for ever.
    pub async fn call(&mut self, call: LockCall, name: Option<String>, seconds: f64, killer: &Killer) -> Result<Value> {
        if call == LockCall::ReleaseAll {
            let n = self.held.len();
            self.held.clear();
            return Ok(Value::UInt(n as u64));
        }
        if call == LockCall::Sleep {
            killer.wait("User sleep", std::pin::pin!(tokio::time::sleep(Duration::from_secs_f64(seconds.clamp(0.0, FOR_EVER))))).await?;
            return Ok(Value::Int(0));
        }
        let shown = if name.is_some() { "" } else { "NULL" };
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return Err(Error::new(3057, format!("Incorrect user-level lock name '{shown}'. The name is empty, NULL, or can not be expressed in the current character-set.")));
        };
        if name.chars().count() > 64 {
            return Err(Error::new(4163, format!("User-level lock name '{name}' should not exceed 64 characters.")));
        }
        // They compare without case, and with everything else.
        let name = Name { schema: String::new(), name: name.to_lowercase() };
        let owner = self.all.holder(&name);
        Ok(match call {
            LockCall::Get => {
                let wait = if seconds < 0.0 { Duration::from_secs_f64(FOR_EVER) } else { Duration::from_secs_f64(seconds.min(FOR_EVER)) };
                match self.all.lock(self.owner, name, Mode::Alone, wait, killer).await {
                    Ok(held) => {
                        self.held.push(held);
                        Value::Int(1)
                    }
                    Err(e) if e.code == 1205 => Value::Int(0),
                    Err(e) if e.code == 1213 => {
                        return Err(Error::new(3058, "Deadlock found when trying to get user-level lock; try rolling back transaction/releasing locks and restarting lock acquisition."));
                    }
                    Err(e) => return Err(e),
                }
            }
            LockCall::Release => match self.held.iter().rposition(|h| *h.name() == name) {
                Some(at) => {
                    self.held.remove(at);
                    Value::Int(1)
                }
                None if owner.is_some() => Value::Int(0),
                None => Value::Null,
            },
            LockCall::IsFree => Value::Int(owner.is_none() as i64),
            LockCall::IsUsed | LockCall::ReleaseAll | LockCall::Sleep => owner.map_or(Value::Null, |o| Value::UInt(o as u64)),
        })
    }
}

//! What a session keeps from one statement to the next, counted in what the connections of its database
//! may hold together. What a statement can make as large as it likes (variables, prepared statements,
//! names of locks, savepoints) has to find room before it is kept; the rest is counted afterwards.

use mysql_types::{Error, Result, Type, Value};
use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

/// The memory the connections of a database may hold: the server's to say.
pub trait Room: Send + Sync {
    /// `n` bytes more. `false`: there is no room for them, and they are counted only if they `must`
    /// be, being there already.
    fn take(&self, n: usize, must: bool) -> bool;
    fn give(&self, n: usize);
}

/// What an entry of a map or a list takes beside its text, about.
pub const ENTRY: usize = 128;

/// The bytes of one part of a session, for as long as it lives.
#[derive(Default)]
pub struct Kept {
    room: Option<Arc<dyn Room>>,
    bytes: usize,
}

impl Kept {
    pub fn new(room: Option<Arc<dyn Room>>) -> Kept {
        Kept { room, bytes: 0 }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// It is to be `bytes`. 1041 if there is no room for them, and nothing changed.
    pub fn set(&mut self, bytes: usize) -> Result<()> {
        if self.change(bytes, false) {
            return Ok(());
        }
        Err(Error::new(1041, "Out of memory: the connections of this database keep too much in variables, prepared statements and locks"))
    }

    /// It is `bytes`, whether there is room or not.
    pub fn is(&mut self, bytes: usize) {
        self.change(bytes, true);
    }

    fn change(&mut self, bytes: usize, must: bool) -> bool {
        if let Some(room) = &self.room {
            match bytes.checked_sub(self.bytes) {
                Some(0) => {}
                Some(more) if !room.take(more, must) && !must => return false,
                Some(_) => {}
                None => room.give(self.bytes - bytes),
            }
        }
        self.bytes = bytes;
        true
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.is(0);
    }
}

/// A session's `@variables`.
#[derive(Default)]
pub struct UserVars {
    all: HashMap<String, (Value, Type)>,
    kept: Kept,
}

impl UserVars {
    pub fn new(room: Option<Arc<dyn Room>>) -> UserVars {
        UserVars { all: HashMap::new(), kept: Kept::new(room) }
    }

    /// Those of a session that slept.
    pub fn wake(all: HashMap<String, (Value, Type)>, room: Option<Arc<dyn Room>>) -> UserVars {
        let mut kept = Kept::new(room);
        kept.is(all.iter().map(|(n, (v, _))| size(n, v)).sum());
        UserVars { all, kept }
    }

    pub fn insert(&mut self, name: String, value: (Value, Type)) -> Result<()> {
        let before = self.all.get(&name).map_or(0, |(v, _)| size(&name, v));
        self.kept.set(self.kept.bytes() - before + size(&name, &value.0))?;
        self.all.insert(name, value);
        Ok(())
    }
}

impl Deref for UserVars {
    type Target = HashMap<String, (Value, Type)>;
    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

fn size(name: &str, v: &Value) -> usize {
    name.len() + v.heap_size() + ENTRY
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Of(usize, Mutex<usize>);

    impl Room for Of {
        fn take(&self, n: usize, must: bool) -> bool {
            let mut held = self.1.lock().unwrap();
            let fits = *held + n <= self.0;
            if fits || must {
                *held += n;
            }
            fits
        }
        fn give(&self, n: usize) {
            *self.1.lock().unwrap() -= n;
        }
    }

    #[test]
    fn a_variable_is_kept_only_if_there_is_room_and_gives_it_back() {
        let room = Arc::new(Of(3000, Mutex::default()));
        let mut vars = UserVars::new(Some(room.clone()));
        let text = |n: usize| (Value::bytes(vec![b'x'; n]), Type::double());
        vars.insert("a".into(), text(2000)).unwrap();
        assert_eq!(vars.insert("b".into(), text(1000)).unwrap_err().code, 1041);
        assert_eq!((vars.len(), *room.1.lock().unwrap()), (1, 2001 + ENTRY));
        // Another value in its place needs only the difference.
        vars.insert("a".into(), text(2500)).unwrap();
        vars.insert("a".into(), text(10)).unwrap();
        vars.insert("b".into(), text(1000)).unwrap();
        // What woke is there already.
        let woken = UserVars::wake([("c".to_string(), text(9000))].into(), Some(room.clone()));
        assert_eq!(vars.insert("a".into(), text(11)).unwrap_err().code, 1041);
        drop((vars, woken));
        assert_eq!(*room.1.lock().unwrap(), 0);
    }
}

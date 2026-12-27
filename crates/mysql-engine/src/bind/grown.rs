//! What names make of a statement: `SELECT * FROM v` is as large as the view, those in it and all of
//! their tables' columns, however short its text.

use crate::api::Killer;
use crate::exec::place::All;
use crate::kept::{Kept, Room};
use mysql_types::{Error, Result};
use std::sync::{Arc, Mutex};

/// The views a statement may expand to, one named twice counted twice.
const MOST: usize = 1000;

/// The views bound for a session's statement, and the bytes of what became of them and of its tables.
#[derive(Default)]
pub struct Grown(Arc<Mutex<(usize, Kept)>>, Killer);

/// How far it had grown at a time.
#[derive(Clone, Copy)]
pub struct Mark(usize, usize);

impl Grown {
    pub fn new(room: Option<Arc<dyn Room>>, killer: Killer, all: All) -> Grown {
        Grown(Arc::new(Mutex::new((0, Kept::in_place(room, &killer, all)))), killer)
    }

    pub fn mark(&self) -> Mark {
        let all = self.0.lock().unwrap();
        Mark(all.0, all.1.bytes())
    }

    /// What was bound since is gone.
    pub fn back(&self, to: Mark) {
        let mut all = self.0.lock().unwrap();
        all.0 = to.0;
        all.1.is(to.1);
    }

    /// A statement, or a part of it, is bound from its beginning.
    pub fn again(&self, from: Mark) {
        self.back(Mark(0, from.1));
    }

    /// One more view.
    pub fn view(&self) -> Result<()> {
        let mut all = self.0.lock().unwrap();
        all.0 += 1;
        if all.0 > MOST {
            return Err(Error::new(1116, format!("Too many tables; the views a statement names may expand to {MOST} views, those inside of them counted each time")));
        }
        Ok(())
    }

    /// 1041 if there is no room for so many bytes more. (And 1317 when it is killed: a long statement
    /// names many tables.)
    pub fn add(&self, bytes: usize) -> Result<()> {
        self.1.check()?;
        let mut all = self.0.lock().unwrap();
        let now = all.1.bytes() + bytes;
        all.1.set(now)
    }

    /// The same for as long as what this returns is there.
    pub fn hold(&self, bytes: usize) -> Result<Held> {
        self.add(bytes)?;
        Ok(Held(self.0.clone(), bytes))
    }
}

/// Nothing, by default.
#[derive(Default)]
pub struct Held(Arc<Mutex<(usize, Kept)>>, usize);

impl Drop for Held {
    fn drop(&mut self) {
        let kept = &mut self.0.lock().unwrap().1;
        kept.is(kept.bytes().saturating_sub(self.1));
    }
}

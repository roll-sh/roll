//! Writes that arrive together, made together: the callers of a [`Group`] wait for theirs as they
//! would for [`Db::write`], and those that come while another write is going share the next one.
//!
//! For rows many callers write at once (thousands of jobs ending in a minute, each adding to the
//! same counters): the write sees everything it holds, so it can add up what goes to one row and
//! send the rest in one round trip. No timer: a lone write goes at once, and writes gather by
//! themselves under load. No thread either: the caller that finds nobody writing writes for
//! everyone who waits, then hands that on.

use crate::{Conn, Db, Error, Result};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};

/// What makes a [`Group`]'s writes: one answer per item, in order. Run in one [`Db::write`], so it
/// may run more than once and only touches the database.
pub type Apply<I, O> = fn(&Conn<'_>, &[I]) -> Result<Vec<O>>;

pub struct Group<I, O> {
    /// The most items one transaction holds.
    max: usize,
    apply: Apply<I, O>,
    state: parking_lot::Mutex<State<I, O>>,
}

struct State<I, O> {
    waiting: VecDeque<(I, Sender<Told<O>>)>,
    /// Someone is writing, or was told to.
    leading: bool,
}

enum Told<O> {
    /// Write for everyone who waits, this caller first.
    Lead,
    Done(Result<O>),
}

/// Whoever writes now. Dropped (a panic included), the next one waiting does.
struct Lead<'a, I, O>(&'a Group<I, O>);

impl<I, O> Drop for Lead<'_, I, O> {
    fn drop(&mut self) {
        let mut s = self.0.state.lock();
        // It waits until it's told, so it's there to hear it.
        s.leading = s.waiting.front().is_some_and(|(_, tx)| tx.send(Told::Lead).is_ok());
    }
}

impl<I, O> Group<I, O> {
    pub fn new(max: usize, apply: Apply<I, O>) -> Group<I, O> {
        Group { max: max.max(1), apply, state: parking_lot::Mutex::new(State { waiting: VecDeque::new(), leading: false }) }
    }

    /// Write `item` with whatever else waits; durable when this returns, as [`Db::write`] is. An
    /// item the database refuses fails alone.
    pub fn write(&self, db: &Db, item: I) -> Result<O> {
        let (tx, rx) = channel();
        let lead = {
            let mut s = self.state.lock();
            s.waiting.push_back((item, tx));
            !std::mem::replace(&mut s.leading, true)
        };
        if !lead && let Told::Done(o) = wait(&rx)? {
            return o;
        }
        {
            // Whoever leads is the first in line: a new leader found nobody waiting, and the one
            // before hands it to the first who does.
            let _lead = Lead(self);
            let (items, told): (Vec<I>, Vec<Sender<Told<O>>>) = {
                let mut s = self.state.lock();
                let n = s.waiting.len().min(self.max);
                s.waiting.drain(..n).unzip()
            };
            for (tx, o) in told.into_iter().zip(self.together(db, &items)) {
                let _ = tx.send(Told::Done(o));
            }
        }
        match wait(&rx)? {
            Told::Done(o) => o,
            Told::Lead => Err(gone()),
        }
    }

    fn together(&self, db: &Db, items: &[I]) -> Vec<Result<O>> {
        let one = |items: &[I]| -> Result<Vec<O>> {
            let out = db.write(|c| (self.apply)(c, items))?;
            if out.len() == items.len() { Ok(out) } else { Err(Error::Other(format!("{} answers for {} writes", out.len(), items.len()))) }
        };
        match one(items) {
            Ok(out) => out.into_iter().map(Ok).collect(),
            Err(e) if items.len() == 1 => vec![Err(e)],
            // One of them was refused, and nothing was written: each on its own.
            Err(e) if e.is_statement() => items.iter().map(|i| one(std::slice::from_ref(i)).and_then(|mut o| o.pop().ok_or_else(gone))).collect(),
            // The database didn't answer (or may have written them): trying each would only wait
            // again, or write twice.
            Err(e) => items.iter().map(|_| Err(e.again())).collect(),
        }
    }
}

fn gone() -> Error {
    Error::Other("the write this one was part of didn't finish".into())
}

/// Waiting blocks the thread: a Tokio worker is handed back meanwhile.
fn wait<O>(rx: &Receiver<Told<O>>) -> Result<Told<O>> {
    let recv = || rx.recv().map_err(|_| gone());
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(recv),
        _ => recv(),
    }
}

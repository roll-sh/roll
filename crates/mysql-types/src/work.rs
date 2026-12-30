//! What evaluation takes of the statement it is part of: memory, and time.
//!
//! **Memory.** A few words of SQL make values of many megabytes, and documents of thirty times the text
//! they are read from. So whatever builds something large asks first ([`Work::take`]), and what it built
//! holds that part until its last copy is dropped ([`Held`]). Nobody has to say when a row is over.
//!
//! **Time.** Whatever may take long counts its steps ([`Work::step`]); every so many of them the
//! statement is asked whether it goes on: KILL and a time limit end a call in the middle.
//!
//! docs/mysql/README.md, "What a function may take", has the bounds.

use crate::error::Result;
use crate::json::Doc;
use crate::value::Value;
use crate::held_text::{BLOCK, Text};
use bytes::Bytes;
use std::fmt;
use std::sync::Arc;

/// The statement, as evaluation sees it.
pub trait Host: Send + Sync {
    /// Before so many bytes are taken: the client's error when there isn't so much.
    fn take(&self, bytes: usize) -> Result<()>;
    fn give(&self, bytes: usize);
    /// What was taken and not given back yet.
    fn taken(&self) -> usize;
    /// Now and then in a long call: an error ends it, and it may take a while when others go first.
    fn tick(&self) -> Result<()>;
    /// The statement gave its thread to others just now.
    fn rested(&self) {}
    /// The same before something that takes some milliseconds: when there are too many of them already it goes on, and only its thread
    /// has others.
    fn aside_if_there_is_room(&self) -> Result<()> {
        self.aside()
    }
    /// Before something that takes long and can't ask: others have the thread meanwhile.
    fn aside(&self) -> Result<()> {
        Ok(())
    }
}

/// A step is some nanoseconds of work, so these are a millisecond at most, and fifty in a debug build,
/// where some steps take a microsecond.
const EVERY: usize = 1 << 15;
/// Smaller values aren't counted here: a call's own tree is about as large, and whoever keeps many of them
/// counts its rows.
pub const LARGE: usize = 256;

/// For nobody, it counts nothing and never ends: constants in tests, what the server makes itself.
#[derive(Default)]
pub struct Work {
    host: Option<Arc<dyn Host>>,
    steps: usize,
    /// The call at work is given a long text, and others got the thread before it began.
    is_aside: bool,
    /// What the function at work took for its result.
    result: Held,
}

/// The same statement, and nothing of what is being built.
impl Clone for Work {
    fn clone(&self) -> Work {
        Work { host: self.host.clone(), ..Work::default() }
    }
}

impl fmt::Debug for Work {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.host.is_some() { "Work" } else { "Work of nobody" })
    }
}

impl Work {
    pub fn on(host: Arc<dyn Host>) -> Work {
        Work { host: Some(host), ..Work::default() }
    }

    /// `n` steps more.
    #[inline]
    pub fn step(&mut self, n: usize) -> Result<()> {
        self.steps = self.steps.saturating_add(n);
        if self.steps < EVERY { Ok(()) } else { self.tick() }
    }

    #[cold]
    fn tick(&mut self) -> Result<()> {
        self.steps = 0;
        self.host.as_ref().map_or(Ok(()), |h| h.tick())
    }

    /// A call begins: what the last one went aside for is over.
    #[inline]
    pub fn begins(&mut self) {
        self.is_aside = false;
    }

    /// Before a call that is given so many bytes of text, which it goes through in one piece. A megabyte takes 1 to 75 ms
    /// (`QUOTE` 15 to 25, `WEIGHT_STRING` most), and 16 a second: others have the thread meanwhile. There may only be so many long
    /// calls at once, but from there on alone it is an error to be one more.
    #[inline]
    pub fn before(&mut self, bytes: usize) -> Result<()> {
        if bytes < 1 << 20 {
            return self.step(1 + bytes / 64);
        }
        self.is_aside = true;
        if bytes < 16 << 20 {
            self.steps = 0;
            return self.host.as_ref().map_or(Ok(()), |h| h.aside_if_there_is_room());
        }
        self.ask()?;
        self.aside()
    }

    pub fn aside(&self) -> Result<()> {
        self.host.as_ref().map_or(Ok(()), |h| h.aside())
    }

    /// Before so many bytes are made in one piece: a text is filled or copied, a document's members are sorted. 60 MB take a tenth of a
    /// second where memory is slow to come: others have the thread meanwhile, and it is never an error. What is made of a long text
    /// went aside for that ([`Work::before`]), and stays the long call it is.
    pub fn makes(&mut self, bytes: usize) -> Result<()> {
        if self.is_aside || bytes < 4 << 20 {
            return self.step(1 + bytes / 64);
        }
        self.steps = 0;
        self.host.as_ref().map_or(Ok(()), |h| h.aside_if_there_is_room())
    }

    pub fn rested(&self) {
        if let Some(h) = &self.host {
            h.rested();
        }
    }

    /// Now, whatever was counted: after something that isn't in steps.
    pub fn ask(&mut self) -> Result<()> {
        self.tick()
    }

    /// What the statement's functions hold now, results that somebody keeps among it.
    pub fn taken(&self) -> usize {
        self.host.as_ref().map_or(0, |h| h.taken())
    }

    /// Nothing yet: what is to grow.
    pub fn nothing(&self) -> Held {
        Held { host: self.host.clone(), bytes: 0, spare: 0 }
    }

    /// For something that is built on the way to a result.
    pub fn take(&self, bytes: usize) -> Result<Held> {
        let mut h = self.nothing();
        if bytes >= LARGE {
            h.reach(bytes)?;
        }
        Ok(h)
    }

    /// The function at work builds a result of so many bytes at least.
    pub fn build(&mut self, bytes: usize) -> Result<()> {
        if bytes < LARGE {
            return Ok(());
        }
        if self.result.host.is_none() {
            self.result.host = self.host.clone();
        }
        self.result.reach(bytes)
    }

    /// For a result that grows: by how much, when it has no room for `more`.
    pub fn room(&mut self, len: usize, capacity: usize, more: usize) -> Result<usize> {
        if len + more <= capacity {
            return Ok(0);
        }
        let now = (len + more).max(2 * capacity);
        self.build(now)?;
        Ok(now - len)
    }

    /// The function failed: there is no result.
    pub fn forget(&mut self) {
        self.result = Held::default();
    }

    /// The function is done: its result holds what it takes, and the rest goes back. One that is a part
    /// of an argument holds nothing more: they share their bytes.
    pub fn done(&mut self, mut v: Value, args: &[Value]) -> Result<Value> {
        // A little of something large that the function made on the way, or was given: that goes with it.
        if let Value::Bytes(b) = &mut v
            && b.len() < LARGE
            && b.holds() > BLOCK
        {
            b.keep();
        }
        let large = match &v {
            Value::Bytes(b) => b.holds() >= LARGE,
            v => matches!(v, Value::Json(_)),
        };
        if !large && self.result.is_empty() {
            return Ok(v);
        }
        let mut held = std::mem::take(&mut self.result);
        if self.host.is_none() {
            return Ok(v);
        }
        held.host = self.host.clone();
        Ok(match v {
            Value::Bytes(b) if b.holds() >= LARGE && !args.iter().any(|a| matches!(a, Value::Bytes(a) if shares(a, &b))) => {
                Value::Bytes(counted(b, held)?)
            }
            Value::Json(mut d) => {
                // (One that others have too is counted already.)
                if let Some(d) = Arc::get_mut(&mut d) {
                    let size = d.heap_size();
                    if size >= LARGE && !d.is_held() {
                        held.is(size)?;
                        d.hold(held);
                    }
                }
                Value::Json(d)
            }
            v => v,
        })
    }

    /// A text that was made of another, counted from here on.
    pub fn keep(&self, b: Text, mut held: Held) -> Result<Text> {
        if self.host.is_none() || b.holds() < LARGE {
            return Ok(b);
        }
        held.host = self.host.clone();
        counted(b, held)
    }
}

/// `b` with what is counted for it: all that it keeps, until the last copy of it is gone.
fn counted(b: Text, mut held: Held) -> Result<Text> {
    let size = b.holds();
    held.is(size)?;
    Ok(b.with(|bytes| Kept { bytes, _held: held }))
}

/// Is `part` in `whole`'s buffer?
fn shares(whole: &Bytes, part: &Bytes) -> bool {
    let (a, b) = (whole.as_ptr().addr(), part.as_ptr().addr());
    a <= b && b + part.len() <= a + whole.len()
}

struct Kept {
    bytes: Bytes,
    _held: Held,
}

impl AsRef<[u8]> for Kept {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// A part of the statement's memory, given back when it is dropped.
#[derive(Default)]
pub struct Held {
    host: Option<Arc<dyn Host>>,
    /// What was taken, and how much of it isn't used yet.
    bytes: usize,
    spare: usize,
}

/// Many small things are taken together.
const STEP: usize = 64 << 10;

impl Held {
    /// So much more, for one of many small things.
    pub fn grow(&mut self, bytes: usize) -> Result<()> {
        if bytes <= self.spare {
            self.spare -= bytes;
            return Ok(());
        }
        let Some(host) = &self.host else { return Ok(()) };
        // In larger parts the more there is: a small document doesn't ask for much.
        let more = bytes.max(self.bytes.clamp(LARGE, STEP));
        host.take(more)?;
        self.bytes += more;
        self.spare += more - bytes;
        Ok(())
    }

    /// So much in all, at least.
    fn reach(&mut self, bytes: usize) -> Result<()> {
        match &self.host {
            Some(host) if bytes > self.bytes => {
                host.take(bytes - self.bytes)?;
                self.bytes = bytes;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Exactly so much.
    fn is(&mut self, bytes: usize) -> Result<()> {
        self.reach(bytes)?;
        self.give(self.bytes.saturating_sub(bytes));
        self.spare = 0;
        Ok(())
    }

    /// Nothing more comes.
    pub fn settle(&mut self) {
        let spare = std::mem::take(&mut self.spare);
        self.give(spare);
    }

    pub fn join(&mut self, mut other: Held) {
        if self.host.is_none() {
            self.host = other.host.clone();
        }
        self.bytes += std::mem::take(&mut other.bytes);
        self.spare += std::mem::take(&mut other.spare);
    }

    fn give(&mut self, bytes: usize) {
        if let Some(host) = self.host.as_ref().filter(|_| bytes > 0) {
            host.give(bytes);
            self.bytes -= bytes;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.give(self.bytes);
    }
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.bytes)
    }
}

/// The document of an argument, to be changed: the only copy of it, or a new one.
pub fn owned(d: Arc<Doc>, work: &Work) -> Result<(crate::json::Json, Held)> {
    match Arc::try_unwrap(d) {
        Ok(d) => Ok(d.into_parts()),
        Err(d) => {
            let held = work.take(d.heap_size())?;
            Ok(((**d).clone(), held))
        }
    }
}

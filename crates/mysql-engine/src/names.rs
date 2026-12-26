//! Locks on names: a table's definition stays as it is while a transaction uses it, and one DDL
//! statement changes it at a time. Rows' locks are kv-store's.
//!
//! As the manual's "Metadata Locking" has it: a statement takes the tables it names, a transaction
//! keeps them to its end, DDL waits for them and new users wait behind the DDL. LOCK TABLES is the
//! same lock held by the session.

use crate::api::Killer;
use mysql_types::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// A schema (`name` empty), or something in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Name {
    pub schema: String,
    pub name: String,
}

impl Name {
    /// What DDL has alone beside the name, from its beginning to its end: another one waits for it here,
    /// where it is in nobody's way. No name has a NUL.
    pub fn definer(&self) -> Name {
        Name { schema: self.schema.clone(), name: format!("\0{}", self.name) }
    }

    fn is_definer(&self) -> bool {
        self.name.starts_with('\0')
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// A query, or a change of rows.
    Use,
    /// LOCK TABLES … READ: others read, nobody writes.
    Read,
    /// A change of rows: it can't pass [`Mode::Read`].
    Write,
    /// DDL, and LOCK TABLES … WRITE.
    Alone,
}

impl Mode {
    fn goes_with(self, o: Mode) -> bool {
        use Mode::*;
        !matches!((self, o), (Alone, _) | (_, Alone) | (Read, Write) | (Write, Read))
    }
}

struct Wait {
    owner: u32,
    mode: Mode,
    granted: oneshot::Sender<()>,
}

#[derive(Default)]
struct Entry {
    held: Vec<(u32, Mode)>,
    queue: VecDeque<Wait>,
}

impl Entry {
    fn free_for(&self, owner: u32, mode: Mode) -> bool {
        self.held.iter().all(|(o, m)| *o == owner || m.goes_with(mode))
    }

    /// Whom the owner of `wait` waits for: holders in its way, and those before it in the queue.
    fn blockers<'a>(&'a self, owner: u32, mode: Mode) -> impl Iterator<Item = u32> + 'a {
        let before = self.queue.iter().take_while(move |w| w.owner != owner).filter(move |w| !w.mode.goes_with(mode)).map(|w| w.owner);
        self.held.iter().filter(move |(o, m)| *o != owner && !m.goes_with(mode)).map(|(o, _)| *o).chain(before)
    }

    fn release(&mut self, owner: u32, mode: Mode) {
        if let Some(at) = self.held.iter().position(|h| *h == (owner, mode)) {
            self.held.swap_remove(at);
        }
    }

    fn grant(&mut self) {
        while let Some(w) = self.queue.front() {
            if !self.free_for(w.owner, w.mode) {
                return;
            }
            let w = self.queue.pop_front().unwrap();
            // Its receiver lives as long as it is in the queue: [`Waiting`].
            if w.granted.send(()).is_ok() {
                self.held.push((w.owner, w.mode));
            }
        }
    }
}

/// The engine's locked names. A name nobody holds takes no memory. With what the process list says
/// of who waits.
pub struct Names(Mutex<HashMap<Name, Entry>>, &'static str);

/// A lock, until it's dropped.
pub struct Held {
    names: Arc<Names>,
    name: Name,
    owner: u32,
    mode: Mode,
}

impl Held {
    pub fn name(&self) -> &Name {
        &self.name
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut all = self.names.0.lock().unwrap();
        let Some(e) = all.get_mut(&self.name) else { return };
        e.release(self.owner, self.mode);
        e.grant();
        if e.held.is_empty() && e.queue.is_empty() {
            all.remove(&self.name);
        }
    }
}

/// A place in the queue. Dropped (the wait gave up, or its future went), it leaves the queue, and
/// lets go of a lock granted in that moment that nobody took.
struct Waiting<'a> {
    names: &'a Arc<Names>,
    name: &'a Name,
    owner: u32,
    mode: Mode,
    granted: oneshot::Receiver<()>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut all = self.names.0.lock().unwrap();
        let Some(e) = all.get_mut(self.name) else { return };
        e.queue.retain(|w| w.owner != self.owner);
        if self.granted.try_recv().is_ok() {
            e.release(self.owner, self.mode);
        }
        e.grant();
        if e.held.is_empty() && e.queue.is_empty() {
            all.remove(self.name);
        }
    }
}

impl Names {
    pub fn new(state: &'static str) -> Names {
        Names(Mutex::default(), state)
    }

    /// Every lock held and waited for: whose, in which mode, and whether it is granted.
    pub fn all(&self) -> Vec<(Name, u32, Mode, bool)> {
        let all = self.0.lock().unwrap();
        let mut out: Vec<_> = all.iter().filter(|(n, _)| !n.is_definer()).flat_map(|(n, e)| {
            let held = e.held.iter().map(|(o, m)| (n.clone(), *o, *m, true));
            held.chain(e.queue.iter().map(|w| (n.clone(), w.owner, w.mode, false)))
        }).collect();
        out.sort();
        out
    }

    /// Who holds a name, if anybody does.
    pub fn holder(&self, name: &Name) -> Option<u32> {
        self.0.lock().unwrap().get(name)?.held.first().map(|(o, _)| *o)
    }

    /// Lock `name` for the connection `owner`. It waits at most `timeout` (`lock_wait_timeout`:
    /// 1205), and not at all in a circle (1213). A lock the owner has already in this mode or a
    /// higher one is still taken again: each [`Held`] is let go on its own.
    pub async fn lock(self: &Arc<Self>, owner: u32, name: Name, mode: Mode, timeout: Duration, killer: &Killer) -> Result<Held> {
        let granted = {
            let mut all = self.0.lock().unwrap();
            let e = all.entry(name.clone()).or_default();
            let mine = e.held.iter().any(|(o, _)| *o == owner);
            // Who has the name already goes before those who wait: they wait for its owner.
            if e.free_for(owner, mode) && (mine || e.queue.iter().all(|w| w.mode.goes_with(mode))) {
                e.held.push((owner, mode));
                None
            } else {
                let (granted, wait) = oneshot::channel();
                let w = Wait { owner, mode, granted };
                if mine { e.queue.push_front(w) } else { e.queue.push_back(w) }
                if circle(&all, owner) {
                    let e = all.get_mut(&name).unwrap();
                    e.queue.retain(|w| w.owner != owner);
                    e.grant();
                    return Err(Error::new(1213, "Deadlock found when trying to get lock; try restarting transaction"));
                }
                Some(wait)
            }
        };
        if let Some(granted) = granted {
            let mut w = Waiting { names: self, name: &name, owner, mode, granted };
            match killer.wait(self.1, std::pin::pin!(tokio::time::timeout(timeout, &mut w.granted))).await? {
                Ok(Ok(())) => {}
                _ => return Err(Error::new(1205, "Lock wait timeout exceeded; try restarting transaction")),
            }
        }
        Ok(Held { names: self.clone(), name, owner, mode })
    }
}

/// Does `from` wait, through others, for itself?
fn circle(all: &HashMap<Name, Entry>, from: u32) -> bool {
    let mut seen = Vec::new();
    let mut next = vec![from];
    while let Some(o) = next.pop() {
        for e in all.values() {
            for w in e.queue.iter().filter(|w| w.owner == o) {
                for b in e.blockers(o, w.mode) {
                    if b == from {
                        return true;
                    }
                    if !seen.contains(&b) {
                        seen.push(b);
                        next.push(b);
                    }
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: &str) -> Name {
        Name { schema: "app".into(), name: n.into() }
    }

    async fn lock(n: &Arc<Names>, owner: u32, on: &str, mode: Mode, ms: u64) -> Result<Held> {
        n.lock(owner, name(on), mode, Duration::from_millis(ms), &Killer::default()).await
    }

    #[tokio::test(start_paused = true)]
    async fn ddl_waits_for_readers_and_new_readers_wait_for_it() {
        let n = Arc::new(Names::new(""));
        let reader = lock(&n, 1, "t", Mode::Use, 10).await.unwrap();
        let n2 = n.clone();
        let ddl = tokio::spawn(async move { lock(&n2, 2, "t", Mode::Alone, 60_000).await });
        tokio::task::yield_now().await;
        assert_eq!(lock(&n, 3, "t", Mode::Use, 10).await.err().unwrap().code, 1205);
        // The one that has it goes on using it.
        drop(lock(&n, 1, "t", Mode::Write, 10).await.unwrap());
        drop(reader);
        let ddl = ddl.await.unwrap().unwrap();
        assert_eq!(lock(&n, 3, "t", Mode::Use, 10).await.err().unwrap().code, 1205);
        drop(ddl);
        drop(lock(&n, 3, "t", Mode::Use, 10).await.unwrap());
        assert!(n.0.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_circle_of_waits_is_found_at_once() {
        let n = Arc::new(Names::new(""));
        let _a = lock(&n, 1, "a", Mode::Use, 10).await.unwrap();
        let b = lock(&n, 2, "b", Mode::Use, 10).await.unwrap();
        let n2 = n.clone();
        let one = tokio::spawn(async move { lock(&n2, 1, "b", Mode::Alone, 60_000).await.map(|_| ()) });
        tokio::task::yield_now().await;
        assert_eq!(lock(&n, 2, "a", Mode::Alone, 60_000).await.err().unwrap().code, 1213);
        drop(b);
        one.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_killed_wait_leaves_nothing_behind() {
        let n = Arc::new(Names::new(""));
        let held = lock(&n, 1, "t", Mode::Alone, 10).await.unwrap();
        let k = Killer::default();
        let (n2, k2) = (n.clone(), k.clone());
        let waiting = tokio::spawn(async move { n2.lock(2, name("t"), Mode::Use, Duration::from_secs(60), &k2).await.map(|_| ()) });
        tokio::task::yield_now().await;
        k.kill_query();
        assert_eq!(waiting.await.unwrap().unwrap_err().code, 1317);
        drop(held);
        assert!(n.0.lock().unwrap().is_empty());
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    /// Its place in the queue is by this.
    ticket: i64,
    owner: u32,
    mode: Mode,
    /// Or not: it is in a circle, and gives way.
    granted: oneshot::Sender<bool>,
}

#[derive(Default)]
struct Entry {
    /// By whom, how, and whether it is a transaction's ([`Held::for_transaction`]).
    held: Vec<(u32, Mode, bool)>,
    queue: VecDeque<Wait>,
}

impl Entry {
    fn free_for(&self, owner: u32, mode: Mode) -> bool {
        self.held.iter().all(|(o, m, _)| *o == owner || m.goes_with(mode))
    }

    fn release(&mut self, held: (u32, Mode, bool)) {
        if let Some(at) = self.held.iter().position(|h| *h == held) {
            self.held.swap_remove(at);
        }
    }

    fn grant(&mut self, waiting: &mut HashMap<u32, (Name, Mode, i64)>) {
        while let Some(w) = self.queue.front() {
            if !self.free_for(w.owner, w.mode) {
                return;
            }
            let w = self.queue.pop_front().unwrap();
            waiting.remove(&w.owner);
            // Its receiver lives as long as it is in the queue: [`Waiting`].
            if w.granted.send(true).is_ok() {
                self.held.push((w.owner, w.mode, false));
            }
        }
    }
}

#[derive(Default)]
struct All {
    names: HashMap<Name, Entry>,
    /// What each connection waits for that waits: it does nothing else meanwhile, so it is one thing.
    waiting: HashMap<u32, (Name, Mode, i64)>,
    /// Of the last who came to the end of a queue, and to the front of one.
    tickets: (i64, i64),
}

impl All {
    /// Nobody waits for `owner` there any more, or it doesn't: whoever can goes on.
    fn go_on(&mut self, name: &Name) {
        let Some(e) = self.names.get_mut(name) else { return };
        e.grant(&mut self.waiting);
        if e.held.is_empty() && e.queue.is_empty() {
            self.names.remove(name);
        }
    }

    fn leave_queue(&mut self, name: &Name, owner: u32) {
        self.waiting.remove(&owner);
        if let Some(e) = self.names.get_mut(name) {
            e.queue.retain(|w| w.owner != owner);
        }
    }

    /// Does `from` wait, through others, for itself? Then the others of such a circle. Everybody it can reach is
    /// looked at once, and so is each place in a queue for each way to wait, however many wait there.
    fn circle(&self, from: u32) -> Option<Vec<u32>> {
        // Of a name and a mode: whether its holders were looked at, and how much of its queue.
        let mut looked: HashMap<(&Name, Mode), (bool, usize)> = HashMap::new();
        // Who was met, and by whom.
        let mut seen = HashMap::from([(from, from)]);
        let mut next = vec![from];
        while let Some(o) = next.pop() {
            let Some((name, mode, ticket)) = self.waiting.get(&o) else { continue };
            let Some(e) = self.names.get(name) else { continue };
            let (holders, before) = looked.entry((name, *mode)).or_default();
            let mut found = Vec::new();
            if !*holders {
                // (One that holds it itself isn't in its own way, but may be in another's.)
                *holders = !e.held.iter().any(|(h, ..)| *h == o);
                found.extend(e.held.iter().filter(|(h, m, _)| *h != o && !m.goes_with(*mode)).map(|(h, ..)| *h));
            }
            let mine = e.queue.partition_point(|w| w.ticket < *ticket);
            if mine > *before {
                found.extend(e.queue.range(*before..mine).filter(|w| !w.mode.goes_with(*mode)).map(|w| w.owner));
                *before = mine;
            }
            for b in found {
                if b == from {
                    let mut others = vec![o];
                    while let Some(by) = others.last().and_then(|l| seen.get(l)).filter(|by| **by != from) {
                        others.push(*by);
                    }
                    others.retain(|o| *o != from);
                    return Some(others);
                }
                if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(b) {
                    e.insert(o);
                    next.push(b);
                }
            }
        }
        None
    }

    /// `owner` waits, and maybe in a circle. A transaction that is in it and wants to use one more table gives
    /// way to LOCK TABLES and to DDL, as in MySQL: those have nothing they could begin again with, and would never
    /// come through beside enough writers. `false`: nobody does, so it is `owner` that can't wait.
    fn may_wait(&mut self, owner: u32) -> bool {
        while let Some(others) = self.circle(owner) {
            let is_use = |o: &u32| self.waiting.get(o).is_some_and(|(_, m, _)| matches!(m, Mode::Use | Mode::Write));
            if is_use(&owner) {
                return false;
            }
            let Some(loses) = others.into_iter().find(is_use) else { return false };
            let (name, ..) = self.waiting.remove(&loses).expect("just seen");
            if let Some(e) = self.names.get_mut(&name)
                && let Some(at) = e.queue.iter().position(|w| w.owner == loses)
            {
                let _ = e.queue.remove(at).expect("it is there").granted.send(false);
            }
            self.go_on(&name);
        }
        true
    }
}

/// So many wait for one name at most; one more hears at once that it waited in vain.
const WAITING: usize = 1000;

/// The engine's locked names. A name nobody holds takes no memory. With what the process list says
/// of who waits.
pub struct Names(Mutex<All>, &'static str);

/// A lock, until it's dropped.
pub struct Held {
    names: Arc<Names>,
    name: Name,
    owner: u32,
    mode: Mode,
    transaction: bool,
}

impl Held {
    /// It is let go when a transaction ends, and not only when the session says so, as LOCK TABLES' is: [`Names::is_wanted`].
    pub fn for_transaction(mut self) -> Held {
        let mut all = self.names.0.lock().unwrap();
        if let Some(h) = all.names.get_mut(&self.name).and_then(|e| e.held.iter_mut().find(|h| **h == (self.owner, self.mode, self.transaction))) {
            h.2 = true;
        }
        drop(all);
        self.transaction = true;
        self
    }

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
        let Some(e) = all.names.get_mut(&self.name) else { return };
        e.release((self.owner, self.mode, self.transaction));
        all.go_on(&self.name);
    }
}

/// A place in the queue. Dropped (the wait gave up, or its future went), it leaves the queue, and
/// lets go of a lock granted in that moment that nobody took.
struct Waiting<'a> {
    names: &'a Arc<Names>,
    name: &'a Name,
    owner: u32,
    mode: Mode,
    granted: oneshot::Receiver<bool>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut all = self.names.0.lock().unwrap();
        all.leave_queue(self.name, self.owner);
        if self.granted.try_recv() == Ok(true)
            && let Some(e) = all.names.get_mut(self.name)
        {
            e.release((self.owner, self.mode, false));
        }
        all.go_on(self.name);
    }
}

impl Names {
    pub fn new(state: &'static str) -> Names {
        Names(Mutex::default(), state)
    }

    /// Whether anybody waits for a name that `owner`'s transaction has, and would get nearer to it when that ends: not if the session
    /// keeps the name all the same, nor if it is only in others' way.
    pub fn is_wanted(&self, owner: u32) -> bool {
        let all = self.0.lock().unwrap();
        // (Each name once, however many wait for it.)
        !all.waiting.is_empty() && all.names.values().filter(|e| !e.queue.is_empty()).any(|e| {
            let mine = || e.held.iter().filter(|(o, ..)| *o == owner);
            mine().any(|(_, m, _)| e.queue.iter().any(|w| !w.mode.goes_with(*m))) && mine().all(|(.., transaction)| *transaction)
        })
    }

    /// Every lock held and waited for: whose, in which mode, and whether it is granted.
    pub fn all(&self) -> Vec<(Name, u32, Mode, bool)> {
        let all = self.0.lock().unwrap();
        let mut out: Vec<_> = all.names.iter().filter(|(n, _)| !n.is_definer()).flat_map(|(n, e)| {
            let held = e.held.iter().map(|(o, m, _)| (n.clone(), *o, *m, true));
            held.chain(e.queue.iter().map(|w| (n.clone(), w.owner, w.mode, false)))
        }).collect();
        out.sort();
        out
    }

    /// Who holds a name, if anybody does.
    pub fn holder(&self, name: &Name) -> Option<u32> {
        self.0.lock().unwrap().names.get(name)?.held.first().map(|(o, ..)| *o)
    }

    /// Lock `name` for the connection `owner`. It waits at most `timeout` (`lock_wait_timeout`:
    /// 1205), and not at all in a circle (1213). A lock the owner has already in this mode or a
    /// higher one is still taken again: each [`Held`] is let go on its own.
    pub async fn lock(self: &Arc<Self>, owner: u32, name: Name, mode: Mode, timeout: Duration, killer: &Killer) -> Result<Held> {
        let granted = {
            let mut all = self.0.lock().unwrap();
            let all = &mut *all;
            let e = all.names.entry(name.clone()).or_default();
            let mine = e.held.iter().any(|(o, ..)| *o == owner);
            // Who has the name already goes before those who wait: they wait for its owner.
            if e.free_for(owner, mode) && (mine || e.queue.iter().all(|w| w.mode.goes_with(mode))) {
                e.held.push((owner, mode, false));
                None
            } else {
                if e.queue.len() >= WAITING {
                    return Err(Error::new(1205, "Lock wait timeout exceeded; too many connections wait for this lock already"));
                }
                let (granted, wait) = oneshot::channel();
                let ticket = if mine { all.tickets.1 -= 1; all.tickets.1 } else { all.tickets.0 += 1; all.tickets.0 };
                let w = Wait { ticket, owner, mode, granted };
                if mine { e.queue.push_front(w) } else { e.queue.push_back(w) }
                all.waiting.insert(owner, (name.clone(), mode, ticket));
                if !all.may_wait(owner) {
                    all.leave_queue(&name, owner);
                    all.go_on(&name);
                    return Err(deadlock());
                }
                Some(wait)
            }
        };
        if let Some(granted) = granted {
            let mut w = Waiting { names: self, name: &name, owner, mode, granted };
            match killer.wait(self.1, std::pin::pin!(tokio::time::timeout(timeout, &mut w.granted))).await? {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => return Err(deadlock()),
                _ => return Err(Error::new(1205, "Lock wait timeout exceeded; try restarting transaction")),
            }
        }
        Ok(Held { names: self.clone(), name, owner, mode, transaction: false })
    }
}

fn deadlock() -> Error {
    Error::new(1213, "Deadlock found when trying to get lock; try restarting transaction")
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

    /// Only what a transaction has is let go when it ends, and only who is in the way is wanted.
    #[tokio::test(start_paused = true)]
    async fn a_transaction_is_wanted_when_its_end_would_help() {
        let n = Arc::new(Names::new(""));
        let waits = |owner, mode| {
            let n = n.clone();
            tokio::spawn(async move { lock(&n, owner, "t", mode, 1000).await.map(drop) })
        };
        let reads = lock(&n, 1, "t", Mode::Use, 10).await.unwrap().for_transaction();
        let locks = lock(&n, 2, "t", Mode::Read, 10).await.unwrap();
        assert!(!n.is_wanted(1) && !n.is_wanted(2));
        // Who writes waits for LOCK TABLES … READ, and not for who reads.
        let writes = waits(3, Mode::Write);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(!n.is_wanted(1) && !n.is_wanted(2) && !n.is_wanted(3));
        // DDL waits for both, and a transaction's end helps it. LOCK TABLES' lock has its session's word.
        let ddl = waits(4, Mode::Alone);
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(n.is_wanted(1) && !n.is_wanted(2));
        // A session that has both keeps the name whatever its transaction does.
        let too = lock(&n, 1, "t", Mode::Use, 10).await.unwrap();
        assert!(!n.is_wanted(1));
        drop(too);
        assert!(n.is_wanted(1));
        drop((reads, locks));
        assert!(writes.await.unwrap().is_ok() && ddl.await.unwrap().is_ok());
        assert!(n.0.lock().unwrap().names.is_empty());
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
        assert!({ let all = n.0.lock().unwrap(); all.names.is_empty() && all.waiting.is_empty() });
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
        assert!({ let all = n.0.lock().unwrap(); all.names.is_empty() && all.waiting.is_empty() });
    }

    /// Two that share a lock and both want it alone wait for each other, though one name is all there is.
    #[tokio::test(start_paused = true)]
    async fn who_holds_what_they_wait_for_can_be_in_a_circle() {
        let n = Arc::new(Names::new(""));
        let one = lock(&n, 1, "t", Mode::Use, 10).await.unwrap();
        let _two = lock(&n, 2, "t", Mode::Use, 10).await.unwrap();
        let n2 = n.clone();
        let waits = tokio::spawn(async move { lock(&n2, 1, "t", Mode::Alone, 60_000).await.map(|_| ()) });
        tokio::task::yield_now().await;
        assert_eq!(lock(&n, 2, "t", Mode::Alone, 60_000).await.err().unwrap().code, 1213);
        drop(_two);
        waits.await.unwrap().unwrap();
        drop(one);
    }

    /// However many wait for a name, one more costs a look at each of them, and there is an end to them.
    #[tokio::test]
    async fn a_long_queue_is_looked_at_once() {
        let n = Arc::new(Names::new(""));
        let held = lock(&n, 1, "t", Mode::Alone, 10).await.unwrap();
        let mut all = Vec::new();
        for owner in 2..2 + WAITING as u32 {
            let n = n.clone();
            all.push(tokio::spawn(async move { lock(&n, owner, "t", Mode::Alone, 600_000).await.map(|_| ()) }));
        }
        let began = std::time::Instant::now();
        while n.0.lock().unwrap().waiting.len() < WAITING {
            tokio::task::yield_now().await;
        }
        // A million looks at a queue, where each new one looked at everybody for each of the others before.
        assert!(began.elapsed() < Duration::from_secs(60), "{:?}", began.elapsed());
        assert_eq!(lock(&n, 9999, "t", Mode::Alone, 600_000).await.err().unwrap().code, 1205);
        drop(held);
        for t in all {
            t.await.unwrap().unwrap();
        }
    }
}

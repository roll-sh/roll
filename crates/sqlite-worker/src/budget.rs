//! What a node gives away, and to whom. Everything that a client or a worker can make rolld hold (memory, requests, sockets,
//! streams, processes) is counted against one [`Budget`] of its kind for as long as it's held, by a [`Hold`]. A budget has three
//! bounds: for the node, for one owner's databases together and for one database, so that nobody can take what the others need,
//! with however many databases (docs/databases/README.md, "What a node gives away").

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Notify;
use tokio::time::Instant;

/// For whom something is held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// Whoever pays for the database. Databases whose owner isn't known are each their own.
    pub owner: Arc<str>,
    pub database: Arc<str>,
    /// How much of what one owner may have is theirs, in percent: their plan's. It is never less than
    /// one database may have: what fits a database fits for everybody.
    pub percent: u8,
}

impl Who {
    pub fn new(owner: &str, database: &str) -> Self {
        Who { owner: owner.into(), database: database.into(), percent: 100 }
    }

    pub fn with_percent(self, percent: u8) -> Self {
        Who { percent: percent.min(100), ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub node: usize,
    /// One owner's databases together.
    pub owner: usize,
    pub database: usize,
}

pub struct Budget {
    share: Share,
    held: Mutex<Held>,
    freed: Notify,
}

/// Nothing is kept for who holds nothing.
#[derive(Default)]
struct Held {
    node: usize,
    owners: HashMap<Arc<str>, usize>,
    databases: HashMap<Arc<str>, usize>,
}

/// A bound was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Full {
    #[error("this node is busy: try again in a moment")]
    Node,
    #[error("this account's databases have too much in progress at once")]
    Owner,
    #[error("this database has too much in progress at once")]
    Database,
}

impl Budget {
    pub fn new(share: Share) -> Arc<Self> {
        Arc::new(Budget { share, held: Mutex::default(), freed: Notify::new() })
    }

    /// `n` of it, now or not at all.
    pub fn take(self: &Arc<Self>, who: &Who, n: usize) -> Result<Hold, Full> {
        self.add(who, n)?;
        Ok(Hold { budget: self.clone(), who: who.clone(), n })
    }

    /// `n` of it, as soon as there is so much, but no later than `until`.
    pub async fn wait(self: &Arc<Self>, who: &Who, n: usize, until: Instant) -> Result<Hold, Full> {
        loop {
            let freed = self.freed.notified();
            match self.take(who, n) {
                Ok(h) => return Ok(h),
                Err(full) => tokio::time::timeout_at(until, freed).await.map_err(|_| full)?,
            }
        }
    }

    /// How much is held now, of the whole node.
    pub fn held(&self) -> usize {
        self.held.lock().node
    }

    fn add(&self, who: &Who, n: usize) -> Result<(), Full> {
        let mut h = self.held.lock();
        let (owner, database) = (h.owners.get(&who.owner).copied().unwrap_or(0), h.databases.get(&who.database).copied().unwrap_or(0));
        let over = |held: usize, most: usize| held.checked_add(n).is_none_or(|sum| sum > most);
        if over(database, self.share.database) {
            return Err(Full::Database);
        }
        let owners = (self.share.owner as u128 * who.percent as u128 / 100) as usize;
        if over(owner, owners.max(self.share.database.min(self.share.owner))) {
            return Err(Full::Owner);
        }
        if over(h.node, self.share.node) {
            return Err(Full::Node);
        }
        if n > 0 {
            h.node += n;
            *h.owners.entry(who.owner.clone()).or_default() += n;
            *h.databases.entry(who.database.clone()).or_default() += n;
        }
        Ok(())
    }

    fn give_back(&self, who: &Who, n: usize) {
        if n == 0 {
            return;
        }
        let mut h = self.held.lock();
        h.node -= n;
        let Held { owners, databases, .. } = &mut *h;
        for (of, key) in [(owners, &who.owner), (databases, &who.database)] {
            if let Some(held) = of.get_mut(key) {
                *held -= n;
                if *held == 0 {
                    of.remove(key);
                }
            }
        }
        drop(h);
        self.freed.notify_waiters();
    }
}

/// What is held of a budget, until it's dropped.
pub struct Hold {
    budget: Arc<Budget>,
    who: Who,
    n: usize,
}

impl Hold {
    pub fn size(&self) -> usize {
        self.n
    }

    pub fn grow(&mut self, n: usize) -> Result<(), Full> {
        self.budget.add(&self.who, n)?;
        self.n += n;
        Ok(())
    }

    /// Give back all but `n`.
    pub fn shrink_to(&mut self, n: usize) {
        let less = self.n.saturating_sub(n);
        self.n -= less;
        self.budget.give_back(&self.who, less);
    }

    /// Part of it, up to `n`, as a hold of its own.
    pub fn split(&mut self, n: usize) -> Hold {
        let n = n.min(self.n);
        self.n -= n;
        Hold { budget: self.budget.clone(), who: self.who.clone(), n }
    }

    /// Two of the same budget and for the same become one.
    pub fn join(&mut self, mut other: Hold) {
        debug_assert!(Arc::ptr_eq(&self.budget, &other.budget) && self.who == other.who);
        self.n += std::mem::take(&mut other.n);
    }
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hold({})", self.n)
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.budget.give_back(&self.who, self.n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn nobody_takes_what_others_need() {
        let small = Budget::new(Share { node: 100, owner: 40, database: 5 });
        let part = |percent, database: &str| Who::new("o", database).with_percent(percent);
        let _held = (small.take(&part(25, "a"), 5).unwrap(), small.take(&part(25, "b"), 5).unwrap());
        assert_eq!(small.take(&part(25, "c"), 1).unwrap_err(), Full::Owner, "a quarter of 40 is taken");
        assert!(small.take(&part(100, "c"), 5).is_ok());
        assert!(Budget::new(Share { node: 100, owner: 40, database: 5 }).take(&part(1, "a"), 5).is_ok(), "one database's worth is everybody's");

        let b = Budget::new(Share { node: 10, owner: 6, database: 4 });
        let (a1, a2, c) = (Who::new("a", "1"), Who::new("a", "2"), Who::new("c", "3"));
        let mut one = b.take(&a1, 3).unwrap();
        assert_eq!(b.take(&a1, 2).unwrap_err(), Full::Database);
        let two = b.take(&a2, 3).unwrap();
        assert_eq!(one.grow(1).unwrap_err(), Full::Owner);
        let mut three = b.take(&c, 4).unwrap();
        assert_eq!(b.take(&Who::new("d", "4"), 1).unwrap_err(), Full::Node);
        // One that waits gets it as soon as it's there, or gives up in time.
        let until = Instant::now() + Duration::from_millis(50);
        assert_eq!(b.wait(&a1, 1, until).await.unwrap_err(), Full::Owner);
        let (got, ()) = tokio::join!(b.wait(&a1, 1, Instant::now() + Duration::from_secs(5)), async { drop(two) });
        one.join(got.unwrap());
        let part = three.split(3);
        three.shrink_to(0);
        assert_eq!((one.size(), part.size(), b.held()), (4, 3, 7));
        drop((one, part, three));
        let h = b.held.lock();
        assert!(h.node == 0 && h.owners.is_empty() && h.databases.is_empty());
    }
}

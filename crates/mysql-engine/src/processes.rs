//! The connections of a database: SHOW PROCESSLIST, `performance_schema.processlist` and `threads`,
//! KILL.
//!
//! Those whose session is awake enter themselves here. The others are the server's
//! ([`Sleepers`]): this engine may not have been loaded when they fell asleep.

use crate::access::account::{ROLL, Who};
use crate::api::{Access, Killer, Login};
use mysql_types::{Error, Result};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The most of a statement's text that is kept for others to see.
const MAX_INFO: usize = 64 << 10;

/// A connection, as others see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub id: u32,
    pub user: String,
    /// `address:port`
    pub host: String,
    pub database: Option<String>,
    /// `Query`, `Execute`, `Sleep` and so on.
    pub command: &'static str,
    /// How long it does that.
    pub seconds: u64,
    pub state: &'static str,
    /// The statement that runs.
    pub info: Option<String>,
    pub attributes: Vec<(String, String)>,
}

impl Process {
    /// What it takes in memory.
    pub fn size(&self) -> usize {
        let attributes: usize = self.attributes.iter().map(|(n, v)| 2 * size_of::<String>() + n.len() + v.len()).sum();
        size_of::<Process>() + self.user.len() + self.host.len() + self.database.as_ref().map_or(0, String::len) + self.info.as_ref().map_or(0, String::len) + attributes
    }

    /// A connection whose session has been asleep for `seconds`.
    pub fn asleep(login: &Login, database: Option<String>, seconds: u64) -> Process {
        Process { seconds, ..Process::of(login, database) }
    }

    fn of(l: &Login, database: Option<String>) -> Process {
        let host = if l.port == 0 { l.host.clone() } else { format!("{}:{}", l.host, l.port) };
        Process { id: l.connection_id, user: l.user.clone(), host, database, command: "Sleep", seconds: 0, state: "", info: None, attributes: l.attributes.clone() }
    }
}

/// The connections of the database as the server knows them, whose sessions may be asleep.
pub trait Sleepers: Send + Sync {
    /// Those asleep.
    fn list(&self) -> Vec<Process>;
    /// How many those are.
    fn count(&self) -> usize;
    /// Whose connection this is, whatever it does just now.
    fn user(&self, id: u32) -> Option<String>;
    /// Close a connection, whatever it does just now: asleep, on its way there or back, or sending
    /// to a client that doesn't read.
    fn kill(&self, id: u32);
    /// The database may have connections on other nodes too, asleep since it was there.
    fn elsewhere(&self) -> bool;
}

pub struct Processes {
    awake: Mutex<BTreeMap<u32, Arc<Running>>>,
    sleepers: Option<Arc<dyn Sleepers>>,
    /// How many lists are made or sent now that weren't asked whether there is room ([`Processes::list`]).
    lists: Arc<AtomicUsize>,
    /// Connections there have been, and the most at once.
    pub started: AtomicU64,
    pub most: AtomicUsize,
}

impl Processes {
    pub fn new(sleepers: Option<Arc<dyn Sleepers>>) -> Processes {
        Processes { awake: Mutex::default(), sleepers, lists: Arc::default(), started: AtomicU64::new(0), most: AtomicUsize::new(0) }
    }

    pub fn enter(&self, login: &Login, killer: Killer) -> Arc<Running> {
        let now = Now { process: Process::of(login, None), since: Instant::now() };
        let r = Arc::new(Running { id: login.connection_id, who: login.who(), killer, now: Mutex::new(now) });
        self.awake.lock().unwrap().insert(r.id, r.clone());
        r
    }

    /// A session ended or went to sleep. Its id may have another one by now (COM_RESET_CONNECTION).
    pub fn leave(&self, r: &Arc<Running>) {
        let mut awake = self.awake.lock().unwrap();
        if awake.get(&r.id).is_some_and(|other| Arc::ptr_eq(other, r)) {
            awake.remove(&r.id);
        }
    }

    pub fn awake(&self) -> usize {
        self.awake.lock().unwrap().len()
    }

    pub fn killer(&self, id: u32) -> Option<Killer> {
        self.awake.lock().unwrap().get(&id).map(|r| r.killer.clone())
    }

    /// Every connection, by id. One that is waking is there once, awake.
    pub fn all(&self) -> Vec<Process> {
        let mut all: BTreeMap<u32, Process> = self.sleepers.iter().flat_map(|s| s.list()).map(|p| (p.id, p)).collect();
        all.extend(self.awake.lock().unwrap().values().map(|r| (r.id, r.seen())));
        all.into_values().collect()
    }

    /// A place among the SHOW PROCESSLIST that aren't asked whether there is room, until it's dropped. With all of them taken by clients
    /// that don't read, the next one is asked like any statement.
    pub fn list(&self) -> Option<List> {
        self.lists.try_update(Relaxed, Relaxed, |n| (n < LISTS).then_some(n + 1)).ok().map(|_| List(self.lists.clone()))
    }

    /// Those a user may see ([`Processes::seen_by`]), by id, without what is long: what one that is awake does is read when its turn comes
    /// ([`Processes::now`]).
    pub fn brief(&self, by: &Login, others: bool) -> Vec<Process> {
        let mut all: BTreeMap<u32, Process> = self.sleepers.iter().flat_map(|s| s.list()).filter(|p| reaches(by, others, p.id, &p.user)).map(|p| (p.id, Process { attributes: Vec::new(), ..p })).collect();
        for r in self.awake.lock().unwrap().values() {
            let now = r.now.lock().unwrap();
            let p = &now.process;
            if reaches(by, others, r.id, &p.user) {
                all.insert(r.id, Process { id: p.id, user: p.user.clone(), host: p.host.clone(), database: p.database.clone(), command: "Sleep", seconds: 0, state: "", info: None, attributes: Vec::new() });
            }
        }
        all.into_values().collect()
    }

    /// What a connection of [`Processes::brief`] does now: as it is there if it has fallen asleep, and `None` if it has gone. So it is if it's
    /// another user's now (COM_CHANGE_USER keeps the id): who asked may see only what this one did.
    pub fn now(&self, was: &Process) -> Option<Process> {
        let awake = self.awake.lock().unwrap().get(&was.id).cloned();
        match awake {
            Some(r) => Some(r.seen()).filter(|p| p.user == was.user),
            None => self.sleepers.as_ref().and_then(|s| s.user(was.id)).filter(|user| *user == was.user).map(|_| was.clone()),
        }
    }

    /// How many there are. (One that wakes this moment may count twice: it is asleep until it has.)
    pub fn count(&self) -> usize {
        self.awake() + self.sleepers.as_ref().map_or(0, |s| s.count())
    }

    /// Those with a command at work.
    pub fn running(&self) -> usize {
        self.awake.lock().unwrap().values().filter(|r| r.now.lock().unwrap().process.command != "Sleep").count()
    }

    /// Those a user may see: their own, and with PROCESS (`others`) all.
    pub fn seen_by(&self, by: &Login, others: bool) -> Vec<Process> {
        let mut all = self.all();
        all.retain(|p| reaches(by, others, p.id, &p.user));
        all
    }

    /// End the sessions of accounts that are gone or locked, but for the one that did it. One asleep
    /// is refused when it wakes.
    pub fn end(&self, of: &[Who], except: u32) {
        let awake = self.awake.lock().unwrap();
        awake.values().filter(|r| r.id != except && of.contains(&r.who)).for_each(|r| r.killer.kill_connection());
    }

    /// KILL and KILL QUERY. 1094 for a connection that isn't there, 1095 for another user's
    /// (`others`: CONNECTION_ADMIN).
    pub fn kill(&self, id: u32, query: bool, by: &Login, others: bool) -> Result<()> {
        let awake = self.awake.lock().unwrap().get(&id).cloned();
        let whose = match &awake {
            Some(r) => Some(r.now.lock().unwrap().process.user.clone()),
            None => self.sleepers.as_ref().and_then(|s| s.user(id)),
        };
        let Some(whose) = whose else {
            let hint = if self.sleepers.as_ref().is_some_and(|s| s.elsewhere()) { " (one that was idle when the database last moved to another server isn't known here until it sends something)" } else { "" };
            return Err(Error::new(1094, format!("Unknown thread id: {id}{hint}")));
        };
        if !reaches(by, others, id, &whose) {
            return Err(Error::new(1095, format!("You are not owner of thread {id}")));
        }
        match &awake {
            Some(r) if query => r.killer.kill_query(),
            Some(r) => r.killer.kill_connection(),
            None => {}
        }
        // It may fall asleep or wake this moment, or have nothing left to do but send. (Its own the
        // server closes after telling it.)
        if let Some(s) = &self.sleepers
            && !query
            && id != by.connection_id
        {
            s.kill(id);
        }
        Ok(())
    }
}

/// May this connection see another, or end it? `others`: it has the privilege for everybody's, which a
/// request that may only read doesn't use, whoever's rights it is running with. Requests over the HTTP API are
/// all the same user, [`ROLL`], and still not each other's.
fn reaches(by: &Login, others: bool, id: u32, user: &str) -> bool {
    let reads = by.access == Access::ReadOnly;
    id == by.connection_id || others && !reads || by.user == user && !(reads && user == ROLL)
}

/// An awake session's place in the list.
pub struct Running {
    id: u32,
    who: Who,
    pub killer: Killer,
    now: Mutex<Now>,
}

struct Now {
    process: Process,
    since: Instant,
}

impl Running {
    /// A command begins. It is over when what this returns is dropped.
    pub fn command(self: &Arc<Self>, command: &'static str, text: &[u8]) -> Busy {
        self.change(|p| {
            (p.command, p.state) = (command, "executing");
            p.info = shown(text);
        }, true);
        Busy(self.clone())
    }

    /// The next statement of the same text.
    pub fn statement(&self, text: &[u8]) {
        self.change(|p| p.info = shown(text), false);
    }

    pub fn state(&self, state: &'static str) {
        self.change(|p| p.state = state, false);
    }

    pub fn database(&self, name: Option<&str>) {
        self.change(|p| p.database = name.map(str::to_string), false);
    }

    fn change(&self, f: impl FnOnce(&mut Process), anew: bool) {
        let mut now = self.now.lock().unwrap();
        f(&mut now.process);
        if anew {
            now.since = Instant::now();
        }
    }

    fn seen(&self) -> Process {
        let now = self.now.lock().unwrap();
        let state = self.killer.waits_for().unwrap_or(now.process.state);
        Process { seconds: now.since.elapsed().as_secs(), state, ..now.process.clone() }
    }
}

fn shown(text: &[u8]) -> Option<String> {
    (!text.is_empty()).then(|| crate::access::password::hidden(&String::from_utf8_lossy(&text[..text.len().min(MAX_INFO)])).into_owned())
}

/// A command at work.
pub struct Busy(Arc<Running>);

/// So many of a database there may be.
const LISTS: usize = 16;

/// [`Processes::list`]
pub struct List(Arc<AtomicUsize>);

impl Drop for List {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.change(|p| (p.command, p.state, p.info) = ("Sleep", "", None), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Access;

    struct Others(Vec<Process>, Mutex<Vec<u32>>);

    impl Sleepers for Others {
        fn list(&self) -> Vec<Process> {
            self.0.clone()
        }
        fn count(&self) -> usize {
            self.0.len()
        }
        fn user(&self, id: u32) -> Option<String> {
            self.0.iter().find(|p| p.id == id).map(|p| p.user.clone())
        }
        fn elsewhere(&self) -> bool {
            true
        }
        fn kill(&self, id: u32) {
            self.1.lock().unwrap().push(id);
        }
    }

    fn login(id: u32, user: &str, access: Access) -> Login {
        Login { connection_id: id, user: user.into(), host: "10.0.0.1".into(), port: 5000 + id as u16, access, ..Login::default() }
    }

    #[test]
    fn a_user_sees_and_ends_their_own_and_one_with_full_access_all() {
        let (app, reader) = (login(1, "app", Access::Full), login(2, "reader", Access::ReadOnly));
        let others = Arc::new(Others(vec![Process::of(&login(3, "app", Access::Full), Some("shop".into())), Process::of(&reader, None)], Mutex::default()));
        let all = Processes::new(Some(others.clone()));
        let (a, r) = (all.enter(&app, Killer::default()), all.enter(&reader, Killer::default()));
        let busy = a.command("Query", b"SELECT 1");
        // In parts: what is long is read when its turn comes, and one that has fallen asleep since is there still.
        let brief = all.brief(&app, true);
        assert!(brief.len() == 3 && brief.iter().all(|p| p.info.is_none() && p.attributes.is_empty()));
        assert_eq!(all.now(&brief[0]).unwrap().info.as_deref(), Some("SELECT 1"));
        let other = Processes::new(None);
        let theirs = other.enter(&reader, Killer::default());
        let was = other.brief(&reader, false).remove(0);
        assert!(other.now(&was).is_some());
        other.leave(&theirs);
        let _admins = other.enter(&login(2, "admin", Access::Full), Killer::default());
        assert!(other.now(&was).is_none(), "the same connection, and another user's");
        assert_eq!(all.now(&brief[2]).unwrap().database.as_deref(), Some("shop"));
        assert!(all.now(&Process { id: 9, ..brief[2].clone() }).is_none());
        let seen: Vec<_> = all.seen_by(&app, true).into_iter().map(|p| (p.id, p.host, p.command, p.info)).collect();
        assert_eq!(seen, [
            (1, "10.0.0.1:5001".into(), "Query", Some("SELECT 1".into())),
            (2, "10.0.0.1:5002".into(), "Sleep", None),
            (3, "10.0.0.1:5003".into(), "Sleep", None),
        ]);
        drop(busy);
        assert_eq!(all.all()[0].command, "Sleep");
        assert_eq!(all.seen_by(&reader, false).iter().map(|p| p.id).collect::<Vec<_>>(), [2]);
        assert_eq!(all.kill(1, false, &reader, false).unwrap_err().code, 1095);
        let e = all.kill(9, true, &app, true).unwrap_err();
        assert!(e.code == 1094 && e.message.contains("moved to another server"), "{e:?}");
        assert_eq!((all.count(), all.running()), (4, 0));
        all.kill(3, true, &app, true).unwrap();
        assert!(others.1.lock().unwrap().is_empty());
        all.kill(3, false, &app, true).unwrap();
        assert_eq!(*others.1.lock().unwrap(), [3]);
        all.kill(2, false, &reader, false).unwrap();
        assert_eq!(others.1.lock().unwrap().len(), 1);
        assert!(r.killer.connection_killed() && !a.killer.connection_killed());
        // Another session with the same id took its place: the old one's end doesn't end it.
        let again = all.enter(&reader, Killer::default());
        all.leave(&r);
        assert_eq!(all.awake(), 2);
        all.leave(&again);
        assert_eq!(all.awake(), 1);
    }
}

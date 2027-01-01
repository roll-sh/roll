//! Making, changing, branching, restoring and deleting databases.

use crate::catalog::no_such;
use crate::limits::{Adds, Allowance, Allowances, For, Room, Standing};
use crate::together::Together;
use crate::{Catalog, Charge, Cuts, DAY_MS, Database, Error, Found, HISTORY_DAYS, MAX_HISTORY_DAYS, Page, Payers, Prices, Product, Result, Usage, check_name, random_name};
use code_sql::now_ms;
use parking_lot::Mutex;
use roll_cluster::Cluster;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tenant_log::{At, Log};
use tokio::task::JoinHandle;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the product does with the data: the shared part never looks inside.
pub trait Engine: Send + Sync + 'static {
    /// Store a new, empty `tenant`, whose history is kept for `keep`.
    fn create<'a>(&'a self, tenant: &'a str, keep: Duration) -> Fut<'a, Result<()>>;
    /// Store `to` as `from` was at a moment. `from` may be in use, here or elsewhere.
    fn branch<'a>(&'a self, from: &'a str, to: &'a str, at: At, keep: Duration) -> Fut<'a, Result<()>>;
    /// `to` was just made from `from`, and nobody uses it yet: what of the product's own rows goes along.
    fn inherit(&self, _from: &str, _to: &str) -> Result<()> {
        Ok(())
    }
    /// Let database `id` go on this node: its requests end, and what it acknowledged is stored.
    /// Nothing if it isn't open here.
    fn close<'a>(&'a self, id: &'a str) -> Fut<'a, anyhow::Result<()>>;
    /// Database `id` is another node's now. As [`Engine::close`], unless its connections can follow.
    fn leave<'a>(&'a self, id: &'a str) -> Fut<'a, anyhow::Result<()>> {
        self.close(id)
    }
    fn is_open(&self, id: &str) -> bool;
    /// Whether this node is to keep database `id`'s lease: it is open, or clients wait on it here.
    fn in_use(&self, id: &str) -> bool {
        self.is_open(id)
    }
    /// Open `d` and let it go again as after a request: what a node that died left in its log is put
    /// in order. [`Error::Elsewhere`] and [`Error::Moving`]: it's another node's by now, or soon.
    fn wake<'a>(&'a self, d: &'a Database) -> Fut<'a, Result<()>>;
    /// What database `id` may do from now on, if it's open here. One that is opened asks [`Control::room`].
    fn room(&self, _id: &str, _room: Room) {}
    /// The history of `tenant` is to be kept for `keeps`, if it's what database `id` has open here. Told whenever it's known anew: a
    /// close weighs what it stores by it, and asks nobody, as its clients wait and the catalog may be slow.
    fn keeps(&self, _id: &str, _tenant: &str, _keeps: Duration) {}
    /// How large `tenant` is now, with a history of `keeps`, if it's what database `id` has open here, and nobody else may have
    /// written to it since that was opened: without asking storage.
    fn size_now(&self, _id: &str, _tenant: &str, _keeps: Duration) -> Option<SizeNow> {
        None
    }
    /// Once an hour, on one node: put the product's own rows in order, of all databases at once.
    fn tidy(&self) -> Result<()> {
        Ok(())
    }
    /// Delete the product's own rows of a database that is gone for good (tokens, users).
    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()>;
}

/// An open database.
#[derive(Clone, Copy, Debug)]
pub struct SizeNow {
    /// About its data as it is now.
    pub size: i64,
    /// How much of that it grew by since it was opened. (A branch shares its data with where it came from: only this is its own.)
    pub grown: i64,
    /// What it needs of its own by now, its history included, as far as its manifest has it. One that is written over and
    /// over and never closes is as large as ever, and only this tells.
    pub own: Option<i64>,
}

/// Told `(parent, branch)` of each branch made; an error undoes it.
pub type OnBranch = Box<dyn Fn(&Database, &Database) -> std::result::Result<(), String> + Send + Sync>;

/// Told the id of each database that is gone for good.
pub type OnPurged = Box<dyn Fn(&str) + Send + Sync>;

/// The databases of a workspace project, by id.
pub type InProject = Box<dyn Fn(&str) -> std::result::Result<Vec<String>, String> + Send + Sync>;

/// Who pays for a database. All of an account's databases share what one account may have of a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payer {
    pub account: String,
    /// How much of that its plan gives it, in percent.
    pub percent: u8,
}

/// Database `id` as its own payer.
fn alone(id: &str) -> Payer {
    Payer { account: id.to_string(), percent: 100 }
}

/// The payer of database `id`; `None` for one that no account pays for (the operator's).
pub type PaidBy = Box<dyn Fn(&str) -> std::result::Result<Option<Payer>, String> + Send + Sync>;

impl Database {
    /// How far back it goes at most.
    pub fn keeps(&self) -> Duration {
        keeps(self.history_days, self.history_ms)
    }
}

/// What a caller may set.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct Settings {
    pub name: Option<String>,
    pub history_days: Option<i64>,
    pub protected: Option<bool>,
    /// The workspace project a new one is made in, whose account pays for it (the request's `x-roll-project`).
    #[serde(skip)]
    pub project: Option<String>,
}

pub struct Control {
    pub catalog: Catalog,
    pub log: Arc<Log>,
    pub usage: Arc<Usage>,
    engine: Arc<dyn Engine>,
    region: String,
    cluster: OnceLock<Arc<Cluster>>,
    on_branch: OnceLock<OnBranch>,
    on_purged: OnceLock<OnPurged>,
    in_project: OnceLock<InProject>,
    paid_by: OnceLock<PaidBy>,
    allowances: OnceLock<Allowances>,
    pub(crate) payers: OnceLock<Payers>,
    /// When and how far history is cut, if it is.
    pub(crate) cuts: Mutex<Option<Cuts>>,
    pub(crate) charges: OnceLock<(Prices, Charge)>,
    pub(crate) notify: OnceLock<(String, crate::Notify)>,
    /// What accounts' databases may do.
    rooms: Mutex<HashMap<String, Said>>,
    asks: Together<Room>,
    /// Open databases of accounts that have no room, and until when they are looked at more often than others ([`SOON`]).
    tight: Mutex<HashMap<String, Instant>>,
    /// One of them closed, and what was counted is written in a moment.
    flushes: AtomicBool,
    /// Those that are got ready on this node just now (`restoring.rs`).
    pub(crate) preparing: Mutex<HashSet<String>>,
    /// When those that wait for it for long were last named in the log (Unix ms).
    pub(crate) named_ms: AtomicI64,
    pub(crate) me: Weak<Self>,
}

/// What an account's databases may do, as it was last told.
struct Said {
    room: Room,
    /// Good to know until then. After that it's asked again, and this only holds until that is answered.
    until: Instant,
    /// Then nobody remembers it any more.
    forgotten: Instant,
}

/// How long it's good to know what an account's databases may do.
const KNOWN: Duration = Duration::from_secs(60);
/// How often an account that has no room is looked at while its databases are in use: somebody may have made some, here or on another node,
/// and its clients wait for it.
const SOON: Duration = Duration::from_secs(15);
/// So long after they last did something. (Then they're looked at when they do again, as all others.)
const IN_USE: Duration = Duration::from_secs(600);
/// And how long it's remembered, for when nobody can tell just then.
const REMEMBERED: Duration = Duration::from_secs(3600);
/// How long a database that is opened waits for what its account may do.
const WAITS: Duration = Duration::from_secs(2);

/// Of so many accounts at most it's asked at once: the plan of each is a question of its own.
const AT_ONCE: usize = 16;

/// What a database that is opened may do.
pub struct RoomNow {
    pub room: Room,
    /// Nobody could tell in time, and the question goes on: what it says holds from then on.
    pub later: Option<JoinHandle<Room>>,
}

/// How long a database may take to be made. One whose maker died before it was done is purged then.
pub(crate) const MAKING_MS: i64 = 3_600_000;

fn history(days: i64) -> Duration {
    Duration::from_millis((days * DAY_MS) as u64)
}

pub(crate) fn keeps(history_days: i64, history_ms: Option<i64>) -> Duration {
    history(history_days).min(Duration::from_millis(history_ms.unwrap_or(i64::MAX) as u64))
}

impl Control {
    /// `usage` is made first, from the same catalog, so that the engine can count in it.
    pub fn new(catalog: Catalog, log: Arc<Log>, usage: Arc<Usage>, engine: Arc<dyn Engine>, region: &str) -> Arc<Self> {
        Arc::new_cyclic(|me: &Weak<Self>| {
            let of = me.clone();
            usage.on_written(Box::new(move |ids| {
                if let Some(c) = of.upgrade()
                    && let Err(e) = c.used(ids)
                {
                    tracing::warn!(error = %e, "counting what open databases store, or seeing whether they may grow, failed; trying again in a minute");
                }
            }));
            let of = me.clone();
            let asks = Together::new(AT_ONCE, move |accounts| of.upgrade().map(|c| c.ask_rooms(accounts)).unwrap_or_default());
            Self {
                asks, catalog, log, usage, engine, region: region.to_string(), cluster: OnceLock::new(), on_branch: OnceLock::new(), on_purged: OnceLock::new(),
                in_project: OnceLock::new(), paid_by: OnceLock::new(), allowances: OnceLock::new(), payers: OnceLock::new(), cuts: Mutex::new(Cuts::NOW), charges: OnceLock::new(), notify: OnceLock::new(), rooms: Mutex::default(), tight: Mutex::default(), flushes: AtomicBool::new(false), preparing: Mutex::default(), named_ms: AtomicI64::new(0), me: me.clone(),
            }
        })
    }

    pub fn product(&self) -> Product {
        self.catalog.product()
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.engine
    }

    /// Serve databases only while this node holds their leases. Once, before any request.
    pub fn join(self: &Arc<Self>, cluster: Arc<Cluster>) {
        if self.cluster.set(cluster.clone()).is_ok() {
            tokio::spawn(crate::cluster::release_idle_leases(Arc::downgrade(self)));
            tokio::spawn(crate::cluster::follow_leases(Arc::downgrade(self), cluster.subscribe_ownership()));
        }
    }

    pub fn cluster(&self) -> Option<&Arc<Cluster>> {
        self.cluster.get()
    }

    /// Tell `f` of each branch made (rolld puts it in its parent's workspace project). Set once.
    pub fn on_branch(&self, f: OnBranch) {
        let _ = self.on_branch.set(f);
    }

    /// Tell `f` of each database purged (rolld takes it off its project). Set once.
    pub fn on_purged(&self, f: OnPurged) {
        let _ = self.on_purged.set(f);
    }

    /// How `?project=` finds a project's databases (rolld asks the workspace). Set once.
    pub fn in_project(&self, f: InProject) {
        let _ = self.in_project.set(f);
    }

    /// How a database's payer is found (rolld asks the workspace and billing). Set once.
    pub fn paid_by(&self, f: PaidBy) {
        let _ = self.paid_by.set(f);
    }

    /// How an account's allowance is found. Set once.
    pub fn allowances(&self, f: Allowances) {
        let _ = self.allowances.set(f);
    }

    pub(crate) fn allowance(&self, of: For<'_>) -> Result<Option<Allowance>> {
        let found = self.allowances.get().map_or(Ok(None), |f| f(of));
        found.map_err(|e| Error::Internal(anyhow::anyhow!("finding what an account may have: {e}")))
    }

    /// What the account that pays for database `id` has, beside what its plan gives. `None`: nothing limits it.
    pub fn standing(&self, id: &str) -> Result<Option<Standing>> {
        self.standing_of(For::Database(id))
    }

    pub(crate) fn standing_of(&self, of: For<'_>) -> Result<Option<Standing>> {
        let Some(Allowance { account, plan, limits: Some(l), .. }) = self.allowance(of)? else { return Ok(None) };
        let held = self.catalog.held(&account)?;
        Ok(Some(Standing {
            plan: (!l.is_for_all()).then_some(plan), databases: held.databases, max_databases: l.databases, stored_bytes: held.stored_bytes, max_stored_bytes: l.stored_bytes,
            all_bytes: held.all_bytes, max_all_bytes: l.all_bytes(), stops_at_bytes: l.hard_bytes(),
            stops_from_ms: self.catalog.stops(&account, l.hard_bytes())?.passed(held.all_bytes).filter(|ms| *ms < i64::MAX),
        }))
    }

    /// What `account`'s databases may do. Where it can't be told they may do what was said last, or everything if nothing was.
    pub fn room(&self, account: &str) -> Room {
        if self.allowances.get().is_none() {
            return Room::default();
        }
        if let Some(room) = self.said(account, true) {
            return room;
        }
        self.ask_rooms(vec![account.to_string()]).remove(account).unwrap_or_default()
    }

    /// The same for a database that is opened: all that are at the same time are in one question. Its clients wait, so it takes no
    /// longer than [`WAITS`]: then it's what was said last of the account that `may_pay`, or everything, until the question is answered.
    /// `payer` finds who does pay.
    pub async fn room_soon(self: &Arc<Self>, may_pay: &str, payer: impl Future<Output = String> + Send + 'static) -> RoomNow {
        if self.allowances.get().is_none() {
            return RoomNow { room: Room::default(), later: None };
        }
        let me = self.clone();
        let mut asked = tokio::spawn(async move {
            let account = payer.await;
            match me.said(&account, true) {
                Some(room) => room,
                None => {
                    let began = Instant::now();
                    let room = me.asks.ask(&account).await.or_else(|| me.said(&account, false)).unwrap_or_default();
                    tracing::info!(product = me.product().name, account, ms = began.elapsed().as_millis() as u64, "a database that is opened asked what its account may do");
                    room
                }
            }
        });
        match tokio::time::timeout(WAITS, &mut asked).await {
            Ok(Ok(room)) => RoomNow { room, later: None },
            Ok(Err(_)) => RoomNow { room: self.said(may_pay, false).unwrap_or_default(), later: None },
            Err(_) => {
                tracing::warn!(account = may_pay, "what an account's databases may do isn't known yet: one is opened with what was said last");
                RoomNow { room: self.said(may_pay, false).unwrap_or_default(), later: Some(asked) }
            }
        }
    }

    /// What was said last of `account`; `now`: if that is good still.
    fn said(&self, account: &str, now: bool) -> Option<Room> {
        let at = Instant::now();
        self.rooms.lock().get(account).filter(|s| at < if now { s.until } else { s.forgotten }).map(|s| s.room)
    }

    /// What these accounts' databases may do, asked now. One of which it can't be told stays as it was.
    fn ask_rooms(&self, accounts: Vec<String>) -> HashMap<String, Room> {
        let unknown = |account: &str, e: &Error| {
            tracing::warn!(account, error = %e, "what an account's databases may do can't be told: they may do what was said last, or everything");
            self.said(account, false).unwrap_or_default()
        };
        let (mut rooms, mut limited) = (HashMap::with_capacity(accounts.len()), Vec::new());
        for account in accounts {
            match self.allowance(For::Account(&account)) {
                Ok(Some(a)) => limited.push(Allowance { account, ..a }),
                Ok(None) => _ = rooms.insert(account, Room::default()),
                Err(e) => {
                    let room = unknown(&account, &e);
                    rooms.insert(account, room);
                }
            }
        }
        match self.catalog.rooms(&limited) {
            Ok(found) => rooms.extend(found.into_iter().map(|(account, room)| {
                let room = room.unwrap_or_else(|e| unknown(&account, &e));
                (account, room)
            })),
            Err(e) => rooms.extend(limited.into_iter().map(|a| {
                let room = unknown(&a.account, &e);
                (a.account, room)
            })),
        }
        let now = Instant::now();
        let mut said = self.rooms.lock();
        for (account, room) in &rooms {
            said.insert(account.clone(), Said { room: *room, until: now + KNOWN, forgotten: now + REMEMBERED });
        }
        rooms
    }

    /// Something changed what accounts may do: all are asked again when one of their databases is opened next.
    fn ask_again(&self) {
        let now = Instant::now();
        self.rooms.lock().values_mut().for_each(|s| s.until = now);
    }

    /// Somebody made room for the account of database `id`, or changed what counts: its databases that are open here hear of it
    /// at once. (Those on other nodes within a minute, or [`SOON`].) What they wrote until now is counted first, as every minute: or they would have
    /// it given back.
    async fn made_room(&self, account: Option<&str>) -> Result<()> {
        let Some(account) = account.filter(|_| self.allowances.get().is_some()) else { return Ok(()) };
        self.usage.flush().await;
        self.used(&self.catalog.used_lately(account)?)
    }

    /// Accounts of which it's known what they may do (tests: none while idle).
    pub fn accounts_known(&self) -> usize {
        self.rooms.lock().len()
    }

    /// Databases that did something in the last minute: what they store counts, whoever pays for it and whether or not there
    /// are limits, and they grow no more once their account has all it may.
    fn used(&self, ids: &[String]) -> Result<()> {
        let tight = self.look(ids)?;
        self.watch(tight);
        Ok(())
    }

    /// Database `id` was opened, and told that it may do this.
    pub fn told(&self, id: &str, room: Room) {
        if room.is_tight() {
            self.watch(vec![id.to_string()]);
        }
    }

    /// Database `id` was closed, and what it stores is counted ([`Usage::add`]). If its account has no room that is written now, and not with
    /// the next minute's: the account's others may wait for what it let go of. (Of all that close within a second at once.)
    pub fn closed(&self, id: &str) {
        if self.tight.lock().contains_key(id)
            && let Ok(rt) = tokio::runtime::Handle::try_current()
            && !self.flushes.swap(true, SeqCst)
        {
            let me = self.me.clone();
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Some(c) = me.upgrade() {
                    c.flushes.store(false, SeqCst);
                    c.usage.flush().await;
                }
            });
        }
    }

    fn watch(&self, tight: Vec<String>) {
        if tight.is_empty() {
            return;
        }
        let until = Instant::now() + IN_USE;
        let first = {
            let mut all = self.tight.lock();
            let first = all.is_empty();
            all.extend(tight.into_iter().map(|id| (id, until)));
            first
        };
        if first && let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(Self::look_soon(self.me.clone()));
        }
    }

    /// Look at them again and again, for as long as there are any.
    async fn look_soon(me: Weak<Self>) {
        loop {
            tokio::time::sleep(SOON).await;
            let Some(c) = me.upgrade() else { return };
            let all = c.clone();
            let looked = tokio::task::spawn_blocking(move || {
                let now = Instant::now();
                let ids: Vec<String> = c.tight.lock().iter().filter(|(_, until)| **until > now).map(|(id, _)| id.clone()).collect();
                let still = c.look(&ids).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "seeing whether full accounts have room again failed; trying again soon");
                    ids.clone()
                });
                // (What came meanwhile stays.)
                let (seen, still): (HashSet<_>, HashSet<_>) = (ids.into_iter().collect(), still.into_iter().collect());
                let mut all = c.tight.lock();
                all.retain(|id, until| *until > now && (!seen.contains(id) || still.contains(id)));
                if all.is_empty() {
                    all.shrink_to_fit();
                }
                !all.is_empty()
            });
            match looked.await {
                Ok(true) => {}
                Ok(false) => return,
                // (They're found again when they do something.)
                Err(_) => return all.tight.lock().clear(),
            }
        }
    }

    /// Count what these databases store, and tell those that are open what they may do. Those whose account has no room come back.
    fn look(&self, ids: &[String]) -> Result<Vec<String>> {
        let used = self.catalog.sizes(ids)?;
        used.iter().for_each(|d| self.engine.keeps(&d.id, &d.tenant, d.keeps));
        let open: Vec<_> = used.iter().filter_map(|d| Some((d, self.engine.size_now(&d.id, &d.tenant, d.keeps)?))).collect();
        self.catalog.grow(&open)?;
        if self.allowances.get().is_none() {
            return Ok(Vec::new());
        }
        // Only accounts that were in use lately stay known, and on a node that isn't used only those that may not do everything.
        {
            let (now, mut known) = (Instant::now(), self.rooms.lock());
            known.retain(|_, s| s.forgotten > now && (!ids.is_empty() || s.room.is_tight()));
            if known.len() < known.capacity() / 4 {
                known.shrink_to_fit();
            }
        }
        let mut of = HashMap::<&str, Vec<&str>>::new();
        for d in &used {
            if let Some(account) = &d.account {
                of.entry(account).or_default().push(&d.id);
            }
        }
        let rooms = self.ask_rooms(of.keys().map(|a| a.to_string()).collect());
        let is_open: HashSet<&str> = open.iter().map(|(d, _)| &*d.id).collect();
        let mut tight = Vec::new();
        for (account, ids) in of {
            let room = rooms.get(account).copied().unwrap_or_default();
            ids.iter().for_each(|id| self.engine.room(id, room));
            if room.is_tight() {
                tight.extend(ids.into_iter().filter(|id| is_open.contains(id)).map(String::from));
            }
        }
        Ok(tight)
    }

    /// Who pays for database `id`. One that nobody pays for, or whose payer can't be found just now,
    /// is on its own, with what one database may have.
    pub fn payer(&self, id: &str) -> Payer {
        self.find_payer(id).unwrap_or_else(|e| {
            tracing::warn!(id, error = %e, "finding who pays for a database failed: it's counted by itself");
            alone(id)
        })
    }

    /// The same for a database whose payer is known already, and stays that if this fails.
    pub fn find_payer(&self, id: &str) -> std::result::Result<Payer, String> {
        let found = self.paid_by.get().map_or(Ok(None), |f| f(id))?;
        if self.paid_by.get().is_some() {
            self.catalog.bill_to(id, found.as_ref().map(|p| p.account.as_str())).map_err(|e| e.to_string())?;
        }
        Ok(found.unwrap_or_else(|| alone(id)))
    }

    pub(crate) fn project_databases(&self, project: &str) -> Result<Vec<String>> {
        let find = self.in_project.get().ok_or_else(|| Error::Invalid("project: there are no projects here".into()))?;
        find(project).map_err(|e| Error::Internal(anyhow::anyhow!("reading a project's databases: {e}")))
    }

    fn check(&self, d: &Database) -> Result<()> {
        check_name(&d.name)?;
        if !(0..=MAX_HISTORY_DAYS).contains(&d.history_days) {
            return Err(Error::Invalid(format!("history_days: 0 to {MAX_HISTORY_DAYS}")));
        }
        if d.protected && d.parent_id.is_some() {
            return Err(Error::Invalid("protected: a branch is never protected".into()));
        }
        Ok(())
    }

    /// Make `d` with `data`. It is in the trash until its data is there, so one left half made by a
    /// crash is purged like any deleted database, and nobody can use it before.
    async fn make(&self, d: Database, payer: Option<Allowance>, adds: Adds, data: impl Future<Output = Result<()>>) -> Result<Database> {
        self.check(&d)?;
        let now = now_ms();
        self.catalog.insert_for(&Database { deleted_ms: Some(now), purge_ms: Some(now + MAKING_MS), ..d.clone() }, payer.as_ref(), adds)?;
        if let Err(e) = data.await {
            // (Also what may still arrive in storage, minutes later: `Log::delete` leaves it no place.)
            self.purge(&d).await;
            return Err(e);
        }
        Ok(d)
    }

    /// Give up on a database that was just made. What can't be undone now, housekeeping does.
    async fn purge(&self, d: &Database) {
        if let Err(e) = self.purge_now(d, i64::MAX).await {
            tracing::warn!(id = d.id, error = %e, "undoing a database that couldn't be made failed; it is purged later");
        }
    }

    /// `due_ms`: only if its time in the trash ends then at the latest. False: it isn't in the trash any more as `d` says, and
    /// nothing was done.
    async fn purge_now(&self, d: &Database, due_ms: i64) -> Result<bool> {
        // Another node's clock may be behind: somebody may have undeleted it there just now. From here on nobody can.
        if !self.catalog.condemn(d, due_ms)? {
            return Ok(false);
        }
        // Only once storage has answered that is it gone, whatever becomes of requests on their way.
        self.log.delete(&d.tenant).await?;
        self.catalog.forget(&d.id, |c| self.engine.forget(c, &d.id))?;
        if let Some(f) = self.on_purged.get() {
            f(&d.id);
        }
        Ok(true)
    }

    fn new_row(&self, name: String, history_days: i64) -> Database {
        let id = format!("{}{}", self.product().id_prefix, random_name(12));
        Database {
            tenant: format!("{}/{id}", self.product().name),
            id,
            name,
            region: self.region.clone(),
            parent_id: None,
            parent_at_ms: None,
            history_days,
            protected: false,
            size_bytes: 0,
            created_ms: now_ms(),
            last_used_ms: None,
            deleted_ms: None,
            purge_ms: None,
            history_ms: None,
            restoring_ms: None,
            restoring_failed_ms: None,
        }
    }

    pub async fn create(&self, s: Settings) -> Result<Database> {
        let name = s.name.ok_or_else(|| Error::Invalid("name: a database needs one".into()))?;
        let mut d = self.new_row(name, s.history_days.unwrap_or(HISTORY_DAYS));
        d.protected = s.protected.unwrap_or(false);
        let (tenant, keep) = (d.tenant.clone(), history(d.history_days));
        let payer = self.allowance(For::Project(s.project.as_deref()))?;
        let d = self.make(d, payer, Adds::Database, async { self.engine.create(&tenant, keep).await }).await?;
        self.made(&d)?;
        Ok(d)
    }

    /// What was made is there from now on.
    fn made(&self, d: &Database) -> Result<()> {
        match self.catalog.undelete(&d.id)? {
            true => Ok(()),
            false => Err(Error::Busy(format!("making {} took too long, and it was given up: nothing is left of it; try again", d.name))),
        }
    }

    /// A copy of `d` as it was at `at_ms` (now without one), still in the trash.
    async fn copy(&self, d: &Database, name: String, at_ms: Option<i64>, adds: Adds) -> Result<Database> {
        let mut b = self.new_row(name, d.history_days);
        b.parent_id = Some(d.id.clone());
        b.parent_at_ms = Some(at_ms.unwrap_or(b.created_ms));
        b.size_bytes = d.size_bytes;
        b.restoring_ms = at_ms.map(|_| b.created_ms);
        let (tenant, keep) = (b.tenant.clone(), history(b.history_days));
        let id = b.id.clone();
        let copied = async {
            self.engine.branch(&d.tenant, &tenant, at_ms.map_or(At::Now, At::Ms), keep).await?;
            self.engine.inherit(&d.id, &id)
        };
        self.make(b, self.allowance(For::Database(&d.id))?, adds, copied).await
    }

    /// A new database with what `id` held at `at_ms`. No data is copied.
    pub async fn branch(&self, id: &str, name: Option<String>, at_ms: Option<i64>) -> Result<Database> {
        let d = self.catalog.live(id)?;
        let b = self.copy(&d, name.unwrap_or_else(|| suffixed(&d.name, "-branch")), at_ms, Adds::Database).await?;
        if let Some(Err(e)) = self.on_branch.get().map(|f| f(&d, &b)) {
            self.purge(&b).await;
            return Err(Error::Internal(anyhow::anyhow!("the branch couldn't go in its parent's project, so it wasn't made: {e}")));
        }
        self.made(&b)?;
        self.prepare_soon(&b);
        Ok(b)
    }

    /// Put database `id` back to what it held at `at_ms`. Answers it, and the id of the deleted
    /// database that holds what it was. Runs on its owner.
    pub async fn restore(&self, id: &str, at_ms: i64) -> Result<(Database, String)> {
        let d = self.catalog.live(id)?;
        let copy = self.copy(&d, suffixed(&d.name, "-before-restore"), Some(at_ms), Adds::Copy).await?;
        // At home beside it, so that who may undelete it can.
        let placed = self.on_branch.get().map_or(Ok(()), |f| f(&d, &copy)).map_err(|e| Error::Internal(anyhow::anyhow!("nothing was restored: {e}")));
        if let Err(e) = placed {
            self.purge(&copy).await;
            return Err(e);
        }
        // (From here on the copy may be the database's data, also after an error: nothing is purged by what was read before. The
        // copy's row says what it holds, and housekeeping deletes that.)
        let swapped = self.catalog.swap(&d, &copy);
        // Once it's done requests find the restored data. Whoever still has the old open
        // lets it go: this node now, and one that wrongly believes it owns the database when it
        // next writes, since opening the old data here refuses it.
        if let Err(e) = self.engine.close(&d.id).await {
            tracing::warn!(id, error = %e, "closing a database after its restore failed");
        }
        if self.cluster().is_some()
            && let Err(e) = self.log.fence(&d.tenant).await
        {
            tracing::warn!(id, error = %e, "taking over what a database was before its restore failed");
        }
        // (That close said what the old data takes: whoever asks for it now sees it.)
        self.usage.flush().await;
        // (What was too much may be in the trash now.)
        self.ask_again();
        if !swapped? {
            return Err(Error::Busy(format!("{} was changed by another restore just now, or this one took too long: nothing was restored; look at it, then try again", d.name)));
        }
        let d = self.catalog.live(id)?;
        self.prepare_soon(&d);
        Ok((d, copy.id))
    }

    /// The oldest moment `d` can be restored to.
    pub async fn restorable_from_ms(&self, d: &Database) -> Result<i64> {
        Ok(self.log.oldest_ms(&d.tenant).await?)
    }

    pub async fn update(&self, id: &str, s: Settings) -> Result<Database> {
        let old = self.catalog.live(id)?;
        let mut d = old.clone();
        d.name = s.name.unwrap_or(d.name);
        d.history_days = s.history_days.unwrap_or(d.history_days);
        d.protected = s.protected.unwrap_or(d.protected);
        self.check(&d)?;
        // (No longer than its account has room for.)
        if d.history_days != old.history_days {
            self.log.set_retention(&d.tenant, d.keeps()).await?;
        }
        self.catalog.update(&d)?;
        // A restore may have put its data elsewhere meanwhile, with the history it had.
        let now = self.catalog.live(id)?;
        if (&now.tenant, now.history_days, now.history_ms) != (&d.tenant, d.history_days, d.history_ms) {
            self.log.set_retention(&now.tenant, now.keeps()).await?;
        }
        self.engine.keeps(id, &now.tenant, now.keeps());
        // What it kept longer than that counts no more from here on, though its space is free only after a collection of garbage.
        if d.history_days < old.history_days
            && let Ok((_, own)) = self.log.weigh(&now.tenant, &[now.keeps()]).await
        {
            self.catalog.weighed(id, own.first().map_or(0, |b| crate::count(*b)))?;
            self.made_room(self.catalog.account_of(id)?.as_deref()).await?;
        }
        Ok(d)
    }

    /// To the trash. Its credentials are refused from here on. Runs on its owner.
    pub async fn delete(&self, id: &str) -> Result<Database> {
        self.catalog.live(id)?;
        self.catalog.delete(id)?;
        self.ask_again();
        self.engine.close(id).await?;
        self.catalog.find(id)?.ok_or_else(|| no_such(id))
    }

    /// Delete a database for good that is in the trash: nobody can bring it back. What it stored counts no more.
    pub async fn delete_for_good(&self, id: &str) -> Result<()> {
        let d = self.catalog.find(id)?.ok_or_else(|| no_such(id))?;
        if d.deleted_ms.is_none() {
            return Err(Error::conflict("not_deleted", format!("{} isn't deleted: delete it first, then for good", d.name)));
        }
        let account = self.catalog.account_of(id)?;
        if !self.purge_now(&d, i64::MAX).await? {
            return Err(Error::Busy(format!("{} was undeleted or restored just now, and nothing was deleted: look at it, then try again", d.name)));
        }
        self.made_room(account.as_deref()).await
    }

    pub fn undelete(&self, id: &str) -> Result<Database> {
        let d = self.catalog.find(id)?.ok_or_else(|| no_such(id))?;
        if d.deleted_ms.is_none() {
            return Err(Error::conflict("not_deleted", format!("{} isn't deleted", d.name)));
        }
        if !self.catalog.undelete_for(id, self.allowance(For::Database(id))?.as_ref())? {
            return Err(no_such(id));
        }
        self.catalog.live(id)
    }

    pub fn branches(&self, id: &str) -> Result<Vec<Database>> {
        self.catalog.live(id)?;
        Ok(self.catalog.list(&Page { parent: Some(id.to_string()), ..Default::default() }, 200, |_| true)?.0)
    }

    /// Before the process ends: what databases did is written. What they acknowledged is stored.
    pub async fn shutdown(&self) {
        self.usage.flush().await;
    }

    /// Purge what has been in the trash long enough, and collect garbage if anything was written.
    /// Asks only the catalog when there is nothing to do. Answers what the garbage said of databases
    /// ([`Catalog::found`]): both products' tenants are among them.
    pub async fn housekeeping(&self) -> Result<Found> {
        if let Err(e) = self.bill().await {
            tracing::warn!(product = self.product().name, error = %e, "yesterday's bills aren't written; trying again in an hour");
        }
        // One that can't be purged now stays until the next time, and is in nobody's way.
        let mut failed = 0;
        loop {
            // (They are the oldest.)
            let (before, most) = (failed, 100 + failed);
            let due = self.catalog.due(most)?;
            for d in due.iter().skip(before) {
                if let Err(e) = self.purge_now(d, d.purge_ms.unwrap_or(0)).await {
                    tracing::warn!(id = d.id, error = %e, "purging a deleted database failed; trying again in an hour");
                    failed += 1;
                }
            }
            if due.len() < most {
                break;
            }
        }
        // (Before who has room again is forgotten.)
        if let Err(e) = self.tell_crowded().await {
            tracing::warn!(product = self.product().name, error = %e, "accounts past their bound couldn't be looked at; trying again in an hour");
        }
        if let Err(e) = self.shorten().await {
            tracing::warn!(product = self.product().name, error = %e, "how far back databases go couldn't be looked at; trying again in an hour");
        }
        if let Err(e) = self.engine.tidy() {
            tracing::warn!(product = self.product().name, error = %e, "the product's own rows couldn't be put in order; trying again in an hour");
        }
        if self.catalog.garbage_due()? {
            let began = code_sql::now_ms();
            let done = self.log.collect_garbage().await;
            if done.as_ref().map_or(true, |c| !c.held.is_empty()) {
                self.catalog.garbage_stopped()?;
            }
            let c = done?;
            for why in &c.held {
                tracing::error!(why, "garbage of roll sqlite or roll mysql stays until someone has looked: docs/databases/garbage.md");
            }
            for why in &c.newer {
                tracing::info!(why, "garbage that a newer release wrote stays until a node of that release has the turn");
            }
            // (If it can't be written, the collection isn't over, and is done again in an hour.)
            let found = Found { kept: c.kept, shorter: c.shorter, began_ms: began };
            self.catalog.found(&found)?;
            self.catalog.collected(began, c.next_ms, c.held.is_empty() && !c.blind)?;
            tracing::info!(product = self.product().name, objects = c.gone, held = c.held.len(), "garbage collected");
            return Ok(found);
        }
        Ok(Found::default())
    }
}

/// [`Control::housekeeping`] of both products every hour, on one node of a cluster and one after
/// the other: they share the log whose garbage they collect.
pub fn spawn_housekeeping(controls: Vec<Arc<Control>>) {
    let controls: Vec<Weak<Control>> = controls.iter().map(Arc::downgrade).collect();
    crate::restoring::spawn(controls.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            for c in &controls {
                let Some(c) = c.upgrade() else { return };
                if let Some(cluster) = c.cluster().cloned()
                    && !tokio::task::spawn_blocking(move || cluster.singleton("databases-housekeeping")).await.unwrap_or(false)
                {
                    break;
                }
                match c.housekeeping().await {
                    // (One it can't be written for now is told again by the next collection.)
                    Ok(found) => {
                        for other in controls.iter().filter_map(Weak::upgrade).filter(|o| !Arc::ptr_eq(o, &c)) {
                            if let Err(e) = other.catalog.found(&found) {
                                tracing::warn!(product = other.product().name, error = %e, "what the garbage said of databases couldn't be written");
                            }
                        }
                    }
                    Err(e) => tracing::warn!(product = c.product().name, error = %e, "housekeeping failed; trying again in an hour"),
                }
            }
        }
    });
}

/// `name` with `suffix`, cut to a name's length.
fn suffixed(name: &str, suffix: &str) -> String {
    let keep = name.len().min(63 - suffix.len());
    format!("{}{suffix}", &name[..keep])
}

//! One connection: its database, variables, prepared statements and transaction.

use crate::access::account::{Account, Known, ROLL, Who, full, read_only};
use crate::access::rights::Rights;
use crate::walk::{owning, tall};
use crate::api::{Access, Asleep, Awake, Column, ColumnFlags, Done, Killer, Login, Param, Prepared, Sink, Status, StoredVariable};
use crate::engine::Engine;
use crate::exec;
use crate::error::{from_parser, from_parser_in, from_store};
use crate::bind::Grown;
use crate::kept::{ENTRY, Kept, LONG, LONG_WORK, UserVars, parse_shared};
use crate::listed::Among;
use crate::names::{Held, Mode, Name};
use crate::processes::{Busy, Process, Running};
use crate::status::Counts;
use crate::table_locks::TableLocks;
use crate::temporary::Temporary;
use crate::userlocks::UserLocks;
use crate::vars::Vars;
use bytes::Bytes;
use mysql_parser::ast;
use kv_store::{Aside, InUse, Isolation, Savepoint, Tally, Tx, TxOptions, Used};
use mysql_types::error::{Level, Warning};
use mysql_types::{Charset, Collation, Decimal, Env, Error, Kind, Result, Type, Value, Warnings, cast};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The most prepared statements a session has, as `max_prepared_stmt_count` bounds a server's.
const MAX_PREPARED: usize = 16_382;
/// Characters a parameter that is a text has room for.
const TEXT: u32 = 16_383;

pub struct Session {
    pub(crate) engine: Arc<Engine>,
    pub(crate) login: Login,
    /// What it may do, as the accounts were at [`Known::version`]: looked at before each statement.
    pub(crate) rights: Arc<Rights>,
    pub(crate) accounts: Arc<Known>,
    pub(crate) database: Option<String>,
    pub(crate) killer: Killer,
    /// Its place in the process list.
    pub(crate) me: Arc<Running>,
    pub(crate) counts: Counts,
    pub(crate) vars: Vars,
    pub(crate) user_vars: UserVars,
    /// What runs the prepared statement: `EXECUTE`, or the protocol's `mysqld_stmt_execute`.
    pub(crate) executes: &'static str,
    /// What the parameters of the statement just described are, as far as somebody says so.
    pub(crate) described: BTreeMap<u32, Type>,
    /// And the user variables it names.
    pub(crate) described_vars: BTreeMap<String, Option<Type>>,
    /// LOAD DATA writes what is in a file.
    pub(crate) loading: bool,
    /// Those of the prepared statement that runs.
    pub(crate) prepared_vars: Option<Arc<BTreeMap<String, Option<Type>>>>,
    /// What is old in the running text was warned of when it was prepared.
    pub(crate) said: bool,
    /// Of the file that is being loaded.
    pub(crate) rows_before: u64,
    /// While the rows of one INSERT go in some at a time.
    pub(crate) among: Option<Among>,
    pub(crate) transaction: Transaction,
    /// The store ended the last one, which nobody used for long: the next statement is told.
    lost: bool,
    pub(crate) locked: TableLocks,
    pub(crate) user_locks: UserLocks,
    pub(crate) temporary: Temporary,
    pub(crate) programs: crate::programs::State,
    prepared: BTreeMap<u32, Statement>,
    /// What `prepared` takes.
    texts: Kept,
    /// What everything takes that doesn't count itself: [`Session::settle`].
    pub(crate) rest: Kept,
    next_statement: u32,
    pub(crate) last_insert_id: u64,
    pub(crate) found_rows: u64,
    pub(crate) row_count: i64,
    /// While EXPLAIN binds: views are seen through only by who may.
    pub(crate) explaining: bool,
    /// The last statement's, for SHOW WARNINGS.
    pub(crate) warnings: Warnings,
    /// `@@warning_count` and `@@error_count`: of the statement before this one, and of this one when it is over.
    pub(crate) counts_before: (u64, u64),
    pub(crate) counts_now: (u64, u64),
    /// The running statement's names, as its rights were asked about.
    pub(crate) named: crate::access::named::Named,
    /// The running statement's text, and where it stood in the client's.
    pub(crate) text: (Bytes, u32),
    /// What the names in it have made of it.
    pub(crate) grown: Grown,
    pub(crate) tally: Arc<Tally>,
    /// What it evaluates now is for a program's variable: strict as what a column is given.
    pub(crate) storing: bool,
    pub(crate) anew: Anew,
    /// Its login's own password, when it gave itself another: [`Session::new_password`].
    pub(crate) new_password: Option<[u8; 32]>,
}

/// A statement that finds no room and can begin again goes back to its text: its tree is a part of what it holds, and
/// nobody waits for memory while they hold some. Whoever parsed it waits and parses it once more.
#[derive(Default)]
pub(crate) struct Anew {
    /// Said by whoever has the text, of the statement they run next.
    pub has_text: bool,
    /// The statement at work can go back to its text. (A program's can't: it has none.)
    pub can: bool,
    /// It has gone back, and wanted so much memory in all.
    pub wanted: Option<usize>,
    /// How often it began again.
    pub tries: u32,
    /// Its time goes on.
    pub limit: Option<crate::api::TimeLimit>,
}

/// The session's transaction: open from its first statement on.
#[derive(Default)]
pub(crate) struct Transaction {
    /// Shared with the [`Session::nested`] one of a statement at work.
    pub tx: Option<Arc<Tx>>,
    /// BEGIN was said: it lasts until COMMIT whatever `autocommit` says.
    pub begun: bool,
    pub read_only: bool,
    /// By name; and whether nothing had been read, locked or written before it.
    pub savepoints: Vec<(String, Savepoint, bool)>,
    /// Definitions it uses: they stay as they are until it ends.
    pub names: Vec<Held>,
    /// It changed rows, or locked them: not to be forgotten without a word.
    pub holds: bool,
    /// It changed rows that are stored for good, and not only temporary tables'.
    pub stored: bool,
    /// While a statement runs: whatever that waits for, the store doesn't take it for idle.
    pub in_use: Option<InUse>,
    /// `SET TRANSACTION`, for the next one only.
    pub next: (Option<Isolation>, Option<bool>),
}

/// A prepared statement: its text, and the name when SQL's PREPARE made it.
pub(crate) struct Statement {
    pub name: Option<String>,
    pub text: Arc<str>,
    pub params: u32,
    /// The user variables it names, and what they were when it was prepared: it takes them as that whatever they are when it runs.
    pub vars: Arc<BTreeMap<String, Option<Type>>>,
}

impl Statement {
    fn size(&self) -> usize {
        self.text.len() + self.name.as_ref().map_or(0, String::len) + ENTRY + self.vars.keys().map(|n| n.len() + size_of::<Type>() + ENTRY).sum::<usize>()
    }
}

impl Transaction {
    /// When it took the snapshot that all of its queries read, at the levels that keep one.
    pub fn reads_at(&self) -> Option<Instant> {
        let tx = self.tx.as_ref().filter(|tx| matches!(tx.isolation(), Isolation::RepeatableRead | Isolation::Serializable))?;
        tx.snapshot_at()
    }

    /// It holds a lock on the name that is as good as one in `mode`.
    pub fn has(&self, name: &Name, mode: Mode) -> bool {
        self.names.iter().any(|h| (h.mode() == mode || h.mode() == Mode::Alone || mode == Mode::Use) && h.name() == name)
    }
}

impl Session {
    pub(crate) async fn start(engine: Arc<Engine>, login: Login) -> Result<Session> {
        let database = login.database.clone();
        let mut s = Session::fresh(engine, login, Killer::default());
        s.log_in().await?;
        if let Some(name) = database {
            s.use_database(&name).await?;
        }
        Ok(s)
    }

    fn fresh(engine: Arc<Engine>, login: Login, killer: Killer) -> Session {
        if matches!(login.access, Access::Account { owners: true, .. })
            && let Some(more) = engine.room.as_ref().and_then(|r| r.beyond())
        {
            killer.counts_in(more);
        }
        let me = engine.processes.enter(&login, killer.clone());
        // Nothing, until the accounts were read.
        let rights = Arc::new(Rights::fixed(Account { who: login.who(), ..Account::default() }.into(), &login.host));
        let mut vars = Vars::default();
        if let Some(c) = Collation::by_id(login.collation) && c.charset().is_ascii_based() {
            vars.set_names(c);
        }
        let user_locks = UserLocks::new(engine.user_locks.clone(), login.connection_id, killer.room(&engine));
        let kept = || Kept::new(killer.room(&engine));
        Session {
            texts: kept(), rest: kept(), grown: Grown::new(killer.room(&engine), killer.clone(), engine.held.clone()), user_vars: UserVars::new(killer.room(&engine)), executes: "EXECUTE", described: BTreeMap::new(), described_vars: BTreeMap::new(), loading: false, prepared_vars: None, said: false, rows_before: 0, among: None, engine, rights, accounts: Arc::default(), me, counts: Counts::default(), locked: TableLocks::default(), user_locks, temporary: Temporary::default(), programs: Default::default(), login, database: None, killer, vars, transaction: Transaction::default(), lost: false,
            prepared: BTreeMap::new(), next_statement: 1, last_insert_id: 0, found_rows: 0, row_count: 0, explaining: false, warnings: Warnings::default(), counts_before: (0, 0), counts_now: (0, 0), named: Default::default(), text: Default::default(), tally: Arc::default(), storing: false, anew: Anew::default(), new_password: None,
        }
    }

    /// A session for the stored functions and triggers of one of this one's statements: they run in its
    /// transaction, with its variables, and have a current database, warnings and savepoints of their own.
    pub(crate) fn nested(&self, state: crate::programs::State) -> Session {
        let t = &self.transaction;
        Session {
            engine: self.engine.clone(),
            login: self.login.clone(),
            rights: self.rights.clone(),
            accounts: self.accounts.clone(),
            explaining: false,
            database: self.database.clone(),
            killer: self.killer.clone(),
            me: self.me.clone(),
            storing: false,
            anew: Anew::default(),
            new_password: None,
            // What a trigger does, the statement that fired it did.
            tally: self.tally.clone(),
            counts: self.counts.clone(),
            vars: self.vars.clone(),
            user_vars: UserVars::default(), executes: "EXECUTE", described: BTreeMap::new(), described_vars: BTreeMap::new(), loading: false, prepared_vars: None, said: false,
            rows_before: 0,
            among: None,
            // Begun: none of its statements ends the transaction.
            transaction: Transaction { tx: t.tx.clone(), begun: true, read_only: t.read_only, stored: t.stored, ..Transaction::default() },
            // LOCK TABLES has what their statements use too, and no name is refused them.
            locked: TableLocks::default(),
            user_locks: UserLocks::new(self.engine.user_locks.clone(), self.login.connection_id, self.killer.room(&self.engine)),
            // Those it makes are the session's afterwards.
            temporary: self.temporary.clone(),
            lost: false,
            named: Default::default(),
            text: self.text.clone(),
            grown: Grown::new(self.killer.room(&self.engine), self.killer.clone(), self.engine.held.clone()),
            programs: state,
            prepared: BTreeMap::new(),
            texts: Kept::new(self.killer.room(&self.engine)),
            rest: Kept::new(self.killer.room(&self.engine)),
            next_statement: 1,
            last_insert_id: self.last_insert_id,
            found_rows: self.found_rows,
            row_count: 0,
            warnings: Warnings::default(),
            // For a trigger's first statement.
            counts_before: (0, 0),
            counts_now: self.counts_before,
        }
    }

    pub(crate) async fn wake(engine: Arc<Engine>, asleep: Asleep) -> Result<Session> {
        let mut s = Session::fresh(engine, asleep.login, Killer::default());
        s.come_back().await?;
        s.take_roles(asleep.roles);
        s.me.database(asleep.database.as_deref());
        s.counts = asleep.counts;
        s.vars = Vars::from_stored(asleep.variables)?;
        s.database = asleep.database;
        s.user_vars = UserVars::wake(asleep.user_variables.into_iter().map(|(n, v)| (n, v.wake())).collect(), s.killer.room(&s.engine));
        // (They are now what they were when the statements were prepared, or it had stayed awake.)
        let vars: BTreeMap<_, _> = s.user_vars.iter().map(|(n, (_, ty))| (n.clone(), Some(ty.clone()))).collect();
        let vars = Arc::new(vars);
        for (id, name, text) in asleep.prepared {
            // It was parsed once: how many parameters it has is in the text.
            let params = mysql_parser::parse(text.as_bytes(), &s.parser()).map(|p| (p.params, tall(p.height, || drop(p.statement))).0).map_err(from_parser)?;
            s.prepared.insert(id, Statement { name, text: text.into(), params, vars: vars.clone() });
        }
        s.texts.is(s.prepared.values().map(Statement::size).sum());
        s.next_statement = asleep.next_statement;
        (s.transaction.begun, s.transaction.read_only, s.lost) = (asleep.begun, asleep.read_only, asleep.lost);
        s.transaction.next = (asleep.next.0.map(|n| level(&n)), asleep.next.1);
        (s.last_insert_id, s.found_rows, s.row_count) = (asleep.last_insert_id, asleep.found_rows, asleep.row_count);
        s.settle();
        Ok(s)
    }

    /// `COM_QUERY`. `sql` is in `character_set_client`. Several statements run in turn when the
    /// client may send them; the first error ends the text and is returned (what ran before it
    /// stays done). Dropping the future cancels the statement and rolls it back.
    pub async fn execute(&mut self, sql: &[u8], sink: &mut dyn Sink) -> Result<()> {
        let mut copy = Kept::of(&self.engine, &self.killer);
        self.count_text(&mut copy, sql.len()).await.inspect_err(|e| self.note(e))?;
        self.execute_shared(Bytes::copy_from_slice(sql), sink).await
    }

    /// [`Session::execute`] of a text that its caller counts until this is over: what is long in the
    /// statements are parts of it.
    pub async fn execute_shared(&mut self, sql: Bytes, sink: &mut dyn Sink) -> Result<()> {
        let _busy = self.begin_command("Query", &sql)?;
        let mut other = Kept::of(&self.engine, &self.killer);
        let converted = match self.statement_text(&sql) {
            Cow::Borrowed(_) => None,
            Cow::Owned(text) => Some(Bytes::from(text)),
        };
        self.count_text(&mut other, converted.as_ref().map_or(0, Bytes::len)).await.inspect_err(|e| self.note(e))?;
        let sql = converted.unwrap_or(sql);
        let mut at = 0;
        let mut tree = Kept::of(&self.engine, &self.killer);
        loop {
            let parsed = self.parsed(sql.len() - at, &mut tree, |mode, tree| parse_shared(&sql.slice(at..), mode, tree)).await?;
            let parsed = parsed.map_err(|e| from_parser_in(e, self.database())).inspect_err(|e| {
                self.warnings = self.fresh_warnings();
                self.note(e)
            })?;
            let planned = self.grown.planned(tree.plan());
            let height = parsed.height;
            if parsed.params > 0 {
                return Err(Error::new(1064, "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '?' at line 1"));
            }
            if let Some(next) = parsed.next && !self.login.options.multi_statements {
                let rest = &sql[at + next..];
                let near: String = String::from_utf8_lossy(rest).chars().take(80).collect();
                return Err(Error::new(1064, format!("You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{near}' at line 1")));
            }
            let text = sql.slice_ref(parsed.statement.span.of(&sql[at..]));
            if at > 0 || parsed.next.is_some() {
                self.me.statement(&text);
            }
            let next = parsed.next;
            self.anew.has_text = true;
            let run = async { let parsed = parsed; self.run(&parsed.statement, text, &[], next.is_some(), sink).await };
            let ran = owning(height, run).await;
            drop(planned);
            if self.goes_back(&mut tree).await? {
                continue;
            }
            self.settle();
            ran?;
            match next {
                Some(next) => at += next,
                None => return Ok(()),
            }
        }
    }

    /// Parse, and if there is no room for the tree just now, once there is.
    pub(crate) async fn parsed(&self, length: usize, tree: &mut Kept, parse: impl Fn(&mysql_parser::Mode, &mut Kept) -> std::result::Result<mysql_parser::Parsed, mysql_parser::ParseError>) -> Result<std::result::Result<mysql_parser::Parsed, mysql_parser::ParseError>> {
        let mode = self.parser();
        if length > LONG_WORK {
            exec::turns::hand_on();
        }
        for tries in 1.. {
            let began = Instant::now();
            let out = parse(&mode, tree);
            let short = matches!(&out, Err(e) if e.code == 1041);
            // Each time it may turn out to need more, and somebody else have taken that meanwhile: its time counts, and not how
            // often. What it does once more is a part of that, or one that never waits for long would never end.
            if tries > 1 {
                self.killer.place().has_waited(began.elapsed());
                if short && self.killer.place().patience_left().is_zero() {
                    tree.give_up();
                    self.has_room_enough();
                    return Err(Error::new(1041, "Out of memory: others have too much of it for this statement now: try again in a moment"));
                }
            }
            if !short || !self.waits_for_room(tree, tries).await? {
                // (What is left of a place that was kept for it is for the statement itself.)
                if out.is_err() {
                    self.has_room_enough();
                }
                return Ok(out);
            }
        }
        unreachable!("it returns")
    }

    /// `bytes` of a statement's text, counted in `kept`, once there is room.
    pub(crate) async fn count_text(&self, kept: &mut Kept, bytes: usize) -> Result<()> {
        if bytes > LONG && let Err(e) = kept.set(bytes) {
            if !self.waits_for_room(kept, 1).await? {
                return Err(e);
            }
            let out = kept.set(bytes);
            self.has_room_enough();
            return out;
        }
        Ok(())
    }

    /// `kept` had no room: a place is kept for it, unless it is part of a program's statement.
    pub(crate) async fn waits_for_room(&self, kept: &mut Kept, tries: u32) -> Result<bool> {
        let wanted = kept.give_up();
        if wanted == 0 || self.programs.nested.is_some() {
            return Ok(false);
        }
        self.killer.place().is_brief(self.keeps_locks());
        // Nor does it wait with the smaller place that it had.
        self.killer.place().end();
        self.larger_place(wanted, tries).await.map(|()| true)
    }

    /// What a statement that can't begin again binds found no room (`e`), and gave back what it had: it waits where it is, no
    /// longer than for a row, until there is as much room as it lacked and it is its turn.
    pub(crate) async fn waits_where_it_is(&self, waits: &mut budget::line::InMiddle<'_>, since: Instant, e: Error) -> Result<()> {
        let place = self.killer.place();
        let (Some(lacks), Some(room)) = (place.lacks(), self.killer.room(&self.engine)) else { return Err(e) };
        let room = room.hold();
        place.keeps_no_more();
        waits.was_refused(room.fits(lacks));
        loop {
            let began = Instant::now();
            if since.elapsed() > place.patience() / 3 || place.patience_midway().is_zero() || !waits.may(place.holds(), lacks, &room, self.engine.held.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(e);
            }
            // (First: whoever was refused with room there would try without a pause.)
            self.killer.wait(crate::MEMORY, std::pin::pin!(tokio::time::sleep(Duration::from_millis(20)))).await?;
            place.has_waited_midway(began.elapsed());
            if waits.is_its_turn(std::ptr::from_ref(place).addr(), lacks, |n| room.fits(n)) {
                return Ok(());
            }
        }
    }

    /// The statement that ran, whose tree is gone, is to begin again from its text: there is room for all of it now.
    async fn goes_back(&mut self, tree: &mut Kept) -> Result<bool> {
        let Some(wanted) = self.anew.wanted.take() else {
            self.anew = Anew::default();
            self.leaves_place();
            return Ok(false);
        };
        tree.is(0);
        let ready = self.place_for(wanted, self.anew.tries).await;
        if let Err(e) = &ready {
            self.anew = Anew::default();
            self.killer.place().over();
            self.warnings = self.fresh_warnings();
            self.note(e);
            self.row_count = -1;
        }
        ready.map(|()| true)
    }

    /// What of that isn't needed goes back.
    pub(crate) fn has_room_enough(&self) {
        if self.programs.nested.is_none() {
            self.killer.place().end();
        }
    }

    /// `COM_STMT_PREPARE`.
    pub async fn prepare(&mut self, sql: &[u8]) -> Result<Prepared> {
        let _busy = self.begin_command("Prepare", sql)?;
        self.count("stmt_prepare");
        let text = self.statement_text(sql).into_owned();
        // It has warnings of its own, those of the statement before are gone.
        self.warnings = self.fresh_warnings();
        self.counts_before = std::mem::take(&mut self.counts_now);
        let made = match self.describe(&text).await {
            Ok((params, columns)) => self.keep(None, text, params).map(|id| (id, params, columns)),
            Err(e) => Err(e),
        };
        let (id, params, columns) = made.inspect_err(|e| self.note(e))?;
        self.counts_now = self.counts();
        // A driver may send what it is told here: mysql2 for Node sends whole numbers as integers where one is asked for,
        // and as doubles where it is told of texts.
        let text = Type::varchar(TEXT, self.vars.collation("collation_connection"));
        let described = std::mem::take(&mut self.described);
        let param = |n: u32| {
            let ty = described.get(&n).filter(|t| !t.is_string()).unwrap_or(&text).clone();
            let (length, decimals, flags) = match ty.kind {
                Kind::BigInt => (21, 0, ColumnFlags::BINARY | if ty.unsigned { ColumnFlags::UNSIGNED } else { 0 }),
                Kind::Decimal => (67, 30, ColumnFlags::BINARY),
                Kind::Double => (23, 31, ColumnFlags::BINARY),
                Kind::Json => (u32::MAX - 3, 31, ColumnFlags::BINARY),
                Kind::Year | Kind::Bit => (if ty.kind == Kind::Bit { 64 } else { 4 }, 0, ColumnFlags::BINARY | ColumnFlags::UNSIGNED),
                _ if ty.is_temporal() => (cast::text_width(&ty) * 4, ty.scale, ColumnFlags::BINARY),
                _ => (65_532, 31, ColumnFlags::BINARY),
            };
            Column { schema: String::new(), table: String::new(), org_table: String::new(), name: "?".into(), org_name: String::new(), ty, length, collation: 63, decimals, flags: ColumnFlags(flags) }
        };
        Ok(Prepared { id, params: (0..params).map(param).collect(), columns, warnings: self.counts_now.0.min(u16::MAX as u64) as u16 })
    }

    pub(crate) fn keep(&mut self, name: Option<String>, text: Vec<u8>, params: u32) -> Result<u32> {
        let text = String::from_utf8(text).map_err(|_| Error::new(1300, "Invalid utf8mb4 character string in a prepared statement"))?;
        if let Some(id) = name.as_deref().and_then(|n| self.named(n)) {
            self.forget(id);
        }
        if self.prepared.len() >= MAX_PREPARED {
            return Err(Error::new(1461, format!("Can't create more than max_prepared_stmt_count statements (current value: {MAX_PREPARED})")));
        }
        let statement = Statement { name, text: text.into(), params, vars: Arc::new(std::mem::take(&mut self.described_vars)) };
        self.texts.set(self.texts.bytes() + statement.size())?;
        let id = self.next_statement;
        self.next_statement = self.next_statement.wrapping_add(1).max(1);
        self.prepared.insert(id, statement);
        Ok(id)
    }

    fn forget(&mut self, id: u32) -> Option<Statement> {
        let s = self.prepared.remove(&id)?;
        self.texts.is(self.texts.bytes() - s.size());
        Some(s)
    }

    /// Count what the session keeps and nothing else counts: its variables, warnings, savepoints and
    /// tables' locks, and who it is. After every statement a client sends. (The store counts what a transaction
    /// changes and locks.)
    pub(crate) fn settle(&mut self) {
        let t = &self.transaction;
        let text = |s: &Option<String>| s.as_ref().map_or(0, String::len);
        let login: usize = self.login.attributes.iter().map(|(k, v)| k.len() + v.len() + ENTRY).sum();
        // (Once more in the process list.)
        let n = size_of::<Session>() + 2 * login + self.vars.size() + text(&self.database)
            + self.warnings.kept.iter().map(|w| w.message.len() + ENTRY).sum::<usize>()
            + t.savepoints.iter().map(|(n, ..)| n.len() + ENTRY).sum::<usize>()
            + (t.names.len() + self.locked.len()) * 2 * ENTRY + self.temporary.size();
        self.rest.is(n);
    }

    pub(crate) fn named(&self, name: &str) -> Option<u32> {
        self.prepared.iter().find(|(_, s)| s.name.as_deref().is_some_and(|n| crate::catalog::same_name(n, name))).map(|(id, _)| *id)
    }

    /// `COM_STMT_EXECUTE`. 1243 for an id that isn't there, 1210 for a wrong number of parameters.
    /// A cursor is the server's: it keeps the rows or stops reading them.
    pub async fn execute_prepared(&mut self, id: u32, params: Vec<Param>, sink: &mut dyn Sink) -> Result<()> {
        let text = self.prepared.get(&id).map_or_else(|| "".into(), |s| s.text.clone());
        let _busy = self.begin_command("Execute", text.as_bytes())?;
        self.count("stmt_execute");
        let ran = self.run_prepared(id, params, "mysqld_stmt_execute", sink).await;
        self.settle();
        ran
    }

    pub(crate) async fn run_prepared(&mut self, id: u32, params: Vec<Param>, by: &'static str, sink: &mut dyn Sink) -> Result<()> {
        let Some(s) = self.prepared.get(&id) else { return Err(unknown_statement(&id.to_string(), by)) };
        if s.params as usize != params.len() {
            return Err(Error::new(1210, format!("Incorrect arguments to {by}")));
        }
        let text = s.text.clone();
        let vars = Some(s.vars.clone());
        let mut copy = Kept::of(&self.engine, &self.killer);
        self.count_text(&mut copy, text.len()).await?;
        let text = Bytes::copy_from_slice(text.as_bytes());
        let mut tree = Kept::of(&self.engine, &self.killer);
        let mut converted = Kept::of(&self.engine, &self.killer);
        let mut params: Vec<(Value, Type)> = params.into_iter().map(|p| (p.value, p.ty)).collect();
        let mut first = true;
        // It can't PREPARE or EXECUTE itself again: the parser takes neither as a statement's text here.
        let around = (self.executes, self.said);
        loop {
            let parsed = self.parsed(text.len(), &mut tree, |mode, tree| parse_shared(&text, mode, tree)).await?.map_err(from_parser)?;
            if std::mem::take(&mut first) && by != "EXECUTE" {
                self.as_written(&mut params, &mut converted).await?;
            }
            let planned = self.grown.planned(tree.plan());
            // (Of a query. The names in others are looked at when they run.)
            (self.executes, self.said) = (by, matches!(parsed.statement.kind, mysql_parser::ast::StatementKind::Query(_)));
            // Its own part, as of any other text: positions are counted from where it begins.
            let its = text.slice_ref(parsed.statement.span.of(&text));
            self.anew.has_text = true;
            let vars = std::mem::replace(&mut self.prepared_vars, vars.clone());
            let ran = owning(parsed.height, async { let parsed = parsed; self.run(&parsed.statement, its, &params, false, sink).await }).await;
            (self.executes, self.said) = around;
            self.prepared_vars = vars;
            drop(planned);
            match self.goes_back(&mut tree).await {
                Ok(true) => {}
                Ok(false) => break ran,
                Err(e) => break Err(e),
            }
        }
    }

    /// A text the protocol brought is like one that is written in the statement: in the connection's character set, and
    /// of its collation. Its bytes stay the packet's, unless they are other ones there.
    async fn as_written(&mut self, params: &mut [(Value, Type)], kept: &mut Kept) -> Result<()> {
        let connection = self.vars.collation("collation_connection");
        let mut all = 0;
        for (v, ty) in params.iter_mut().filter(|(_, t)| t.is_string() && t.collation != Collation::BINARY) {
            let mut length = ty.length;
            if let (Value::Bytes(b), true) = (&*v, ty.charset() != connection.charset()) {
                all += b.len() * connection.charset().max_len() as usize;
                self.count_text(kept, all).await?;
                let made = mysql_types::cast::convert_lossy(v, ty, connection, &mut Env::default())?;
                length = connection.charset().chars(&made) as u32;
                *v = Value::Bytes(made);
            }
            // (A column that is made of it has room for any, as MySQL's has.)
            *ty = Type::varchar(length.max(TEXT), connection);
        }
        Ok(())
    }

    /// `COM_STMT_CLOSE`: no answer, and no error for an id that isn't there.
    pub fn close_prepared(&mut self, id: u32) {
        if self.forget(id).is_some() {
            self.count("stmt_close");
        }
    }

    /// `COM_INIT_DB`, and `USE`.
    pub async fn use_database(&mut self, name: &str) -> Result<()> {
        self.renew_rights().await?;
        let name = crate::access::named::canonical(name);
        self.rights.may_enter(name)?;
        let held = self.lock_name(Name { schema: name.into(), name: String::new() }, Mode::Use).await?;
        let collation = match name {
            "information_schema" => Collation::by_name("utf8mb3_general_ci")?,
            own if crate::info::is_system(own) => Collation::DEFAULT,
            _ => {
                let schema = self.engine.catalog.schema(name).await?.ok_or_else(|| unknown_database(name))?;
                Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT)
            }
        };
        drop(held);
        self.vars.set_database(collation);
        self.database = Some(name.to_string());
        self.me.database(Some(name));
        Ok(())
    }

    /// The current database, for session tracking and the process list.
    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// `COM_RESET_CONNECTION`: as if just connected, without another login.
    pub async fn reset(&mut self) -> Result<()> {
        let ended = self.roll_back().await;
        self.drop_all_temporary().await;
        ended?;
        let (login, engine) = (self.login.clone(), self.engine.clone());
        // The current database is the one thing that stays.
        let database = self.database.clone();
        let killer = self.killer.clone();
        // The connection is the same: who holds its killer still can.
        *self = Session::fresh(engine, login, killer);
        self.log_in().await?;
        if let Some(name) = database {
            self.use_database(&name).await?;
        }
        Ok(())
    }

    /// `COM_SET_OPTION`: several statements in one text, or not.
    pub fn set_multi_statements(&mut self, on: bool) {
        self.login.options.multi_statements = on;
    }

    /// `COM_CHANGE_USER`, once the new user's password was checked. The connection id stays.
    pub async fn change_user(&mut self, login: Login) -> Result<()> {
        self.database = login.database.clone();
        self.login = Login { connection_id: self.login.connection_id, ..login };
        self.reset().await
    }

    /// Ends this session's statement from another task.
    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    pub fn status(&self) -> Status {
        Status {
            in_transaction: self.in_transaction(),
            read_only_transaction: self.in_transaction() && self.transaction.read_only,
            autocommit: self.vars.on("autocommit"),
            no_backslash_escapes: self.vars.has_mode("NO_BACKSLASH_ESCAPES"),
            ..Status::default()
        }
    }

    /// The rows it read and wrote until now: what a statement did is the difference.
    pub fn used(&self) -> Used {
        self.tally.used()
    }

    pub fn login(&self) -> &Login {
        &self.login
    }

    /// A session variable as text (`wait_timeout`, `net_write_timeout`, `max_allowed_packet`,
    /// `character_set_results`…), or `None` for one there isn't.
    pub fn variable(&self, name: &str) -> Option<String> {
        self.vars.text(name).ok().flatten()
    }

    /// Let the database go, if nothing holds it ([`Session::awake`]): the small value that
    /// [`Engine::wake`] makes a session of again. The session back otherwise.
    pub fn sleep(mut self) -> Result<Asleep, Box<(Awake, Session)>> {
        // (One is left when a statement was dropped as it ran.)
        self.transaction.in_use = None;
        self.forget_ended();
        if let Some(why) = self.awake() {
            return Err(Box::new((why, self)));
        }
        Ok(Asleep {
            login: self.login.clone(),
            roles: self.rights.roles.clone(),
            database: self.database.clone(),
            variables: self.vars.to_stored(),
            user_variables: self.user_vars.iter().map(|(n, (v, ty))| (n.clone(), StoredVariable::of(v, ty))).collect(),
            prepared: self.prepared.iter().map(|(id, s)| (*id, s.name.clone(), s.text.to_string())).collect(),
            next_statement: self.next_statement,
            begun: self.transaction.begun,
            read_only: self.transaction.read_only,
            next: (self.transaction.next.0.map(|i| level_name(i).to_string()), self.transaction.next.1),
            lost: self.lost,
            counts: self.counts.clone(),
            last_insert_id: self.last_insert_id,
            found_rows: self.found_rows,
            row_count: self.row_count,
        })
    }

    /// Whether a user variable is what it was: `None` if it had no value.
    fn is_still(&self, name: &str, was: Option<&Type>) -> bool {
        match (self.user_vars.get(name), was) {
            (Some((_, now)), Some(was)) => (now.kind, now.unsigned, now.collation) == (was.kind, was.unsigned, was.collation),
            _ => false,
        }
    }

    /// Why it can't sleep now.
    pub fn awake(&self) -> Option<Awake> {
        match () {
            // (BEGIN alone holds nothing: that it was said goes to sleep with the session.)
            _ if self.transaction.tx.is_some() || !self.transaction.names.is_empty() => Some(Awake::Transaction),
            _ if !self.locked.is_empty() => Some(Awake::LockTables),
            _ if !self.temporary.is_empty() => Some(Awake::TemporaryTable),
            _ if !self.user_locks.is_empty() => Some(Awake::UserLock),
            _ if self.prepared.values().any(|s| s.vars.iter().any(|(name, was)| !self.is_still(name, was.as_ref()))) => Some(Awake::VariableType),
            _ => None,
        }
    }

    /// A transaction the store ended lets go of what else it held: definitions that others wait for, and
    /// the database itself. One that nobody asked for by name (`autocommit = 0`) and that only read plainly
    /// goes without a word: clients leave those open all day. Whoever said BEGIN, reads SERIALIZABLE or
    /// has a lock of any kind counts on it, and is told.
    fn forget_ended(&mut self) {
        let Some(tx) = self.transaction.tx.as_ref().filter(|t| self.programs.nested.is_none() && t.is_ended()) else { return };
        self.lost |= self.transaction.begun || self.transaction.holds || tx.isolation() == Isolation::Serializable
            || !self.locked.is_empty() || !self.user_locks.is_empty();
        drop(self.end_transaction());
    }

    /// The error of a lost transaction, once: for whatever comes next but ROLLBACK.
    pub(crate) fn check_lost(&mut self, s: &ast::StatementKind) -> Result<()> {
        match self.transaction.tx.as_ref().map(|t| t.in_use()) {
            Some(Ok(guard)) => self.transaction.in_use = Some(guard),
            Some(Err(_)) => self.forget_ended(),
            None => {}
        }
        match std::mem::take(&mut self.lost) {
            true if !matches!(s, ast::StatementKind::Rollback(_)) => {
                // Nobody is to go on in autocommit, believing to be in their transaction.
                self.killer.kill_connection();
                Err(from_store(kv_store::Error::Ended("it was idle for too long")))
            }
            _ => Ok(()),
        }
    }

    /// The connection closed: roll back, let locks and temporary tables go.
    pub async fn end(mut self) {
        // There is nobody to tell.
        let _ = self.roll_back().await;
        self.drop_all_temporary().await;
    }

    // -- a command's beginning

    /// Until what it returns is dropped, the process list says that this is done.
    fn begin_command(&mut self, command: &'static str, text: &[u8]) -> Result<Busy> {
        if self.killer.connection_killed() {
            return Err(Error::new(1927, "Connection was killed"));
        }
        self.killer.begin();
        self.leave_programs();
        // (One that was cut off as it waited to begin again is in its place still.)
        self.anew = Anew::default();
        self.killer.place().over();
        // One that was dropped as it ran left its own.
        self.text = Default::default();
        self.count("questions");
        Ok(self.me.command(command, text))
    }

    /// The statement's text in UTF-8, whatever the client's character set.
    fn statement_text<'a>(&self, sql: &'a [u8]) -> Cow<'a, [u8]> {
        match self.vars.charset("character_set_client") {
            None | Some(Charset::Utf8mb4 | Charset::Utf8mb3 | Charset::Binary | Charset::ASCII) => Cow::Borrowed(sql),
            Some(c) => Cow::Owned(c.decode_lossy(sql).to_string().into_bytes()),
        }
    }

    pub(crate) fn parser(&self) -> mysql_parser::Mode {
        self.vars.parser(self.login.options.ignore_space)
    }

    /// A statement's settings, its clock and its warnings.
    pub(crate) fn env(&self) -> Env {
        let mut env = self.vars.env();
        env.writing = self.storing;
        if env.now_utc == 0 {
            env.now_utc = now_micros();
        }
        env.work = mysql_types::Work::on(Arc::new(exec::work::Evaluation::new(exec::work::Budget::of(&self.engine, &self.killer), self.killer.clone(), self.engine.turns.clone())));
        let i = &mut env.info;
        i.connection_id = self.login.connection_id as u64;
        i.user = format!("{}@{}", self.login.user, self.login.host);
        i.current_user = self.rights.who.plain();
        i.current_role = match self.rights.roles.is_empty() {
            true => "NONE".into(),
            false => self.rights.roles.iter().map(Who::to_string).collect::<Vec<_>>().join(","),
        };
        i.database = self.database.clone();
        i.version = crate::VERSION.into();
        i.last_insert_id = self.last_insert_id;
        i.row_count = self.row_count;
        i.found_rows = self.found_rows;
        self.programs.apply(&mut env);
        env
    }

    /// An error is a row of SHOW WARNINGS too.
    pub(crate) fn note(&mut self, e: &Error) {
        self.warnings.add(Warning { level: Level::Error, code: e.code, message: e.message.clone(), signal: e.signal.clone() });
        self.counts_now = self.counts();
    }

    /// How many warnings there are, and how many of them are errors.
    pub(crate) fn counts(&self) -> (u64, u64) {
        (self.warnings.count, self.warnings.kept.iter().filter(|w| w.level == Level::Error).count() as u64)
    }

    // -- whose session it is

    /// What checks the login's password from now on, if a statement of this session has changed it since
    /// this was asked last: the connection stays, others with the old one don't.
    pub fn new_password(&mut self) -> Option<[u8; 32]> {
        self.new_password.take()
    }

    /// The connections it may know of.
    pub(crate) fn processes(&self) -> Vec<Process> {
        self.engine.processes.seen_by(&self.login, self.rights.has_one_of("PROCESS"))
    }

    /// The account, with the roles it has at a login. 1045 when it is gone since its password was
    /// checked. A connection that isn't let in is over: it has no second try.
    async fn log_in(&mut self) -> Result<()> {
        Box::pin(self.admit()).await.inspect_err(|_| self.killer.kill_connection())
    }

    /// The same for one that was asleep, which its client doesn't know. It isn't a login: a password that
    /// expired meanwhile is asked for by the next one.
    async fn come_back(&mut self) -> Result<()> {
        let out = Box::pin(self.look_up()).await.and_then(|_| self.is_open());
        out.inspect_err(|_| self.killer.kill_connection())
    }

    /// 3118 for an account that is locked.
    fn is_open(&self) -> Result<()> {
        if matches!(self.login.access, Access::Account { .. }) && self.rights.account().locked {
            return Err(Error::new(3118, format!("Access denied for user '{}'@'{}'. Account is locked.", self.login.user, self.login.host)));
        }
        Ok(())
    }

    async fn admit(&mut self) -> Result<()> {
        self.look_up().await?;
        self.is_open()?;
        let a = self.rights.account();
        if matches!(self.login.access, Access::Account { .. }) {
            let since = now_micros() / 1000 - a.password_ms;
            if a.expired || a.lifetime_days.is_some_and(|d| d > 0 && since > d as i64 * 86_400_000) {
                return Err(Error::new(1862, "Your password has expired. To log in you must change it using a client that supports expired passwords."));
            }
        }
        self.take_roles(self.accounts.roles_at_login(a));
        Ok(())
    }

    /// The accounts as they are now, when they changed. A stored program goes on with the rights it
    /// began with.
    pub(crate) async fn renew_rights(&mut self) -> Result<()> {
        if self.programs.at_work() || self.engine.accounts.version() == self.accounts.version {
            return Ok(());
        }
        // Without its account it is over; what couldn't be read is asked again by the next statement.
        Box::pin(self.look_up()).await.inspect_err(|e| if e.code == 1045 { self.killer.kill_connection() })
    }

    async fn look_up(&mut self) -> Result<()> {
        let known = self.engine.accounts.known().await?;
        let who = self.login.who();
        let account = match &self.login.access {
            Access::Full => Account { who, grants: full(), ..Account::default() }.into(),
            Access::Data => {
                // What it makes to run as somebody else would do there what it may not.
                let mut grants = full();
                grants.dynamic.remove("SET_ANY_DEFINER");
                Account { who, grants, ..Account::default() }.into()
            }
            Access::ReadOnly => Account { who, grants: read_only(), ..Account::default() }.into(),
            Access::Account { id, .. } => {
                let found = known.get(&who).filter(|a| a.managed.map_or(a.id, |at| at as u64) == *id);
                found.cloned().ok_or_else(|| self.rights.no_server())?
            }
        };
        self.rights = Rights::new(&known, &account, self.rights.roles.clone(), &self.login.host, self.rights.own().clone()).into();
        self.accounts = known;
        Ok(())
    }

    /// SET ROLE. A role that was revoked since stays named, and gives nothing.
    pub(crate) fn take_roles(&mut self, roles: BTreeSet<Who>) {
        self.rights = Rights::new(&self.accounts, self.rights.account(), roles, &self.login.host, self.rights.own().clone()).into();
    }

    /// Before anything is changed, whoever's rights it is changed with: a request that only reads
    /// writes nothing through a view's function either.
    pub(crate) fn may_write(&self) -> Result<()> {
        self.may_change()?;
        if self.transaction.read_only && self.in_transaction() {
            return Err(Error::new(1792, "Cannot execute statement in a READ ONLY transaction."));
        }
        Ok(())
    }

    /// Before anything about accounts is changed, whoever's rights it is changed with.
    pub(crate) fn may_change_accounts(&self) -> Result<()> {
        if matches!(self.login.access, Access::Data | Access::ReadOnly) {
            return Err(Error::new(1227, "Access denied; users and privileges are changed by who may administer the database"));
        }
        // Somebody who may not may have left it there, for one who may to run.
        if self.programs.at_work() && self.rights.who.user == ROLL {
            return Err(Error::new(1227, format!("Access denied; a stored program that runs as {ROLL} changes no users and privileges")));
        }
        Ok(())
    }

    /// The same, of what isn't rows: accounts' settings, which no transaction has.
    pub(crate) fn may_change(&self) -> Result<()> {
        match self.login.access == Access::ReadOnly {
            true => Err(Error::new(1142, format!("command denied to user '{}'@'{}': it may only read", self.login.user, self.login.host))),
            false => Ok(()),
        }
    }

    // -- the transaction

    /// What a client is told: a transaction that began and has done something, or BEGIN.
    fn in_transaction(&self) -> bool {
        self.transaction.begun || self.transaction.tx.is_some()
    }

    /// The store asks the running statement's place for what it keeps of its changes and locks.
    fn grow(&self) -> kv_store::Grow {
        let killer = self.killer.clone();
        kv_store::Grow(Arc::new(move |hold, n| killer.place().draw(hold, n)))
    }

    /// A statement that waits for a lock ends when it is killed, its time is over or its client is gone.
    fn ends(&self) -> kv_store::Ends {
        let killer = self.killer.clone();
        kv_store::Ends(Arc::new(move || {
            let killer = killer.clone();
            Box::pin(async move { killer.ended().await.into() })
        }))
    }

    /// The names of its tables stay locked until its commit is stored: others may wait for them. (Not GET_LOCK's, which its session
    /// keeps when a commit is refused.)
    fn wanted(&self) -> kv_store::Wanted {
        let (engine, me) = (Arc::downgrade(&self.engine), self.login.connection_id);
        kv_store::Wanted(Arc::new(move || engine.upgrade().is_some_and(|e| e.names.is_wanted(me))))
    }

    /// Locks from before this statement stay when it goes back to where it began.
    pub(crate) fn keeps_locks(&self) -> bool {
        self.transaction.holds && (self.transaction.begun || !self.vars.on("autocommit"))
    }

    /// The transaction, begun if there's none: for a statement that reads or writes rows.
    pub(crate) fn open_transaction(&mut self) -> Result<()> {
        if self.transaction.tx.is_some() {
            return Ok(());
        }
        let level = level(&self.vars.text("transaction_isolation")?.unwrap_or_default());
        let (isolation, read_only) = std::mem::take(&mut self.transaction.next);
        let options = TxOptions {
            isolation: isolation.unwrap_or(level),
            lock_wait: Duration::from_secs(self.vars.number("innodb_lock_wait_timeout")),
            tally: self.tally.clone(),
            grow: Some(self.grow()),
            reads: Some(crate::exec::work::Budget::reads(&self.engine, &self.killer)),
            ends: Some(self.ends()),
            wanted: Some(self.wanted()),
            aside: self.killer.runs().cloned().map(|runs| Aside(Arc::new(move |work| runs.aside(work)))),
        };
        let tx = self.engine.db.begin(options).map_err(from_store)?;
        self.transaction.in_use = Some(tx.in_use().map_err(from_store)?);
        self.transaction.tx = Some(Arc::new(tx));
        if !self.transaction.begun {
            self.transaction.read_only = read_only.unwrap_or(self.vars.on("transaction_read_only"));
        }
        Ok(())
    }

    /// Nothing of the transaction was in the store yet when the savepoint was set, so going back there ends it:
    /// its snapshot, its locks and its changes. The next read begins anew.
    pub(crate) async fn begin_again(&mut self) -> Result<()> {
        let Some(old) = self.transaction.tx.take() else { return Ok(()) };
        self.transaction.next.0 = Some(old.isolation());
        self.transaction.in_use = None;
        self.transaction.holds = false;
        self.transaction.stored = false;
        let ended = match Arc::into_inner(old) {
            Some(tx) => tx.rollback().await.map_err(from_store),
            None => Ok(()),
        };
        self.engine.watched.ended(self.login.connection_id);
        self.open_transaction()?;
        let at = self.transaction.tx.as_ref().expect("just opened").savepoint();
        self.transaction.savepoints.iter_mut().for_each(|s| s.1 = at);
        ended
    }

    /// COMMIT, or the end of a statement by itself.
    pub(crate) async fn commit(&mut self) -> Result<()> {
        if self.programs.nested.is_some() {
            return Err(crate::programs::ends_transaction());
        }
        let mut t = self.end_transaction();
        let Some(tx) = t.tx.take() else { return Ok(()) };
        let tx = Arc::into_inner(tx).ok_or_else(|| Error::new(1105, "Unknown error: a statement of the transaction is still at work"))?;
        // The names stay locked until the commit is stored: DDL waits for it. (Also if nobody waits for this any more.)
        let stored = std::pin::pin!(tx.commit_holding(t));
        let out = match self.killer.runs() {
            Some(runs) => runs.waits_for(budget::cores::For::Commit, stored).await,
            None => stored.await,
        };
        let out = out.map(|_| ()).map_err(crate::error::of_commit);
        self.engine.watched.ended(self.login.connection_id);
        out
    }

    /// Of a nested session it's nothing: the statement around it fails too, and ends what there is.
    /// Answered when what the transaction saw is stored: an error may be about a row that isn't yet.
    /// An error here (1053) takes the place of the statement's: that row may be lost.
    pub(crate) async fn roll_back(&mut self) -> Result<()> {
        if self.programs.nested.is_none()
            && let Some(tx) = self.end_transaction().tx
            // Else the last one to let go of it rolls it back.
            && let Some(tx) = Arc::into_inner(tx)
        {
            let out = tx.rollback().await.map_err(from_store);
            self.engine.watched.ended(self.login.connection_id);
            out?;
        }
        Ok(())
    }

    fn end_transaction(&mut self) -> Transaction {
        let next = std::mem::take(&mut self.transaction.next);
        std::mem::replace(&mut self.transaction, Transaction { next, ..Transaction::default() })
    }

    pub(crate) async fn lock_name(&self, name: Name, mode: Mode) -> Result<Held> {
        let timeout = Duration::from_secs(self.vars.number("lock_wait_timeout"));
        self.engine.names.lock(self.login.connection_id, name, mode, timeout, &self.killer).await
    }

    pub(crate) fn done(&self, more: bool) -> Done {
        Done { warnings: self.warnings.count.min(u16::MAX as u64) as u16, status: Status { more_results: more, ..self.status() }, ..Done::default() }
    }
}

impl Session {
    /// The level of the transaction, or of the one that the next statement begins.
    pub(crate) fn level_now(&self) -> Result<Isolation> {
        let t = &self.transaction;
        Ok(match t.tx.as_ref().map(|tx| tx.isolation()).or(t.next.0) {
            Some(level) => level,
            None => level(&self.vars.text("transaction_isolation")?.unwrap_or_default()),
        })
    }
}

/// An isolation level by the name `transaction_isolation` has for it.
pub(crate) fn level(name: &str) -> Isolation {
    [Isolation::ReadUncommitted, Isolation::ReadCommitted, Isolation::Serializable].into_iter().find(|i| level_name(*i) == name).unwrap_or(Isolation::RepeatableRead)
}

fn level_name(i: Isolation) -> &'static str {
    match i {
        Isolation::ReadUncommitted => "READ-UNCOMMITTED",
        Isolation::ReadCommitted => "READ-COMMITTED",
        Isolation::RepeatableRead => "REPEATABLE-READ",
        Isolation::Serializable => "SERIALIZABLE",
    }
}

impl Drop for Session {
    /// A dropped session is a dropped connection: nobody finds its killer any more.
    fn drop(&mut self) {
        if self.programs.nested.is_none() {
            self.engine.processes.leave(&self.me);
            // (What is left knows the killer itself.)
            self.killer.left().clear();
        }
    }
}

impl StoredVariable {
    fn of(v: &Value, ty: &Type) -> StoredVariable {
        match v {
            Value::Null if ty.kind == Kind::Null => StoredVariable::Null,
            Value::Null => StoredVariable::NullOf(Box::new(match ty.kind {
                _ if ty.is_integer() => if ty.unsigned { StoredVariable::Unsigned(0) } else { StoredVariable::Int(0) },
                _ if ty.is_real() => StoredVariable::Double(0.0),
                Kind::Decimal => StoredVariable::Decimal(format!("{:.*}", ty.scale as usize, 0.0)),
                _ => StoredVariable::Text { bytes: Vec::new(), collation: if ty.is_string() { ty.collation.id() } else { Collation::DEFAULT.id() } },
            })),
            Value::Int(n) => StoredVariable::Int(*n),
            Value::UInt(n) => StoredVariable::Unsigned(*n),
            Value::Real(r) => StoredVariable::Double(*r),
            Value::Decimal(d) => StoredVariable::Decimal(d.to_string()),
            // A date in a variable is its text already: assignment made it so.
            v => StoredVariable::Text {
                bytes: mysql_types::value::text(v, ty, &mysql_types::Zone::utc()).unwrap_or_default().to_vec(),
                collation: if ty.is_string() { ty.collation.id() } else { Collation::DEFAULT.id() },
            },
        }
    }

    fn wake(self) -> (Value, Type) {
        match self {
            StoredVariable::Null => (Value::Null, Type::new(Kind::Null)),
            StoredVariable::NullOf(like) => (Value::Null, like.wake().1),
            StoredVariable::Int(n) => (Value::Int(n), Type::int(Kind::BigInt, false)),
            StoredVariable::Unsigned(n) => (Value::UInt(n), Type::int(Kind::BigInt, true)),
            StoredVariable::Double(r) => (Value::Real(r), Type::double()),
            StoredVariable::Decimal(s) => match Decimal::parse(s.as_bytes()) {
                Some((d, _)) => (Value::Decimal(d), Type::decimal(65, d.scale())),
                None => (Value::Null, Type::new(Kind::Null)),
            },
            StoredVariable::Text { bytes, collation } => {
                let c = Collation::by_id(collation).unwrap_or(Collation::DEFAULT);
                let ty = Type::string(Kind::LongText, u32::MAX, c);
                (Value::bytes(bytes), ty)
            }
        }
    }
}

pub(crate) fn now_micros() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64)
}

pub(crate) fn unknown_database(name: &str) -> Error {
    Error::new(1049, format!("Unknown database '{name}'"))
}

pub(crate) fn unknown_statement(name: &str, by: &str) -> Error {
    Error::new(1243, format!("Unknown prepared statement handler ({name}) given to {by}"))
}

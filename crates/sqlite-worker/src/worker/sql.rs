//! Runs a tenant's SQL on one connection.

use super::memory::{self, Held};
use super::sys;
use super::vfs::{self, Connection};
use crate::wire::{self, Bounds, Column, Counts, Description, Done, FromWorker, Ran, SqlError, State, Statement, Value, columns_size, row_size};
use libsqlite3_sys as ffi;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::time::{Duration, Instant};

/// PRAGMAs a tenant may use besides those the file answers (`vfs::ANSWERED`): about the database, ...
const TELLING: &[&str] = &[
    "application_id", "collation_list", "compile_options", "data_version", "database_list", "foreign_key_check", "foreign_key_list", "freelist_count", "function_list",
    "incremental_vacuum", "index_info", "index_list", "index_xinfo", "integrity_check", "module_list", "optimize", "page_count", "pragma_list", "quick_check", "schema_version", "table_info", "table_list", "table_xinfo",
    "user_version", "wal_checkpoint",
];
/// ... and about the connection only: whatever SQLite sets on it while it prepares the PRAGMA, though it may be the database's in the end.
const SETTING: &[&str] = &[
    "analysis_limit", "auto_vacuum", "automatic_index", "busy_timeout", "case_sensitive_like", "cell_size_check", "defer_foreign_keys", "encoding", "foreign_keys", "full_column_names", "ignore_check_constraints", "legacy_alter_table", "recursive_triggers",
    "reverse_unordered_selects", "secure_delete", "short_column_names",
];

const NO_MEMORY: &str = "the server has no memory for this statement at the moment";

pub struct Sql {
    db: *mut ffi::sqlite3,
    /// SQLite's callbacks have this pointer too: borrow it only between calls into SQLite.
    connection: *mut Connection,
}

/// A prepared statement.
struct Prepared(*mut ffi::sqlite3_stmt);

impl Drop for Prepared {
    fn drop(&mut self) {
        unsafe { sys::finalize(self.0) };
    }
}

fn refuse(code: c_int, message: impl Into<String>) -> SqlError {
    SqlError { code, message: message.into() }
}

impl Sql {
    pub fn open(connection: Connection) -> Result<Self, SqlError> {
        let limits = connection.shared.limits.clone();
        let connection = Box::into_raw(Box::new(connection));
        vfs::opening(connection);
        let mut db = std::ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_NOMUTEX | ffi::SQLITE_OPEN_EXRESCODE;
        let rc = unsafe { sys::open_v2(c"main".as_ptr(), &mut db, flags, std::ptr::null()) };
        vfs::opening(std::ptr::null_mut());
        let this = Sql { db, connection };
        if rc != ffi::SQLITE_OK {
            return Err(this.again(false, this.error(rc)));
        }
        let p = connection as *mut c_void;
        let setup = CString::new(format!("PRAGMA journal_mode=MEMORY; PRAGMA cache_size=-{}; PRAGMA max_page_count={}; PRAGMA cell_size_check=ON;", limits.connection_cache_bytes >> 10, limits.max_pages)).unwrap();
        unsafe {
            sys::busy_handler(db, on_busy, p);
            sys::progress_handler(db, 1000, on_progress, p);
            for (id, value) in [
                (ffi::SQLITE_LIMIT_LENGTH, limits.value_bytes as c_int),
                (ffi::SQLITE_LIMIT_SQL_LENGTH, limits.sql_bytes as c_int),
                (ffi::SQLITE_LIMIT_VDBE_OP, 10_000_000),
                (ffi::SQLITE_LIMIT_ATTACHED, 1),
                (ffi::SQLITE_LIMIT_TRIGGER_DEPTH, 200),
                (ffi::SQLITE_LIMIT_WORKER_THREADS, 0),
            ] {
                sys::limit(db, id, value);
            }
            for (op, on) in [(ffi::SQLITE_DBCONFIG_DEFENSIVE, 1), (ffi::SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION, 0), (ffi::SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, 0)] {
                sys::db_config(db, op, on);
            }
            // (A connection that can't be made for want of memory is made by the next request.)
            let mut rc = sys::vec(db);
            if rc == ffi::SQLITE_OK {
                rc = sys::exec(db, setup.as_ptr());
            }
            if rc == ffi::SQLITE_OK {
                rc = sys::set_authorizer(db, on_authorize, p);
            }
            if rc != ffi::SQLITE_OK {
                return Err(this.again(false, this.error(rc)));
            }
        }
        this.connection().tenant = true;
        this.connection().running.open(db);
        Ok(this)
    }

    /// The connection's side of it, between calls into SQLite.
    #[allow(clippy::mut_from_ref)]
    pub fn connection(&self) -> &mut Connection {
        unsafe { &mut *self.connection }
    }

    pub fn handle(&self) -> *mut ffi::sqlite3 {
        self.db
    }

    /// Run a statement and send its rows.
    pub fn execute(&self, s: &Statement, b: &Bounds, fresh: Option<Counts>, most: u32, write: bool) -> Result<Done, SqlError> {
        self.begin(Some(b), fresh);
        self.at_most(most);
        self.connection().write = write;
        let open = self.in_transaction();
        self.one(s, b).map(Done::Ran).map_err(|e| self.again(open, e))
    }

    /// Run every statement of a text, up to the first that fails.
    pub fn sequence(&self, sql: &str, b: &Bounds, fresh: Option<Counts>, most: u32, write: bool) -> Result<Done, SqlError> {
        self.begin(Some(b), fresh);
        self.at_most(most);
        self.connection().write = write;
        let text = no_nul(sql)?;
        let mut at = 0;
        let mut all = Ran::default();
        while at < text.as_bytes().len() {
            // (A short statement never looks at the time, but there may be many.)
            if self.connection().stop() {
                return Err(self.error(ffi::SQLITE_INTERRUPT));
            }
            let open = self.in_transaction();
            let (prepared, next) = self.prepare(&text, at).map_err(|e| self.again(open, e))?;
            at = next;
            if let Some(prepared) = prepared {
                let ran = self.run(&prepared, &Statement::default(), b);
                drop(prepared);
                let ran = ran.map_err(|e| self.again(open, e))?;
                all = Ran { rows_read: all.rows_read + ran.rows_read, rows_written: all.rows_written + ran.rows_written, ..ran };
            }
        }
        Ok(Done::Ran(all))
    }

    pub fn describe(&self, sql: &str, fresh: Option<Counts>) -> Result<Done, SqlError> {
        self.begin(None, fresh);
        let text = no_nul(sql)?;
        let s = self.single(&text)?;
        let params: Vec<_> = (1..=unsafe { sys::bind_parameter_count(s.0) }).map(|i| unsafe { sys::text(sys::bind_parameter_name(s.0, i)) }).collect();
        let columns = self.columns(&s, params.iter().map(|p| p.as_deref().map_or(1, |p| 4 + p.len())).sum())?;
        let (is_explain, is_readonly) = unsafe { (sys::stmt_isexplain(s.0) != 0, sys::stmt_readonly(s.0) != 0) };
        Ok(Done::Described(Description { params, columns, is_explain, is_readonly }))
    }

    /// After every request, whatever came of it.
    pub fn state(&self) -> State {
        let c = self.connection();
        c.after_statement();
        let counts = unsafe { Counts { last_insert_rowid: sys::last_insert_rowid(self.db), changes: sys::changes64(self.db), total_changes: sys::total_changes64(self.db) } };
        State { autocommit: unsafe { sys::get_autocommit(self.db) } != 0, writing: c.writing(), session: c.session, not_begun: false, counts, version: c.version }
    }

    fn at_most(&self, pages: u32) {
        let c = self.connection();
        if c.most != pages {
            c.most = pages;
            unsafe { sys::max_pages(self.db, pages) };
        }
    }

    fn begin(&self, b: Option<&Bounds>, fresh: Option<Counts>) {
        let c = self.connection();
        c.deadline = Instant::now() + b.map_or(Duration::from_secs(10), |b| Duration::from_millis(b.time_ms));
        c.turn.begin();
        (c.error, c.pragma) = (None, None);
        // (What is only described doesn't run.)
        c.read_only = b.is_some_and(|b| b.read_only);
        if let Some(c) = fresh {
            unsafe { sys::set_counts(self.db, c.last_insert_rowid, c.changes, c.total_changes) };
        }
    }

    fn one(&self, s: &Statement, b: &Bounds) -> Result<Ran, SqlError> {
        let text = no_nul(&s.sql)?;
        let prepared = self.single(&text)?;
        self.bind(&prepared, s)?;
        self.run(&prepared, s, b)
    }

    /// The statement of a text that begins at `at`, if there is one before its end, and where it ends.
    fn prepare(&self, sql: &CStr, at: usize) -> Result<(Option<Prepared>, usize), SqlError> {
        let (mut s, mut tail) = (std::ptr::null_mut(), std::ptr::null());
        let rest = &sql.to_bytes_with_nul()[at..];
        // (Its length says that it ends in a NUL: then the limit is for each statement, not for the whole text.)
        let n = rest.len().try_into().map_err(|_| refuse(ffi::SQLITE_TOOBIG, "the SQL is too long"))?;
        let rc = unsafe { sys::prepare_v3(self.db, rest.as_ptr() as *const c_char, n, 0, &mut s, &mut tail) };
        if rc != ffi::SQLITE_OK {
            return Err(self.error(rc));
        }
        let end = if tail.is_null() { sql.count_bytes() } else { tail as usize - sql.as_ptr() as usize };
        Ok(((!s.is_null()).then(|| Prepared(s)), end))
    }

    /// The only statement of a text.
    fn single(&self, sql: &CStr) -> Result<Prepared, SqlError> {
        let (first, mut at) = self.prepare(sql, 0)?;
        let first = first.ok_or_else(|| refuse(ffi::SQLITE_ERROR, "there is no SQL statement"))?;
        let pragma = self.connection().pragma.take();
        // (Comments may follow it.)
        while sql.to_bytes()[at..].iter().any(|c| !c.is_ascii_whitespace() && *c != b';') {
            let (more, end) = self.prepare(sql, at)?;
            if more.is_some() {
                return Err(refuse(ffi::SQLITE_ERROR, "one statement at a time: send several as a batch"));
            }
            at = end;
        }
        self.connection().pragma = pragma;
        Ok(first)
    }

    fn bind(&self, p: &Prepared, s: &Statement) -> Result<(), SqlError> {
        let n = unsafe { sys::bind_parameter_count(p.0) } as usize;
        if s.args.len() > n {
            return Err(refuse(ffi::SQLITE_RANGE, format!("{} values for {n} parameters", s.args.len())));
        }
        let mut used = vec![false; s.named.len()];
        for i in 1..=n {
            let name = unsafe { sys::text(sys::bind_parameter_name(p.0, i as c_int)) };
            let named = name.as_deref().and_then(|name| s.named.iter().position(|(k, _)| k == name || (!k.is_empty() && name.get(1..) == Some(k))));
            let value = match named {
                Some(at) => {
                    used[at] = true;
                    &s.named[at].1
                }
                None => s.args.get(i - 1).ok_or_else(|| refuse(ffi::SQLITE_RANGE, format!("no value for the parameter {}", name.unwrap_or_else(|| format!("?{i}")))))?,
            };
            let i = i as c_int;
            let rc = unsafe {
                match value {
                    Value::Null => sys::bind_null(p.0, i),
                    Value::Integer(v) => sys::bind_int64(p.0, i, *v),
                    Value::Real(v) => sys::bind_double(p.0, i, *v),
                    Value::Text(v) => sys::bind_text64(p.0, i, v.as_ptr() as *const c_char, v.len() as u64),
                    Value::Blob(v) => sys::bind_blob64(p.0, i, v.as_ptr() as *const c_void, v.len() as u64),
                }
            };
            if rc != ffi::SQLITE_OK {
                return Err(self.error(rc));
            }
        }
        match used.iter().position(|used| !used) {
            Some(i) => Err(refuse(ffi::SQLITE_RANGE, format!("the statement has no parameter {}", s.named[i].0))),
            None => Ok(()),
        }
    }

    /// The names of a statement's columns, unless they're too long together with `other` bytes.
    fn columns(&self, p: &Prepared, other: usize) -> Result<Vec<Column>, SqlError> {
        let pragma = self.connection().pragma.take();
        let mut length = other;
        (0..unsafe { sys::column_count(p.0) })
            .map(|i| unsafe {
                // (SQLite names the column of a PRAGMA that the file answered after the answer.)
                let c = Column { name: pragma.clone().or_else(|| sys::text(sys::column_name(p.0, i))).unwrap_or_default(), decltype: sys::text(sys::column_decltype(p.0, i)) };
                length += 8 + c.name.len() + c.decltype.as_deref().map_or(0, str::len);
                if length > wire::MAX_NAMES { Err(refuse(ffi::SQLITE_TOOBIG, "the names of the answer's columns are too long: give them shorter ones with AS")) } else { Ok(c) }
            })
            .collect()
    }

    fn step(&self, p: &Prepared) -> c_int {
        self.connection().stepping = true;
        let rc = unsafe { sys::step(p.0) };
        self.connection().stepping = false;
        rc
    }

    fn run(&self, p: &Prepared, s: &Statement, b: &Bounds) -> Result<Ran, SqlError> {
        let readonly = unsafe { sys::stmt_readonly(p.0) } != 0;
        if b.read_only && !readonly {
            return Err(refuse(ffi::SQLITE_READONLY, "attempt to write a readonly database"));
        }
        // (It was to stop before it was here. SQLite forgets that when a statement begins.)
        if self.connection().running.stopped() {
            return Err(self.error(ffi::SQLITE_INTERRUPT));
        }
        let before = unsafe { sys::total_changes64(self.db) };
        let mut rows = vec![];
        let pulled = self.pull(p, s, b, readonly, &mut rows);
        let (rows_read, entries) = unsafe { (sys::rows_read(p.0).max(0) as u64, if readonly { 0 } else { sys::index_rows(p.0).max(0) as u64 }) };
        self.connection().cost.rows_read += rows_read;
        let truncated = pulled?;
        // (Ends a statement that has more rows, and commits what it wrote.)
        let rc = unsafe { sys::reset(p.0) };
        if rc != ffi::SQLITE_OK {
            return Err(self.error(rc));
        }
        if !rows.is_empty() {
            self.send_rows(&rows)?;
        }
        let changed = (unsafe { sys::total_changes64(self.db) } - before).max(0) as u64;
        self.connection().cost.rows_written += changed + entries;
        Ok(Ran {
            changes: if changed > 0 { unsafe { sys::changes64(self.db) as u64 } } else { 0 },
            last_insert_rowid: unsafe { sys::last_insert_rowid(self.db) },
            rows_read,
            rows_written: changed + entries,
            truncated,
        })
    }

    /// Step a statement to its end and send its rows, all but the last few. True: there were more than `b` lets through.
    fn pull(&self, p: &Prepared, s: &Statement, b: &Bounds, readonly: bool, rows: &mut Vec<u8>) -> Result<bool, SqlError> {
        let (mut sent, mut first) = (0u64, true);
        loop {
            let rc = self.step(p);
            if rc != ffi::SQLITE_ROW && rc != ffi::SQLITE_DONE {
                return Err(self.error(rc));
            }
            if s.want_rows && std::mem::take(&mut first) {
                let columns = self.columns(p, 0)?;
                sent += columns_size(&columns) as u64;
                if !columns.is_empty() && (sent <= b.answer_bytes || b.truncate) {
                    self.send(&FromWorker::Columns(columns))?;
                }
            }
            if rc == ffi::SQLITE_DONE {
                return Ok(false);
            }
            if !s.want_rows {
                continue;
            }
            let undo = || {
                // What it wrote is undone: an error must not leave it there.
                if !readonly {
                    unsafe { sys::interrupt(self.db) };
                    self.step(p);
                }
            };
            // (The row, and its copy on the way to rolld.)
            let large = Some(2 * self.size(p)).filter(|n| *n > wire::FRAME);
            let held = large.map(Held::new);
            if matches!(held, Some(None)) {
                undo();
                return Err(self.no_memory());
            }
            let row = self.row(p)?;
            let size = row_size(&row);
            sent += size as u64;
            let largest = self.connection().shared.limits.answer_bytes;
            if sent > b.answer_bytes || size as u64 > largest {
                if !b.truncate || size as u64 > largest {
                    undo();
                    return Err(refuse(ffi::SQLITE_TOOBIG, if size as u64 > largest { format!("a row is larger than {} MB: read a large value in parts, with substr()", largest >> 20) } else { format!("the answer is larger than {} MB: ask for fewer rows", b.answer_bytes >> 20) }));
                }
                return Ok(true);
            }
            wire::put_row(rows, &row);
            if rows.len() >= wire::FRAME {
                self.send_rows(rows)?;
                rows.clear();
            }
        }
    }

    /// How much text and BLOBs the row has.
    fn size(&self, p: &Prepared) -> usize {
        let of = |i| unsafe { if matches!(sys::column_type(p.0, i), ffi::SQLITE_TEXT | ffi::SQLITE_BLOB) { sys::column_bytes(p.0, i) as usize } else { 0 } };
        (0..unsafe { sys::column_count(p.0) }).map(of).sum()
    }

    fn row(&self, p: &Prepared) -> Result<Vec<Value>, SqlError> {
        let bytes = |i, at: *const u8| {
            let n = unsafe { sys::column_bytes(p.0, i) } as usize;
            if n == 0 || at.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(at, n) } }
        };
        (0..unsafe { sys::column_count(p.0) })
            .map(|i| unsafe {
                Ok(match sys::column_type(p.0, i) {
                    ffi::SQLITE_INTEGER => Value::Integer(sys::column_int64(p.0, i)),
                    ffi::SQLITE_FLOAT => Value::Real(sys::column_double(p.0, i)),
                    ffi::SQLITE_TEXT => {
                        let at = sys::column_text(p.0, i);
                        if at.is_null() {
                            return Err(self.error(ffi::SQLITE_NOMEM));
                        }
                        let text = std::str::from_utf8(bytes(i, at)).map_err(|_| {
                            let name = sys::text(sys::column_name(p.0, i)).unwrap_or_default();
                            refuse(ffi::SQLITE_MISMATCH, format!("the text in {name} isn't valid UTF-8: read it with CAST(… AS BLOB)"))
                        })?;
                        Value::Text(text.to_string())
                    }
                    ffi::SQLITE_BLOB => {
                        let at = sys::column_blob(p.0, i) as *const u8;
                        Value::Blob(bytes(i, at).to_vec())
                    }
                    _ => Value::Null,
                })
            })
            .collect()
    }

    fn send_rows(&self, rows: &[u8]) -> Result<(), SqlError> {
        let c = self.connection();
        c.turn.leave();
        rows.chunks(wire::FRAME).try_for_each(|piece| wire::send_raw(&mut &*c.socket, &FromWorker::Rows { version: c.version }, piece)).map_err(|e| refuse(ffi::SQLITE_INTERRUPT, e.to_string()))
    }

    fn send(&self, message: &FromWorker) -> Result<(), SqlError> {
        wire::send(&mut &*self.connection().socket, message).map_err(|e| refuse(ffi::SQLITE_INTERRUPT, e.to_string()))
    }

    /// A request that there was no memory for: nothing of it was done, and a transaction goes on.
    pub fn not_read(&self) -> SqlError {
        self.again(false, self.no_memory())
    }

    fn in_transaction(&self) -> bool {
        unsafe { sys::get_autocommit(self.db) == 0 }
    }

    /// An error that is over when the statement is tried again. But if its transaction went with it, the statement alone isn't what its client
    /// meant: then it's another error. (`open`: whether there was one.)
    fn again(&self, open: bool, mut e: SqlError) -> SqlError {
        if e.code != ffi::SQLITE_BUSY {
            return e;
        }
        if open && !self.in_transaction() {
            (e.code, e.message) = (ffi::SQLITE_ABORT_ROLLBACK, format!("{}: the transaction was rolled back, begin it again", e.message));
        } else if [NO_MEMORY, wire::BUSY].contains(&e.message.as_str()) {
            e.message.push_str(": try again");
        }
        e
    }

    /// The request needs more memory than the database's statements may have, or others leave it too little now: this node's, or its own
    /// database's.
    fn no_memory(&self) -> SqlError {
        memory::was_short();
        match memory::too_much() {
            Some(most) => refuse(ffi::SQLITE_NOMEM, format!("out of memory: the statements of a database here have {} MB together at most", most >> 20)),
            None => refuse(ffi::SQLITE_BUSY, NO_MEMORY),
        }
    }

    /// What went wrong, in SQLite's words unless there are better ones.
    fn error(&self, rc: c_int) -> SqlError {
        let c = self.connection();
        let code = match if self.db.is_null() { rc } else { unsafe { sys::extended_errcode(self.db) } } {
            _ if rc == ffi::SQLITE_INTERRUPT => rc,
            // (A statement that was stopped as it read a page. A commit that failed is never called that.)
            ffi::SQLITE_IOERR_READ if c.stop() => {
                c.error = None;
                ffi::SQLITE_INTERRUPT
            }
            ffi::SQLITE_OK => rc,
            code => code,
        };
        if code & 0xff == ffi::SQLITE_NOMEM || code == ffi::SQLITE_IOERR_NOMEM {
            c.error = None;
            return self.no_memory();
        }
        let code = if c.error.as_deref() == Some(wire::BUSY) { ffi::SQLITE_BUSY } else { code };
        let message = match (c.error.take(), code & 0xff) {
            (Some(message), _) => message,
            (None, ffi::SQLITE_INTERRUPT) if c.stop() => "the statement ran longer than it may".into(),
            (None, ffi::SQLITE_FULL) if c.most < c.shared.limits.max_pages => wire::FULL.into(),
            _ => unsafe { sys::text(sys::errmsg(self.db)) }.unwrap_or_default(),
        };
        SqlError { code, message }
    }
}

impl Drop for Sql {
    fn drop(&mut self) {
        // (Rolls back what's open. Every statement is finalized by now.)
        self.connection().running.open(std::ptr::null_mut());
        unsafe {
            sys::close(self.db);
            drop(Box::from_raw(self.connection));
        }
    }
}

fn no_nul(sql: &str) -> Result<CString, SqlError> {
    CString::new(sql).map_err(|_| refuse(ffi::SQLITE_ERROR, "the SQL has a NUL character in it"))
}

/// # Safety
/// `p` is the pointer given with the callback: the connection, on whose thread SQLite calls.
unsafe fn of<'a>(p: *mut c_void) -> &'a mut Connection {
    unsafe { &mut *(p as *mut Connection) }
}

unsafe extern "C" fn on_busy(p: *mut c_void, _: c_int) -> c_int {
    unsafe { of(p) }.busy() as c_int
}

unsafe extern "C" fn on_progress(p: *mut c_void) -> c_int {
    let c = unsafe { of(p) };
    c.turn.go_on(|| c.stop());
    c.stop() as c_int
}

/// What a tenant's SQL may do. It's their database, so only what reaches beyond it, or breaks how it's stored, is refused.
unsafe extern "C" fn on_authorize(p: *mut c_void, action: c_int, a: *const c_char, b: *const c_char, schema: *const c_char, _: *const c_char) -> c_int {
    let c = unsafe { of(p) };
    let (a, b, schema) = unsafe { (sys::text(a), sys::text(b), sys::text(schema)) };
    if schema.as_deref() == Some("temp") {
        c.session = true;
    }
    let allowed = match action {
        // VACUUM attaches a temporary database, in memory, by itself.
        ffi::SQLITE_ATTACH => c.stepping && a.as_deref() == Some(""),
        ffi::SQLITE_DETACH => false,
        ffi::SQLITE_PRAGMA => {
            let name = a.unwrap_or_default().to_ascii_lowercase();
            let name = name.as_str();
            if SETTING.contains(&name) && b.is_some() {
                c.session = true;
            }
            let main = schema.as_deref().is_none_or(|s| s.eq_ignore_ascii_case("main"));
            let allowed = if vfs::ANSWERED.contains(&name) { main } else { TELLING.contains(&name) || SETTING.contains(&name) } && !(name == "schema_version" && b.is_some());
            // (It's for a later VACUUM, and SQLite says nothing.)
            if name == "auto_vacuum" && b.is_some() && c.read_only {
                c.error = Some("attempt to write a readonly database".into());
                return ffi::SQLITE_DENY;
            }
            if !allowed {
                c.error = Some(format!("PRAGMA {name}{} can't be used here", if b.is_some() { " = …" } else { "" }));
            }
            allowed
        }
        ffi::SQLITE_FUNCTION => !b.is_some_and(|b| b.eq_ignore_ascii_case("load_extension")),
        _ => true,
    };
    if !allowed && matches!(action, ffi::SQLITE_ATTACH | ffi::SQLITE_DETACH) {
        c.error = Some("there is one database here: ATTACH, DETACH and VACUUM INTO can't be used".into());
    }
    if allowed { ffi::SQLITE_OK } else { ffi::SQLITE_DENY }
}

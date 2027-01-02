//! Parsing SQL with Postgres's own grammar (libpg_query), keeping the error position that the
//! safe wrapper drops.

use crate::error::{Error, Result, code};
use pg_query::protobuf::{ParseResult, RawStmt};
use prost::Message;
use std::ffi::{CStr, CString, c_char, c_int};

#[repr(C)]
struct PgQueryError {
    message: *mut c_char,
    funcname: *mut c_char,
    filename: *mut c_char,
    lineno: c_int,
    cursorpos: c_int,
    context: *mut c_char,
}

#[repr(C)]
struct PgQueryProtobuf {
    len: usize,
    data: *mut c_char,
}

#[repr(C)]
struct PgQueryProtobufParseResult {
    parse_tree: PgQueryProtobuf,
    stderr_buffer: *mut c_char,
    error: *mut PgQueryError,
}

unsafe extern "C" {
    fn pg_query_parse_protobuf_opts(input: *const c_char, options: c_int) -> PgQueryProtobufParseResult;
    fn pg_query_free_protobuf_parse_result(result: PgQueryProtobufParseResult);
    fn assign_max_stack_depth(newval: c_int, extra: *mut std::ffi::c_void);
}

/// The stack libpg_query gets: its tree output checks a limit (`max_stack_depth`) it sizes
/// from the thread's stack below the call (less a 512kB slop, at most 2MB), so on the
/// thread's own stack 1MB is enough; on a segment of the engine's (outside the bounds it
/// reads) it keeps the 2MB set here, and gets that with its slop.
const C_PARSE_STACK: usize = 1 << 20;
const C_PARSE_STACK_ON_SEGMENT: usize = 3 << 20;

/// The stack of a parse the 2MB limit stopped: libpg_query's limit is this less 1MB (its
/// frames take up to 2kB a level unoptimised; Postgres analyses 4,000 levels in its 2MB).
const C_DEEP_STACK: usize = 32 << 20;

/// libpg_query's check_stack_depth error.
const DEPTH_MSG: &[u8] = b"stack depth limit exceeded";

/// Parse a query string into its statements. Syntax errors carry Postgres's message and the
/// 1-based character position. Strings are read the standard way: this is for text the engine
/// keeps (see `parse_live` for what a client or a function body sends).
pub fn parse(sql: &str) -> Result<Vec<RawStmt>> {
    parse_opts(sql, 0)
}

/// Parse a query string as the scanner reads it under the session's settings
/// (`standard_conforming_strings`, `backslash_quote`, `escape_string_warning`). Returns the
/// text the statements' locations point into: with `standard_conforming_strings` off, the
/// query with its ordinary literals made standard (character positions kept). Warnings go
/// to `scs::take_warnings`.
pub fn parse_live(sql: &str) -> Result<(std::borrow::Cow<'_, str>, Vec<RawStmt>)> {
    let (text, stmts) = parse_live_lazy(sql)?;
    let trees = stmts.into_trees(&text);
    Ok((text, trees))
}

/// `parse_live`, a statement read through a template left as its template and literals
/// (`literals::Stmts`).
pub fn parse_live_lazy(sql: &str) -> Result<(std::borrow::Cow<'_, str>, super::literals::Stmts)> {
    use super::literals::Stmts;
    use super::scs;
    use std::borrow::Cow;
    let o = scs::opts();
    // (In a database whose encoding isn't UTF8, escapes in literals make its characters.)
    if let Some((text, ws)) = super::srvlit::rewrite(sql, o.encoding, o.standard_strings)? {
        let n = scs::pending();
        let r = parse_scanned(&text, o);
        if !ws.is_empty() {
            // (The rewritten literals' warnings, in token order with the others.)
            let mut all = scs::take_warnings();
            let mut mine = all.split_off(n.min(all.len()));
            mine.extend(ws);
            mine.sort_by_key(|w| w.position.unwrap_or(0));
            all.extend(mine);
            scs::push_warnings(all);
        }
        let (t, stmts) = r?;
        let trees = stmts.into_trees(&t);
        return Ok((Cow::Owned(t.into_owned()), Stmts::Trees(trees)));
    }
    parse_scanned(sql, o)
}

fn parse_scanned(sql: &str, o: super::scs::LexOpts) -> Result<(std::borrow::Cow<'_, str>, super::literals::Stmts)> {
    use super::literals::Stmts;
    use super::scs;
    use std::borrow::Cow;
    // Where a syntax error stopped the scanner.
    let stop_at = |e: Option<&Error>| e.map(|e| e.position.map_or(sql.len(), |p| char_to_byte(sql, p as usize)));
    if o.is_default() {
        let r = with_param_junk(sql, true, parse_templated(sql));
        scs::push_warnings(scs::with_long_identifiers(sql, true, stop_at(r.as_ref().err()), Vec::new()));
        return Ok((Cow::Borrowed(sql), r?));
    }
    let mut bits = 0;
    if o.no_backslash_quote {
        bits |= pg_query::ParserOptions::DISABLE_BACKSLASH_QUOTE.bits();
    }
    if !o.standard_strings {
        bits |= pg_query::ParserOptions::DISABLE_STANDARD_CONFORMING_STRINGS.bits();
    }
    let checked = with_param_junk(sql, o.standard_strings, parse_opts(sql, bits));
    // Warnings come from the tokens scanned before an error.
    let stop = stop_at(checked.as_ref().err());
    if o.standard_strings {
        scs::push_warnings(scs::with_long_identifiers(sql, true, stop, Vec::new()));
        return checked.map(|s| (Cow::Borrowed(sql), Stmts::Trees(s)));
    }
    let scan = scs::scan(sql, o, stop);
    scs::push_warnings(scs::with_long_identifiers(sql, false, stop, scan.warnings));
    let stmts = checked?;
    if let Some(e) = scan.error {
        return Err(e);
    }
    match scan.rewritten {
        Some(text) => {
            let stmts = parse(&text)?;
            Ok((Cow::Owned(text), Stmts::Trees(stmts)))
        }
        None => Ok((Cow::Borrowed(sql), Stmts::Trees(stmts))),
    }
}

/// A query string of several statements read a statement at a time, each as a query of that
/// one statement is (`parse_one`: its template, or the parse tree cache by its own text), so
/// that the statements of a string sent again with other constants are parsed, and planned
/// (`session::litplan`), once. PostgreSQL parses the whole string before it runs any of it:
/// None unless every piece `literals::split` finds parses on its own as exactly one
/// statement, and the string is then parsed whole as before (its syntax error, with its
/// position; a `BEGIN ATOMIC` body, whose statements are no pieces).
fn parse_pieces(sql: &str) -> Option<super::literals::Stmts> {
    use super::literals::{Piece, Stmts};
    let ranges = super::literals::split(sql)?;
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let stmts = parse_one(&sql[r.clone()]).ok()?;
        match &stmts {
            Stmts::Trees(t) if t.len() == 1 && t[0].stmt.is_some() => {}
            Stmts::Template(_, t) if t.stmts.len() == 1 => {}
            _ => return None,
        }
        // (A piece that runs to the string's end has no `;` of its own.)
        out.push(Piece { at: r.start, end: r.end, closed: r.end < sql.len(), stmts });
    }
    Some(Stmts::Pieces(out))
}

/// `parse`, through the query's template when it has literals (`literals`); a string of
/// several statements, through each statement's (`parse_pieces`).
fn parse_templated(sql: &str) -> Result<super::literals::Stmts> {
    use super::literals::{NoScan, Stmts};
    // (The one scan a query of one statement had before tells which it is: a templated
    // statement, or one without a literal, a pipelined Parse's, is never looked at a second
    // time for a `;`. That look cost a pipelined point select 130 to 220 instructions.)
    let mut why = NoScan::Refused;
    let sc = super::literals::scan_why(sql, &mut why);
    match (sc, why) {
        (Some(sc), _) => return parse_scanned_one(sql, sc),
        (None, NoScan::Plain) => return parse(sql).map(Stmts::Trees),
        (None, _) => {}
    }
    if let Some(pieces) = parse_pieces(sql) {
        // (Debug builds: the statements read one at a time are the parser's of the string.)
        #[cfg(debug_assertions)]
        if let super::literals::Stmts::Pieces(ps) = &pieces {
            crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || {
                let made: Vec<RawStmt> = ps.iter().map(|p| p.tree(sql)).collect();
                assert!(parse_uncached(sql, 0).ok().as_ref() == Some(&made), "piecewise parse of {sql:?} differs");
            });
        }
        return Ok(pieces);
    }
    parse(sql).map(Stmts::Trees)
}

/// `parse_templated` of a string read as it is: one of a query string's statements.
fn parse_one(sql: &str) -> Result<super::literals::Stmts> {
    use super::literals::Stmts;
    match super::literals::scan(sql) {
        Some(sc) => parse_scanned_one(sql, sc),
        None => parse(sql).map(Stmts::Trees),
    }
}

/// `sql`, one statement whose literals `sc` holds, through its template.
fn parse_scanned_one(sql: &str, sc: super::literals::Scan) -> Result<super::literals::Stmts> {
    #[cfg(debug_assertions)]
    use super::literals::Stmts;
    let r = super::literals::parse(sql, sc, || parse_opts(sql, 0));
    // (Debug builds: the tree the template makes is the parser's.)
    #[cfg(debug_assertions)]
    if let Ok(s) = &r {
        crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || {
            let made = match s {
                Stmts::Trees(t) => t.clone(),
                Stmts::Template(sc, t) => super::literals::instantiate(t, sql, sc),
                Stmts::Pieces(_) => unreachable!("one string read as it is"),
            };
            assert!(parse_uncached(sql, 0).ok().as_ref() == Some(&made), "template parse of {sql:?} differs");
        });
    }
    r
}

/// Postgres's scanner rejects `$1a` ("trailing junk after parameter"), which libpg_query reads
/// as `$1 a`: that error, unless the parse failed earlier in the text.
fn with_param_junk<T>(sql: &str, standard: bool, r: Result<T>) -> Result<T> {
    let Some((s, e)) = super::scs::param_junk(sql, standard) else {
        return r;
    };
    let pos = sql[..s].chars().count() + 1;
    if let Err(err) = &r
        && err.position.is_some_and(|p| (p as usize) < pos)
    {
        return r;
    }
    Err(Error::new(
        code::SYNTAX_ERROR,
        format!("trailing junk after parameter at or near \"{}\"", &sql[s..e]),
    )
    .position(pos as u32))
}

/// `cached_parse`'s tag of SQL-standard bodies.
const STORED_BODY: c_int = -5;

/// A routine's body for binding: a `BEGIN ATOMIC` / `RETURN` body is text the engine stored
/// (standard strings); any other is read under the current settings, its warnings left for
/// `scs::take_warnings`.
pub fn parse_body(f: &crate::catalog::Function) -> Result<Vec<RawStmt>> {
    if f.sql_body.is_some() {
        f.uses.usable()?;
    }
    if f.sql_body.is_some() && f.uses.is_made() {
        crate::sql::binder::ast::parse_written_body(&f.body)
    } else if f.sql_body.is_some() {
        cached_parse(STORED_BODY, &f.body, || {
            // (The upgrade writes a NATURAL JOIN out before the body has its answers: `old_defs::joined`.)
            let mut stmts = crate::sql::binder::ast::parse_written_body(&f.body)?;
            crate::stack::with_headroom(crate::stack::tree_headroom(f.body.len()), || crate::sql::binder::pin::pin(&mut stmts));
            Ok(stmts)
        })
    } else {
        parse_live(&f.body).map(|(_, s)| s)
    }
}

/// `parse_body` only to look at the statements: no warnings.
pub fn parse_body_quiet(f: &crate::catalog::Function) -> Result<Vec<RawStmt>> {
    let n = super::scs::pending();
    let r = parse_body(f);
    super::scs::discard_since(n);
    r
}

/// Whether a SQL function's body runs statement by statement when called (never bound as
/// one query, inlined or evaluated while planning): it has several statements, or a utility
/// statement.
pub fn body_runs_by_statement(f: &crate::catalog::Function) -> bool {
    use pg_query::NodeEnum as N;
    parse_body_quiet(f).is_ok_and(|s| {
        s.len() > 1
            || s.first()
                .and_then(|r| r.stmt.as_deref())
                .and_then(|n| n.node.as_ref())
                .is_some_and(|n| {
                    matches!(n, N::SelectStmt(s) if crate::sql::binder::ast::select_into(s).is_some())
                        || !matches!(
                        n,
                        N::SelectStmt(_)
                            | N::InsertStmt(_)
                            | N::UpdateStmt(_)
                            | N::DeleteStmt(_)
                            | N::MergeStmt(_)
                    )
                })
    })
}

/// Whether SQL function `f` returns nothing and its one statement is a query that may have several rows (one that calls a
/// set-returning function in its select list too), or it has none: it isn't bound into the calling query, which would read
/// one row, but runs to its end (fmgr_sql), for every row's effects: `SELECT pg_notify('c', x) FROM t`. So does a SETOF void
/// function's, whatever it is, which returns no rows.
pub fn void_query(f: &crate::catalog::Function, cat: &crate::catalog::Catalog) -> bool {
    // (Whether a function of the name returns a set, not what the name means: any one's word is taken for it.)
    let _open = crate::catalog::seal::seal(false);
    use pg_query::NodeEnum as N;
    let srf = |n: &pg_query::protobuf::Node| match n.node.as_ref() {
        Some(N::FuncCall(c)) => match c.funcname.last().and_then(|n| n.node.as_ref()) {
            Some(N::String(s)) => {
                super::func::registry().funcs.get(s.sval.as_str()).into_iter().flatten().any(|d| d.is_srf())
                    || cat.functions_named(&s.sval).any(|f| f.returns_set)
            }
            _ => false,
        },
        _ => false,
    };
    f.ret == crate::types::DataType::Void
        && f.language == "sql"
        && parse_body_quiet(f).is_ok_and(|s| {
            let one = s.first().filter(|_| s.len() == 1).and_then(|r| r.stmt.as_deref()).and_then(|n| n.node.as_ref());
            s.is_empty()
                || f.returns_set && one.is_some()
                || matches!(one, Some(N::SelectStmt(s)) if !s.from_clause.is_empty() || s.values_lists.len() > 1 || s.larg.is_some()
                    || crate::stack::with_tree_headroom(|| s.target_list.iter().any(|t| super::nodewalk::any(t, &mut |n| srf(n)))))
        })
}

/// Whether 1-based character position `pos` of `sql` is inside a `U&'...'` literal.
fn in_unicode_literal(sql: &str, pos: c_int) -> bool {
    let at = char_to_byte(sql, pos.max(1) as usize);
    let before = &sql[..at];
    let Some(start) = before.rfind("U&'").max(before.rfind("u&'")) else {
        return false;
    };
    // Inside while the quotes after the opening one pair up ('').
    before[start + 3..].matches('\'').count().is_multiple_of(2)
}

/// The byte offset of 1-based character position `p` in `s`.
fn char_to_byte(s: &str, p: usize) -> usize {
    s.char_indices()
        .nth(p.saturating_sub(1))
        .map_or(s.len(), |(b, _)| b)
}

/// Parse trees of texts parsed lately, by (options, text), shared by every session: a parse
/// is a pure function of them, and the same texts come again and again (a client's repeated
/// simple queries, function bodies, stored defaults, checks and view bodies deparsed for
/// each catalog read), from new connections too. Bounded by an estimate of the trees' bytes.
static PARSED: crate::lru::Shared<(c_int, Box<str>), std::sync::Arc<Trees>> =
    crate::lru::Shared::new("parse trees", PARSE_CACHE_BYTES);

const PARSE_CACHE_BYTES: usize = crate::lru::PLAN_CACHE_BYTES / 9 * 6;
/// Longer texts aren't kept.
const PARSE_CACHE_MAX_TEXT: usize = 16 << 10;

/// A cached parse and the length of its text: whichever session drops it last drops it with
/// the stack its depth needs.
pub(crate) struct Trees(Result<Vec<RawStmt>>, usize);

impl Drop for Trees {
    fn drop(&mut self) {
        let trees = std::mem::replace(&mut self.0, Ok(Vec::new()));
        crate::stack::drop_deep(trees, self.1);
    }
}

/// The parse tree cache's footprint (`lru::footprints`).
pub(crate) fn parsed_footprint() -> (&'static str, crate::lru::Footprint) {
    PARSED.footprint()
}

/// `PARSED`'s bound (`lru::set_plan_cache_bytes`).
pub(crate) fn set_parse_cache_bytes(bytes: usize) {
    drop(PARSED.set_capacity(bytes));
}

/// Empty it: memory is short (`lru::let_all_go`).
pub(crate) fn let_parsed_go() {
    drop(PARSED.clear());
}

/// A migration names a different relation in each command. Wait for reuse
/// before retaining those trees, both by text and by template. A fingerprint
/// collision can only affect admission. Cache lookups still use the full key.
pub(super) fn admit_tree(key: &str, stmts: &[RawStmt]) -> bool {
    use pg_query::NodeEnum as N;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::atomic::{AtomicU32, Ordering};

    let [stmt] = stmts else { return true };
    if !matches!(
        stmt.stmt.as_ref().and_then(|s| s.node.as_ref()),
        Some(N::CreateStmt(_) | N::IndexStmt(_) | N::AlterTableStmt(_) | N::DropStmt(_))
    ) {
        return true;
    }
    static RECENT: [AtomicU32; 1024] = [const { AtomicU32::new(0) }; 1024];
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    let hash = h.finish();
    let fingerprint = (hash >> 32) as u32;
    RECENT[hash as usize % RECENT.len()].swap(fingerprint, Ordering::Relaxed) == fingerprint
}

/// `parse` through `PARSED` (a copy of the tree kept for `tag` and `sql`).
pub fn cached_parse(
    tag: c_int,
    sql: &str,
    parse: impl FnOnce() -> Result<Vec<RawStmt>>,
) -> Result<Vec<RawStmt>> {
    if sql.len() > PARSE_CACHE_MAX_TEXT {
        return parse();
    }
    if let Some(t) = PARSED.get(&(tag, Box::<str>::from(sql))) {
        return t.copy();
    }
    let r = parse();
    keep(tag, sql, &r);
    r
}

/// `cached_parse` without the copy.
pub(crate) fn kept_parse(tag: c_int, sql: &str, parse: impl FnOnce() -> Result<Vec<RawStmt>>) -> Result<std::sync::Arc<Trees>> {
    if sql.len() > PARSE_CACHE_MAX_TEXT {
        return Ok(std::sync::Arc::new(Trees(Ok(parse()?), sql.len())));
    }
    if let Some(t) = PARSED.get(&(tag, Box::<str>::from(sql))) {
        return Ok(t);
    }
    let r = parse();
    Ok(keep(tag, sql, &r).unwrap_or_else(|| std::sync::Arc::new(Trees(r, sql.len()))))
}

/// Put parse `r` of `sql` into the cache, unless it isn't one to keep: a copy of it, which is what `tree_bytes` counts.
/// (The parser's own tree has room left in its lists: twice the bytes.)
fn keep(tag: c_int, sql: &str, r: &Result<Vec<RawStmt>>) -> Option<std::sync::Arc<Trees>> {
    if let Ok(stmts) = r
        && !admit_tree(sql, stmts)
    {
        return None;
    }
    // (Copying a tree recurses as deep as it goes, and so does measuring it.)
    let (copy, bytes) = crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || (r.clone(), tree_bytes(r)));
    let trees = std::sync::Arc::new(Trees(copy, sql.len()));
    drop(PARSED.insert((tag, sql.into()), trees.clone(), bytes + 2 * sql.len() + 128));
    Some(trees)
}

impl Trees {
    pub(crate) fn stmts(&self) -> &[RawStmt] {
        self.0.as_deref().unwrap_or_default()
    }

    /// (Copying a tree recurses as deep as it goes.)
    fn copy(&self) -> Result<Vec<RawStmt>> {
        crate::stack::with_headroom(crate::stack::tree_headroom(self.1), || self.0.clone())
    }
}

/// What a parse's trees hold on the heap, about: their protobuf encoding's length times the
/// in-memory trees' size per encoded byte (every node a box of its message's whole struct,
/// every list a vector). `tests/memory_load.rs` checks it against an allocator's count. The
/// text's length times 8 (the estimate until round 22) was a tenth of it: the cache "of 32
/// MB" held 300 MB of trees after a few thousand ORM-style queries.
pub(crate) fn tree_bytes(r: &Result<Vec<RawStmt>>) -> usize {
    match r {
        Ok(v) => stmts_bytes(v),
        Err(e) => e.message.len() + 256,
    }
}

/// `tree_bytes` of parsed statements.
pub(crate) fn stmts_bytes(v: &[RawStmt]) -> usize {
    use prost::Message;
    v.iter().map(|s| s.encoded_len()).sum::<usize>() * TREE_BYTES_PER_ENCODED
}

const TREE_BYTES_PER_ENCODED: usize = 56;

fn parse_opts(sql: &str, options: c_int) -> Result<Vec<RawStmt>> {
    cached_parse(options, sql, || parse_uncached(sql, options))
}

/// A libpg_query parse with the engine's stack handling: the parser's depth limit is set for
/// each call and a parse that limit stopped is retried on the deep stack (a bare
/// `pg_query::parse` keeps whatever limit the thread's last parse left). Parse deep text,
/// stored texts included, through here.
pub(crate) fn parse_uncached(sql: &str, options: c_int) -> Result<Vec<RawStmt>> {
    let input = CString::new(sql).map_err(|_| {
        Error::new(
            code::SYNTAX_ERROR,
            "invalid byte sequence for encoding \"UTF8\": 0x00",
        )
    })?;
    // SAFETY: libpg_query takes a NUL-terminated string and returns owned buffers that we free
    // below exactly once; the setting is libpg_query's thread-local.
    let parse = || unsafe {
        assign_max_stack_depth(2048, std::ptr::null_mut());
        pg_query_parse_protobuf_opts(input.as_ptr(), options)
    };
    // It runs with that stack below it: on the thread's own, or on a segment of 3MB.
    let mut r = if crate::stack::on_thread_stack(C_PARSE_STACK) {
        parse()
    } else {
        crate::stack::with_headroom(C_PARSE_STACK_ON_SEGMENT, parse)
    };
    // Its tree output takes more stack per level than Postgres's analysis does, so a tree
    // Postgres takes can exceed that 2MB: then it parses again with more, on a stack below
    // the thread's (where libpg_query keeps the limit it is given), and the depth limits
    // that apply are the engine's own.
    // SAFETY: as above.
    if unsafe { !r.error.is_null() && CStr::from_ptr((*r.error).message).to_bytes() == DEPTH_MSG }
    {
        let kb = C_DEEP_STACK / 1024 - 1024;
        let deep = crate::stack::below_thread_stack(C_DEEP_STACK, || unsafe {
            assign_max_stack_depth(kb as c_int, std::ptr::null_mut());
            pg_query_parse_protobuf_opts(input.as_ptr(), options)
        });
        if let Some(deep) = deep {
            // SAFETY: freed once; `r` is replaced.
            unsafe { pg_query_free_protobuf_parse_result(r) };
            r = deep;
        }
    }
    unsafe {
        let out = if !r.error.is_null() {
            let e = &*r.error;
            let msg = CStr::from_ptr(e.message).to_string_lossy().to_string();
            // (libpg_query's tree output also stops at 10,000 nested messages: Postgres has
            // no such limit, but fails with this error not much deeper.)
            if msg.as_bytes() == DEPTH_MSG
                || msg == "parse tree is nested too deeply to serialize to protobuf"
            {
                pg_query_free_protobuf_parse_result(r);
                return Err(crate::stack::depth_error());
            }
            // Grammar errors that aren't syntax errors.
            let c = if msg.starts_with("unsafe use of \\' ") {
                code::NONSTANDARD_USE_OF_ESCAPE_CHARACTER
            } else if msg.starts_with("invalid byte sequence for encoding") {
                code::CHARACTER_NOT_IN_REPERTOIRE
            } else if msg == "invalid Unicode escape" && !in_unicode_literal(sql, e.cursorpos) {
                code::INVALID_ESCAPE_SEQUENCE
            } else if msg.starts_with("role name \"") && msg.ends_with("is reserved")
                || msg.ends_with("cannot be used as a role name here")
            {
                code::RESERVED_NAME
            } else if msg.starts_with("frame start")
                || msg.starts_with("frame end")
                || msg.starts_with("frame starting from")
            {
                // (gram.y's checks of a window frame's bounds.)
                code::WINDOWING_ERROR
            } else if msg.starts_with("column number must be in range")
                || msg.starts_with("precision for type float must be")
                || msg.starts_with("unrecognized JSON encoding")
                || msg.starts_with("unrecognized partitioning strategy")
            {
                code::INVALID_PARAMETER_VALUE
            } else if msg.ends_with("for hash partition provided more than once") {
                code::DUPLICATE_OBJECT
            } else if msg.contains("is no longer supported")
                || msg.contains("not supported") && !msg.starts_with("syntax error")
                || msg.starts_with("only string constants are supported")
                || msg.starts_with("unsafe use of string constant")
                || msg.contains("constraints cannot be marked")
            {
                code::FEATURE_NOT_SUPPORTED
            } else {
                code::SYNTAX_ERROR
            };
            let hint = match msg.as_str() {
                "missing argument" => {
                    Some("Use NONE to denote the missing argument of a unary operator.")
                }
                // U&'...' (`str_udeescape`) or E'...' (the scanner).
                "invalid Unicode escape" if in_unicode_literal(sql, e.cursorpos) => {
                    Some("Unicode escapes must be \\XXXX or \\+XXXXXX.")
                }
                "invalid Unicode escape" => Some("Unicode escapes must be \\uXXXX or \\UXXXXXXXX."),
                m if m.starts_with("unrecognized row security option") => {
                    Some("Only PERMISSIVE or RESTRICTIVE policies are supported currently.")
                }
                "UNENCRYPTED PASSWORD is no longer supported" => {
                    Some("Remove UNENCRYPTED to store the password in encrypted form instead.")
                }
                "LIMIT #,# syntax is not supported" => Some("Use separate LIMIT and OFFSET clauses."),
                "unsafe use of \\' in a string literal" => Some(
                    "Use '' to write quotes in strings. \\' is insecure in client-only encodings.",
                ),
                _ => None,
            };
            let unicode_off = msg == "unsafe use of string constant with Unicode escapes";
            let pub_list = msg == "invalid publication object list";
            let mut err = Error::new(c, msg);
            if unicode_off {
                err = err.detail(
                    "String constants with Unicode escapes cannot be used when \"standard_conforming_strings\" is off.",
                );
            }
            if pub_list {
                err = err.detail(
                    "One of TABLE or TABLES IN SCHEMA must be specified before a standalone table or schema name.",
                );
            }
            if let Some(h) = hint {
                err = err.hint(h);
            }
            if e.cursorpos > 0 {
                err = err.position(e.cursorpos as u32);
            }
            Err(err)
        } else {
            let data = std::slice::from_raw_parts(r.parse_tree.data as *const u8, r.parse_tree.len);
            decode_tree(data)
        };
        pg_query_free_protobuf_parse_result(r);
        out
    }
}

/// The parse tree's protobuf form decoded. Its nesting is the grammar's (Postgres takes a
/// UNION of hundreds of arms, a list nested as deep), so prost's recursion limit is off; the
/// decoder recurses once per level, at most one level per two bytes, so it runs with stack
/// enough for the tree's size.
fn decode_tree(data: &[u8]) -> Result<Vec<RawStmt>> {
    crate::stack::with_headroom(crate::stack::tree_headroom(data.len()), || {
        ParseResult::decode(data)
            .map(|p| p.stmts)
            .map_err(|e| crate::error::internal(format!("parse tree: {e}")))
    })
}

/// Where `stmt_text` starts in `sql`.
pub fn stmt_offset(sql: &str, s: &RawStmt) -> usize {
    let start = (s.stmt_location.max(0) as usize).min(sql.len());
    start + sql[start..].len() - sql[start..].trim_start().len()
}

/// The text of one statement out of a multi-statement string.
pub fn stmt_text<'a>(sql: &'a str, s: &RawStmt) -> &'a str {
    let start = (s.stmt_location.max(0) as usize).min(sql.len());
    let end = if s.stmt_len > 0 {
        (start + s.stmt_len as usize).min(sql.len())
    } else {
        sql.len()
    };
    sql.get(start..end).unwrap_or(sql).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A string of several statements read a statement at a time gives the parser's trees of
    /// the string (in debug builds `parse_templated` checks every one it reads so; here the
    /// forms are named, with which are read so and which are left to the whole parse).
    #[test]
    fn pieces_are_the_strings_statements() {
        let split = [
            "SELECT 1; SELECT 2",
            "SELECT a FROM t WHERE id = 7; UPDATE t SET a = a + 1 WHERE id = 8;",
            "BEGIN; INSERT INTO t VALUES (1, 'a;b'); END",
            "SELECT 1 ; ; SELECT 2 ;; ",
            "SELECT 1; -- one; two\n SELECT 2 /* ; */; /* c */ SELECT 3",
            "WITH w AS (SELECT 1) SELECT * FROM w; WITH v AS (SELECT 2) SELECT * FROM v",
            "SELECT \";\" FROM t; SELECT (ARRAY[1, 2])[1]; SELECT $1 + 1",
            "  SELECT 1;\n\tSELECT 'é', 2;\nVALUES (1), (2)",
            "SELECT 1; SELECT 2 INTO x FROM t; CREATE TABLE y (a int)",
            // One statement beside empty ones.
            "SELECT 1 ;\n;",
            ";; SELECT 2;",
            // A statement right at the `;` before it.
            "SELECT 1;SELECT 2",
            "BEGIN;UPDATE t SET a = a + 1 WHERE id = 8;COMMIT;",
            ";SELECT 1;SELECT 'a;b';;SELECT 3",
            ";;SELECT 2;",
            "SELECT 1;WITH w AS (SELECT 2) SELECT * FROM w;/* c */SELECT 3",
        ];
        for sql in split {
            assert!(parse_pieces(sql).is_some(), "{sql:?} is read a statement at a time");
            let (text, trees) = parse_live(sql).unwrap();
            assert_eq!(text, sql);
            assert!(parse_uncached(sql, 0).ok().as_ref() == Some(&trees), "{sql:?}");
        }
        let whole = [
            // One statement.
            "SELECT 1",
            "SELECT 1;",
            "SELECT 'a;b'",
            ";SELECT 1",
            // What the scanner leaves to the grammar's.
            "SELECT $$a;b$$; SELECT 2",
            "SELECT E'a\\';'; SELECT 2",
            "SELECT U&'a'; SELECT 2",
            // Statements inside a statement.
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2; END",
            "CREATE RULE r AS ON INSERT TO t DO ALSO (INSERT INTO u VALUES (1); INSERT INTO u VALUES (2))",
        ];
        for sql in whole {
            assert!(parse_pieces(sql).is_none(), "{sql:?} is parsed whole");
            let (_, trees) = parse_live(sql).unwrap();
            assert!(parse_uncached(sql, 0).ok().as_ref() == Some(&trees), "{sql:?}");
        }
        // A syntax error anywhere is the string's, with its position in the string.
        for sql in ["SELECT 1; SELEC 2", "SELECT 1 FRM t; SELECT 2", "SELECT 1; SELECT (2; SELECT 3"] {
            assert!(parse_pieces(sql).is_none(), "{sql:?}");
            let (e, w) = (parse_live(sql).unwrap_err(), parse_uncached(sql, 0).unwrap_err());
            assert_eq!((&e.message, e.position), (&w.message, w.position), "{sql:?}");
        }
    }

    #[test]
    fn syntax_error_position() {
        let e = parse("SELECT 1 FRM t").unwrap_err();
        assert_eq!(e.message, "syntax error at or near \"t\"");
        assert_eq!(e.position, Some(14));
        assert_eq!(parse("select 1; select 2").unwrap().len(), 2);
    }
}

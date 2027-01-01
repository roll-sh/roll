//! COPY ... FROM STDIN / TO STDOUT in text, CSV and binary formats, and FROM / TO a server
//! file when the server allows them (`crate::server_files`).

use std::borrow::Cow;
use super::{Outcome, QueryResult, Session};
use crate::catalog::{Relation, Table};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::binder::ast::{const_str, inner, names, with_pos};
use crate::sql::binder::{Binder, table_rules};
use crate::sql::expr::Expr;
use crate::sql::plan::{CopyRaw, CopyRow, InsertPlan, Plan, StoredLines};
use crate::types::{DataType, Value};
use crate::types::text::{format_value, parse_value};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct CopyFormat {
    pub csv: bool,
    pub binary: bool,
    pub delimiter: char,
    pub null: String,
    /// DEFAULT marker: the field takes the column's default.
    pub default: Option<String>,
    pub header: bool,
    /// HEADER MATCH: the header line must name the columns.
    pub header_match: bool,
    pub quote: char,
    pub escape: char,
    pub force_quote: Vec<String>,
    pub force_quote_all: bool,
    pub force_not_null: Vec<String>,
    pub force_not_null_all: bool,
    pub force_null: Vec<String>,
    pub force_null_all: bool,
    /// ON_ERROR ignore: rows with values that don't convert are skipped.
    pub on_error_ignore: bool,
    /// LOG_VERBOSITY: 0 silent, 1 default, 2 verbose.
    pub log_verbosity: u8,
    pub reject_limit: Option<i64>,
    /// FREEZE.
    pub freeze: bool,
    /// ENCODING: the data's encoding (None: the client's).
    pub encoding: Option<i32>,
}

/// A FORCE_* option's columns: `*` or a list.
fn force_columns(d: &pb::DefElem) -> Result<(Vec<String>, bool)> {
    match d.arg.as_deref().and_then(inner) {
        Some(NodeEnum::AStar(_)) => Ok((Vec::new(), true)),
        Some(NodeEnum::List(l)) => Ok((names(&l.items), false)),
        _ => Err(with_pos(
            Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!(
                    "argument to option \"{}\" must be a list of column names",
                    d.defname
                ),
            ),
            d.location,
        )),
    }
}

/// A boolean option value (no argument means true).
fn copy_bool(d: &pb::DefElem) -> Result<bool> {
    let Some(arg) = d.arg.as_deref().and_then(inner) else {
        return Ok(true);
    };
    let s = match arg {
        NodeEnum::Boolean(b) => return Ok(b.boolval),
        NodeEnum::Integer(i) if i.ival == 0 || i.ival == 1 => return Ok(i.ival == 1),
        NodeEnum::String(s) => s.sval.to_ascii_lowercase(),
        _ => String::new(),
    };
    match s.as_str() {
        "true" | "on" => Ok(true),
        "false" | "off" => Ok(false),
        _ => Err(Error::new(
            code::SYNTAX_ERROR,
            format!("{} requires a Boolean value", d.defname),
        )),
    }
}

impl CopyFormat {
    /// ProcessCopyOptions.
    pub(crate) fn parse(opts: &[pb::Node], is_from: bool) -> Result<CopyFormat> {
        let mut f = CopyFormat {
            csv: false,
            binary: false,
            delimiter: '\t',
            null: String::new(),
            default: None,
            header: false,
            header_match: false,
            quote: '"',
            escape: '"',
            force_quote: vec![],
            force_quote_all: false,
            force_not_null: vec![],
            force_not_null_all: false,
            force_null: vec![],
            force_null_all: false,
            on_error_ignore: false,
            log_verbosity: 1,
            reject_limit: None,
            freeze: false,
            encoding: None,
        };
        let (mut delim, mut null, mut quote, mut escape) = (None, None, None, None);
        let mut seen: Vec<&str> = Vec::new();
        let mut freeze = false;
        for o in opts {
            let Some(NodeEnum::DefElem(d)) = inner(o) else {
                continue;
            };
            let name = d.defname.as_str();
            let key = match name {
                "force_quote"
                | "force_not_null"
                | "force_null"
                | "format"
                | "freeze"
                | "delimiter"
                | "null"
                | "default"
                | "header"
                | "quote"
                | "escape"
                | "encoding"
                | "on_error"
                | "log_verbosity"
                | "reject_limit"
                | "convert_selectively" => name,
                _ => {
                    return Err(with_pos(
                        Error::new(
                            code::SYNTAX_ERROR,
                            format!("option \"{name}\" not recognized"),
                        ),
                        d.location,
                    ));
                }
            };
            if seen.contains(&key) {
                return Err(with_pos(
                    Error::new(code::SYNTAX_ERROR, "conflicting or redundant options"),
                    d.location,
                ));
            }
            seen.push(key);
            let arg = d.arg.as_deref();
            let sval = || arg.and_then(const_str).unwrap_or_default();
            match name {
                "format" => match sval().as_str() {
                    "csv" => f.csv = true,
                    "text" => {}
                    "binary" => f.binary = true,
                    other => {
                        return Err(with_pos(
                            Error::new(
                                code::INVALID_PARAMETER_VALUE,
                                format!("COPY format \"{other}\" not recognized"),
                            ),
                            d.location,
                        ));
                    }
                },
                "freeze" => freeze = copy_bool(d)?,
                "delimiter" => delim = Some(sval()),
                "null" => null = Some(sval()),
                "default" => f.default = Some(sval()),
                "header" => {
                    if arg.and_then(inner).is_some_and(|a| matches!(a, NodeEnum::String(s) if s.sval.eq_ignore_ascii_case("match"))) {
                        if !is_from {
                            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "cannot use \"match\" with HEADER in COPY TO"));
                        }
                        f.header = true;
                        f.header_match = true;
                    } else {
                        f.header = copy_bool(d).map_err(|_| Error::new(code::SYNTAX_ERROR, "header requires a Boolean value or \"match\""))?;
                    }
                }
                "quote" => quote = Some(sval()),
                "escape" => escape = Some(sval()),
                "force_quote" => (f.force_quote, f.force_quote_all) = force_columns(d)?,
                "force_not_null" => (f.force_not_null, f.force_not_null_all) = force_columns(d)?,
                "force_null" => (f.force_null, f.force_null_all) = force_columns(d)?,
                "encoding" => {
                    f.encoding = crate::types::encnames::encoding_id(&sval());
                    if f.encoding.is_none() {
                        return Err(with_pos(
                            Error::new(
                                code::INVALID_PARAMETER_VALUE,
                                "argument to option \"encoding\" must be a valid encoding name",
                            ),
                            d.location,
                        ));
                    }
                }
                "on_error" => {
                    if !is_from {
                        return Err(with_pos(
                            Error::new(
                                code::INVALID_PARAMETER_VALUE,
                                "COPY ON_ERROR cannot be used with COPY TO",
                            ),
                            d.location,
                        ));
                    }
                    match sval().to_ascii_lowercase().as_str() {
                        "stop" => {}
                        "ignore" => f.on_error_ignore = true,
                        other => {
                            return Err(with_pos(
                                Error::new(
                                    code::INVALID_PARAMETER_VALUE,
                                    format!("COPY ON_ERROR \"{other}\" not recognized"),
                                ),
                                d.location,
                            ));
                        }
                    }
                }
                "log_verbosity" => {
                    f.log_verbosity = match sval().to_ascii_lowercase().as_str() {
                        "silent" => 0,
                        "default" => 1,
                        "verbose" => 2,
                        other => {
                            return Err(with_pos(
                                Error::new(
                                    code::INVALID_PARAMETER_VALUE,
                                    format!("COPY LOG_VERBOSITY \"{other}\" not recognized"),
                                ),
                                d.location,
                            ));
                        }
                    }
                }
                "reject_limit" => {
                    // defGetCopyRejectLimitOption: a string (file_fdw's options) is read as
                    // an int8.
                    let n = match arg.and_then(inner) {
                        None => {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "reject_limit requires a numeric value",
                            ));
                        }
                        Some(NodeEnum::String(s)) => {
                            let ty = crate::types::DataType::Int8;
                            match parse_value(&s.sval, &ty, &Default::default())? {
                                Value::Int8(n) => n,
                                _ => 0,
                            }
                        }
                        Some(_) => arg.and_then(crate::sql::binder::ast::ival).unwrap_or(0),
                    };
                    if n <= 0 {
                        return Err(Error::new(
                            code::INVALID_PARAMETER_VALUE,
                            format!("REJECT_LIMIT ({n}) must be greater than zero"),
                        ));
                    }
                    f.reject_limit = Some(n);
                }
                _ => {}
            }
        }
        // Incompatible options (checked before defaults are filled in).
        if f.binary && delim.is_some() {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "cannot specify DELIMITER in BINARY mode",
            ));
        }
        if f.binary && null.is_some() {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "cannot specify NULL in BINARY mode",
            ));
        }
        if f.binary && f.default.is_some() {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "cannot specify DEFAULT in BINARY mode",
            ));
        }
        let delim = delim.unwrap_or_else(|| if f.csv { ",".into() } else { "\t".into() });
        f.null = null.unwrap_or_else(|| if f.csv { String::new() } else { "\\N".into() });
        let unsupported = |m: &str| Err(Error::new(code::FEATURE_NOT_SUPPORTED, m.to_string()));
        let invalid = |m: String| Err(Error::new(code::INVALID_PARAMETER_VALUE, m));
        if delim.len() != 1 {
            return unsupported("COPY delimiter must be a single one-byte character");
        }
        f.delimiter = delim.chars().next().unwrap();
        if matches!(f.delimiter, '\r' | '\n') {
            return invalid("COPY delimiter cannot be newline or carriage return".into());
        }
        if f.null.contains(['\r', '\n']) {
            return invalid(
                "COPY null representation cannot use newline or carriage return".into(),
            );
        }
        if f.default.as_ref().is_some_and(|d| d.contains(['\r', '\n'])) {
            return invalid(
                "COPY default representation cannot use newline or carriage return".into(),
            );
        }
        if !f.csv && "\\.abcdefghijklmnopqrstuvwxyz0123456789".contains(f.delimiter) {
            return invalid(format!("COPY delimiter cannot be \"{delim}\""));
        }
        if f.binary && f.header {
            return unsupported("cannot specify HEADER in BINARY mode");
        }
        if !f.csv && quote.is_some() {
            return unsupported("COPY QUOTE requires CSV mode");
        }
        if f.csv {
            let q = quote.unwrap_or_else(|| "\"".into());
            if q.len() != 1 {
                return unsupported("COPY quote must be a single one-byte character");
            }
            f.quote = q.chars().next().unwrap();
            if f.delimiter == f.quote {
                return invalid("COPY delimiter and quote must be different".into());
            }
        }
        if !f.csv && escape.is_some() {
            return unsupported("COPY ESCAPE requires CSV mode");
        }
        if f.csv {
            let e = escape.unwrap_or_else(|| f.quote.to_string());
            if e.len() != 1 {
                return unsupported("COPY escape must be a single one-byte character");
            }
            f.escape = e.chars().next().unwrap();
        }
        let forced = |list: &Vec<String>, all: bool| all || !list.is_empty();
        if !f.csv && forced(&f.force_quote, f.force_quote_all) {
            return unsupported("COPY FORCE_QUOTE requires CSV mode");
        }
        if forced(&f.force_quote, f.force_quote_all) && is_from {
            return unsupported("COPY FORCE_QUOTE cannot be used with COPY FROM");
        }
        if !f.csv && forced(&f.force_not_null, f.force_not_null_all) {
            return unsupported("COPY FORCE_NOT_NULL requires CSV mode");
        }
        if forced(&f.force_not_null, f.force_not_null_all) && !is_from {
            return invalid("COPY FORCE_NOT_NULL cannot be used with COPY TO".into());
        }
        if !f.csv && forced(&f.force_null, f.force_null_all) {
            return unsupported("COPY FORCE_NULL requires CSV mode");
        }
        if forced(&f.force_null, f.force_null_all) && !is_from {
            return invalid("COPY FORCE_NULL cannot be used with COPY TO".into());
        }
        if f.null.contains(f.delimiter) {
            return invalid(
                "COPY delimiter character must not appear in the NULL specification".into(),
            );
        }
        if f.csv && f.null.contains(f.quote) {
            return invalid("CSV quote character must not appear in the NULL specification".into());
        }
        if freeze && !is_from {
            return invalid("COPY FREEZE cannot be used with COPY TO".into());
        }
        if let Some(d) = &f.default {
            if !is_from {
                return unsupported("COPY DEFAULT cannot be used with COPY TO");
            }
            if d.contains(f.delimiter) {
                return invalid(
                    "COPY delimiter character must not appear in the DEFAULT specification".into(),
                );
            }
            if f.csv && d.contains(f.quote) {
                return invalid(
                    "CSV quote character must not appear in the DEFAULT specification".into(),
                );
            }
            if *d == f.null {
                return unsupported(
                    "NULL specification and DEFAULT specification cannot be the same",
                );
            }
        }
        if f.binary && f.on_error_ignore {
            return Err(Error::new(code::SYNTAX_ERROR, "only ON_ERROR STOP is allowed in BINARY mode"));
        }
        // (ON_ERROR stop, written or not, takes no REJECT_LIMIT.)
        if f.reject_limit.is_some() && !f.on_error_ignore {
            return invalid("COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE".into());
        }
        f.freeze = freeze;
        Ok(f)
    }

    /// FORCE_* columns must be among those copied.
    fn check_forced(&self, t: &Table, target: &[usize]) -> Result<()> {
        for (what, list) in [
            ("FORCE_QUOTE", &self.force_quote),
            ("FORCE_NOT_NULL", &self.force_not_null),
            ("FORCE_NULL", &self.force_null),
        ] {
            for c in list {
                let i = column_for_copy(t, c)?;
                if !target.contains(&i) {
                    return Err(Error::new(
                        code::INVALID_COLUMN_REFERENCE,
                        format!("{what} column \"{c}\" not referenced by COPY"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn forces_not_null(&self, col: &str) -> bool {
        self.force_not_null_all || self.force_not_null.iter().any(|c| c == col)
    }

    fn forces_null(&self, col: &str) -> bool {
        self.force_null_all || self.force_null.iter().any(|c| c == col)
    }
}

/// A COPY FROM STDIN waiting for its data.
pub struct CopyIn {
    pub table: Arc<Table>,
    pub target: Vec<usize>,
    pub format: Box<CopyFormat>,
    pub ncols: usize,
    /// COPY FROM ... WHERE: over the table's row.
    pub filter: Option<Expr>,
    /// The size of the server file the data comes from (None: from the client).
    pub file_size: Option<i64>,
    /// The data comes from a program (COPY FROM PROGRAM).
    pub program: bool,
    /// CopyFrom refuses it (FREEZE where it can't): once the COPY started.
    pub refused: Option<Error>,
}

/// COPY FROM data read so far, a batch at a time (`Session::copy_in_run`).
#[derive(Default)]
pub struct CopyInParsed {
    rows: Vec<CopyRow>,
    /// A plain COPY (`CopyReader::plain`): records are parsed straight into values.
    plain: bool,
    /// And one whose insert copies stored rows (`stored_copy`): a line without escapes is
    /// encoded straight into one (`CopyRow::Stored`).
    stored: bool,
    /// With a DEFAULT marker, which columns have a column or type default.
    has_default: Vec<bool>,
    /// Each row's line number and text (that of rows as stored: the first one's number).
    lines: Vec<(usize, CopyRaw)>,
    /// The rows in `rows`' `CopyRow::Stored`, and their lines' bytes.
    stored_rows: usize,
    stored_bytes: usize,
    /// Rows ON_ERROR ignore skipped.
    skipped: usize,
    /// Records (lines; binary tuples) read.
    records: usize,
    /// Physical lines read (a CSV record may span several).
    phys_lines: usize,
    /// The first unescaped line ending sets the format across all input chunks.
    eol: Option<Eol>,
    /// Embedded line endings in CSV fields, counted by CopyReadLineText.
    csv_quoted_lines: usize,
    /// Bytes taken.
    bytes: usize,
    /// The end-of-copy marker or the binary trailer came: what follows is ignored.
    ended: bool,
    /// Binary: the header was read.
    header: bool,
    /// The target positions of NOT NULL columns, checked as rows are read (ExecConstraints
    /// runs on each row before it is buffered); None until known, empty when that can't
    /// be done early (BEFORE ROW triggers or a WHERE may change or drop the row).
    not_null: Option<Vec<usize>>,
    /// A NOT NULL column COPY doesn't give, with no default: every row fails.
    not_null_missing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eol {
    Lf,
    Cr,
    CrLf,
}

impl Eol {
    // Once CR has been established, a following LF belongs to the next record.
    fn read(previous: Option<Self>, ch: char, next_lf: bool) -> Self {
        match ch {
            '\n' => Self::Lf,
            _ if next_lf && previous != Some(Self::Cr) => Self::CrLf,
            _ => Self::Cr,
        }
    }

    fn mismatch(self, csv: bool) -> Error {
        let (what, escape) = match self {
            Self::Lf => ("newline", r#""\n""#),
            _ => ("carriage return", r#""\r""#),
        };
        let (kind, how) = if csv { ("unquoted", "quoted CSV field") } else { ("literal", escape) };
        Error::new(code::BAD_COPY_FILE_FORMAT, format!("{kind} {what} found in data"))
            .hint(format!("Use {how} to represent {what}."))
    }
}

/// Keep a trailing CR for the next chunk in case it's the start of CRLF.
fn record_boundary(data: &[u8], f: &CopyFormat) -> usize {
    if !f.csv {
        // Clients such as pgbench send a complete row in each message.
        if let [.., prev, b'\n'] = data && *prev != b'\\' {
            return data.len();
        }
        for i in memchr::memrchr2_iter(b'\n', b'\r', data) {
            // Don't split a marker's CR from a second CR. In CRLF mode the
            // latter distinguishes a style mismatch from a truncated marker.
            if matches!(&data[i..], b"\r" | b"\r\r") {
                continue;
            }
            if data[..i].iter().rev().take_while(|&&b| b == b'\\').count().is_multiple_of(2) {
                return i + 1;
            }
        }
        return 0;
    }
    let (Ok(q), Ok(esc)) = (u8::try_from(f.quote), u8::try_from(f.escape)) else {
        return 0;
    };
    let (mut in_quotes, mut end, mut i) = (false, 0, 0);
    while i < data.len() {
        let b = data[i];
        if in_quotes {
            // (As split_csv reads them: an escape before a quote or an escape stands for it.)
            if b == esc && data.get(i + 1).is_some_and(|&n| n == q || n == esc) {
                i += 2;
                continue;
            }
            if b == q {
                in_quotes = false;
            }
        } else if b == q {
            in_quotes = true;
        } else if b == b'\n' || (b == b'\r' && i + 1 < data.len()) {
            end = i + 1;
        }
        i += 1;
    }
    end
}

/// COPY TO STDOUT output: one data message per line.
pub struct CopyOut {
    pub data: Vec<Vec<u8>>,
    pub ncols: usize,
    pub tag: String,
    pub binary: bool,
    /// Notices raised after the rows went out (the query's AFTER triggers, which fire at its
    /// end): they follow the data.
    pub trailing: Vec<Error>,
    /// An error making a row's data (its output function's, or the conversion to the
    /// client's encoding): Postgres sends it after CopyOutResponse and the rows before it.
    pub error: Option<Error>,
}

impl Session {
    /// An error if a dump's restore would refuse the rows of `t`, by a definition that an upgrade left (`old_defs::not_restored`), or
    /// for a generated column fails for one now (`Catalog::unsaved`: tried again, for it may be mended).
    pub(crate) fn refuse_lost(&mut self, cat: &crate::catalog::Catalog, t: &Arc<crate::catalog::Table>, may: impl FnOnce(&ExecCtx) -> Result<()>) -> Result<()> {
        use crate::catalog::old_defs;
        let mut lost = old_defs::not_restored(cat, t);
        if lost.is_none() && let Some((what, mend)) = self.with_ctx(&[], |ctx| Ok(old_defs::by_a_setting(cat, t, ctx)))? {
            let why = format!("A restore refuses {what}: it converts a constant by a setting (DateStyle, TimeZone), so it isn't immutable.");
            lost = Some(old_defs::lost_in_a_dump(cat, t, why, &format!("Before the dump, {mend}.")));
        }
        if lost.is_none() && !cat.unsaved.contains(&t.oid) {
            return Ok(());
        }
        self.with_ctx(&[], |ctx| may(ctx))?;
        if let Some(e) = lost {
            return Err(e);
        }
        let found = self.with_ctx(&[], |ctx| crate::session::maintain::as_owner(ctx, t.owner, |ctx| crate::exec::dml::restored(t, &[], ctx)))?;
        match found.lost {
            None => Ok(()),
            Some((column, e)) => Err(old_defs::lost_in_a_dump(
                cat,
                t,
                format!("Its generated column \"{column}\" is computed anew by a restore, and that fails for a row: {}", crate::engine::Engine::without_values(&e)),
                &format!("Mend the row or the function, or ALTER TABLE .. ALTER COLUMN {} DROP EXPRESSION, which keeps the values.", crate::catalog::quote_ident(&column)),
            )),
        }
    }

    /// DoCopy's table_openrv: the relation is locked before anything is read of it, and its name
    /// looked up again once the lock is held (`Ddl::open_locked`).
    fn copy_lock(&mut self, s: &pb::CopyStmt, params: &[Value]) -> Result<()> {
        let Some(rv) = s.relation.as_ref().filter(|_| s.query.is_none()) else { return Ok(()) };
        let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
        let mode = if s.is_from { crate::txn::locks::LockMode::RowExclusive } else { crate::txn::locks::LockMode::AccessShare };
        // (DoCopy runs under the snapshot PortalRunUtility took, from before the lock.)
        self.utility_snapshot = self.with_ctx(params, |ctx| Ok(ctx.txn.borrow().utility_snapshot()))?;
        self.with_ctx(params, |ctx| {
            let mut last = None;
            let mut path = ctx.live_path();
            // (One that isn't there, or can't be read, is refused by what looks at it next.)
            while let Ok(Some(r)) = ctx.catalog().lookup(schema, &rv.relname, &path) {
                if last == Some(r.oid()) {
                    break;
                }
                let mut txn = ctx.txn.borrow_mut();
                let mark = txn.lock_mark();
                txn.lock_relation(r.oid(), mode, crate::txn::locks::WaitPolicy::Block, &|| rv.relname.clone())?;
                last = Some(r.oid());
                drop(txn);
                path = path.over(&ctx.catalog());
                if !matches!(ctx.catalog().lookup(schema, &rv.relname, &path), Ok(Some(n)) if n.oid() == r.oid()) {
                    ctx.txn.borrow_mut().release_locks_since(mark);
                }
            }
            Ok(())
        })
    }

    pub(super) fn copy_stmt(&mut self, s: &pb::CopyStmt, params: &[Value]) -> Result<Outcome> {
        if let Some(NodeEnum::SelectStmt(sel)) = s.query.as_deref().and_then(inner)
            && crate::sql::binder::ast::select_into(sel).is_some()
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "COPY (SELECT INTO) is not supported",
            ));
        }
        // Server files and programs are reachable only when the server allows them (and then
        // by the roles Postgres lets in): the errors are the ones Postgres gives a role
        // without pg_read_server_files / pg_write_server_files / pg_execute_server_program
        // (DoCopy).
        if s.is_program || !s.filename.is_empty() {
            let enabled = if s.is_program {
                self.state.cluster.server_programs().is_some()
            } else {
                self.state.cluster.server_files().is_some()
            };
            let allowed = enabled
                && {
                    let cat = {
                        self.ensure_txn();
                        self.txn.as_ref().unwrap().borrow().catalog()
                    };
                    let role = if s.is_program {
                        crate::server_files::PG_EXECUTE_SERVER_PROGRAM
                    } else if s.is_from {
                        crate::server_files::PG_READ_SERVER_FILES
                    } else {
                        crate::server_files::PG_WRITE_SERVER_FILES
                    };
                    let me = self.state.current_role(&cat);
                    cat.has_privs_of_role(me, role, self.state.db_owner(&cat))
                };
            let (msg, role, what) = if s.is_program {
                (
                    "permission denied to COPY to or from an external program",
                    "pg_execute_server_program",
                    "COPY to or from an external program",
                )
            } else if s.is_from {
                ("permission denied to COPY from a file", "pg_read_server_files", "COPY from a file")
            } else {
                ("permission denied to COPY to a file", "pg_write_server_files", "COPY to a file")
            };
            if !allowed {
                return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, msg)
                    .detail(format!("Only roles with privileges of the \"{role}\" role may {what}."))
                    .hint("Anyone can COPY to stdout or from stdin. psql's \\copy command also works for anyone."));
            }
        }
        self.copy_lock(s, params)?;
        let cols = names(&s.attlist);
        // DoCopy opens the relation and resolves the column list (CopyGetAttnums) before
        // BeginCopyFrom / BeginCopyTo process the options; COPY TO refuses what it can't
        // read before them too.
        let format = match CopyFormat::parse(&s.options, s.is_from) {
            Ok(f) => f,
            Err(e) => return Err(self.copy_relation_error(s, &cols).unwrap_or(e)),
        };
        if let Some(e) = self.copy_relation_error(s, &cols) {
            return Err(e);
        }
        if s.is_from {
            let rv = s.relation.as_ref().unwrap();
            let cat = {
                self.ensure_txn();
                self.txn.as_ref().unwrap().borrow().catalog()
            };
            let schema = if rv.schemaname.is_empty() {
                None
            } else {
                Some(rv.schemaname.as_str())
            };
            // (CopyFrom's FREEZE checks: after the COPY started, CopyInResponse sent.)
            let mut refused = None;
            let t = match cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat))? {
                Some(Relation::Table(t)) => {
                    // CopyFrom refuses FREEZE before it asks a foreign table's wrapper.
                    if format.freeze && (t.partkey.is_some() || t.is_foreign()) {
                        refused = Some(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            format!(
                                "cannot perform COPY FREEZE on a {} table",
                                if t.is_foreign() { "foreign" } else { "partitioned" }
                            ),
                        ));
                    } else if let Some(e) = cat.fdw_routine_error(&t) {
                        // A foreign table's wrapper would take the rows.
                        return Err(e);
                    } else if format.freeze
                        && !self.txn.as_ref().unwrap().borrow().storage_new_here(t.oid)
                    {
                        refused = Some(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            "cannot perform COPY FREEZE because the table was not created or truncated in the current subtransaction",
                        ));
                    }
                    t
                }
                // A view with an INSTEAD OF INSERT row trigger takes the rows through it.
                Some(Relation::View(v))
                    if !v.materialized
                        && cat.triggers.values().any(|x| {
                            use crate::catalog::trigger_type as tt;
                            x.table == v.oid
                                && x.tgtype & tt::INSTEAD != 0
                                && x.tgtype & tt::INSERT != 0
                                && x.tgtype & tt::ROW != 0
                        }) =>
                {
                    v.as_table()
                }
                Some(r) => {
                    let e = Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("cannot copy to {} \"{}\"", r.kind_name(), rv.relname),
                    );
                    return Err(if matches!(r, Relation::View(_)) {
                        e.hint("To enable copying to a view, provide an INSTEAD OF INSERT trigger.")
                    } else {
                        e
                    });
                }
                None => return Err(crate::catalog::no_such_relation(schema, &rv.relname)),
            };
            let target = target_columns(&t, &cols)?;
            format.check_forced(&t, &target)?;
            let ncols = target.len();
            let perms = crate::sql::binder::perms::Perms {
                rels: vec![crate::sql::binder::perms::RelPerm {
                    oid: t.oid,
                    privs: crate::catalog::acl::INSERT,
                    insert_cols: target.iter().map(|c| *c as i16 + 1).collect(),
                    ..Default::default()
                }],
                locks: vec![(t.oid, crate::txn::locks::LockMode::RowExclusive)],
                named_locks: 1,
                ..crate::sql::binder::perms::Perms::new(self.txn.as_ref().unwrap().borrow().bound(cat.version))
            };
            let filter = self.with_ctx(params, |ctx| {
                crate::sql::binder::perms::check(&perms, ctx)?;
                if Binder::new(ctx, Vec::new()).rls_enabled(&t)? {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "COPY FROM not supported with row-level security",
                    )
                    .hint("Use INSERT statements instead."));
                }
                let Some(w) = s.where_clause.as_deref() else {
                    return Ok(None);
                };
                let mut b = Binder::new(ctx, Vec::new());
                let e = b.bind_over_table(&t, w, crate::sql::binder::Clause::CopyWhere)?;
                // Generated columns aren't computed yet when the condition is checked.
                let mut gen_col = None;
                e.walk(&mut |x| {
                    if let Expr::Col(i, _) = x
                        && gen_col.is_none()
                        && t.columns.get(*i).is_some_and(|c| c.generated.is_some())
                    {
                        gen_col = Some(*i);
                    }
                });
                let whole = crate::sql::binder::ast::mentions_whole_row(w, &t.name);
                if gen_col.is_none() && whole {
                    gen_col = t.columns.iter().position(|c| c.generated.is_some() && !c.dropped);
                }
                if let Some(i) = gen_col {
                    return Err(Error::new(
                        code::INVALID_COLUMN_REFERENCE,
                        "generated columns are not supported in COPY FROM WHERE conditions",
                    )
                    .detail(format!("Column \"{}\" is a generated column.", t.columns[i].name)));
                }
                let e = b.coerce_bool(e, "WHERE")?;
                // (Its functions; the columns are COPY's own.)
                b.perms.rels.clear();
                b.check_perms()?;
                Ok(Some(e))
            })?;
            let mut cin = CopyIn {
                table: t,
                target,
                format: Box::new(format),
                ncols,
                filter,
                file_size: None,
                program: false,
                refused,
            };
            if s.filename.is_empty() {
                return Ok(Outcome::CopyIn(cin));
            }
            // BeginCopyFrom's program: its output read as the insert takes it, its exit status
            // checked at the end (EndCopyFrom).
            if s.is_program {
                cin.program = true;
                let mut pipe = open_program(&*self.state.cluster, &s.filename, true)?;
                let r = self.copy_in_run(&cin, &mut || {
                    let mut chunk = vec![0u8; COPY_READ];
                    let n = pipe.read(&mut chunk)?;
                    chunk.truncate(n);
                    Ok((n > 0).then_some(chunk))
                })?;
                pipe.close()?;
                return Ok(Outcome::Done(r));
            }
            // BeginCopyFrom: the file is read where the client's data would come.
            let data = self.read_copy_file(&s.filename)?;
            cin.file_size = Some(data.len() as i64);
            return self.copy_in_rows(&cin, &data).map(Outcome::Done);
        }
        // COPY TO: a query. (A table's privileges are checked, and its lock taken, as the query
        // starts: `rel_perms`.)
        let mut rel_perms = None;
        let sql = match (&s.relation, &s.query) {
            (_, Some(q)) => {
                // Rules on the statement's relation must leave one query (BeginCopyTo).
                self.with_ctx(params, |ctx| {
                    Binder::new(ctx, Vec::new()).copy_rewritten(q).map(|_| ())
                })?;
                let returning = match inner(q) {
                    Some(NodeEnum::InsertStmt(i)) => {
                        Some(crate::sql::binder::ast::returning(&i.returning_clause))
                    }
                    Some(NodeEnum::UpdateStmt(u)) => {
                        Some(crate::sql::binder::ast::returning(&u.returning_clause))
                    }
                    Some(NodeEnum::DeleteStmt(d)) => {
                        Some(crate::sql::binder::ast::returning(&d.returning_clause))
                    }
                    Some(NodeEnum::MergeStmt(m)) => {
                        Some(crate::sql::binder::ast::returning(&m.returning_clause))
                    }
                    _ => None,
                };
                if returning.is_some_and(|r| r.is_empty()) {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "COPY query must have a RETURNING clause",
                    ));
                }
                crate::sql::binder::ast::deparse_stmt(q)?
            }
            (Some(rv), None) => 'rel: {
                let cat = {
                    self.ensure_txn();
                    self.txn.as_ref().unwrap().borrow().catalog()
                };
                let schema = if rv.schemaname.is_empty() {
                    None
                } else {
                    Some(rv.schemaname.as_str())
                };
                // A system catalog (pg_dump --schema=pg_catalog copies them all).
                if cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat))?.is_none()
                    && let Some(st) = crate::catalog::system::SysTable::lookup(
                        schema,
                        &rv.relname,
                        &self.state.lookup_path(&cat),
                    )
                {
                    if st.is_view() {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("cannot copy from view \"{}\"", rv.relname),
                        )
                        .hint("Try the COPY (SELECT ...) TO variant."));
                    }
                    let all: Vec<String> = st.columns().iter().map(|c| c.0.clone()).collect();
                    if let Some(c) = cols.iter().find(|c| !all.contains(c)) {
                        return Err(Error::new(
                            code::UNDEFINED_COLUMN,
                            format!("column \"{c}\" of relation \"{}\" does not exist", rv.relname),
                        ));
                    }
                    let list = if cols.is_empty() { &all } else { &cols };
                    let list: Vec<String> = list.iter().map(|c| crate::catalog::quote_ident(c)).collect();
                    break 'rel format!(
                        "SELECT {} FROM pg_catalog.{}",
                        list.join(", "),
                        crate::catalog::quote_ident(st.name())
                    );
                }
                let found = cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat))?;
                let queried = match &found {
                    Some(Relation::Table(t)) if t.partkey.is_some() => self.copy_as_query(t)?,
                    _ => false,
                };
                let t = match found {
                    Some(Relation::Table(t)) if t.partkey.is_some() && !queried || t.is_foreign() => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!(
                                "cannot copy from {} \"{}\"",
                                if t.is_foreign() {
                                    "foreign table"
                                } else {
                                    "partitioned table"
                                },
                                t.name
                            ),
                        )
                        .hint("Try the COPY (SELECT ...) TO variant."));
                    }
                    Some(Relation::Table(t)) => t,
                    // A materialized view copies out its rows, once it has them.
                    Some(Relation::View(v)) if v.materialized => {
                        if !v.populated {
                            return Err(Error::new(
                                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                format!(
                                    "cannot copy from unpopulated materialized view \"{}\"",
                                    v.name
                                ),
                            )
                            .hint("Use the REFRESH MATERIALIZED VIEW command."));
                        }
                        match &v.storage {
                            Some(t) => t.clone(),
                            None => return Err(crate::error::internal("materialized view without storage")),
                        }
                    }
                    Some(Relation::View(v)) => {
                        if let Some(c) = view_column_error(&v, &cols) {
                            return Err(c);
                        }
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("cannot copy from view \"{}\"", v.name),
                        )
                        .hint("Try the COPY (SELECT ...) TO variant."));
                    }
                    Some(r) => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("cannot copy from {} \"{}\"", r.kind_name(), rv.relname),
                        )
                        .hint("Try the COPY (SELECT ...) TO variant."));
                    }
                    None => return Err(crate::catalog::no_such_relation(schema, &rv.relname)),
                };
                let target = target_columns(&t, &cols)?;
                format.check_forced(&t, &target)?;
                // DoCopy checks the privileges before row-level security.
                let perms = crate::sql::binder::perms::Perms {
                    rels: vec![crate::sql::binder::perms::RelPerm {
                        oid: t.oid,
                        privs: crate::catalog::acl::SELECT,
                        select_cols: target.iter().map(|c| *c as i16 + 1).collect(),
                        ..Default::default()
                    }],
                    locks: vec![(t.oid, crate::txn::locks::LockMode::AccessShare)],
                    named_locks: 1,
                    ..crate::sql::binder::perms::Perms::new(self.txn.as_ref().unwrap().borrow().bound(cat.version))
                };
                // (What pg_dump asks for: it would end well, and its dump restore without these rows.)
                self.refuse_lost(&cat, &t, |ctx| crate::sql::binder::perms::check(&perms, ctx))?;
                rel_perms = Some(perms);
                let rel = if rv.schemaname.is_empty() {
                    crate::catalog::quote_ident(&rv.relname)
                } else {
                    format!(
                        "{}.{}",
                        crate::catalog::quote_ident(&rv.schemaname),
                        crate::catalog::quote_ident(&rv.relname)
                    )
                };
                let list = target
                    .iter()
                    .map(|&c| crate::catalog::quote_ident(&t.columns[c].name))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("SELECT {list} FROM ONLY {rel}")
            }
            _ => return Err(crate::error::internal("COPY without source")),
        };
        // A query as written (errors point into the statement).
        let stmt = match &s.query {
            Some(q) => (**q).clone(),
            None => crate::sql::parse::parse(&sql)?
                .into_iter()
                .next()
                .and_then(|s| s.stmt)
                .map(|b| *b)
                .unwrap(),
        };
        // The data goes to the client as it is made, CopyOutResponse first (DoCopyTo sends it
        // before the executor runs), or into the file; the query's notices interleave with
        // it, its AFTER triggers' (which fire at its end) follow it. Without a sink that
        // takes it (an embedder's session) the data is collected into `Outcome::CopyOut`,
        // the AFTER triggers' notices kept for after it (`trailing`).
        let to_file = !s.filename.is_empty();
        let mut sink = if to_file { None } else { self.row_sink.take().filter(|k| k.takes_copy()) };
        let collecting = sink.is_none() && !to_file;
        let held = self.state.notice_hold.get();
        if collecting {
            self.state.notice_hold.set(held + 1);
        }
        let enc = self.copy_encoding(&format);
        let run = self.with_ctx(params, |ctx| {
            // (DoCopy opens the table under the snapshot the statement took before: a wait for
            // its lock doesn't move it, as a query's own wait doesn't. Checked in a context of
            // its own, the query's began again after the wait, reading what the transaction
            // waited for committed.)
            if let Some(p) = &rel_perms {
                crate::sql::binder::perms::check(p, ctx)?;
            }
            let bind = |ctx: &ExecCtx| Binder::new(ctx, Vec::new()).bind_statement(&stmt);
            let bq = crate::sql::binder::perms::locked(ctx, bind(ctx)?, |b| &b.perms, bind)?;
            bq.check_perms(ctx)?;
            // BeginCopyTo opens the file (or starts the program) once the query is planned.
            let file = match (to_file, s.is_program) {
                (false, _) => None,
                (true, true) => Some(CopyDest::Program(open_program(&*ctx.sess.cluster, &s.filename, false)?)),
                (true, false) => {
                    let (name, f) = create_copy_file(ctx, &s.filename)?;
                    Some(CopyDest::File(name, std::io::BufWriter::new(f)))
                }
            };
            if s.query.is_some() {
                for c in &format.force_quote {
                    if !bq.cols.iter().any(|o| o.name == *c) {
                        return Err(Error::new(
                            code::UNDEFINED_COLUMN,
                            format!("column \"{c}\" does not exist"),
                        ));
                    }
                }
            }
            // (With the catalog's names: regclass, regtype, ... columns are written as names,
            // as their output functions write them.)
            let mut lines = CopyLines::new(&format, &bq.cols, super::sink::format_ctx(ctx), enc)?;
            let mut dest = match (file, sink.as_deref_mut()) {
                (Some(d), _) => d,
                (None, Some(k)) => {
                    k.copy_begin(format.binary, bq.cols.len())?;
                    CopyDest::Client(k)
                }
                (None, None) => CopyDest::Collect(Vec::new()),
            };
            let (mut n, mut mark) = (0usize, 0);
            let run = lines.header().and_then(|h| h.map_or(Ok(()), |h| dest.put(h))).and_then(|()| {
                // (One statement around both, so the query's own doesn't run the queue.)
                ctx.statement(|| {
                    crate::exec::trigger::batch(ctx, || {
                        // (A table's rows formatted from their stored bytes where they can be,
                        // `CopyLines::row_stored`.)
                        crate::exec::run_each_stored(&bq.plan, ctx, &mut |s| {
                            // (A cancel while the data goes out stops it: `sink::Feed::row`.)
                            ctx.check()?;
                            let line = match s {
                                crate::exec::Stored::Bytes(b) => match lines.row_stored(b)? {
                                    Some(line) => line,
                                    None => return Ok(false),
                                },
                                crate::exec::Stored::Cols(..) => return Ok(false),
                                crate::exec::Stored::Row(r) => lines.row(&r)?,
                            };
                            n += 1;
                            dest.put(line)?;
                            Ok(true)
                        })?;
                        if let Some(t) = lines.trailer() {
                            dest.put(t)?;
                        }
                        ctx.check_now()?;
                        dest.end()?;
                        mark = ctx.notices.borrow().len();
                        Ok(())
                    })
                })
            });
            let after = if run.is_ok() { ctx.notices.borrow().len() - mark } else { 0 };
            // An error into a file, or to a client the data streams to, is the statement's.
            let failed = match run {
                // (An error into a file, or to a client the data streams to, is the
                // statement's.)
                Err(e) if !collecting => return Err(e),
                r => r.err(),
            };
            Ok((failed, dest.collected(), n, after, bq.cols.len()))
        });
        self.state.notice_hold.set(held);
        self.row_sink = self.row_sink.take().or(sink);
        let (failed, data, n, after, ncols) = run?;
        let tag = format!("COPY {n}");
        if !collecting {
            return Ok(Outcome::Done(QueryResult::command(tag)));
        }
        // An error running the query comes after CopyOutResponse and the rows before it.
        let trailing = self.notices.split_off(self.notices.len().saturating_sub(after));
        Ok(Outcome::CopyOut(CopyOut {
            data,
            ncols,
            tag: if failed.is_some() { String::new() } else { tag },
            binary: format.binary,
            trailing,
            error: failed,
        }))
    }

    /// BeginCopyFrom's file: its contents (relative names are in the server's files
    /// directory).
    fn read_copy_file(&self, name: &str) -> Result<Vec<u8>> {
        let Some(sf) = self.state.cluster.server_files() else {
            return Err(crate::error::internal("COPY from a file without server files"));
        };
        let mut f = open_copy_file(Some(sf), name)?;
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut data).map_err(|e| {
            crate::server_files::file_error(&e, &format!("could not read from COPY file \"{name}\""))
        })?;
        Ok(data)
    }

    /// The data of a COPY FROM STDIN, all of it at hand (an in-process client's).
    pub fn copy_in_finish(&mut self, c: CopyIn, data: &[u8]) -> Result<QueryResult> {
        let mut chunks = data.chunks(COPY_READ);
        self.copy_in_stream(c, &mut || Ok(chunks.next().map(|d| d.to_vec())))
    }

    /// COPY FROM, its data read as the insert takes it, as CopyFrom reads lines as the client
    /// sends them: `read` gives the next piece of the data (None: the end). The rows go in a
    /// batch at a time (CopyFrom's multi-insert buffer: COPY_TUPLES rows or COPY_BYTES of
    /// lines), each batch parsed whole first; a bad line fails the COPY before the rest of
    /// the data has come, and memory holds a batch, not the data.
    pub fn copy_in_stream(
        &mut self,
        c: CopyIn,
        read: &mut dyn FnMut() -> Result<Option<Vec<u8>>>,
    ) -> Result<QueryResult> {
        let r = self.copy_in_run(&c, read);
        if r.is_err() {
            self.on_error();
        }
        self.pgss_copy_done(&r);
        r
    }

    /// The encoding COPY data is in: the ENCODING option's, else the client's.
    fn copy_encoding(&self, f: &CopyFormat) -> i32 {
        f.encoding.unwrap_or_else(|| {
            let e = self.state.settings.borrow().get_raw("client_encoding");
            e.as_deref()
                .and_then(crate::types::encnames::encoding_id)
                .unwrap_or(crate::types::mbconv::UTF8)
        })
    }

    fn copy_in_rows(&mut self, c: &CopyIn, data: &[u8]) -> Result<QueryResult> {
        let mut chunks = data.chunks(COPY_READ);
        self.copy_in_run(c, &mut || Ok(chunks.next().map(|d| d.to_vec())))
    }

    /// COPY FROM's insert, fed a batch of rows at a time from `read`'s data.
    fn copy_in_run(
        &mut self,
        c: &CopyIn,
        read: &mut dyn FnMut() -> Result<Option<Vec<u8>>>,
    ) -> Result<QueryResult> {
        if let Some(e) = &c.refused {
            return Err(e.clone());
        }
        // CopyFrom's CheckValidResultRel, before any row is read: a foreign table's
        // wrapper must take rows.
        if c.table.is_foreign() {
            self.ensure_txn();
            let cat = self.txn.as_ref().unwrap().borrow().catalog();
            if let Some(e) = cat.fdw_modify_error(&c.table, "insert into") {
                return Err(e);
            }
        }
        let t = c.table.clone();
        let f = &c.format;
        let enc = self.copy_encoding(f);
        let processed = self.with_ctx(&[], |ctx| {
            let mut fmt = ctx.sess.settings.borrow().format_ctx(ctx.fmt().clock);
            // (regclass, regtype, ... input looks names up: the transaction's catalog, the
            // path.)
            fmt.names = Some(Arc::new(crate::catalog::names::CatalogNames::new(
                ctx.txn.borrow().catalog(),
                ctx.search_path.clone(),
            )));
            let mut rd = CopyReader {
                c,
                st: CopyInParsed::default(),
                pending: Vec::new(),
                eof: false,
                fmt: &fmt,
                enc,
                read,
                excluded: 0,
                null_stop: false,
                failed: None,
                batch_bytes: 0,
            };
            let mut rules = table_rules(&t, ctx)?;
            if f.default.is_some() {
                rd.st.has_default = rules.defaults.iter().map(Option::is_some).collect();
            }
            rd.st.not_null = Some(rd.not_null_columns(&rules, ctx));
            // A plain COPY (no WHERE, DEFAULT markers or domain input checks) parses its
            // records straight into the values that go in.
            rd.st.plain = c.filter.is_none()
                && f.default.is_none()
                && c.target.iter().all(|&col| rules.domain_checks.get(col).is_none_or(|d| d.is_none()));
            let target = rd.target();
            let ncols = target.len();
            // CopyFrom buffers rows unless BEFORE ROW triggers or volatile defaults
            // (other than nextval) need them one at a time.
            let volatile_default = rules.defaults.iter().enumerate().any(|(i, d)| {
                !target.contains(&i)
                    && d.as_ref().is_some_and(|d| {
                        let mut v = false;
                        d.walk(&mut |e| match e {
                            Expr::Call(f, ..) if f.volatility == 'v' && f.name != "nextval" => {
                                v = true
                            }
                            Expr::Subquery(_) => v = true,
                            _ => {}
                        });
                        v
                    })
            });
            let multi = !volatile_default
                && !crate::exec::trigger::any(
                    &rules.triggers,
                    true,
                    true,
                    crate::catalog::trigger_type::INSERT,
                    ctx,
                );
            rd.st.stored = rd.st.plain && multi && stored_copy(&t, &rules, &target, ctx);
            // The defaults COPY may use are planned when it starts (BeginCopyFrom): those of
            // the columns not copied, and with DEFAULT, every column's.
            for (i, d) in rules.defaults.iter().enumerate() {
                if let Some(d) = d
                    && (f.default.is_some() || !target.contains(&i))
                    && t.columns[i].generated.is_none()
                {
                    rules.needs(i)?;
                    crate::sql::binder::check_folds(d, ctx)?;
                }
            }
            let copy = Arc::new(crate::sql::plan::CopyLines {
                table: t.name.as_str().into(),
                multi,
                plain: rd.st.plain,
                freeze: f.freeze,
                binary: f.binary,
                feed: Default::default(),
            });
            let route = crate::sql::binder::partition_routing(&t, ctx)?;
            // NextCopyFrom coerces supplied fields (prepare) and real defaults to
            // their domains. An omitted column without a default stays NULL without
            // a coercion. Only generated columns still need a domain check at insert.
            for (default, check) in rules.defaults.iter_mut().zip(&rules.domain_checks) {
                if let Some(d) = check
                    && let Some(expr) = default.take()
                {
                    *default = Some(Expr::CoerceToDomain(Box::new(expr), d.clone()));
                }
            }
            let mut insert_rules = rules.clone();
            insert_rules.keep_generated_domains();
            let extra = crate::sql::plan::LeafExtra { generated_domains: true, ..Default::default() };
            let route = route.map(|r| Arc::new(Arc::unwrap_or_clone(r).with_extra(extra)));
            let plan = Arc::new(Plan::Insert(Box::new(InsertPlan {
                rules: insert_rules,
                source: Arc::new(Plan::Values {
                    rows: Vec::new(),
                    ncols,
                    rti: Default::default(),
                }),
                target,
                values_domains_first: false,
                on_conflict: None,
                returning: Vec::new(),
                old_new: None,
                overriding_system: true,
                overriding_user: false,
                sys: false,
                route,
                copy: Some(copy.clone()),
                alias: None,
            })));
            *ctx.sess.copy_progress.borrow_mut() = Some(super::state::CopyProgress {
                relid: t.oid,
                command: 1,
                // PROGRESS_COPY_TYPE_FILE (with the file's size), _PROGRAM or _PIPE.
                kind: if c.program {
                    2
                } else if c.file_size.is_some() {
                    1
                } else {
                    3
                },
                bytes_total: c.file_size.unwrap_or(0),
                ..Default::default()
            });
            let r = ctx.statement(|| {
                let mut node = crate::exec::nodes::open(&plan, ctx)?;
                loop {
                    match node.next(ctx) {
                        Ok(Some(_)) => {}
                        Ok(None) => return Ok(()),
                        Err(e) if e.code == crate::exec::dml::NEED_COPY_ROWS => {
                            rd.next_batch(&rules, &copy, ctx)?
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
            *ctx.sess.copy_progress.borrow_mut() = None;
            r?;
            if rd.null_stop {
                return Err(crate::error::internal(
                    "COPY row with a null in a NOT NULL column went in",
                ));
            }
            // Through a view's INSTEAD OF trigger every row counts (CopyFrom's processed).
            if ctx.catalog().views.contains_key(&t.oid) {
                return Ok(copy.feed.lock().unwrap().fed as u64);
            }
            Ok(ctx.processed.get())
        })?;
        Ok(QueryResult::command(format!("COPY {processed}")))
    }
}

/// COPY FROM's data, read and parsed a batch at a time (`Session::copy_in_run`).
struct CopyReader<'a> {
    c: &'a CopyIn,
    st: CopyInParsed,
    /// Data read and not yet parsed (a record's start).
    pending: Vec<u8>,
    eof: bool,
    fmt: &'a crate::types::text::FormatCtx,
    enc: i32,
    read: &'a mut dyn FnMut() -> Result<Option<Vec<u8>>>,
    /// Rows WHERE left out.
    excluded: i64,
    /// A row a NOT NULL column refuses was read: it is the last to go in, and fails.
    null_stop: bool,
    /// One row at a time (CopyFrom's CIM_SINGLE, `!copy.multi`): the error of a record that
    /// failed to parse, raised once the records before it have gone in (whose unique
    /// violations, triggers' errors and notices come first).
    failed: Option<Error>,
    /// The bytes of the lines in the batch being read.
    batch_bytes: usize,
}

impl CopyReader<'_> {
    /// The columns the rows going in give: the copied ones, or with WHERE every column
    /// (the rows that pass carry them all).
    fn target(&self) -> Vec<usize> {
        if self.c.filter.is_none() {
            return self.c.target.clone();
        }
        self.c
            .table
            .columns
            .iter()
            .enumerate()
            .filter(|(_, col)| !col.dropped && col.generated.is_none())
            .map(|(i, _)| i)
            .collect()
    }

    /// The target positions of NOT NULL columns, checked as rows are read (ExecConstraints
    /// runs on each row before it is buffered); empty when that can't be done early
    /// (BEFORE ROW triggers or a WHERE may change or drop the row).
    fn not_null_columns(&mut self, rules: &crate::sql::plan::TableRules, ctx: &ExecCtx) -> Vec<usize> {
        let (c, t) = (self.c, &self.c.table);
        let early = c.filter.is_none()
            && t.partkey.is_none()
            && !crate::exec::trigger::any(
                &rules.triggers,
                true,
                true,
                crate::catalog::trigger_type::INSERT,
                ctx,
            );
        let mut cols = Vec::new();
        if early {
            for (k, &col) in c.target.iter().enumerate() {
                let tc = &t.columns[col];
                if tc.not_null && tc.domain.is_none() {
                    cols.push(k);
                }
            }
            self.st.not_null_missing = t.columns.iter().enumerate().any(|(i, tc)| {
                tc.not_null
                    && !tc.dropped
                    && !c.target.contains(&i)
                    && tc.default.is_none()
                    && tc.identity.is_none()
                    && tc.generated.is_none()
                    && tc.domain.is_none()
            });
        }
        cols
    }

    /// The first row from `from` on with a NULL a NOT NULL column refuses.
    fn null_violation(&self, from: usize) -> Option<usize> {
        let st = &self.st;
        if st.not_null_missing {
            return (from..st.rows.len()).find(|&r| !matches!(st.rows[r], CopyRow::Skipped(..)));
        }
        let cols = st.not_null.as_ref()?;
        (from..st.rows.len()).find(|&r| {
            cols.iter().any(|&k| match &st.rows[r] {
                CopyRow::Values(v) => matches!(v.get(k), Some(Value::Null)),
                CopyRow::Exprs(e) => matches!(e.get(k), Some(Expr::Const(Value::Null, _))),
                CopyRow::Skipped(..) | CopyRow::Stored(_) => false,
            })
        })
    }

    fn batch_full(&self) -> bool {
        self.st.rows.len() + self.st.stored_rows >= crate::exec::sizing::COPY_TUPLES
            || self.batch_bytes + self.st.stored_bytes >= crate::exec::sizing::COPY_BYTES
    }

    /// Read and parse the next batch of rows into the feed (marking it done at the end of
    /// the data).
    fn next_batch(
        &mut self,
        rules: &crate::sql::plan::TableRules,
        copy: &crate::sql::plan::CopyLines,
        ctx: &ExecCtx,
    ) -> Result<()> {
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        while !self.eof && !self.null_stop && !self.batch_full() {
            let before = self.st.rows.len();
            let mut notices = Vec::new();
            let chunk = (self.read)().map_err(|e| {
                // (CopyFail, a message COPY doesn't take: the line being read when it came,
                // CopyGetData under CopyFromErrorCallback.)
                if e.context.is_none() {
                    let line = self.st.phys_lines + self.pending.iter().filter(|b| **b == b'\n').count() + 1;
                    e.context(format!("COPY {}, line {line}", self.c.table.name))
                } else {
                    e
                }
            })?;
            let parsed = match chunk {
                Some(chunk) => {
                    self.pending.extend_from_slice(&chunk);
                    parse_copy_data(
                        self.c,
                        &mut self.st,
                        &self.pending,
                        false,
                        self.fmt,
                        self.enc,
                        &mut |n| notices.push(n),
                    )
                    .map(|took| {
                        self.pending.drain(..took);
                    })
                }
                None => {
                    let data = std::mem::take(&mut self.pending);
                    self.eof = true;
                    parse_copy_data(
                        self.c,
                        &mut self.st,
                        &data,
                        true,
                        self.fmt,
                        self.enc,
                        &mut |n| notices.push(n),
                    )
                    .map(|_| ())
                }
            };
            // (The rows skipped before a record that fails: their notices came first.)
            for n in notices {
                ctx.notice(n);
            }
            if let Err(e) = parsed {
                // (Rows read earlier in this batch are still to go in first, buffered or not:
                // CopyFrom evaluates each row's defaults and checks it as its line is read,
                // and flushes its multi-insert buffer when it fills, before reading the next
                // line. Those of a buffer the error comes before are never flushed: their
                // sequences moved, their counts are dropped, a unique violation among them
                // isn't found.)
                if self.st.rows.is_empty() {
                    return Err(e);
                }
                self.failed = Some(e);
                self.eof = true;
                self.st.lines.truncate(self.st.rows.len());
            }
            self.batch_bytes += self.st.lines[before..].iter().map(|l| l.1.len()).sum::<usize>();
            // A row a NOT NULL column refuses fails the COPY as it is read: the rows up to it
            // go in (their defaults evaluated; buffered, their counts dropped as the error
            // comes before the buffer is flushed), and its own error is the one inserting
            // them raises.
            if let Some(k) = self.null_violation(before) {
                self.st.rows.truncate(k + 1);
                self.st.lines.truncate(k + 1);
                self.null_stop = true;
            }
        }
        let rows = std::mem::take(&mut self.st.rows);
        let lines = std::mem::take(&mut self.st.lines);
        self.batch_bytes = 0;
        (self.st.stored_rows, self.st.stored_bytes) = (0, 0);
        // (A plain COPY's rows need none of `prepare`'s work.)
        let (mut rows, lines) = if self.st.plain {
            (rows, lines)
        } else {
            let (rows, lines, failed) = self.prepare(rows, lines, rules, ctx)?;
            if let Some(e) = failed {
                self.failed = Some(e);
                self.eof = true;
            }
            (rows, lines)
        };
        if self.st.skipped > 0 {
            for row in &mut rows {
                if let CopyRow::Skipped(exprs, _) = row {
                    for (col, default) in rules.defaults.iter().enumerate() {
                        if !self.c.target.contains(&col) && !self.c.table.columns[col].dropped && self.c.table.columns[col].generated.is_none()
                            && let Some(default) = default
                        {
                            exprs.push(default.clone());
                        }
                    }
                }
            }
        }
        if let Some(p) = ctx.sess.copy_progress.borrow_mut().as_mut() {
            p.bytes_processed = self.st.bytes as i64;
            p.tuples_excluded = self.excluded;
            p.tuples_skipped = self.st.skipped as i64;
        }
        let mut feed = copy.feed.lock().unwrap();
        feed.fed += rows.iter().filter(|r| !matches!(r, CopyRow::Skipped(..))).map(CopyRow::count).sum::<usize>();
        feed.rows
            .extend(rows.into_iter().zip(lines).map(|(r, (line, raw))| (r, line, raw)));
        // (Not done with a record's error still to raise: the next batch raises it.)
        if (self.eof || self.null_stop) && self.failed.is_none() {
            feed.done = true;
            let skipped = self.st.skipped;
            feed.skipped_notice = (skipped > 0 && self.c.format.log_verbosity >= 1).then(|| {
                if skipped == 1 {
                    "1 row was skipped due to data type incompatibility".to_string()
                } else {
                    format!("{skipped} rows were skipped due to data type incompatibility")
                }
            });
        }
        Ok(())
    }

    /// A batch's rows as they go in: WHERE (each row, with the defaults of the columns not
    /// copied, checked before it goes in), the domains' input checks, DEFAULT markers.
    #[allow(clippy::type_complexity)]
    fn prepare(
        &mut self,
        rows: Vec<CopyRow>,
        lines: Vec<(usize, CopyRaw)>,
        rules: &crate::sql::plan::TableRules,
        ctx: &ExecCtx,
    ) -> Result<(Vec<CopyRow>, Vec<(usize, CopyRaw)>, Option<Error>)> {
        let (c, t, fmt) = (self.c, &self.c.table, self.fmt);
        let f = &c.format;
        let target = &c.target;
        let mut kept = Vec::with_capacity(rows.len());
        let mut kept_lines = Vec::with_capacity(lines.len());
        for (row, line) in rows.into_iter().zip(lines) {
            let (mut row, mut skipped) = match row {
                CopyRow::Exprs(e) => (e, None),
                CopyRow::Values(v) => (
                    v.into_iter()
                        .zip(target)
                        .map(|(v, &col)| Expr::Const(v, t.columns[col].ty.clone()))
                        .collect(),
                    None,
                ),
                // (Only a plain COPY's, which `prepare` never sees.)
                CopyRow::Stored(_) => unreachable!("a plain COPY's rows aren't prepared"),
                CopyRow::Skipped(e, context) => (e, Some(context)),
            };
            // Domain input functions run before the missing columns' defaults, like the
            // base input functions in parse_copy_data. A hard error waits for earlier rows.
            if skipped.is_none() {
                for (k, (e, &col)) in row.iter().zip(target).enumerate() {
                    let (Expr::Const(v, ty), Some(Some(d))) = (e, rules.domain_checks.get(col))
                    else {
                        continue;
                    };
                    // (domain_check_input: only what the domain itself refuses is skipped, not what its CHECK raises.)
                    let found = d.refusal(v, ctx);
                    let refused = found.is_ok();
                    if let Some(err) = found.unwrap_or_else(Some) {
                        let within = |err: Error, line: String| match err.context.as_deref().map(|c| format!("{c}\n{line}")) {
                            Some(both) => err.context(both),
                            None => err.context(line),
                        };
                        let colname = &t.columns[col].name;
                        let mut context = format!("COPY {}, line {}, column {colname}", t.name, line.0);
                        if f.binary {
                            return Ok((kept, kept_lines, Some(within(err, context))));
                        }
                        let shown = if v.is_null() {
                            "null input".to_string()
                        } else {
                            let input = copy_field_text(line.1.as_str(), k, f, fmt.server_encoding)
                                .unwrap_or_else(|| format_value(v, ty, fmt));
                            format!("\"{input}\"")
                        };
                        context.push_str(": ");
                        context.push_str(&shown);
                        if !f.on_error_ignore || !refused {
                            return Ok((kept, kept_lines, Some(within(err, context))));
                        }
                        self.st.skipped += 1;
                        if let Some(limit) = f.reject_limit
                            && self.st.skipped as i64 > limit
                        {
                            let mut prefix = row[..k].to_vec();
                            for (e, &col) in prefix.iter_mut().zip(target) {
                                if let Expr::Default(ty) = e {
                                    *e = rules.defaults[col]
                                        .clone()
                                        .unwrap_or_else(|| Expr::null(ty.clone()));
                                }
                            }
                            kept.push(CopyRow::Skipped(prefix, context.clone()));
                            kept_lines.push(line);
                            return Ok((kept, kept_lines, Some(Error::new(code::INVALID_TEXT_REPRESENTATION, format!("skipped more than REJECT_LIMIT ({limit}) rows due to data type incompatibility")).context(context))));
                        }
                        if f.log_verbosity >= 2 {
                            ctx.notice(super::notice(format!("skipping row due to data type incompatibility at line {} for column \"{colname}\": {shown}", line.0)).context(format!("COPY {}", t.name)));
                        }
                        row.truncate(k);
                        skipped = Some(context);
                        break;
                    }
                }
            }
            for (e, &col) in row.iter_mut().zip(target) {
                let Expr::Default(ty) = e else { continue };
                let Some(default) = &rules.defaults[col] else {
                    return Err(crate::error::internal("unresolved COPY default"));
                };
                if rules.domain_checks[col].is_some() && let Some(marker) = &f.default {
                    // A marker's default is evaluated under the field's context.
                    match crate::sql::expr::eval(default, &[], ctx) {
                        Ok(v) => *e = Expr::Const(v, ty.clone()),
                        Err(e) => {
                            let context = format!(
                                "COPY {}, line {}, column {}: \"{marker}\"",
                                t.name, line.0, t.columns[col].name
                            );
                            return Ok((kept, kept_lines, Some(e.context(context))));
                        }
                    }
                } else {
                    *e = default.clone();
                }
            }
            if let Some(filter) = &c.filter {
                let full: Result<Vec<Value>> = (|| {
                    let mut values = row
                        .iter()
                        .map(|e| crate::sql::expr::eval(e, &[], ctx))
                        .collect::<Result<Vec<_>>>()?;
                    if skipped.is_some() {
                        values.resize(target.len(), Value::Null);
                    }
                    // Even a skipped row evaluates all omitted columns' defaults.
                    let full = crate::exec::dml::new_row(rules, target, values, ctx)?;
                    Ok(full)
                })();
                let full = match full {
                    Ok(full) => full,
                    Err(mut e) => {
                        if let Some(context) = &skipped {
                            e.context = Some(match e.context.take() {
                                Some(inner) => format!("{inner}\n{context}").into_boxed_str(),
                                None => context.clone().into_boxed_str(),
                            });
                        } else {
                            e = e.in_frames(&[crate::error::Frame::Copy {
                                table: t.name.as_str().into(),
                                line: line.0,
                                raw: (!f.binary).then(|| line.1.clone()),
                            }]);
                        }
                        return Ok((kept, kept_lines, Some(e)));
                    }
                };
                if skipped.is_some() {
                    continue;
                }
                match crate::sql::expr::eval_bool(filter, &full, ctx) {
                    Ok(false) => {
                        self.excluded += 1;
                        continue;
                    }
                    Ok(true) => {}
                    Err(e) => return Ok((kept, kept_lines, Some(e))),
                }
                row = self
                    .target()
                    .iter()
                    .map(|&i| Expr::Const(full[i].clone(), t.columns[i].ty.clone()))
                    .collect();
            }
            kept.push(match skipped {
                Some(context) => CopyRow::Skipped(row, context),
                None => CopyRow::Exprs(row),
            });
            kept_lines.push(line);
        }
        Ok((kept, kept_lines, None))
    }
}

/// How much of COPY data at hand goes to the parser at a time.
const COPY_READ: usize = 64 << 10;

/// NextCopyFrom over COPY data: the complete records at the start of `data` (every one when
/// `last`), in encoding `enc`, read into `st`; returns the bytes taken. `notice` gets ON_ERROR
/// ignore's verbose notices.
pub(crate) fn parse_copy_data(
    c: &CopyIn,
    st: &mut CopyInParsed,
    data: &[u8],
    last: bool,
    fmt: &crate::types::text::FormatCtx,
    enc: i32,
    notice: &mut dyn FnMut(Error),
) -> Result<usize> {
    let f = &c.format;
    // NextCopyFrom after the binary trailer: the protocol's end must follow at once.
    let after_trailer = |records: usize| {
        Error::new(code::BAD_COPY_FILE_FORMAT, "received copy data after EOF marker")
            .context(format!("COPY {}, line {}", c.table.name, records + 1))
    };
    // (After the end-of-copy marker the rest is ignored.)
    if st.ended {
        if f.binary && !data.is_empty() {
            return Err(after_trailer(st.records));
        }
        st.bytes += data.len();
        return Ok(data.len());
    }
    if f.binary {
        let mut rows = Vec::new();
        let r = binary_copy_in(data, c, fmt, st, last, &mut rows);
        for row in rows {
            st.records += 1;
            st.rows.push(CopyRow::Exprs(row));
            st.lines.push((st.records, CopyRaw::default()));
        }
        let (took, ended) = r?;
        st.ended = ended;
        st.bytes += took;
        if ended && took < data.len() {
            return Err(after_trailer(st.records));
        }
        return Ok(took);
    }
    let take = if last {
        data.len()
    } else {
        record_boundary(data, f)
    };
    if take == 0 {
        return Ok(0);
    }
    let data = &data[..take];
    // Data in another encoding is converted line by line.
    let converted;
    let server = fmt.server_encoding;
    let (text, bad) = if (enc, server) != (crate::types::mbconv::UTF8, crate::types::mbconv::UTF8) {
        let mut out = String::with_capacity(data.len());
        let (mut at, mut bad) = (0, None);
        for line in data.split_inclusive(|b| *b == b'\n') {
            match crate::types::mbconv::server::from_client(line, enc, server) {
                Ok(u) => out.push_str(&u),
                Err(e) => {
                    // (SQL_ASCII has one byte it refuses.)
                    let nul = memchr::memchr(0, line).filter(|_| enc == crate::types::mbconv::SQL_ASCII);
                    bad = Some((at, nul.map_or(e, |p| crate::types::mbconv::invalid_encoding(enc, &line[p..]))));
                    break;
                }
            }
            at += line.len();
        }
        converted = out;
        (&converted[..], bad)
    } else {
        // (A NUL byte is valid UTF-8 to Rust, not to PostgreSQL: pg_utf8_verifystr.)
        let (text, bad) = match std::str::from_utf8(data) {
            Ok(t) => (t, None),
            Err(e) => ("", Some(e.valid_up_to())),
        };
        let bad = memchr::memchr(0, &data[..bad.unwrap_or(data.len())]).or(bad);
        (text, bad.map(|p| (p, crate::types::mbconv::invalid_encoding(enc, &data[p..]))))
    };
    // CopyConvertBuf: what is good before a byte that isn't is read first. The error comes on the line that needs more.
    if let Some((p, e)) = bad {
        let whole = record_boundary(&data[..p], f);
        parse_copy_data(c, st, &data[..whole], false, fmt, enc, notice)?;
        if st.ended {
            st.bytes += take - whole;
            return Ok(take);
        }
        let embedded = if f.csv {
            let nl = if st.eol == Some(Eol::Lf) { b'\n' } else { b'\r' };
            memchr::memchr_iter(nl, &data[whole..p]).count()
        } else {
            0
        };
        let line = st.records + 1 + st.csv_quoted_lines + embedded;
        return Err(e.context(format!("COPY {}, line {line}", c.table.name)));
    }
    st.bytes += take;
    let data = text.as_bytes();
    let newlines = memchr::memchr_iter(b'\n', data).count();
    st.phys_lines += newlines;
    let t = c.table.clone();
    // Without CR, text escapes or CSV quotes, every LF ends a record and
    // every delimiter ends a field. Borrow the lines directly from the chunk.
    let special = if f.csv { f.quote as u8 } else { b'\\' };
    let simple = matches!(st.eol, None | Some(Eol::Lf)) && memchr::memchr2(b'\r', special, data).is_none();
    let (records, open_quote) = if simple {
        if newlines != 0 {
            st.eol = Some(Eol::Lf);
        }
        (Vec::new(), None)
    } else if f.csv {
        split_csv(text, f, &mut st.eol)
    } else {
        (split_text(text, st), None)
    };
    let count = if simple {
        newlines + usize::from(!text.is_empty() && !text.ends_with('\n'))
    } else {
        records.len()
    };
    let first = st.records;
    st.records += count;
    st.rows.reserve(count);
    st.lines.reserve(count);
    let CopyInParsed {
        rows,
        lines,
        skipped,
        plain,
        stored,
        stored_rows,
        stored_bytes,
        eol,
        csv_quoted_lines,
        ..
    } = st;
    let plain = *plain;
    let stored = *stored;
    let ctx_line = |line: usize, raw: &str| format!("COPY {}, line {line}: \"{raw}\"", t.name);
    // (Each record's text as a range of one copy of the chunk: `CopyRaw`. A CSV record's is
    // made apart, as its own.)
    let chunk: std::cell::OnceCell<Arc<str>> = std::cell::OnceCell::new();
    let raw_of = |raw: &Cow<'_, str>| match raw {
        Cow::Borrowed(part) => CopyRaw::within(chunk.get_or_init(|| Arc::from(text)), text, part),
        Cow::Owned(own) => CopyRaw::from(own.as_str()),
    };
    // (Lines without escapes of a plain text COPY: `plain_values`.)
    let direct = plain && !f.csv && f.default.is_none() && f.null.contains('\\') && c.ncols > 0 && c.target.len() == c.ncols;
    let kinds: Vec<PlainKind<'_>> = if direct {
        c.target.iter().map(|&col| PlainKind::of(&t.columns[col].ty)).collect()
    } else {
        Vec::new()
    };
    let mut records = records.into_iter();
    let mut ends = memchr::memchr_iter(b'\n', data);
    let mut start = 0;
    let all = text;
    'records: for lineno in first..st.records {
        let (raw, rec) = if simple {
            let end = ends.next().unwrap_or(text.len());
            let line = &text[start..end];
            start = end + 1;
            (Cow::Borrowed(line), Rec::Plain(line))
        } else {
            let (raw, rec) = records.next().expect("one entry per parsed record");
            if f.csv {
                // Before the first record ends the style is unknown, and PG counts CR.
                let embedded = if lineno > 0 && *eol == Some(Eol::Lf) { '\n' } else { '\r' };
                *csv_quoted_lines += raw.matches(embedded).count();
            }
            (raw, rec)
        };
        let line = lineno + 1 + *csv_quoted_lines;
        let rec = match rec {
            Rec::Fields(v) => v,
            Rec::Invalid(e) => return Err(e.context(format!("COPY {}, line {line}", t.name))),
            Rec::Escaped(_) if lineno == 0 && f.header && !f.header_match => continue,
            Rec::Escaped(text) => split_text_escaped(text, f, server)
                .map_err(|e| e.context(ctx_line(line, &raw)))?,
            Rec::Plain(text) => {
                if direct && !(lineno == 0 && f.header) {
                    if stored && let Cow::Borrowed(part) = raw {
                        let from = part.as_ptr().addr() - all.as_ptr().addr();
                        // (After the line before it, if that is a stored row of this chunk.)
                        let follows = match rows.last() {
                            Some(CopyRow::Stored(r)) => {
                                chunk.get().is_some_and(|c| Arc::ptr_eq(c, &r.chunk)) && lines.last().is_some_and(|l| l.0 + r.rows.len() == line)
                            }
                            _ => false,
                        };
                        let mut new = None;
                        let r = match rows.last_mut() {
                            Some(CopyRow::Stored(r)) if follows => r,
                            _ => new.insert(StoredLines {
                                data: Vec::with_capacity(all.len() - from + 4 * (st.records - lineno)),
                                rows: Vec::with_capacity(st.records - lineno),
                                chunk: chunk.get_or_init(|| Arc::from(all)).clone(),
                            }),
                        };
                        let at = r.data.len();
                        if stored_values(text, c, &kinds, fmt, &mut r.data) {
                            r.rows.push((r.data.len(), from, from + part.len()));
                            *stored_rows += 1;
                            *stored_bytes += part.len();
                            if let Some(r) = new {
                                rows.push(CopyRow::Stored(r));
                                lines.push((line, CopyRaw::default()));
                            }
                            continue;
                        }
                        r.data.truncate(at);
                    } else if let Some(row) = plain_values(text, c, &kinds, fmt) {
                        rows.push(CopyRow::Values(row));
                        lines.push((line, raw_of(&raw)));
                        continue;
                    }
                }
                plain_fields(text, f)
            }
        };
        if lineno == 0 && f.header {
            if f.header_match {
                if rec.len() != c.ncols {
                    return Err(Error::new(
                        code::BAD_COPY_FILE_FORMAT,
                        format!(
                            "wrong number of fields in header line: got {}, expected {}",
                            rec.len(),
                            c.ncols
                        ),
                    )
                    .context(ctx_line(line, &raw)));
                }
                for (n, (field, &col)) in rec.iter().zip(&c.target).enumerate() {
                    let want = &t.columns[col].name;
                    if field.is_null(f) {
                        return Err(Error::new(code::BAD_COPY_FILE_FORMAT, format!("column name mismatch in header line field {}: got null value (\"{}\"), expected \"{want}\"", n + 1, f.null))
                            .context(ctx_line(line, &raw)));
                    }
                    if field.value != *want {
                        return Err(Error::new(code::BAD_COPY_FILE_FORMAT, format!("column name mismatch in header line field {}: got \"{}\", expected \"{want}\"", n + 1, field.value))
                            .context(ctx_line(line, &raw)));
                    }
                }
            }
            continue;
        }
        // (NextCopyFrom: with no columns to fill, a line's fields are ignored.)
        if c.ncols > 0 && rec.len() > c.ncols {
            return Err(Error::new(
                code::BAD_COPY_FILE_FORMAT,
                "extra data after last expected column",
            )
            .context(ctx_line(line, &raw)));
        }
        // (CopyReadAttributes: a DEFAULT marker for a column without a default fails the line
        // before any of its fields converts, a soft error ON_ERROR ignore skips or not.)
        for (field, &col) in rec.iter().zip(&c.target) {
            let c = &t.columns[col];
            if field.is_default(f) && !st.has_default.get(col).copied().unwrap_or_else(|| {
                // file_fdw reads fields without planning an insert.
                c.default.is_some() || c.identity.is_some() || c.domain.is_some()
            }) {
                return Err(Error::new(code::BAD_COPY_FILE_FORMAT, "unexpected default marker in COPY data")
                    .detail(format!("Column \"{}\" has no default value.", c.name))
                    .context(ctx_line(line, &raw)));
            }
        }
        // (A missing field is found after the ones before it converted: NextCopyFrom.)
        let missing = (rec.len() < c.ncols).then_some(rec.len());
        // (A plain COPY's values as they are; otherwise expressions, DEFAULT markers too.)
        let mut row = Vec::with_capacity(if plain { 0 } else { c.ncols });
        let mut vals = Vec::with_capacity(if plain { c.ncols } else { 0 });
        for (field, &col) in rec.into_iter().zip(&c.target) {
            let colname = &t.columns[col].name;
            let ty = &t.columns[col].ty;
            if field.is_default(f) {
                row.push(Expr::Default(ty.clone()));
                continue;
            }
            let mut value = if field.is_null(f) {
                None
            } else {
                Some(field.value)
            };
            if f.csv {
                if value.is_none() && f.forces_not_null(colname) {
                    value = Some(Cow::Owned(f.null.clone()));
                } else if value.as_ref().is_some_and(|v| *v == f.null) && f.forces_null(colname)
                {
                    value = None;
                }
            }
            let v = match value {
                None => Value::Null,
                Some(s) => match parse_value(&s, ty, fmt) {
                    Ok(v) => v,
                    Err(_) if f.on_error_ignore => {
                        *skipped += 1;
                        if let Some(limit) = f.reject_limit
                            && *skipped as i64 > limit
                        {
                            rows.push(CopyRow::Skipped(row, format!("COPY {}, line {line}, column {colname}: \"{s}\"", t.name)));
                            lines.push((line, raw_of(&raw)));
                            return Err(Error::new(code::INVALID_TEXT_REPRESENTATION, format!("skipped more than REJECT_LIMIT ({limit}) rows due to data type incompatibility"))
                                .context(format!("COPY {}, line {line}, column {colname}: \"{s}\"", t.name)));
                        }
                        if f.log_verbosity >= 2 {
                            notice(
                                super::notice(format!("skipping row due to data type incompatibility at line {line} for column \"{colname}\": \"{s}\"")).context(format!("COPY {}", t.name)),
                            );
                        }
                        rows.push(CopyRow::Skipped(row, format!("COPY {}, line {line}, column {colname}: \"{s}\"", t.name)));
                        lines.push((line, raw_of(&raw)));
                        continue 'records;
                    }
                    Err(e) => {
                        return Err(e.context(format!(
                            "COPY {}, line {line}, column {colname}: \"{s}\"",
                            t.name
                        )));
                    }
                },
            };
            if plain {
                vals.push(v);
            } else {
                row.push(Expr::Const(v, ty.clone()));
            }
        }
        if let Some(n) = missing {
            let col = &t.columns[c.target[n]].name;
            return Err(Error::new(
                code::BAD_COPY_FILE_FORMAT,
                format!("missing data for column \"{col}\""),
            )
            .context(ctx_line(line, &raw)));
        }
        rows.push(if plain { CopyRow::Values(vals) } else { CopyRow::Exprs(row) });
        lines.push((line, raw_of(&raw)));
    }
    if let Some(raw) = open_quote {
        let embedded = if st.eol == Some(Eol::Lf) { '\n' } else { '\r' };
        let line = st.records + 1 + st.csv_quoted_lines + raw.matches(embedded).count();
        return Err(Error::new(code::BAD_COPY_FILE_FORMAT, "unterminated CSV quoted field")
            .context(ctx_line(line, &raw)));
    }
    Ok(take)
}

/// BeginCopyFrom's file, opened: relative names are in the server's files directory (`sf`),
/// errors are PostgreSQL's for a file it can't open (or a directory). Without server files
/// no file can be opened.
pub(crate) fn open_copy_file(
    sf: Option<&crate::server_files::ServerFiles>,
    name: &str,
) -> Result<std::fs::File> {
    let open_error = |e: std::io::Error| {
        let err = crate::server_files::file_error(
            &e,
            &format!("could not open file \"{name}\" for reading"),
        );
        if crate::server_files::is_enoent_or_eacces(&e) {
            err.hint("COPY FROM instructs the PostgreSQL server process to read a file. You may want a client-side facility such as psql's \\copy.")
        } else {
            err
        }
    };
    let Some(sf) = sf else {
        return Err(open_error(std::io::ErrorKind::PermissionDenied.into()));
    };
    let path = sf.resolve(name)?;
    let f = std::fs::File::open(&path).map_err(open_error)?;
    let m = f.metadata().map_err(|e| {
        crate::server_files::file_error(&e, &format!("could not stat file \"{name}\""))
    })?;
    if m.is_dir() {
        return Err(Error::new(
            code::WRONG_OBJECT_TYPE,
            format!("\"{name}\" is a directory"),
        ));
    }
    Ok(f)
}

impl CopyInParsed {
    /// The rows read so far (each the copied columns' values, or `Expr::Default` for a
    /// DEFAULT marker), taken; ON_ERROR ignore's count of rows skipped.
    pub(crate) fn take_rows(&mut self) -> (Vec<Vec<Expr>>, usize) {
        self.lines.clear();
        let rows = std::mem::take(&mut self.rows)
            .into_iter()
            .filter_map(|r| match r {
                CopyRow::Exprs(e) => Some(e),
                CopyRow::Skipped(..) => None,
                // (Only `CopyReader` reads plain.)
                CopyRow::Values(_) | CopyRow::Stored(_) => unreachable!("file_fdw's rows are never plain"),
            })
            .collect();
        (rows, self.skipped)
    }
}

/// OpenPipeStream for COPY ... PROGRAM (and file_fdw's `program`): `command` run in the
/// server programs' directory, its output read (`read`) or its input written. Only reached
/// when the server allows programs.
pub(crate) fn open_program(
    cluster: &dyn super::state::Cluster,
    command: &str,
    read: bool,
) -> Result<crate::server_programs::Pipe> {
    let Some(dir) = cluster.server_programs() else {
        return Err(crate::error::internal("COPY ... PROGRAM without server programs"));
    };
    if read {
        crate::server_programs::open_read(dir, command)
    } else {
        crate::server_programs::open_write(dir, command)
    }
}

/// BeginCopyTo's file: an absolute path (in the server's files directory), created or
/// truncated.
fn create_copy_file(ctx: &crate::exec::ExecCtx, name: &str) -> Result<(String, std::fs::File)> {
    let Some(sf) = ctx.sess.cluster.server_files() else {
        return Err(crate::error::internal("COPY to a file without server files"));
    };
    // Too easy to overwrite a database file otherwise.
    if !name.starts_with('/') {
        return Err(Error::new(
            code::INVALID_NAME,
            "relative path not allowed for COPY to file",
        ));
    }
    let path = sf.resolve(name)?;
    let f = std::fs::File::create(&path).map_err(|e| {
        let err = crate::server_files::file_error(
            &e,
            &format!("could not open file \"{name}\" for writing"),
        );
        if crate::server_files::is_enoent_or_eacces(&e) {
            err.hint("COPY TO instructs the PostgreSQL server process to write a file. You may want a client-side facility such as psql's \\copy.")
        } else {
            err
        }
    })?;
    let m = f.metadata().map_err(|e| {
        crate::server_files::file_error(&e, &format!("could not stat file \"{name}\""))
    })?;
    if m.is_dir() {
        return Err(Error::new(
            code::WRONG_OBJECT_TYPE,
            format!("\"{name}\" is a directory"),
        ));
    }
    Ok((name.to_string(), f))
}

/// One input field: its value, plus the raw text when it can match the
/// NULL or DEFAULT marker (unquoted). A field without escapes borrows the data.
struct InField<'a> {
    value: Cow<'a, str>,
    raw: Option<Cow<'a, str>>,
}

impl InField<'_> {
    fn is_null(&self, f: &CopyFormat) -> bool {
        self.raw.as_deref() == Some(f.null.as_str())
    }

    fn is_default(&self, f: &CopyFormat) -> bool {
        f.default.is_some() && self.raw.as_deref() == f.default.as_deref()
    }
}

/// Each record has its raw text and its fields. Quoted CSV records own their text.
type Records<'a> = Vec<(Cow<'a, str>, Rec<'a>)>;

/// A record can borrow an undecoded line or hold fields parsed from CSV.
enum Rec<'a> {
    Fields(Vec<InField<'a>>),
    Plain(&'a str),
    Escaped(&'a str),
    // A malformed line fails only after earlier records have been processed.
    Invalid(Box<Error>),
}

/// Only on a domain input error, recover the field before type conversion
/// (e.g. numeric rounding). Successful rows retain just their shared record.
fn copy_field_text(raw: &str, k: usize, f: &CopyFormat, server: i32) -> Option<String> {
    let fields = if f.csv {
        let (_, Rec::Fields(fields)) = split_csv(raw, f, &mut None).0.pop()? else {
            return None;
        };
        fields
    } else {
        split_text_escaped(raw, f, server).ok()?
    };
    Some(fields.into_iter().nth(k)?.value.into_owned())
}

/// An unescaped text or unquoted CSV line, as fields borrowing it.
fn plain_fields<'a>(line: &'a str, f: &CopyFormat) -> Vec<InField<'a>> {
    line.split(f.delimiter)
        .map(|s| InField {
            value: Cow::Borrowed(s),
            raw: Some(Cow::Borrowed(s)),
        })
        .collect()
}

/// How `plain_values` reads a column's text: the common types by their fast paths
/// (`int_fast`, `float_fast`, the text as it is), falling back to `parse_value` for a value
/// they don't take; any other type by `parse_value`. Made once per chunk.
#[derive(Clone, Copy)]
enum PlainKind<'a> {
    Int(i64, i64, fn(i64) -> Value),
    Float8,
    Text,
    Other(&'a DataType),
}

impl<'a> PlainKind<'a> {
    fn of(ty: &'a DataType) -> PlainKind<'a> {
        match ty {
            DataType::Int2 => PlainKind::Int(i16::MIN as i64, i16::MAX as i64, |v| Value::Int2(v as i16)),
            DataType::Int4 => PlainKind::Int(i32::MIN as i64, i32::MAX as i64, |v| Value::Int4(v as i32)),
            DataType::Int8 => PlainKind::Int(i64::MIN, i64::MAX, Value::Int8),
            DataType::Float8 => PlainKind::Float8,
            DataType::Text => PlainKind::Text,
            ty => PlainKind::Other(ty),
        }
    }

    /// `parse_value` of `s` for this column, None where it fails.
    #[inline]
    fn parse(self, s: &str, ty: &DataType, fmt: &crate::types::text::FormatCtx) -> Option<Value> {
        match self {
            PlainKind::Int(min, max, make) => match crate::types::text::int_fast(s.as_bytes()) {
                Some(v) if v >= min && v <= max => Some(make(v)),
                _ => parse_value(s, ty, fmt).ok(),
            },
            PlainKind::Float8 => match crate::types::text::float_fast(s.as_bytes()) {
                Some(v) => Some(Value::Float8(v)),
                None => parse_value(s, ty, fmt).ok(),
            },
            PlainKind::Text => Some(Value::text(s)),
            PlainKind::Other(ty) => parse_value(s, ty, fmt).ok(),
        }
    }
}

/// A four-digit year first fixes the field order under every DateStyle.
/// Leave year zero, invalid dates and other spellings to date_in.
fn iso_date(s: &[u8]) -> Option<i32> {
    let &[y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = s else { return None };
    let pair = |x: u8, y: u8| {
        if !x.is_ascii_digit() || !y.is_ascii_digit() {
            return None;
        }
        Some(10 * (x - b'0') as u32 + (y - b'0') as u32)
    };
    let year = 100 * pair(y0, y1)? + pair(y2, y3)?;
    if year == 0 {
        return None;
    }
    crate::types::datetime::ymd_to_date(year as i32, pair(m0, m1)?, pair(d0, d1)?)
}

/// A short decimal that needs neither rounding nor a scale change. The
/// unsigned text length bounds the precision, even counting the point.
fn stored_decimal(s: &str, typmod: i32) -> Option<(i64, u32)> {
    let b = s.as_bytes();
    let (digits, neg) = match b.strip_prefix(b"-") {
        Some(rest) => (rest, true),
        None => (b, false),
    };
    let (v, scale) = crate::types::numeric::plain_decimal(digits, neg)?;
    if typmod >= 4 {
        let (p, target) = crate::types::numeric_typmod_parts(typmod);
        if scale as i32 != target || digits.len() > p as usize {
            return None;
        }
    }
    Some((v, scale))
}

impl PlainKind<'_> {
    /// `parse` of `s` encoded onto `out` as `storage::row::encode_value` encodes the value.
    #[inline]
    fn encode(self, s: &str, ty: &DataType, fmt: &crate::types::text::FormatCtx, out: &mut Vec<u8>) -> Option<()> {
        use crate::storage::row::tag;
        match self {
            PlainKind::Int(min, max, _) if let Some(v) = crate::types::text::int_fast(s.as_bytes()).filter(|v| *v >= min && *v <= max) => {
                match ty {
                    DataType::Int2 => {
                        out.push(tag::INT2);
                        out.extend_from_slice(&(v as i16).to_le_bytes());
                    }
                    DataType::Int4 => {
                        out.push(tag::INT4);
                        out.extend_from_slice(&(v as i32).to_le_bytes());
                    }
                    _ => {
                        out.push(tag::INT8);
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            PlainKind::Float8 if let Some(v) = crate::types::text::float_fast(s.as_bytes()) => {
                out.push(tag::FLOAT8);
                out.extend_from_slice(&v.to_le_bytes());
            }
            PlainKind::Other(DataType::Date) if let Some(date) = iso_date(s.as_bytes()) => {
                out.push(tag::DATE);
                out.extend_from_slice(&date.to_le_bytes());
            }
            PlainKind::Other(DataType::Numeric(m)) if let Some((v, scale)) = stored_decimal(s, *m) => {
                crate::storage::row::put_numeric(out, v as i128, scale);
            }
            PlainKind::Other(DataType::Bpchar(m)) if *m >= 4
                && let Some(pad) = ((*m - 4) as usize).checked_sub(crate::types::text::char_len(s)) =>
            {
                out.push(tag::TEXT);
                crate::storage::sst::put_varint(out, (s.len() + pad) as u64);
                out.extend_from_slice(s.as_bytes());
                out.resize(out.len() + pad, b' ');
            }
            PlainKind::Other(DataType::Varchar(m)) if *m < 4 || s.len() <= (*m - 4) as usize => {
                out.push(tag::TEXT);
                crate::storage::row::put_bytes(out, s.as_bytes());
            }
            PlainKind::Text => {
                out.push(tag::TEXT);
                crate::storage::row::put_bytes(out, s.as_bytes());
            }
            // (Never a NULL: a stored COPY row has none, `CopyRow::Stored`.)
            kind => crate::storage::row::encode_value(out, &kind.parse(s, ty, fmt).filter(|v| !v.is_null())?),
        }
        Some(())
    }
}

/// `plain_values`' values, encoded as a stored row holds them after its header (the column
/// count, then each value), at the end of `out` (`CopyRow::Stored`): false, some of them there
/// or none, when the line isn't one of those.
fn stored_values(line: &str, c: &CopyIn, kinds: &[PlainKind<'_>], fmt: &crate::types::text::FormatCtx, out: &mut Vec<u8>) -> bool {
    stored_fields(line, c, kinds, fmt, out).is_some()
}

fn stored_fields(line: &str, c: &CopyIn, kinds: &[PlainKind<'_>], fmt: &crate::types::text::FormatCtx, out: &mut Vec<u8>) -> Option<()> {
    let d = u8::try_from(c.format.delimiter).ok().filter(u8::is_ascii)?;
    crate::storage::sst::put_varint(out, c.ncols as u64);
    let mut ends = memchr::memchr_iter(d, line.as_bytes()).chain(std::iter::once(line.len()));
    let mut start = 0;
    for (&col, kind) in c.target.iter().zip(kinds) {
        let end = ends.next()?;
        kind.encode(&line[start..end], &c.table.columns[col].ty, fmt, out)?;
        start = end + 1;
    }
    ends.next().is_none().then_some(())
}

/// Whether a plain multi-insert COPY into `t` (its `rules`, the columns it gives `target`)
/// copies stored rows: those `dml::StoredInsert::of_copy` takes (every column given, in
/// order; no index, domain, generated, dropped or virtual column, temporary table, change
/// stream or serializable tracking; CHECKs the row alone decides), into a table the insert takes rows into plainly
/// (no triggers, RLS, view checks, partitions or foreign storage).
fn stored_copy(t: &Table, rules: &crate::sql::plan::TableRules, target: &[usize], ctx: &ExecCtx) -> bool {
    !rules.view
        && t.partkey.is_none()
        && t.foreign.is_none()
        && rules.triggers.is_empty()
        && rules.rls_checks.is_empty()
        && rules.view_checks.is_empty()
        && rules.part_check.is_none()
        && crate::exec::dml::copies_stored(t, rules, target, ctx)
}

/// A plain text COPY's line without escapes, when it gives every column a value that
/// parses: the values, as the record loop makes them (no field can be the NULL marker, which
/// has a backslash, or a DEFAULT one, which this COPY hasn't). None: the loop's general path.
/// `kinds`: the target columns' `PlainKind`s.
fn plain_values(line: &str, c: &CopyIn, kinds: &[PlainKind<'_>], fmt: &crate::types::text::FormatCtx) -> Option<Vec<Value>> {
    // (The delimiter is one byte, ASCII: its bytes found as such, not as a char's.)
    let d = u8::try_from(c.format.delimiter).ok().filter(u8::is_ascii)?;
    let mut vals = Vec::with_capacity(c.ncols);
    let mut ends = memchr::memchr_iter(d, line.as_bytes()).chain(std::iter::once(line.len()));
    let mut start = 0;
    for (&col, kind) in c.target.iter().zip(kinds) {
        let end = ends.next()?;
        vals.push(kind.parse(&line[start..end], &c.table.columns[col].ty, fmt)?);
        start = end + 1;
    }
    ends.next().is_none().then_some(vals)
}

/// Columns a COPY reads or writes; generated columns can't be listed.
/// CopyGetAttnums over a view's columns (DoCopy resolves them before BeginCopyTo refuses a
/// view).
fn view_column_error(v: &crate::catalog::ViewDef, cols: &[String]) -> Option<Error> {
    for (k, c) in cols.iter().enumerate() {
        if !v.columns.iter().any(|(n, _)| n == c) {
            return Some(Error::new(
                code::UNDEFINED_COLUMN,
                format!("column \"{c}\" of relation \"{}\" does not exist", v.name),
            ));
        }
        if cols[..k].contains(c) {
            return Some(Error::new(code::DUPLICATE_COLUMN, format!("column \"{c}\" specified more than once")));
        }
    }
    None
}

impl crate::session::Session {
    /// Whether COPY TO of `t` is a query, its row security applying to the role (DoCopy): `SELECT ..
    /// FROM ONLY t`, which a partitioned table may be too (it has no rows of its own).
    fn copy_as_query(&mut self, t: &Table) -> Result<bool> {
        Ok(t.rls && self.with_ctx(&[], |ctx| Binder::new(ctx, Vec::new()).rls_enabled(t))?)
    }

    /// What DoCopy (and, for COPY TO, BeginCopyTo before ProcessCopyOptions) refuses about a
    /// COPY's relation and column list: a missing relation, a column list naming no column
    /// or one twice, a relation COPY TO can't read.
    fn copy_relation_error(&mut self, s: &pb::CopyStmt, cols: &[String]) -> Option<Error> {
        let rv = s.relation.as_ref().filter(|_| s.query.is_none())?;
        self.ensure_txn();
        let cat = self.txn.as_ref()?.borrow().catalog();
        let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
        let rel = match cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat)) {
            Ok(Some(r)) => r,
            Ok(None) if crate::catalog::system::SysTable::lookup(schema, &rv.relname, &self.state.lookup_path(&cat)).is_some() => return None,
            Ok(None) => return Some(crate::catalog::no_such_relation(schema, &rv.relname)),
            Err(e) => return Some(e),
        };
        let refused = |kind: &str, name: &str| {
            (!s.is_from).then(|| {
                Error::new(code::WRONG_OBJECT_TYPE, format!("cannot copy from {kind} \"{name}\""))
                    .hint("Try the COPY (SELECT ...) TO variant.")
            })
        };
        let queried = match &rel {
            Relation::Table(t) if t.partkey.is_some() && !s.is_from => match self.copy_as_query(t) {
                Ok(q) => q,
                Err(e) => return Some(e),
            },
            _ => false,
        };
        match rel {
            Relation::Table(t) => target_columns(&t, cols).err().or_else(|| {
                if t.is_foreign() {
                    refused("foreign table", &t.name)
                } else if t.partkey.is_some() && !queried {
                    refused("partitioned table", &t.name)
                } else {
                    None
                }
            }),
            Relation::View(v) if v.materialized => match &v.storage {
                Some(t) => target_columns(t, cols).err(),
                None => None,
            },
            Relation::View(v) => view_column_error(&v, cols).or_else(|| refused("view", &v.name)),
            _ => None,
        }
    }
}

fn target_columns(t: &Table, cols: &[String]) -> Result<Vec<usize>> {
    if cols.is_empty() {
        return Ok(t
            .live_columns()
            .filter(|(_, c)| c.generated.is_none())
            .map(|(i, _)| i)
            .collect());
    }
    let mut out = Vec::new();
    for c in cols {
        let i = column_for_copy(t, c)?;
        if out.contains(&i) {
            return Err(Error::new(
                code::DUPLICATE_COLUMN,
                format!("column \"{c}\" specified more than once"),
            ));
        }
        out.push(i);
    }
    Ok(out)
}

/// A column named in a COPY column or FORCE_* list.
fn column_for_copy(t: &Table, c: &str) -> Result<usize> {
    let i = t.column_index(c).ok_or_else(|| {
        Error::new(
            code::UNDEFINED_COLUMN,
            format!("column \"{c}\" of relation \"{}\" does not exist", t.name),
        )
    })?;
    if t.columns[i].generated.is_some() {
        return Err(Error::new(
            code::INVALID_COLUMN_REFERENCE,
            format!("column \"{c}\" is a generated column"),
        )
        .detail("Generated columns cannot be used in COPY."));
    }
    Ok(i)
}

/// Text format escaping.
fn text_escape(s: &str, delim: char) -> String {
    let mut out = String::with_capacity(s.len());
    text_escape_into(&mut out, s, delim);
    out
}

/// An integer's text appended to `out`.
fn push_int(out: &mut String, n: i64) {
    let mut b = itoa::Buffer::new();
    out.push_str(b.format(n));
}

/// CopyAttributeOutText: `s` appended to `out`, escaped; text with nothing to escape (no
/// control character, backslash or delimiter) as it is.
fn text_escape_into(out: &mut String, s: &str, delim: char) {
    let plain = |b: &u8| *b >= 0x20 && *b != b'\\' && *b != 0x7f && (!delim.is_ascii() || *b != delim as u8);
    if delim.is_ascii() && (plain_ascii(s.as_bytes(), delim as u8) || s.as_bytes().iter().all(plain)) {
        out.push_str(s);
        return;
    }
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\v"),
            c if c == delim => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
}

/// Whether `s` is ASCII with nothing COPY's text format escapes (a control character,
/// backslash, DEL or the delimiter `delim`): eight bytes at a time. (Text that isn't, the
/// byte at a time check of `text_escape_into`.)
#[inline]
fn plain_ascii(s: &[u8], delim: u8) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    // (Whether some byte of `x` is 0, or below `n`, n <= 128: exact for the word as a whole.)
    let below = |x: u64, n: u8| x.wrapping_sub(ONES * n as u64) & !x & HIGH;
    let bad = |x: u64| (x & HIGH) | below(x, 0x20) | below(x ^ (ONES * 0x7f), 1) | below(x ^ (ONES * b'\\' as u64), 1) | below(x ^ (ONES * delim as u64), 1);
    let n = s.len();
    if n < 8 {
        return s.iter().all(|&b| (0x20..0x7f).contains(&b) && b != b'\\' && b != delim);
    }
    let word = |i: usize| u64::from_le_bytes(s[i..i + 8].try_into().unwrap());
    let mut i = 0;
    while i + 8 <= n {
        if bad(word(i)) != 0 {
            return false;
        }
        i += 8;
    }
    // (The last bytes in the word that ends with them.)
    i == n || bad(word(n - 8)) == 0
}

/// CopyAttributeOutCSV; `single`: the row's only column (where `\.` alone on its line
/// would read as the end-of-data marker).
fn csv_field(s: &str, f: &CopyFormat, force: bool, single: bool) -> String {
    let needs = force
        || s == f.null
        || s.contains(f.delimiter)
        || s.contains(f.quote)
        || s.contains('\n')
        || s.contains('\r')
        || single && s == "\\.";
    if !needs {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push(f.quote);
    for ch in s.chars() {
        if ch == f.quote || ch == f.escape {
            out.push(f.escape);
        }
        out.push(ch);
    }
    out.push(f.quote);
    out
}

/// Find the unescaped record endings. Only lines with backslashes need field decoding.
fn split_text<'a>(data: &'a str, st: &mut CopyInParsed) -> Records<'a> {
    let bytes = data.as_bytes();
    let mut out = Vec::new();
    let mut hits = memchr::memchr3_iter(b'\n', b'\r', b'\\', bytes).peekable();
    let mut start = 0;
    let mut escaped = false;
    while let Some(i) = hits.next() {
        if bytes[i] == b'\\' {
            escaped = true;
            if bytes.get(i + 1) == Some(&b'.') {
                let Some(error) = marker_error(st.eol, &bytes[i + 2..], i == start) else {
                    st.ended = true;
                    return out;
                };
                out.push((Cow::Borrowed(""), Rec::Invalid(Box::new(Error::new(code::BAD_COPY_FILE_FORMAT, error)))));
                return out;
            }
            if hits.peek() == Some(&(i + 1)) {
                hits.next();
            }
            continue;
        }
        let eol = Eol::read(st.eol, bytes[i] as char, bytes.get(i + 1) == Some(&b'\n'));
        if *st.eol.get_or_insert(eol) != eol {
            out.push((Cow::Borrowed(""), Rec::Invalid(Box::new(eol.mismatch(false)))));
            return out;
        }
        let line = &data[start..i];
        let rec = if escaped { Rec::Escaped(line) } else { Rec::Plain(line) };
        out.push((Cow::Borrowed(line), rec));
        escaped = false;
        start = i + 1;
        if eol == Eol::CrLf {
            hits.next();
            start += 1;
        }
    }
    if start < data.len() {
        let line = &data[start..];
        out.push((Cow::Borrowed(line), if escaped { Rec::Escaped(line) } else { Rec::Plain(line) }));
    }
    out
}

/// COPY checks the marker's line ending before checking for data on its left.
fn marker_error(eol: Option<Eol>, tail: &[u8], at_start: bool) -> Option<&'static str> {
    const ALONE: &str = "end-of-copy marker is not alone on its line";
    const STYLE: &str = "end-of-copy marker does not match previous newline style";
    match (eol, tail) {
        (Some(Eol::CrLf), [b'\r', b'\n', ..]) => {}
        (Some(Eol::CrLf), [b'\n', ..] | [b'\r', b'\r', ..]) => return Some(STYLE),
        (Some(Eol::CrLf), _) => return Some(ALONE),
        (Some(Eol::Lf), [b'\r', ..]) | (Some(Eol::Cr), [b'\n', ..]) => return Some(STYLE),
        (_, [b'\r' | b'\n', ..]) => {}
        _ => return Some(ALONE),
    }
    (!at_start).then_some(ALONE)
}

/// COPY escapes represent bytes in the database encoding. Consume all digits before
/// testing for a delimiter (which may itself be a hex digit). Verify the complete
/// field only after ruling out NULL and DEFAULT by their raw spelling.
fn split_text_escaped<'a>(line: &'a str, f: &CopyFormat, server: i32) -> Result<Vec<InField<'a>>> {
    use crate::types::mbconv;
    let mut fields = Vec::new();
    let mut chars = line.char_indices().peekable();
    let mut out = Vec::new();
    loop {
        let start = chars.peek().map_or(line.len(), |&(i, _)| i);
        let mut segment = start;
        out.clear();
        let end = loop {
            let Some((i, ch)) = chars.next() else { break line.len() };
            if ch == f.delimiter {
                break i;
            }
            if ch != '\\' {
                continue;
            }
            out.extend_from_slice(&mbconv::server::encode(server, &line[segment..i])?);
            segment = i + 1;
            let Some((_, next)) = chars.next() else { break line.len() };
            let b = match next {
                'n' => b'\n',
                'r' => b'\r',
                't' => b'\t',
                'b' => 8,
                'f' => 12,
                'v' => 11,
                'x' if chars.peek().is_some_and(|(_, c)| c.is_ascii_hexdigit()) => {
                    let mut v = 0;
                    for _ in 0..2 {
                        let Some(d) = chars.peek().and_then(|(_, c)| c.to_digit(16)) else { break };
                        chars.next();
                        v = v * 16 + d as u8;
                    }
                    v
                }
                '0'..='7' => {
                    let mut v = next as u8 - b'0';
                    for _ in 0..2 {
                        let Some((_, d)) = chars.next_if(|(_, c)| matches!(c, '0'..='7')) else { break };
                        v = (v << 3) | (d as u8 - b'0');
                    }
                    v
                }
                // The character after the slash starts the next literal segment.
                _ => continue,
            };
            out.push(b);
            segment = chars.peek().map_or(line.len(), |&(i, _)| i);
        };
        let raw = &line[start..end];
        let mut field = InField { value: Cow::Borrowed(raw), raw: Some(Cow::Borrowed(raw)) };
        if segment != start && !field.is_null(f) && !field.is_default(f) {
            out.extend_from_slice(&mbconv::server::encode(server, &line[segment..end])?);
            mbconv::verify(server, &out)?;
            field.value = Cow::Owned(mbconv::server::decode(server, &out)?);
        }
        fields.push(field);
        if end == line.len() {
            return Ok(fields);
        }
    }
}

/// Split CSV data (quoted fields may span lines); a quoted field left open at the end: the
/// records before it and that record's text, whose error comes after they went in
/// (CopyReadLineText finds it reading that record).
fn split_csv(data: &str, f: &CopyFormat, eol: &mut Option<Eol>) -> (Records<'static>, Option<String>) {
    let mut out = Vec::new();
    let mut fields: Vec<InField> = Vec::new();
    let mut cur = String::new();
    let mut line = String::new();
    let mut quoted = false;
    let mut in_quotes = false;
    let mut chars = data.chars().peekable();
    let finish_field = |cur: &mut String, quoted: &mut bool, fields: &mut Vec<InField>| {
        let value = std::mem::take(cur);
        let raw = if *quoted { None } else { Some(Cow::Owned(value.clone())) };
        fields.push(InField { value: Cow::Owned(value), raw });
        *quoted = false;
    };
    while let Some(ch) = chars.next() {
        if in_quotes {
            line.push(ch);
            // An escape before a quote or another escape stands for that character
            // (CopyReadAttributesCSV).
            if ch == f.escape && chars.peek().is_some_and(|&n| n == f.quote || n == f.escape) {
                let q = chars.next().unwrap();
                line.push(q);
                cur.push(q);
            } else if ch == f.quote {
                if f.escape == f.quote && chars.peek() == Some(&f.quote) {
                    line.push(chars.next().unwrap());
                    cur.push(f.quote);
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
            continue;
        }
        // (CSV data has no end-of-copy marker: `\.` is a value.)
        match ch {
            c if c == f.quote => {
                line.push(c);
                in_quotes = true;
                quoted = true;
            }
            c if c == f.delimiter => {
                line.push(c);
                finish_field(&mut cur, &mut quoted, &mut fields);
            }
            '\n' | '\r' => {
                let ending = Eol::read(*eol, ch, chars.peek() == Some(&'\n'));
                if *eol.get_or_insert(ending) != ending {
                    out.push((Cow::Owned(line), Rec::Invalid(Box::new(ending.mismatch(true)))));
                    return (out, None);
                }
                if ending == Eol::CrLf {
                    chars.next();
                }
                finish_field(&mut cur, &mut quoted, &mut fields);
                out.push((Cow::Owned(std::mem::take(&mut line)), Rec::Fields(std::mem::take(&mut fields))));
            }
            c => {
                line.push(c);
                cur.push(c);
            }
        }
    }
    if in_quotes {
        return (out, Some(line));
    }
    if !cur.is_empty() || !fields.is_empty() || quoted {
        finish_field(&mut cur, &mut quoted, &mut fields);
        out.push((Cow::Owned(line), Rec::Fields(fields)));
    }
    (out, None)
}

/// COPY TO in binary format: the signature, flags and extension area, then each row as a
/// field count and length-prefixed fields (typsend), then the trailer.
/// COPY TO's data, a CopyData message (a line) at a time: the header, each row's, the binary
/// trailer; text in the target encoding (CopyToTextLikeOneRow, CopySendEndOfRow).
struct CopyLines<'a> {
    format: &'a CopyFormat,
    cols: &'a [crate::sql::plan::OutCol],
    fmt: crate::types::text::FormatCtx,
    enc: i32,
    /// The binary signature, not sent yet: it goes out with the first row (or the trailer).
    signature: Option<Vec<u8>>,
}

impl<'a> CopyLines<'a> {
    fn new(
        format: &'a CopyFormat,
        cols: &'a [crate::sql::plan::OutCol],
        fmt: crate::types::text::FormatCtx,
        enc: i32,
    ) -> Result<Self> {
        let mut signature = None;
        if format.binary {
            for c in cols {
                if !crate::types::binary::supports_binary(&c.ty) {
                    return Err(Error::new(
                        code::UNDEFINED_FUNCTION,
                        format!("no binary output function available for type {}", c.ty.display()),
                    ));
                }
            }
            let mut head = b"PGCOPY\n\xff\r\n\0".to_vec();
            head.extend_from_slice(&0i32.to_be_bytes());
            head.extend_from_slice(&0i32.to_be_bytes());
            signature = Some(head);
        }
        Ok(CopyLines { format, cols, fmt, enc, signature })
    }

    /// Text in the target encoding.
    fn encoded(&self, line: String) -> Result<Vec<u8>> {
        use crate::types::mbconv;
        if (self.enc, self.fmt.server_encoding) == (mbconv::UTF8, mbconv::UTF8) {
            return Ok(line.into_bytes());
        }
        Ok(mbconv::server::to_client(&line, self.enc, self.fmt.server_encoding)?.into_owned())
    }

    /// The HEADER line (text and CSV).
    fn header(&self) -> Result<Option<Vec<u8>>> {
        let f = self.format;
        if !f.header || f.binary {
            return Ok(None);
        }
        let single = self.cols.len() == 1;
        let line: Vec<String> = self
            .cols
            .iter()
            .map(|c| if f.csv { csv_field(&c.name, f, false, single) } else { text_escape(&c.name, f.delimiter) })
            .collect();
        self.encoded(format!("{}\n", line.join(&f.delimiter.to_string()))).map(Some)
    }

    fn row(&mut self, r: &[Value]) -> Result<Vec<u8>> {
        use bytes::BufMut;
        let f = self.format;
        if f.binary {
            let mut b = bytes::BytesMut::new();
            if let Some(h) = self.signature.take() {
                b.put_slice(&h);
            }
            b.put_i16(r.len() as i16);
            for (v, c) in r.iter().zip(self.cols) {
                if v.is_null() {
                    b.put_i32(-1);
                    continue;
                }
                let at = b.len();
                b.put_i32(0);
                crate::types::binary::encode(v, &c.ty, &self.fmt, &mut b)?;
                let n = (b.len() - at - 4) as i32;
                b[at..at + 4].copy_from_slice(&n.to_be_bytes());
            }
            return Ok(b.to_vec());
        }
        let single = self.cols.len() == 1;
        let mut line = String::with_capacity(64);
        for (i, (v, c)) in r.iter().zip(self.cols).enumerate() {
            if i > 0 {
                line.push(f.delimiter);
            }
            // (Integers, floats and plain text written straight into the line: no escapes in
            // their text, none needed in most text; but a delimiter their text can hold.)
            let numeric_ok = !f.csv && !matches!(f.delimiter, '-' | '+' | 'I' | 'N');
            match (v, &c.ty) {
                (Value::Null, _) => line.push_str(&f.null),
                (Value::Int4(n), DataType::Int4) if numeric_ok => push_int(&mut line, *n as i64),
                (Value::Int8(n), DataType::Int8) if numeric_ok => push_int(&mut line, *n),
                (Value::Int2(n), DataType::Int2) if numeric_ok => push_int(&mut line, *n as i64),
                (Value::Float8(x), DataType::Float8) if numeric_ok => {
                    crate::types::text::push_float8(&mut line, *x, self.fmt.extra_float_digits)
                }
                (Value::Text(s), DataType::Text | DataType::Varchar(_)) if !f.csv => {
                    text_escape_into(&mut line, s, f.delimiter)
                }
                (v, _) => {
                    let s = format_value(v, &c.ty, &self.fmt);
                    if f.csv {
                        let force = f.force_quote_all || f.force_quote.contains(&c.name);
                        line.push_str(&csv_field(&s, f, force, single));
                    } else {
                        text_escape_into(&mut line, &s, f.delimiter);
                    }
                }
            }
        }
        line.push('\n');
        self.encoded(line)
    }

    /// `row`'s text line formatted from a row's stored bytes (`storage::row`), when its values
    /// are the columns in order and each is NULL, an integer, a float8 or a string of a text
    /// or varchar column: written from the stored value as `row` writes the decoded one. None:
    /// some value isn't (the caller formats the decoded row).
    fn row_stored(&self, stored: &[u8]) -> Result<Option<Vec<u8>>> {
        use crate::storage::row::StoredValue as V;
        let f = self.format;
        if f.binary || f.csv || (self.enc, self.fmt.server_encoding) != (crate::types::mbconv::UTF8, crate::types::mbconv::UTF8) {
            return Ok(None);
        }
        let data = crate::exec::scan::row_data(stored)?;
        let mut pos = 0;
        if crate::storage::sst::get_varint(data, &mut pos)? as usize != self.cols.len() {
            return Ok(None);
        }
        let numeric_ok = !matches!(f.delimiter, '-' | '+' | 'I' | 'N');
        let mut dbuf = [0u8; 4];
        let delim = f.delimiter.encode_utf8(&mut dbuf).as_bytes();
        // (Text of ASCII alone with nothing to escape goes in as its bytes, `plain_ascii`; a
        // delimiter that isn't ASCII, which no such text holds, checked as a backslash.)
        let dbyte = if f.delimiter.is_ascii() { f.delimiter as u8 } else { b'\\' };
        let mut line: Vec<u8> = Vec::with_capacity(64);
        for (i, c) in self.cols.iter().enumerate() {
            if i > 0 {
                line.extend_from_slice(delim);
            }
            match (crate::storage::row::read_stored(data, &mut pos)?, &c.ty) {
                (V::Null, _) => line.extend_from_slice(f.null.as_bytes()),
                (V::Int(n), DataType::Int2 | DataType::Int4 | DataType::Int8) if numeric_ok => {
                    line.extend_from_slice(itoa::Buffer::new().format(n).as_bytes())
                }
                (V::Float8(x), DataType::Float8) if numeric_ok => crate::types::text::push_float8_bytes(&mut line, x, self.fmt.extra_float_digits),
                (V::Text(s), DataType::Text | DataType::Varchar(_)) if plain_ascii(s, dbyte) => line.extend_from_slice(s),
                (V::Text(s), DataType::Text | DataType::Varchar(_)) => match std::str::from_utf8(s) {
                    Ok(s) => {
                        let mut t = String::with_capacity(s.len() + 8);
                        text_escape_into(&mut t, s, f.delimiter);
                        line.extend_from_slice(t.as_bytes());
                    }
                    Err(_) => return Ok(None),
                },
                _ => return Ok(None),
            }
        }
        line.push(b'\n');
        Ok(Some(line))
    }

    /// The binary trailer (with the signature, when no row carried it).
    fn trailer(&mut self) -> Option<Vec<u8>> {
        if !self.format.binary {
            return None;
        }
        let mut tail = self.signature.take().unwrap_or_default();
        tail.extend_from_slice(&(-1i16).to_be_bytes());
        Some(tail)
    }
}

/// Where COPY TO's data goes: the client, as it is made; a server file; or a list.
enum CopyDest<'a> {
    Client(&'a mut dyn super::RowSink),
    File(String, std::io::BufWriter<std::fs::File>),
    Program(crate::server_programs::Pipe),
    Collect(Vec<Vec<u8>>),
}

impl CopyDest<'_> {
    fn put(&mut self, d: Vec<u8>) -> Result<()> {
        use std::io::Write;
        match self {
            CopyDest::Client(k) => k.copy_data(&d),
            CopyDest::File(name, w) => w.write_all(&d).map_err(|e| {
                crate::server_files::file_error(&e, &format!("could not write to COPY file \"{name}\""))
            }),
            CopyDest::Program(p) => p.write(&d),
            CopyDest::Collect(v) => {
                v.push(d);
                Ok(())
            }
        }
    }

    /// The data is complete: CopyDone, or the file flushed.
    fn end(&mut self) -> Result<()> {
        use std::io::Write;
        match self {
            CopyDest::Client(k) => k.copy_end(),
            CopyDest::File(name, w) => w.flush().map_err(|e| {
                crate::server_files::file_error(&e, &format!("could not write to COPY file \"{name}\""))
            }),
            // EndCopyTo: ClosePipeToProgram.
            CopyDest::Program(p) => p.close(),
            CopyDest::Collect(_) => Ok(()),
        }
    }

    fn collected(self) -> Vec<Vec<u8>> {
        match self {
            CopyDest::Collect(v) => v,
            _ => Vec::new(),
        }
    }
}

/// COPY FROM in binary format: each tuple's fields through the columns' typreceive. Reads
/// the header (once) and the complete tuples at the start of `data` (when not `last`, an
/// incomplete one waits for more data) into `out` (those before a tuple that fails stay
/// there: NextCopyFrom read them first); returns the bytes taken and whether the trailer
/// came.
fn binary_copy_in(
    data: &[u8],
    c: &CopyIn,
    fmt: &crate::types::text::FormatCtx,
    st: &mut CopyInParsed,
    last: bool,
    out: &mut Vec<Vec<Expr>>,
) -> Result<(usize, bool)> {
    let t = &c.table;
    let bad = |m: &str| Error::new(code::BAD_COPY_FILE_FORMAT, m.to_string());
    let take = |p: &mut usize, n: usize| -> Option<&[u8]> {
        let s = data.get(*p..*p + n)?;
        *p += n;
        Some(s)
    };
    let i32_at = |s: &[u8]| i32::from_be_bytes([s[0], s[1], s[2], s[3]]);
    let mut p = 0;
    if !st.header {
        const SIG: &[u8] = b"PGCOPY\n\xff\r\n\0";
        // (Each part of the header is checked once it is all there.)
        let have = |n: usize| last || data.len() >= n;
        if !have(SIG.len()) {
            return Ok((0, false));
        }
        if data.len() < SIG.len() || &data[..SIG.len()] != SIG {
            return Err(bad("COPY file signature not recognized"));
        }
        p = SIG.len();
        if !have(p + 4) {
            return Ok((0, false));
        }
        let flags = take(&mut p, 4)
            .map(i32_at)
            .ok_or_else(|| bad("invalid COPY file header (missing flags)"))?;
        if flags & (1 << 16) != 0 {
            return Err(bad("invalid COPY file header (WITH OIDS)"));
        }
        if (flags & !(1 << 16)) >> 16 != 0 {
            return Err(bad("unrecognized critical flags in COPY file header"));
        }
        if !have(p + 4) {
            return Ok((0, false));
        }
        let ext = take(&mut p, 4)
            .map(i32_at)
            .ok_or_else(|| bad("invalid COPY file header (missing length)"))?;
        if ext >= 0 && !have(p + ext as usize) {
            return Ok((0, false));
        }
        if ext < 0 {
            return Err(bad("invalid COPY file header (missing length)"));
        }
        if take(&mut p, ext as usize).is_none() {
            return Err(bad("invalid COPY file header (wrong length)"));
        }
        st.header = true;
    }
    let mut ended = false;
    let mut done = p;
    loop {
        let line = st.records + out.len() + 1;
        let ctx_line = || format!("COPY {}, line {line}", t.name);
        let Some(n) = take(&mut p, 2).map(|s| i16::from_be_bytes([s[0], s[1]])) else {
            // EOF without a trailer is accepted.
            if last {
                done = data.len();
            }
            break;
        };
        // (The trailer: whatever follows it is an error, `parse_copy_data`.)
        if n == -1 {
            ended = true;
            done = p;
            break;
        }
        if n as usize != c.ncols {
            return Err(bad(&format!(
                "row field count is {n}, expected {}",
                c.ncols
            ))
            .context(ctx_line()));
        }
        let mut row = Vec::with_capacity(c.ncols);
        let mut incomplete = false;
        for &col in &c.target {
            let colname = &t.columns[col].name;
            let ty = &t.columns[col].ty;
            // (CopyReadBinaryAttribute's errors, its size's and data's too, name the column.)
            let ctx_col = || format!("COPY {}, line {line}, column {colname}", t.name);
            let Some(len) = take(&mut p, 4).map(i32_at) else {
                if !last {
                    incomplete = true;
                    break;
                }
                return Err(bad("unexpected EOF in COPY data").routine_at("CopyReadBinaryAttribute", 2021).context(ctx_col()));
            };
            if len == -1 {
                row.push(Expr::Const(Value::Null, ty.clone()));
                continue;
            }
            if len < 0 {
                return Err(bad("invalid field size").routine_at("CopyReadBinaryAttribute", 2030).context(ctx_col()));
            }
            let Some(bytes) = take(&mut p, len as usize) else {
                if !last {
                    incomplete = true;
                    break;
                }
                return Err(bad("unexpected EOF in COPY data").routine_at("CopyReadBinaryAttribute", 2040).context(ctx_col()));
            };
            // (A field is received as it is read, CopyReadBinaryAttribute: its error comes
            // before the rest of the tuple has.)
            let v = crate::types::binary::decode(bytes, ty, fmt).map_err(|e| e.context(ctx_col()))?;
            row.push(Expr::Const(v, ty.clone()));
        }
        if incomplete {
            break;
        }
        out.push(row);
        done = p;
    }
    Ok((done, ended))
}

#[cfg(test)]
mod tests {
    /// `plain_ascii` is the byte at a time check, for every length to 40 and bytes from the
    /// ones it looks for.
    #[test]
    fn plain_ascii_is_the_byte_check() {
        let pool = [b'a', b'Z', b' ', b'~', b'\\', b'\t', 0x1f, 0x7f, 0x80, 0xc3, 0xff, b',', b'|', 0];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for n in 0..40 {
            for _ in 0..400 {
                let s: Vec<u8> = (0..n)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        // (Mostly plain, so the words before a bad byte are checked too.)
                        if seed.is_multiple_of(8) { pool[(seed >> 8) as usize % pool.len()] } else { b'a' + (seed >> 16) as u8 % 26 }
                    })
                    .collect();
                for delim in *b"\t,|" {
                    let want = s.iter().all(|&b| (0x20..0x7f).contains(&b) && b != b'\\' && b != delim);
                    assert_eq!(super::plain_ascii(&s, delim), want, "{s:?} {delim}");
                }
            }
        }
    }
}

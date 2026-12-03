//! roll-access's audit log as a chain of this crate's kind (docs/permissions.md, "Tamper
//! evidence"): its rows' canonical form, and an export's rows read for a walk. Here rather than in
//! roll-access so `roll mcp audit verify --file` checks an export with the same code as the
//! server, without the server in the CLI.

use crate::{Keys, Linked, Walk, link_bytes, put, put_opt};
use serde_json::Value;

/// The chain's name: what its digests sign as their `project`.
pub const CHAIN: &str = "access";
/// A digest row's `source`: no request writes it.
pub const DIGEST_SOURCE: &str = "audit";
const LABEL: &str = "roll-access:audit:v1";

/// One row as the chain hashes it: every field the API shows (roll-access's `AuditEvent`), as
/// stored.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    pub id: &'a str,
    pub at: i64,
    pub grant_id: Option<&'a str>,
    pub grant_name: Option<&'a str>,
    pub source: &'a str,
    pub tool: Option<&'a str>,
    pub method: &'a str,
    pub route: &'a str,
    pub product: Option<&'a str>,
    pub action: Option<&'a str>,
    pub resource: Option<&'a str>,
    pub decision: &'a str,
    pub approval: Option<&'a str>,
    pub status: i64,
    pub args: Option<&'a Value>,
    pub ip: Option<&'a str>,
    pub duration_ms: i64,
    pub client: Option<&'a str>,
    pub user: Option<&'a str>,
    pub connection: Option<&'a str>,
    /// Which rule decided, as JSON.
    pub rule: Option<&'a Value>,
}

/// JSON as one text whatever order its objects were built or parsed in: keys sorted at every
/// level, so a row's `args` and `rule` hash the same from the writer, the database and an export.
pub fn canon_json(v: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(&m[k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            scalar => out.push_str(&scalar.to_string()),
        }
    }
    let mut out = String::new();
    write(v, &mut out);
    out
}

/// Text as the row holds it: Postgres refuses a NUL, so roll-access's writer drops them.
fn clean(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\0') { s.replace('\0', "").into() } else { s.into() }
}

/// JSON a row may hold, as hashed: `null` is none.
fn json(v: Option<&Value>) -> Option<String> {
    v.filter(|v| !v.is_null()).map(canon_json)
}

/// The bytes a row's hash covers: every field, as stored, each length-prefixed ([`put`]), under
/// the label `roll-access:audit:v1`, so neither chain's rows pass as the other's.
pub fn canonical(r: &Row<'_>, seq: i64, digest: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    let s = |out: &mut Vec<u8>, v: &str| put(out, &clean(v));
    let o = |out: &mut Vec<u8>, v: Option<&str>| put_opt(out, v.map(clean).as_deref());
    put(&mut out, LABEL);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&r.at.to_be_bytes());
    s(&mut out, r.id);
    o(&mut out, r.grant_id);
    o(&mut out, r.grant_name);
    s(&mut out, r.source);
    o(&mut out, r.tool);
    s(&mut out, r.method);
    s(&mut out, r.route);
    o(&mut out, r.product);
    o(&mut out, r.action);
    o(&mut out, r.resource);
    s(&mut out, r.decision);
    o(&mut out, r.approval);
    out.extend_from_slice(&r.status.to_be_bytes());
    put_opt(&mut out, json(r.args).as_deref());
    o(&mut out, r.ip);
    out.extend_from_slice(&r.duration_ms.to_be_bytes());
    o(&mut out, r.client);
    o(&mut out, r.user);
    o(&mut out, r.connection);
    put_opt(&mut out, json(r.rule).as_deref());
    put_opt(&mut out, digest);
    out
}

/// Walk one row: `false` once the walk is broken.
pub fn push(walk: &mut Walk<'_>, r: &Row<'_>, seq: Option<i64>, hash: Option<&str>, digest: Option<&str>, keys: &Keys) -> bool {
    let linked = Linked { seq, hash, is_digest: r.source == DIGEST_SOURCE, digest };
    walk.push_linked(linked, |prev| link_bytes(prev, &canonical(r, seq.unwrap_or(0), digest)), keys)
}

/// After a walk to the head: rows gone from the end (the head still counts them), or a chain that
/// doesn't end in the head's hash.
pub fn check_head(walk: &mut Walk<'_>, seq: i64, hash: &str) {
    let walked = walk.v.head.unwrap_or(0);
    if walked < seq {
        walk.broken(Some(walked + 1), "truncated", format!("rows #{}–#{seq} are missing from the end", walked + 1));
    } else if walked == seq && walk.last_hash() != Some(hash) {
        walk.broken(Some(seq), "rewritten", format!("the log through #{seq} isn't the one roll wrote"));
    }
}

/// Every field an export's row has: [`ExportRow::from_export`] refuses a row with any other.
const FIELDS: &[&str] = &[
    "id", "at", "grant_id", "grant_name", "source", "tool", "method", "route", "product", "action", "resource", "decision", "approval", "status", "args", "ip", "duration_ms", "client", "user", "connection", "rule", "seq",
    "hash", "digest", "actor_handle", "resource_handle",
];

/// One line of an export (`GET /v1/access/audit?format=jsonl`), for checking offline.
#[derive(Clone, Debug)]
pub struct ExportRow(serde_json::Map<String, Value>);

impl ExportRow {
    /// A field this version doesn't know is refused, never hashed without it: a newer roll may
    /// hash it, and leaving it out would call an honest row `edited`.
    pub fn from_export(line: &str) -> Result<ExportRow, String> {
        let Value::Object(o) = serde_json::from_str(line).map_err(|e| format!("not an audit row: {e}"))? else { return Err("not an audit row".into()) };
        if let Some(k) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("it has a field this roll doesn't know (`{k}`): the export is from a newer roll, so verify it with an up-to-date roll"));
        }
        let row = ExportRow(o);
        row.row()?;
        Ok(row)
    }

    fn str(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(Value::as_str)
    }

    fn int(&self, k: &str) -> Option<i64> {
        self.0.get(k).and_then(Value::as_i64)
    }

    pub fn seq(&self) -> Option<i64> {
        self.int("seq")
    }

    pub fn digest(&self) -> Option<&str> {
        self.str("digest")
    }

    /// The row as the chain hashes it.
    pub fn row(&self) -> Result<Row<'_>, String> {
        let need = |k: &str| self.str(k).ok_or_else(|| format!("not an audit row: no `{k}`"));
        let num = |k: &str| self.int(k).ok_or_else(|| format!("not an audit row: no `{k}`"));
        Ok(Row {
            id: need("id")?,
            at: num("at")?,
            grant_id: self.str("grant_id"),
            grant_name: self.str("grant_name"),
            source: need("source")?,
            tool: self.str("tool"),
            method: need("method")?,
            route: need("route")?,
            product: self.str("product"),
            action: self.str("action"),
            resource: self.str("resource"),
            decision: need("decision")?,
            approval: self.str("approval"),
            status: num("status")?,
            args: self.0.get("args"),
            ip: self.str("ip"),
            duration_ms: num("duration_ms")?,
            client: self.str("client"),
            user: self.str("user"),
            connection: self.str("connection"),
            rule: self.0.get("rule"),
        })
    }

    /// Walk it: `false` once the walk is broken.
    pub fn push(&self, walk: &mut Walk<'_>, keys: &Keys) -> bool {
        match self.row() {
            Ok(r) => push(walk, &r, self.seq(), self.str("hash"), self.digest(), keys),
            Err(_) => false,
        }
    }
}

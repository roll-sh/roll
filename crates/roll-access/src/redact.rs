//! What the audit log and approvals keep of a request: secrets replaced, long strings cut
//! (docs/permissions.md, "Audit").

use crate::catalog::Row;
use roll_auth::scope::Action;
use serde_json::{Map, Value};

pub const REDACTED: &str = "[redacted]";
/// Strings kept at most, in bytes.
const MAX_STRING: usize = 2048;
/// Nesting kept at most.
const MAX_DEPTH: usize = 8;
/// Array items and object fields kept at most.
const MAX_ITEMS: usize = 100;

/// A field name that holds a secret: one rule for the audit log and both MCP servers' argument
/// errors ([`roll_auth::credentials::secret_name`]).
pub use roll_auth::credentials::secret_name;

/// `v`, a call to `product`, with secrets replaced and long strings cut.
pub fn value(v: &Value, product: &str) -> Value {
    walk(v, 0, product, &[], Named::Hidden)
}

/// What becomes of a body field a row names ([`Row::redacts_body`]).
#[derive(Clone, Copy)]
enum Named {
    /// Only its length (the access audit, and an approval leaving roll).
    Hidden,
    /// Whole, never cut: the approval, for the person deciding in the dashboard.
    Whole,
}

/// As [`value`], with each field named in `hidden` (a row's [`Row::redacts_body`]) kept only as
/// its length: what the access audit keeps of a call.
pub fn value_hiding(v: &Value, product: &str, hidden: &[&str]) -> Value {
    walk(v, 0, product, hidden, Named::Hidden)
}

/// Bytes of an object's key kept where only its keys and lengths are.
const MAX_KEY: usize = 64;

/// `[redacted, N bytes]`: a field kept only as its length. An object (an upstream call's
/// `arguments`) is kept as its keys, each with its value's length.
fn length_of(x: &Value) -> Value {
    if let Value::Object(o) = x {
        let mut out: Map<String, Value> = o.iter().take(MAX_ITEMS).map(|(k, v)| (cut_key(k), length_of_value(v))).collect();
        if o.len() > MAX_ITEMS {
            out.insert(END.into(), more(o.len()));
        }
        return Value::Object(out);
    }
    length_of_value(x)
}

/// The key that stands for an object's fields past [`MAX_ITEMS`].
const END: &str = "…";

/// What stands for a list's or an object's end past [`MAX_ITEMS`], so nobody takes what's kept for all.
fn more(all: usize) -> Value {
    Value::String(format!("… ({} more)", all - MAX_ITEMS))
}

/// Whether `v` is that end, kept as it is when a kept value is walked again ([`outward`]).
fn is_more(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.starts_with("… (") && s.ends_with(" more)"))
}

fn cut_key(k: &str) -> String {
    cut(k, MAX_KEY)
}

fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// A name of the row's own product ([`Row::names_own`]) is kept to this many bytes: more than any
/// that exists has.
const MAX_NAMED: usize = 200;

/// What a request is about, as the log keeps it: a name a body gave can be as long as the body.
pub(crate) fn resource(row: Option<&Row>, r: String) -> String {
    if r.len() > MAX_NAMED && row.is_some_and(Row::names_own) { cut(&r, MAX_NAMED) } else { r }
}

fn length_of_value(x: &Value) -> Value {
    let n = match x {
        Value::String(s) => s.len(),
        other => other.to_string().len(),
    };
    Value::String(format!("[redacted, {n} bytes]"))
}

fn walk(v: &Value, depth: usize, product: &str, named: &[&str], mode: Named) -> Value {
    if depth > MAX_DEPTH {
        return Value::String("…".into());
    }
    match v {
        Value::String(s) if s.len() > MAX_STRING => {
            let mut end = MAX_STRING;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            Value::String(format!("{}… ({} bytes)", &s[..end], s.len()))
        }
        Value::Array(a) => {
            let all = a.len() <= MAX_ITEMS || a.len() == MAX_ITEMS + 1 && a.last().is_some_and(is_more);
            let kept = a.iter().take(if all { a.len() } else { MAX_ITEMS }).map(|x| walk(x, depth + 1, product, named, mode));
            Value::Array(kept.chain((!all).then(|| more(a.len()))).collect())
        }
        Value::Object(o) => {
            let mut out = Map::new();
            let all = o.len() <= MAX_ITEMS || o.len() == MAX_ITEMS + 1 && o.get(END).is_some_and(is_more);
            for (k, x) in o.iter().take(if all { o.len() } else { MAX_ITEMS }) {
                // A browser step that types (`{"type": [selector, text]}`: previews' states and runs)
                // can type a password; a `type` that's a word stays.
                let typing = k == "type" && x.is_array();
                let kept = if (secret_name(k, product) || typing) && !x.is_null() {
                    Value::String(REDACTED.into())
                } else if named.contains(&k.as_str()) && !x.is_null() {
                    match mode {
                        Named::Hidden => length_of(x),
                        Named::Whole => x.clone(),
                    }
                } else {
                    walk(x, depth + 1, product, named, mode)
                };
                out.insert(k.clone(), kept);
            }
            if !all {
                out.insert(END.into(), more(o.len()));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// A request body as an approval keeps it: JSON redacted, anything else only its size. The row's
/// [`Row::redacts_body`] fields stay whole for the person deciding in the dashboard; wherever the
/// approval leaves roll they're [`outward`].
pub fn body(row: &Row, body: &[u8]) -> Value {
    if body.is_empty() {
        return Value::Null;
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => walk(&v, 0, row.product, row.redacts_body, Named::Whole),
        Err(_) => serde_json::json!({ "bytes": body.len() }),
    }
}

/// An approval's arguments as they leave roll (a chat card): its route's [`Row::redacts_body`]
/// fields only as their length.
pub fn outward(method: &str, route: &str, path: &str, args: &mut Value) {
    let Some(found) = crate::catalog::find(method, route, path) else { return };
    if !found.row.redacts_body.is_empty() {
        *args = value_hiding(args, found.row.product, found.row.redacts_body);
    }
}

/// Whether arguments as they leave roll ([`outward`]) say less than the request does: a length,
/// `[redacted]`, something cut, a list or an object that may have lost its end ([`MAX_ITEMS`]), or a
/// body that isn't JSON (its size alone).
pub(crate) fn is_partial(v: &Value) -> bool {
    let size = v.as_object().is_some_and(|o| o.len() == 1 && o.get("bytes").is_some_and(Value::is_number));
    size || lost(v)
}

fn lost(v: &Value) -> bool {
    let cut = |s: &str| s.contains('…') || s == REDACTED || s.starts_with("[redacted, ");
    match v {
        Value::String(s) => cut(s) || s.contains(":redacted@"),
        Value::Array(a) => a.len() >= MAX_ITEMS || a.iter().any(lost),
        Value::Object(o) => o.len() >= MAX_ITEMS || o.iter().any(|(k, x)| cut(k) || lost(x)),
        _ => false,
    }
}

/// What a chat card has room for of a request's arguments, as Slack counts them.
const CARD_ARGS: usize = 1500;

/// What it has room for of the request in all: Slack and Discord cut its detail at 3000. The rest is
/// for the link and who approved so far.
const CARD_ALL: usize = 2400;

/// Whether arguments fit on a card whole, beside the `rest` it shows of the request: Slack writes `&`,
/// `<`, `>` and a backtick longer.
pub(crate) fn fits_a_card(v: &Value, rest: &[&str]) -> bool {
    let room = |s: &str| s.chars().map(|c| if matches!(c, '&' | '<' | '>' | '`') { 5 } else { 1 }).sum::<usize>();
    let args = room(&serde_json::to_string_pretty(v).unwrap_or_default());
    args <= CARD_ARGS && args + rest.iter().map(|s| room(s)).sum::<usize>() <= CARD_ALL
}

/// Whether a request's path holds names only, so a card can show it: no value a caller put in it.
pub(crate) fn path_of_names(path: &str) -> bool {
    let name = |p: &str| p.len() <= 128 && p.contains(|c: char| c.is_ascii_alphabetic()) && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'$')) && roll_auth::credentials::kind_in(p).is_none();
    path.split('/').all(|p| p.is_empty() || name(p) || p.len() < 10 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// One line for the person deciding: "delete postgres prj_x (DELETE /v1/projects/{id}, tool postgres_delete_project)".
pub fn summary(row: &Row, action: Action, method: &str, resource: Option<&str>, tool: Option<&str>) -> String {
    let what = resource.map_or_else(|| row.product.to_string(), |r| format!("{} {r}", row.product));
    let via = tool.map(|t| format!(", tool {t}")).unwrap_or_default();
    format!("{action} {what} ({method} {}{via})", row.route)
}

/// A credential hidden: a URL keeps everything but its password (`postgres://roll:[redacted]@host`).
pub(crate) fn hide(x: &Value) -> Value {
    match x {
        Value::String(s) => match url::Url::parse(s) {
            Ok(mut u) if u.password().is_some() => match u.set_password(Some("redacted")) {
                Ok(()) => Value::String(u.to_string()),
                Err(()) => Value::String(REDACTED.into()),
            },
            _ => Value::String(REDACTED.into()),
        },
        Value::Array(a) => Value::Array(a.iter().map(hide).collect()),
        Value::Null => Value::Null,
        _ => Value::String(REDACTED.into()),
    }
}

/// What a bot's turn's grant sees for a credential in an answer (crate::turns): the whole value,
/// whatever it may reveal. `apps_link` lends it to a service in process.
pub const HELD: &str = "<held by roll: use apps_link>";

/// Replace the named fields wherever they are in an answer with [`HELD`], whole (a URL too: its
/// host is no business of a bot's either).
pub fn held(v: &mut Value, names: &[&str]) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if names.contains(&k.as_str()) && !x.is_null() {
                    *x = Value::String(HELD.into());
                } else {
                    held(x, names);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| held(x, names)),
        _ => {}
    }
}

/// Replace the named fields wherever they are in an answer (credentials a grant may not see).
pub fn fields(v: &mut Value, names: &[&str]) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if names.contains(&k.as_str()) && !x.is_null() {
                    *x = hide(x);
                } else {
                    fields(x, names);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| fields(x, names)),
        _ => {}
    }
}

/// Whether [`fields`] would find the field `name` somewhere in `v`.
pub(crate) fn holds(v: &Value, name: &str) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, x)| (k == name && !x.is_null()) || holds(x, name)),
        Value::Array(a) => a.iter().any(|x| holds(x, name)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Secrets go, ids stay, long strings are cut.
    #[test]
    fn keeps_what_matters() {
        let v = value(&serde_json::json!({
            "name": "db", "password": "hunter2", "api_key": "k", "routing_key": "rk", "nested": [{ "token": "t", "sql": "x".repeat(5000) }]
        }), "queues");
        assert_eq!(v["name"], "db");
        assert_eq!(v["password"], REDACTED);
        assert_eq!(v["api_key"], REDACTED);
        assert_eq!(v["routing_key"], "rk", "AMQP's, in roll queues");
        // Anywhere else a routing key is a credential: PagerDuty's, on an apps notification.
        assert_eq!(value(&serde_json::json!({ "kind": "pagerduty", "routing_key": "R0" }), "apps")["routing_key"], REDACTED);
        assert_eq!(v["nested"][0]["token"], REDACTED);
        assert!(v["nested"][0]["sql"].as_str().unwrap().len() < 2200);
        // A browser step that types (a preview's states and runs) keeps neither selector nor text;
        // a `type` that's a word stays.
        let steps = value(&serde_json::json!({ "steps": [{ "click": "#login" }, { "type": ["#password", "hunter2"] }], "type": "personal" }), "previews");
        assert_eq!((&steps["steps"][1]["type"], &steps["steps"][0]["click"], &steps["type"]), (&serde_json::json!(REDACTED), &serde_json::json!("#login"), &serde_json::json!("personal")));
        let mut a = serde_json::json!({ "id": "c1", "password": "p", "branches": [{ "password": "q", "connection_uri": "postgres://roll:pw@h:5432/main" }] });
        fields(&mut a, &["password", "connection_uri"]);
        assert_eq!(
            a,
            serde_json::json!({ "id": "c1", "password": REDACTED, "branches": [{ "password": REDACTED, "connection_uri": "postgres://roll:redacted@h:5432/main" }] })
        );
    }

    /// What a long list or a large object lost is said in its place, and stays so when it's walked again.
    #[test]
    fn what_a_long_list_lost_is_said() {
        let sent = serde_json::json!({ "ids": (0..137).collect::<Vec<_>>(), "all": (0..100).collect::<Vec<_>>(), "map": (0..101).map(|i| (format!("k{i:03}"), i.into())).collect::<Map<_, _>>() });
        let kept = value(&sent, "search");
        assert_eq!((kept["ids"].as_array().unwrap().len(), &kept["ids"][100], &kept["map"][END]), (101, &"… (37 more)".into(), &"… (1 more)".into()));
        assert_eq!(kept["all"], sent["all"]);
        assert_eq!(value(&kept, "search"), kept);
        assert!(is_partial(&kept));
    }

    /// A row's body field that can hold a value (apps' saved `query`, Redis' `command`): the audit and an approval
    /// leaving roll keep its length, the approval itself keeps it whole for the person deciding.
    #[test]
    fn a_rows_body_field_is_kept_only_as_its_length_outside_the_approval() {
        let route = "/v1/apps/services/{id}/environments/{env}/template/queries";
        let row = crate::catalog::rows().iter().find(|r| r.method == "POST" && r.route == route).unwrap();
        let text = format!("SELECT * FROM t WHERE k = 'sk_live_1' {}", "x".repeat(3000));
        let sent = serde_json::json!({ "name": "keys", "query": text });
        let mut kept = body(row, sent.to_string().as_bytes());
        assert_eq!((&kept["query"], &kept["name"]), (&sent["query"], &sent["name"]), "whole, never cut, for the approver");
        let hidden = serde_json::json!(format!("[redacted, {} bytes]", text.len()));
        assert_eq!(value_hiding(&sent, row.product, row.redacts_body)["query"], hidden);
        outward("POST", route, "/v1/apps/services/svc_1/environments/production/template/queries", &mut kept);
        assert_eq!((&kept["query"], &kept["name"]), (&hidden, &sent["name"]));
        // Postgres' SQL and NoSQL's CQL the same way: whole for the approver, a length elsewhere.
        for (route, path, field) in [("/v1/endpoints/{id}/query", "/v1/endpoints/ep_1/query", "sql"), ("/v1/nosql/databases/{id}/cql", "/v1/nosql/databases/ndb_1/cql", "query")] {
            let row = crate::catalog::rows().iter().find(|r| r.method == "POST" && r.route == route).unwrap();
            let text = "INSERT INTO keys VALUES ('sk_live_1')";
            let sent = serde_json::json!({ field: text });
            let mut kept = body(row, sent.to_string().as_bytes());
            assert_eq!(kept[field], sent[field], "{route}: whole for the approver");
            outward("POST", route, path, &mut kept);
            assert_eq!(kept[field], serde_json::json!(format!("[redacted, {} bytes]", text.len())), "{route}");
        }
        // An array (Redis' command and its arguments) is kept as the length of its JSON, never
        // its words.
        let route = "/v1/redis/databases/{id}/command";
        let row = crate::catalog::rows().iter().find(|r| r.method == "POST" && r.route == route).unwrap();
        let sent = serde_json::json!({ "command": ["SET", "session:1", "sk_live_1"] });
        let mut kept = body(row, sent.to_string().as_bytes());
        assert_eq!(kept["command"], sent["command"], "whole for the approver");
        outward("POST", route, "/v1/redis/databases/rds_1/command", &mut kept);
        assert_eq!(kept["command"], serde_json::json!(format!("[redacted, {} bytes]", sent["command"].to_string().len())));
        assert!(!value_hiding(&sent, row.product, row.redacts_body).to_string().contains("sk_live_1"));
        // An upstream call's arguments: their keys and each one's length, never their words.
        let mut kept = serde_json::json!({ "tool": "create_issue", "arguments": { "title": "t", "body": "rows" } });
        outward("POST", "/v1/mcp/upstreams/{id}/tools/{tool}/call", "/v1/mcp/upstreams/mcpu_1/tools/create_issue/call", &mut kept);
        assert_eq!(kept, serde_json::json!({ "tool": "create_issue", "arguments": { "title": "[redacted, 1 bytes]", "body": "[redacted, 4 bytes]" } }));
    }
}

//! Early pieces of MCP's 2027-03-30 release, behind experimental capabilities (docs/mcp.md,
//! "Early pieces of 2027-03-30"): the drafts can still change, so a client sees none of this
//! unless its 2026-07-28 request declares the capability (`clientCapabilities.experimental`).
//!
//! - **ETags** (the roadmap's caching work, beside SEP-2549's `ttlMs` and `cacheScope`): `tools/list`,
//!   `prompts/list` and `resources/read` answers carry a tag, as an HTTP `ETag` header and in
//!   `_meta`, and a request sending one back (`If-None-Match`, either way) that still matches gets
//!   `resultType: "not_modified"` with no body. The tag hashes the answer with the caller's grant:
//!   anything the answer depends on changes it, and two callers never share one.
//! - **`tools/resolve`** (the progressive-disclosure working group's proposal): tool names in,
//!   their full definitions out, as `tools/list` would show them to this caller; a name it
//!   wouldn't list resolves to nothing.

use axum::http::HeaderMap;
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};

/// The client's opt-in, and roll's answer in discovery, for ETags.
pub const ETAGS: &str = "roll/etag";
/// The same for `tools/resolve`.
pub const RESOLVE: &str = "roll/tools-resolve";
/// Where an answer's tag is in `_meta`, and where a request sends one back.
pub const META: &str = "roll/etag";
pub const IF_NONE_MATCH: &str = "roll/ifNoneMatch";
/// The result of a request whose tag still matches: nothing else.
pub const NOT_MODIFIED: &str = "not_modified";
/// The methods whose answers are tagged.
pub const TAGGED: [&str; 3] = ["tools/list", "prompts/list", "resources/read"];
/// The most names one `tools/resolve` takes.
pub const MAX_RESOLVE: usize = 64;

/// Whether a 2026-07-28 request declares an experimental capability (an object, empty or not).
pub fn declared(msg: &Value, key: &str) -> bool {
    msg["params"]["_meta"][crate::modern::CAPABILITIES]["experimental"][key].is_object()
}

/// An answer's tag for one caller (`who`: its grant, or the operator): a hash of both, so it
/// changes whenever the answer does and is never another caller's. In HTTP's form, quoted.
pub fn tag(who: &str, result: &Value) -> String {
    let mut h = Sha256::new();
    h.update(who.as_bytes());
    h.update([0]);
    h.update(serde_json::to_vec(result).unwrap_or_default());
    let d = h.finalize();
    use base64::Engine;
    format!("\"{}\"", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&d[..18]))
}

/// A tag as compared: without `W/` and its quotes (a client may send either form).
fn bare(t: &str) -> &str {
    let t = t.trim();
    let t = t.strip_prefix("W/").unwrap_or(t);
    t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(t)
}

/// The tags a request sends back: the `If-None-Match` header and `_meta`'s, which must agree when
/// both are there (a proxy reading the header and roll reading the body decide the same). `*`
/// matches nothing: it would make every answer "not modified" without its tag ever being seen.
pub fn asked(h: &HeaderMap, params: &Value) -> Result<Vec<String>, String> {
    let split = |s: &str| -> Vec<String> { s.split(',').map(bare).filter(|t| !t.is_empty() && *t != "*").map(str::to_string).collect() };
    let header: Option<Vec<String>> = h.get(axum::http::header::IF_NONE_MATCH).map(|v| v.to_str().map(split).unwrap_or_default());
    let meta = match &params["_meta"][IF_NONE_MATCH] {
        Value::Null => None,
        Value::String(s) => Some(split(s)),
        _ => return Err(format!("_meta[{IF_NONE_MATCH:?}] is a tag, as a string")),
    };
    match (header, meta) {
        (Some(a), Some(b)) if a != b => Err(format!("If-None-Match isn't the body's _meta[{IF_NONE_MATCH:?}]")),
        (a, b) => Ok(a.or(b).unwrap_or_default()),
    }
}

/// An answer, tagged for `who`; "not modified" in its place when the request sent its tag.
pub fn tagged(who: &str, mut resp: Value, asked: &[String]) -> Value {
    let Some(result) = resp.get("result").filter(|r| r.is_object()) else { return resp };
    let t = tag(who, result);
    if asked.iter().any(|a| a == bare(&t)) {
        resp["result"] = json!({ "resultType": NOT_MODIFIED, "_meta": { META: t } });
    } else {
        resp["result"]["_meta"][META] = Value::String(t);
    }
    resp
}

/// `tools/resolve`'s names: strings, at most [`MAX_RESOLVE`], each once, in the order asked.
pub fn names(params: &Value) -> Result<Vec<String>, String> {
    let usage = || format!("names is a list of tool names (strings, at most {MAX_RESOLVE})");
    let list = params["names"].as_array().ok_or_else(usage)?;
    if list.len() > MAX_RESOLVE {
        return Err(usage());
    }
    let mut out: Vec<String> = Vec::new();
    for n in list {
        let n = n.as_str().ok_or_else(usage)?;
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_the_callers_and_the_answers() {
        let a = json!({ "tools": [{ "name": "x" }] });
        let b = json!({ "tools": [{ "name": "y" }] });
        assert_eq!(tag("g1", &a), tag("g1", &a));
        assert_ne!(tag("g1", &a), tag("g2", &a), "never shared across callers");
        assert_ne!(tag("g1", &a), tag("g1", &b));
        let resp = tagged("g1", json!({ "result": a.clone() }), &[]);
        let t = resp["result"]["_meta"][META].as_str().unwrap().to_string();
        for sent in [t.clone(), format!("W/{t}"), bare(&t).to_string(), format!("\"other\", {t}")] {
            let mut h = HeaderMap::new();
            h.insert(axum::http::header::IF_NONE_MATCH, sent.parse().unwrap());
            let asked = asked(&h, &json!({})).unwrap();
            assert_eq!(tagged("g1", json!({ "result": a.clone() }), &asked)["result"]["resultType"], NOT_MODIFIED, "{sent}");
        }
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::IF_NONE_MATCH, "*".parse().unwrap());
        assert!(asked(&h, &json!({})).unwrap().is_empty());
        assert!(asked(&h, &json!({ "_meta": { IF_NONE_MATCH: t } })).is_err(), "the header and the body disagree");
    }
}

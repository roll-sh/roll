//! Role mappings' rules and role templates (Elasticsearch's `ExpressionRoleMapping`): which roles
//! a user of a realm that maps roles gets (the `jwt` realm, [`super::jwt`]). The mappings are the
//! `security.role_mapping` objects `PUT _security/role_mapping` stores ([`super::users`]).
//!
//! A rule is one of `{"any": [rules]}`, `{"all": [rules]}`, `{"field": {name: value(s)}}` and
//! `{"except": rule}` (only directly inside `all`). Fields are `username`, `dn`, `groups`,
//! `realm.name` and `metadata.<key>`; a value matches exactly, by `*`/`?` wildcards, or as a
//! Lucene regular expression written `/…/`, and a list of values matches when one does. Role
//! templates are mustache over the user (`username`, `dn`, `groups`, `metadata`, `realm.name`),
//! rendered to one role name (`format: string`) or a JSON string or list (`format: json`).
//!
//! Patterns are compiled per use from what a cluster stores, never a token: a token only brings
//! the values matched.

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::Value;
use search_index::query::MultiTermQuery;

/// Who a realm authenticated, as rules and templates see them.
pub struct User<'a> {
    pub username: &'a str,
    pub dn: Option<&'a str>,
    pub groups: &'a [String],
    pub realm: &'a str,
    pub metadata: &'a Value,
}

/// The most states a `/regex/` value may determinize to (Lucene's default).
const MAX_STATES: u32 = 10_000;
/// The deepest a rule nests.
const MAX_DEPTH: usize = 32;

/// Why `rules` isn't a rule expression (Elasticsearch's `ExpressionParser` messages), and the
/// key it failed at, so the caller can say where.
pub fn validate(rules: &Value) -> Result<(), (String, Option<String>)> {
    check(rules, None, 0)
}

fn check(rule: &Value, within: Option<&str>, depth: usize) -> Result<(), (String, Option<String>)> {
    let fail = |m: String, at: Option<&str>| Err((format!("failed to parse rules expression. {m}"), at.map(str::to_string)));
    if depth > MAX_DEPTH {
        return fail("it nests too deeply".into(), None);
    }
    let Some(m) = rule.as_object() else { return fail("expected an object".into(), None) };
    if m.len() != 1 {
        return fail(format!("expected exactly one field, found {}", m.len()), None);
    }
    let (k, v) = m.iter().next().unwrap();
    match k.as_str() {
        "any" | "all" => {
            let Some(items) = v.as_array() else { return fail(format!("field [{k}] must be an array"), Some(k)) };
            items.iter().try_for_each(|r| check(r, Some(k), depth + 1))
        }
        "except" if within != Some("all") => match within {
            Some(w) => fail(format!("field [except] is not allowed within [{w}]"), Some(k)),
            None => fail("field [except] is not allowed here".into(), Some(k)),
        },
        "except" => check(v, Some("except"), depth + 1),
        "field" => {
            let Some(f) = v.as_object().filter(|f| f.len() == 1) else { return fail("field [field] must be an object with one field".into(), Some(k)) };
            let (_, values) = f.iter().next().unwrap();
            let one = |v: &Value| matches!(v, Value::Str(_) | Value::Num(_) | Value::Bool(_) | Value::Null);
            let ok = match values {
                Value::Arr(a) => a.iter().all(one),
                other => one(other),
            };
            if ok { Ok(()) } else { fail("a field's value is a string, number, boolean, null or a list of them".into(), Some(k)) }
        }
        other => fail(format!("unexpected field [{other}]"), Some(k)),
    }
}

/// The user's values of field `name`.
fn values(user: &User<'_>, name: &str) -> Vec<Value> {
    match name {
        "username" => vec![Value::from(user.username)],
        "dn" => user.dn.map(Value::from).into_iter().collect(),
        "groups" => user.groups.iter().map(|g| Value::from(g.as_str())).collect(),
        "realm.name" => vec![Value::from(user.realm)],
        _ => match name.strip_prefix("metadata.").and_then(|k| user.metadata.get(k)) {
            Some(Value::Arr(a)) => a.clone(),
            Some(v) => vec![v.clone()],
            None => Vec::new(),
        },
    }
}

/// Whether the user's value `have` matches the rule's `want`.
fn matches(want: &Value, have: &Value) -> bool {
    match (want, have) {
        (Value::Str(w), Value::Str(h)) => {
            if w.len() >= 2 && w.starts_with('/') && w.ends_with('/') {
                let flags = crate::query::term_level::regexp_flags::to_codec(crate::query::term_level::regexp_flags::ALL);
                return MultiTermQuery::regexp(0, &w[1..w.len() - 1], flags, false, MAX_STATES).is_ok_and(|q| q.matches_term(h.as_bytes()));
            }
            if w.contains(['*', '?']) {
                return MultiTermQuery::wildcard(0, w, false).is_ok_and(|q| q.matches_term(h.as_bytes()));
            }
            w == h
        }
        (Value::Num(_), Value::Num(_)) => want.as_f64() == have.as_f64(),
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

fn eval(rule: &Value, user: &User<'_>) -> bool {
    let Some((k, v)) = rule.as_object().and_then(|m| m.iter().next()) else { return false };
    match k.as_str() {
        "any" => v.as_array().is_some_and(|a| a.iter().any(|r| eval(r, user))),
        "all" => v.as_array().is_some_and(|a| a.iter().all(|r| eval(r, user))),
        "except" => !eval(v, user),
        "field" => {
            let Some((name, want)) = v.as_object().and_then(|f| f.iter().next()) else { return false };
            let wanted: Vec<&Value> = match want {
                Value::Arr(a) => a.iter().collect(),
                other => vec![other],
            };
            let have = values(user, name);
            have.iter().any(|h| wanted.iter().any(|w| matches(w, h)))
        }
        _ => false,
    }
}

/// A role template as stored: Elasticsearch keeps the template object as a JSON string, with its
/// `format` (`string` unless given).
pub fn stored_template(t: &Value) -> EsResult<Value> {
    let Some(m) = t.as_object() else { return Err(EsError::parse("a role template is an object")) };
    let template = match m.get("template") {
        Some(Value::Str(s)) => s.clone(),
        Some(v @ Value::Obj(_)) => v.to_json(),
        _ => return Err(EsError::parse("a role template has a [template]")),
    };
    let format = match m.get("format").map(Value::to_es_string).as_deref() {
        None | Some("string") => "string",
        Some("json") => "json",
        Some(f) => return Err(EsError::parse(format!("a role template's [format] is string or json, not [{f}]"))),
    };
    Ok(crate::obj! { "template" => template, "format" => format })
}

/// The roles `user` gets from the cluster's enabled role mappings, sorted and unique. A template
/// that doesn't render to role names fails the authentication, as on Elasticsearch.
pub fn roles(cluster: &Cluster, user: &User<'_>) -> EsResult<Vec<String>> {
    let st = cluster.state();
    let mut out = std::collections::BTreeSet::new();
    let mut model = None;
    for (_, m) in st.metadata.xpack.iter(super::users::MAPPINGS) {
        if m.get("enabled").and_then(Value::as_bool) == Some(false) || !m.get("rules").is_some_and(|r| eval(r, user)) {
            continue;
        }
        if let Some(Value::Arr(roles)) = m.get("roles") {
            out.extend(roles.iter().filter_map(Value::as_str).map(str::to_string));
        }
        if let Some(Value::Arr(templates)) = m.get("role_templates") {
            let model = model.get_or_insert_with(|| {
                let groups: Vec<Value> = user.groups.iter().map(|g| Value::from(g.as_str())).collect();
                crate::scripting::to_serde(&crate::obj! {
                    "username" => user.username,
                    "dn" => user.dn.map(Value::from).unwrap_or(Value::Null),
                    "groups" => Value::Arr(groups),
                    "metadata" => user.metadata.clone(),
                    "realm" => crate::obj! { "name" => user.realm },
                })
            });
            for t in templates {
                out.extend(render(t, model)?);
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn render(t: &Value, model: &serde_json::Value) -> EsResult<Vec<String>> {
    let failed = || EsError::security(401, "error attempting to authenticate request");
    let template = t.get("template").and_then(Value::as_str).and_then(|s| crate::json::parse(s.as_bytes()).ok().flatten()).ok_or_else(failed)?;
    let source = match &template {
        Value::Obj(m) => m.get("source").and_then(Value::as_str).map(str::to_string),
        Value::Str(s) => Some(s.clone()),
        _ => None,
    }
    .ok_or_else(failed)?;
    let mut params = model.clone();
    if let (Some(serde_json::Value::Object(extra)), serde_json::Value::Object(p)) = (template.get("params").map(crate::scripting::to_serde), &mut params) {
        for (k, v) in extra {
            p.entry(k).or_insert(v);
        }
    }
    let compiled = search_painless::mustache::Template::compile(&source, &[]).map_err(|_| failed())?;
    let text = compiled.render_json(&params).map_err(|_| failed())?;
    if t.get("format").and_then(Value::as_str) != Some("json") {
        return Ok((!text.is_empty()).then_some(text).into_iter().collect());
    }
    match crate::json::parse(text.as_bytes()) {
        Ok(Some(Value::Str(s))) => Ok(vec![s]),
        Ok(Some(Value::Arr(a))) => {
            let names: Option<Vec<String>> = a.iter().map(|v| v.as_str().map(str::to_string)).collect();
            names.ok_or_else(failed)
        }
        _ => Err(failed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj;

    #[test]
    fn rules_match_fields_lists_wildcards_and_regexes() {
        let meta = obj! { "jwt_claim_tier" => "gold", "jwt_claim_n" => 3 };
        let groups = vec!["readers".to_string(), "ops".to_string()];
        let u = User { username: "svc-reader", dn: None, groups: &groups, realm: "jwt1", metadata: &meta };
        let p = |s: &str| crate::json::parse(s.as_bytes()).unwrap().unwrap();
        for (rule, want) in [
            (r#"{"field":{"username":"svc-reader"}}"#, true),
            (r#"{"field":{"username":"svc-*"}}"#, true),
            (r#"{"field":{"username":"/svc-.*/"}}"#, true),
            (r#"{"field":{"username":"/svc/"}}"#, false),
            (r#"{"field":{"groups":["x","ops"]}}"#, true),
            (r#"{"field":{"realm.name":"jwt2"}}"#, false),
            (r#"{"field":{"metadata.jwt_claim_n":3}}"#, true),
            (r#"{"all":[{"field":{"metadata.jwt_claim_tier":"gold"}},{"except":{"field":{"groups":"ops"}}}]}"#, false),
            (r#"{"any":[{"field":{"dn":"*"}},{"field":{"groups":"read?rs"}}]}"#, true),
        ] {
            assert!(validate(&p(rule)).is_ok(), "{rule}");
            assert_eq!(eval(&p(rule), &u), want, "{rule}");
        }
        assert_eq!(validate(&p(r#"{"any":[{"except":{"field":{"username":"x"}}}]}"#)).unwrap_err().0, "failed to parse rules expression. field [except] is not allowed within [any]");
        assert!(validate(&p(r#"{"field":{"username":{"x":1}}}"#)).is_err());
        assert!(validate(&p(r#"{"nope":[]}"#)).is_err());
    }
}

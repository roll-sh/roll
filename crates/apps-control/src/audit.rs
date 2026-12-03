//! What an audit entry says a settings change did (docs/apps/README.md, "Audit trail"): each key
//! a request set, with its value before and after for plain settings, and only its name for
//! anything that can hold a secret (an environment's access, its runtime config, its checks'
//! headers). Variables never come here: their entries name them (`audit.variables`).

use serde_json::{Value, json};

/// A value longer than this (as JSON) keeps its key only: fifty sidecars aren't a diff to read.
const LONGEST: usize = 1024;

/// The keys a JSON patch sets (`run.min_instances`, `name`): an object one level down names its
/// own keys.
pub(crate) fn keys(patch: &Value) -> Vec<String> {
    match patch.as_object() {
        Some(o) => o
            .iter()
            .flat_map(|(k, v)| match v.as_object() {
                Some(inner) if !inner.is_empty() => inner.keys().map(|i| format!("{k}.{i}")).collect::<Vec<_>>(),
                _ => vec![k.clone()],
            })
            .collect(),
        None => Vec::new(),
    }
}

fn at<'a>(v: &'a Value, key: &str) -> &'a Value {
    key.split('.').fold(v, |v, k| v.get(k).unwrap_or(&Value::Null))
}

/// Whether the view shows `key` at all (a null is shown; a field left out isn't).
fn shows(v: &Value, key: &str) -> bool {
    let (parent, last) = key.rsplit_once('.').map_or((v, key), |(p, l)| (at(v, p), l));
    parent.get(last).is_some()
}

/// `{key, before, after}` for each key `patch` set whose value moved between `before` and
/// `after` (the resource as its GET answers, which shows no secret), `{key}` alone where `plain`
/// says no, where neither side shows the key, or where a value is long. A plain key whose value
/// didn't move isn't one.
pub(crate) fn changes(patch: &Value, before: &Value, after: &Value, plain: impl Fn(&str) -> bool) -> Vec<Value> {
    keys(patch)
        .into_iter()
        .filter_map(|key| {
            let top = key.split('.').next().unwrap_or(&key);
            if !plain(top) {
                return Some(json!({ "key": key }));
            }
            let (b, a) = (at(before, &key), at(after, &key));
            let shown = shows(before, &key) || shows(after, &key);
            if b == a && (shown || !b.is_null()) {
                return None;
            }
            let long = |v: &Value| v.to_string().len() > LONGEST;
            if !shown || long(b) || long(a) {
                return Some(json!({ "key": key }));
            }
            Some(json!({ "key": key, "before": b, "after": a }))
        })
        .collect()
}

/// An environment's settings shown before→after: the rest (its access, runtime config, data,
/// checks and heartbeats with their headers, snippets, response headers, who closed it) by name.
pub(crate) fn plain_env_key(key: &str) -> bool {
    matches!(
        key,
        "branch" | "ephemeral" | "wait_for_ci" | "run" | "follow_tag" | "redeploy_on_secrets" | "feedback" | "maintenance" | "paused" | "held" | "traces" | "vitals" | "report"
            | "preview_host" | "log_retention_days" | "keep_days" | "approvals" | "scheduled" | "hsts" | "csp_reports" | "allow_ips" | "rate_limit" | "firewall" | "redirects"
            | "routes" | "split" | "mirror" | "freeze" | "pause_schedule" | "egress" | "deploy_tags" | "hostname" | "variables_from"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keys_show_both_sides_and_others_only_their_name() {
        let before = json!({ "name": "web", "run": { "min_instances": 1, "cpu": 1 }, "hard_usd": null });
        let after = json!({ "name": "api", "run": { "min_instances": 2, "cpu": 1 }, "hard_usd": null });
        let patch = json!({ "name": "api", "run": { "min_instances": 2, "cpu": 1 }, "access": { "password": "hunter2" }, "hard_usd": null, "hidden": true });
        let out = changes(&patch, &before, &after, |k| k != "access");
        assert_eq!(out, vec![
            json!({ "key": "access.password" }),
            json!({ "key": "hidden" }),
            json!({ "key": "name", "before": "web", "after": "api" }),
            json!({ "key": "run.min_instances", "before": 1, "after": 2 }),
        ]);
        assert!(!out.iter().any(|c| c.to_string().contains("hunter2")));
    }
}

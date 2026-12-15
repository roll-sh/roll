//! The privilege model: Elasticsearch's named cluster and index privileges as action-name
//! patterns, the action each REST API performs, and the check of a set of role descriptors
//! against an action.
//!
//! Elasticsearch authorizes *transport actions* (`cluster:monitor/health`,
//! `indices:data/read/search`); a privilege is a set of action patterns, and a role grants an
//! action when one of its privileges' patterns matches it (for index actions, on every index the
//! request targets). roll keeps the same model: [`action_of`] names the action of each REST API
//! (generated from the API's name for the families that follow Elasticsearch's naming scheme),
//! and [`CLUSTER`] / [`INDEX`] list the privileges in Elasticsearch's order, narrowest first, so
//! "granted by" lists in errors read the same.

use crate::json::Value;

/// A named privilege and the action patterns it grants (`!pattern` excludes).
pub struct Named {
    pub name: &'static str,
    pub patterns: &'static [&'static str],
}

/// Cluster privileges (the names `GET _security/privilege/_builtin` lists), narrowest first.
pub const CLUSTER: &[Named] = &[
    Named { name: "none", patterns: &[] },
    Named { name: "cancel_task", patterns: &["cluster:admin/tasks/cancel*"] },
    Named { name: "clone_api_key", patterns: &["cluster:admin/xpack/security/api_key/clone"] },
    Named { name: "create_snapshot", patterns: &["cluster:admin/snapshot/create*", "cluster:admin/snapshot/status*", "cluster:admin/snapshot/get", "cluster:admin/repository/get"] },
    Named { name: "cross_cluster_replication", patterns: &["cluster:internal/remote_cluster/handshake", "cluster:internal/remote_cluster/nodes", "internal:admin/tasks/ban", "internal:admin/tasks/cancel_child", "cluster:monitor/xpack/info", "cluster:monitor/state"] },
    Named { name: "cross_cluster_search", patterns: &["cluster:internal/remote_cluster/handshake", "cluster:internal/remote_cluster/nodes", "internal:admin/tasks/ban", "internal:admin/tasks/cancel_child", "cluster:monitor/xpack/info", "cluster:monitor/xpack/enrich/esql/resolve_policy", "cluster:internal:data/read/esql/open_exchange", "cluster:internal:data/read/esql/exchange", "cluster:monitor/stats/remote", "cluster:monitor/stats", "cluster:monitor/stats[n]"] },
    Named { name: "delegate_pki", patterns: &["cluster:admin/xpack/security/delegate_pki", "cluster:admin/xpack/security/token/invalidate"] },
    Named { name: "grant_api_key", patterns: &["cluster:admin/xpack/security/api_key/grant*"] },
    Named { name: "manage_own_api_key", patterns: &["cluster:admin/xpack/security/api_key/*"] },
    Named { name: "manage_token", patterns: &["cluster:admin/xpack/security/token/*"] },
    Named { name: "manage_user_profile", patterns: &["cluster:admin/xpack/security/profile/*"] },
    Named { name: "manage_service_account", patterns: &["cluster:admin/xpack/security/service_account/*"] },
    Named { name: "monitor_connector", patterns: &["cluster:admin/xpack/connector/get", "cluster:admin/xpack/connector/list", "cluster:admin/xpack/connector/sync_job/get", "cluster:admin/xpack/connector/sync_job/list"] },
    Named { name: "monitor_enrich", patterns: &["cluster:monitor/xpack/enrich/*", "cluster:admin/xpack/enrich/get"] },
    Named { name: "monitor_esql", patterns: &["cluster:monitor/xpack/esql/*"] },
    Named { name: "monitor_inference", patterns: &["cluster:monitor/xpack/inference*", "cluster:monitor/xpack/ml/trained_models/deployment/infer"] },
    Named { name: "monitor_ml", patterns: &["cluster:monitor/xpack/ml/*"] },
    Named { name: "monitor_rollup", patterns: &["cluster:monitor/xpack/rollup/*"] },
    Named { name: "monitor_snapshot", patterns: &["cluster:admin/snapshot/status*", "cluster:admin/snapshot/get", "cluster:admin/repository/get"] },
    Named { name: "monitor_stats", patterns: &["cluster:monitor/stats*"] },
    Named { name: "monitor_text_structure", patterns: &["cluster:monitor/text_structure/*"] },
    Named { name: "monitor_transform", patterns: &["cluster:monitor/data_frame/*", "cluster:monitor/transform/*"] },
    Named { name: "monitor_data_frame_transforms", patterns: &["cluster:monitor/data_frame/*", "cluster:monitor/transform/*"] },
    Named { name: "monitor_watcher", patterns: &["cluster:monitor/xpack/watcher/*"] },
    Named { name: "post_behavioral_analytics_event", patterns: &["cluster:admin/xpack/application/analytics/post_event"] },
    Named { name: "read_ccr", patterns: &["cluster:monitor/state", "cluster:admin/xpack/security/user/has_privileges"] },
    Named { name: "read_ilm", patterns: &["cluster:admin/ilm/get", "cluster:admin/ilm/operation_mode/get"] },
    Named { name: "read_pipeline", patterns: &["cluster:admin/ingest/pipeline/get", "cluster:admin/ingest/pipeline/simulate"] },
    Named { name: "read_security", patterns: &["cluster:admin/xpack/security/api_key/get", "cluster:admin/xpack/security/api_key/query", "cluster:admin/xpack/security/privilege/builtin/get", "cluster:admin/xpack/security/privilege/get", "cluster:admin/xpack/security/profile/get", "cluster:admin/xpack/security/profile/has_privileges", "cluster:admin/xpack/security/profile/suggest", "cluster:admin/xpack/security/role/get", "cluster:admin/xpack/security/role/query", "cluster:admin/xpack/security/role_mapping/get", "cluster:admin/xpack/security/service_account/get", "cluster:admin/xpack/security/service_account/credential/get*", "cluster:admin/xpack/security/user/get", "cluster:admin/xpack/security/user/query", "cluster:admin/xpack/security/user/list_privileges", "cluster:admin/xpack/security/user/has_privileges", "cluster:admin/xpack/security/settings/get"] },
    Named { name: "read_slm", patterns: &["cluster:admin/slm/status", "cluster:admin/slm/get", "cluster:admin/ilm/operation_mode/get"] },
    Named { name: "transport_client", patterns: &["cluster:monitor/nodes/liveness", "cluster:monitor/state"] },
    Named { name: "manage_autoscaling", patterns: &["cluster:admin/autoscaling/*"] },
    Named { name: "manage_behavioral_analytics", patterns: &["cluster:admin/xpack/application/analytics/*"] },
    Named { name: "manage_ccr", patterns: &["cluster:admin/xpack/ccr/*", "cluster:monitor/state", "cluster:admin/xpack/security/user/has_privileges"] },
    Named { name: "manage_connector", patterns: &["cluster:admin/xpack/connector/*", "!cluster:admin/xpack/connector/secret/get", "!cluster:admin/xpack/connector/secret/delete", "!cluster:admin/xpack/connector/secret/post", "!cluster:admin/xpack/connector/secret/put"] },
    Named { name: "manage_enrich", patterns: &["cluster:admin/xpack/enrich/*", "cluster:monitor/xpack/enrich/*"] },
    Named { name: "manage_ilm", patterns: &["cluster:admin/ilm/*"] },
    Named { name: "manage_index_templates", patterns: &["indices:admin/template/*", "indices:admin/index_template/*", "cluster:admin/component_template/*"] },
    Named { name: "manage_inference", patterns: &["cluster:admin/xpack/inference/*", "cluster:monitor/xpack/inference*", "cluster:admin/xpack/ml/trained_models/deployment/start", "cluster:admin/xpack/ml/trained_models/deployment/stop", "cluster:monitor/xpack/ml/trained_models/deployment/infer"] },
    Named { name: "manage_logstash_pipelines", patterns: &["cluster:admin/logstash/pipeline/*"] },
    Named { name: "manage_ml", patterns: &["cluster:admin/xpack/ml/*", "cluster:monitor/xpack/ml/*"] },
    Named { name: "manage_rollup", patterns: &["cluster:admin/xpack/rollup/*", "cluster:monitor/xpack/rollup/*"] },
    Named { name: "manage_search_application", patterns: &["cluster:admin/xpack/application/search_application/*"] },
    Named { name: "manage_search_query_rules", patterns: &["cluster:admin/xpack/query_rules/*"] },
    Named { name: "manage_search_synonyms", patterns: &["cluster:admin/synonyms/*", "cluster:admin/synonyms_sets/*", "cluster:admin/synonym_rules/*"] },
    Named { name: "manage_slm", patterns: &["cluster:admin/slm/*", "cluster:admin/ilm/start", "cluster:admin/ilm/stop", "cluster:admin/ilm/operation_mode/get"] },
    Named { name: "manage_watcher", patterns: &["cluster:admin/xpack/watcher/*", "cluster:monitor/xpack/watcher/*"] },
    Named { name: "manage_transform", patterns: &["cluster:admin/data_frame/*", "cluster:monitor/data_frame/*", "cluster:admin/transform/*", "cluster:monitor/transform/*"] },
    Named { name: "manage_data_frame_transforms", patterns: &["cluster:admin/data_frame/*", "cluster:monitor/data_frame/*", "cluster:admin/transform/*", "cluster:monitor/transform/*"] },
    Named { name: "manage_ingest_pipelines", patterns: &["cluster:admin/ingest/pipeline/*"] },
    Named { name: "manage_pipeline", patterns: &["cluster:admin/ingest/pipeline/*"] },
    Named { name: "manage_api_key", patterns: &["cluster:admin/xpack/security/api_key/*"] },
    Named { name: "manage_security", patterns: &["cluster:admin/xpack/security/*", "!cluster:admin/xpack/security/delegate_pki"] },
    Named { name: "manage_oidc", patterns: &["cluster:admin/xpack/security/oidc/*"] },
    Named { name: "manage_saml", patterns: &["cluster:admin/xpack/security/saml/*", "cluster:admin/xpack/security/token/invalidate", "cluster:admin/xpack/security/token/refresh", "cluster:monitor/xpack/security/saml/metadata"] },
    Named { name: "monitor_reindex", patterns: &["cluster:monitor/reindex/*"] },
    Named { name: "manage_reindex", patterns: &["cluster:admin/reindex/*", "cluster:monitor/reindex/*"] },
    Named { name: "read_connector_secrets", patterns: &["cluster:admin/xpack/connector/secret/get"] },
    Named { name: "write_connector_secrets", patterns: &["cluster:admin/xpack/connector/secret/delete", "cluster:admin/xpack/connector/secret/post", "cluster:admin/xpack/connector/secret/put"] },
    Named { name: "read_fleet_secrets", patterns: &["cluster:admin/fleet/secrets/get"] },
    Named { name: "write_fleet_secrets", patterns: &["cluster:admin/fleet/secrets/post", "cluster:admin/fleet/secrets/delete"] },
    Named { name: "read_project_routing", patterns: &["cluster:monitor/project/*", "cluster:monitor/project_routing/*"] },
    Named { name: "manage_project_routing", patterns: &["cluster:monitor/project/*", "cluster:monitor/project_routing/*", "cluster:admin/project_routing/*"] },
    Named { name: "monitor", patterns: &["cluster:monitor/*", "indices:admin/template/get", "cluster:admin/component_template/get", "indices:admin/index_template/get"] },
    Named { name: "manage", patterns: &["cluster:*", "indices:admin/template/*", "indices:admin/index_template/*", "!cluster:admin/xpack/security/*"] },
    Named { name: "all", patterns: &["cluster:*", "indices:admin/template/*", "indices:admin/index_template/*"] },
];

/// Other names Elasticsearch accepts for cluster privileges (no actions of their own in roll).
const CLUSTER_EXTRA: &[&str] = &[
    "manage_data_stream_global_retention",
    "monitor_data_stream_global_retention",
];

/// Index privileges, narrowest first.
pub const INDEX: &[Named] = &[
    Named { name: "none", patterns: &[] },
    Named { name: "auto_configure", patterns: &["indices:admin/auto_create", "indices:admin/mapping/auto_put", "indices:admin/data_stream/create"] },
    Named { name: "create_doc", patterns: &["indices:data/write/index", "indices:data/write/index[*", "indices:data/write/index:op_type/create", "indices:data/write/bulk*", "indices:data/write/simulate/bulk*"] },
    Named { name: "create", patterns: &["indices:data/write/index*", "indices:data/write/bulk*", "indices:data/write/simulate/bulk*"] },
    Named { name: "create_index", patterns: &["indices:admin/create", "indices:admin/auto_create", "indices:admin/data_stream/create"] },
    Named { name: "delete", patterns: &["indices:data/write/delete*", "indices:data/write/bulk*"] },
    Named { name: "delete_index", patterns: &["indices:admin/delete", "indices:admin/data_stream/delete"] },
    Named { name: "index", patterns: &["indices:data/write/index*", "indices:data/write/update*", "indices:data/write/bulk*", "indices:data/write/simulate/bulk*"] },
    Named { name: "maintenance", patterns: &["indices:admin/refresh*", "indices:admin/flush*", "indices:admin/synced_flush", "indices:admin/forcemerge*"] },
    Named { name: "manage_data_stream_lifecycle", patterns: &["indices:admin/data_stream/lifecycle/*"] },
    Named { name: "manage_failure_store", patterns: &["indices:admin/data_stream/failure_store/*"] },
    Named { name: "manage_follow_index", patterns: &["indices:admin/xpack/ccr/*", "indices:admin/close", "indices:admin/create"] },
    Named { name: "manage_ilm", patterns: &["indices:admin/ilm/*"] },
    Named { name: "manage_leader_index", patterns: &["indices:admin/xpack/ccr/forget_follower*"] },
    Named { name: "read_cross_cluster", patterns: &["internal:transport/proxy/indices:data/read/*", "indices:data/read/sql/*", "indices:data/read/esql/*", "indices:admin/shards/search_shards"] },
    Named { name: "read_failure_store", patterns: &["indices:data/read/failure_store/*"] },
    Named {
        name: "view_index_metadata",
        patterns: &[
            "indices:admin/aliases/get",
            "indices:admin/get",
            "indices:admin/mappings/fields/get*",
            "indices:admin/mappings/get",
            "indices:admin/settings/get",
            "indices:monitor/settings/get",
            "indices:admin/resolve/index",
            "indices:admin/validate/query*",
            "indices:data/read/field_caps*",
            "indices:admin/data_stream/get",
            "indices:admin/ilm/explain",
            "indices:admin/data_stream/lifecycle/get",
            "indices:admin/data_stream/lifecycle/explain",
            "indices:admin/exists",
            "indices:admin/shards/search_shards",
        ],
    },
    // ES|QL views (`_query/view/{name}`), authorized on the view's name.
    Named { name: "create_view", patterns: &["indices:admin/esql/view/put"] },
    Named { name: "delete_view", patterns: &["indices:admin/esql/view/delete"] },
    Named { name: "read_view_metadata", patterns: &["indices:admin/esql/view/get"] },
    Named { name: "manage_view", patterns: &["indices:admin/esql/view/*"] },
    // ES|QL federation datasets (`_query/dataset/{name}`), authorized on the dataset's name.
    Named { name: "create_dataset", patterns: &["indices:admin/esql/dataset/put"] },
    Named { name: "delete_dataset", patterns: &["indices:admin/esql/dataset/delete"] },
    Named { name: "read_dataset_metadata", patterns: &["indices:admin/esql/dataset/get"] },
    Named { name: "manage_dataset", patterns: &["indices:admin/esql/dataset/*"] },
    Named { name: "monitor", patterns: &["indices:monitor/*", "indices:admin/data_stream/get", "indices:admin/data_stream/lifecycle/explain"] },
    // `manage` before `read` and `write`, as Elasticsearch lists them where two of them grant
    // an action (`[view_index_metadata,manage,read,all]`, `[auto_configure,manage,write,all]`).
    Named { name: "manage", patterns: &["indices:monitor/*", "indices:admin/*"] },
    // `read` counts an index's shards too (`_search_shards`, a by-query's `slices=auto`): that
    // one action, not what follows its name.
    Named { name: "read", patterns: &["indices:data/read/*", "indices:admin/resolve/index", "indices:admin/shards/search_shards"] },
    Named { name: "write", patterns: &["indices:data/write/*", "indices:admin/mapping/auto_put"] },
    Named { name: "all", patterns: &["indices:*"] },
];

const INDEX_EXTRA: &[&str] = &[
    "cross_cluster_replication",
    "cross_cluster_replication_internal",
];

/// `*` matches any run of characters (a named privilege's patterns, and names that aren't
/// action patterns: fields, users, applications).
pub fn glob(pattern: &str, s: &str) -> bool {
    crate::xcontent::filter::glob_match(pattern, s)
}

/// A privilege name as Elasticsearch resolves it: lowercased first
/// (`ClusterPrivilegeResolver.resolve` and `IndexPrivilege.resolve` both start with
/// `toLowerCase(Locale.ROOT)`), so `MONITOR` is `monitor` and `CLUSTER:MONITOR/HEAL` the prefix
/// `cluster:monitor/heal`. A role keeps the name as it was written (`GET _security/role`).
pub fn lowered(name: &str) -> std::borrow::Cow<'_, str> {
    if name.is_ascii() && !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return std::borrow::Cow::Borrowed(name);
    }
    std::borrow::Cow::Owned(name.to_lowercase())
}

/// One element of an action pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
    Lit(char),
    /// `?`: any one character.
    One,
    /// `*`: any run of characters.
    Many,
}

/// An action pattern, compared with an action or with another pattern. Elasticsearch builds an
/// automaton of each (`Automatons.patterns`) and asks it the same questions.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pattern(Vec<Tok>);

/// The most token pairs two patterns are compared over ([`Pattern::covers`],
/// [`Pattern::overlaps`]): names come from a request's body.
const MAX_PAIRS: usize = 1 << 22;

/// The token pairs one `_has_privileges` request may compare in all ([`within_budget`]): a few
/// pairs of the longest names [`MAX_PAIRS`] lets through, or ten thousand pairs of names as
/// long as actions are. Elasticsearch has no such number: it refuses an automaton that takes
/// too long to build (`too_complex_to_determinize_exception`).
///
/// The one budget of a request: comparing the index names it asks about with the ones held
/// (`patterns::covers`) draws on it too, a step of that search for a pair ([`allowance`],
/// [`spent`]).
pub const REQUEST_PAIRS: u64 = 1 << 24;

/// The index names times privileges one `_has_privileges` request may ask about (each is one
/// answer in its body, and one walk of the caller's roles). Elasticsearch has no such number:
/// 9.5.5 took 97 s for 50,000 names. Kibana asks about tens.
pub const REQUEST_INDEX_CHECKS: usize = 10_000;

thread_local! {
    /// The token pairs left to the comparisons of the request this thread is answering, and
    /// whether one was refused for want of them. `None` outside [`within_budget`].
    static BUDGET: std::cell::Cell<Option<(u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// Runs `f`, which compares patterns ([`Permission::has_cluster_privilege`],
/// [`Permission::has_index_privilege`]), with `pairs` token pairs to spend in all. A comparison
/// there aren't enough left for isn't made and answers as one past [`MAX_PAIRS`] does (not
/// held). The second value: whether that happened, so the caller refuses the request rather
/// than answer from it. Both sides of a comparison can be the caller's (the names asked about,
/// and an API key's own descriptors), and before this a 1 MB body kept a thread for half a
/// minute.
pub fn within_budget<T>(pairs: u64, f: impl FnOnce() -> T) -> (T, bool) {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            BUDGET.set(None);
            super::patterns::forget_asked();
        }
    }
    let refused = || BUDGET.get().is_some_and(|(_, refused)| refused);
    // Inside another: the request's one budget (a profile check runs one per user).
    if BUDGET.get().is_some() {
        let out = f();
        return (out, refused());
    }
    BUDGET.set(Some((pairs, false)));
    let restore = Restore;
    let out = f();
    let spent = refused();
    drop(restore);
    (out, spent)
}

/// What one comparison may spend of the request's budget: `most`, or what is left of it when
/// that is less. Outside [`within_budget`]: `most`.
pub(super) fn allowance(most: u64) -> u64 {
    BUDGET.get().map_or(most, |(left, _)| left.min(most))
}

/// Takes what a comparison `used` of its [`allowance`] from the request's budget. `ran_out`:
/// it stopped for want of more, so its answer isn't one, and the request is refused as one a
/// comparison was left out of is.
pub(super) fn spent(used: u64, ran_out: bool) {
    if let Some((left, refused)) = BUDGET.get() {
        BUDGET.set(Some((left.saturating_sub(used), refused || ran_out)));
    }
}

/// Whether a comparison over `pairs` token pairs may run: always outside [`within_budget`],
/// and inside it while that many are left (they are taken).
fn afford(pairs: usize) -> bool {
    let Some((left, refused)) = BUDGET.get() else { return true };
    match left.checked_sub(pairs as u64) {
        Some(rest) => {
            BUDGET.set(Some((rest, refused)));
            true
        }
        None => {
            BUDGET.set(Some((left, true)));
            false
        }
    }
}

impl Pattern {
    /// Elasticsearch's wildcard syntax (`Automatons.wildcard`): `*` is any run of characters,
    /// `?` any one, and `\` takes the next character as written (a `\` at the end is itself).
    fn wildcard(text: &str) -> Pattern {
        let mut out = Vec::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            out.push(match c {
                '*' => Tok::Many,
                '?' => Tok::One,
                '\\' => Tok::Lit(chars.next().unwrap_or('\\')),
                c => Tok::Lit(c),
            });
        }
        Pattern(out).ordered()
    }

    /// `*` alone: a named privilege's pattern, and an OpenSearch role's.
    fn stars(text: &str) -> Pattern {
        Pattern(text.chars().map(|c| if c == '*' { Tok::Many } else { Tok::Lit(c) }).collect()).ordered()
    }

    /// A raw action name of an Elasticsearch role: the wildcard `<name>*`
    /// (`ClusterPrivilegeResolver.actionToPattern`, `IndexPrivilege` likewise). The `*` is added
    /// to the text, so a name that ends in `\` escapes it and grants no action.
    fn prefix(name: &str) -> Pattern {
        Pattern::wildcard(&format!("{name}*"))
    }

    /// The same pattern with each run of `?` and `*` as its `?`s and then one `*`: `*?` and
    /// `?*` match the same strings, and [`Pattern::covers`] compares token by token.
    fn ordered(self) -> Pattern {
        let mut out: Vec<Tok> = Vec::with_capacity(self.0.len());
        let mut many = false;
        for t in self.0 {
            match t {
                Tok::Many => many = true,
                Tok::One => out.push(Tok::One),
                Tok::Lit(_) => {
                    if std::mem::take(&mut many) {
                        out.push(Tok::Many);
                    }
                    out.push(t);
                }
            }
        }
        if many {
            out.push(Tok::Many);
        }
        Pattern(out)
    }

    /// Whether the pattern matches all of `s`.
    fn matches(&self, s: &str) -> bool {
        let p = &self.0;
        let s: Vec<char> = s.chars().collect();
        let (mut pi, mut si) = (0, 0);
        // The last `*` and how much of `s` it has taken.
        let mut back: Option<(usize, usize)> = None;
        while si < s.len() {
            match p.get(pi) {
                Some(Tok::Many) => {
                    back = Some((pi, si));
                    pi += 1;
                }
                Some(Tok::One) => {
                    pi += 1;
                    si += 1;
                }
                Some(Tok::Lit(c)) if *c == s[si] => {
                    pi += 1;
                    si += 1;
                }
                _ => match back {
                    Some((bp, bs)) => {
                        back = Some((bp, bs + 1));
                        pi = bp + 1;
                        si = bs + 1;
                    }
                    None => return false,
                },
            }
        }
        p[pi..].iter().all(|t| *t == Tok::Many)
    }

    /// Whether the pattern matches every string `asked` matches (Elasticsearch's
    /// `Operations.subsetOf` of the two automata). Each of `asked`'s tokens is taken by one that
    /// accepts all it stands for: a character by itself, `?` or `*`; `?` by `?` or `*`; `*` by
    /// `*`, or by a `?` when what follows either way is covered: the `*` standing for nothing
    /// (the `?` takes what comes after it), and for a character or more (the `?` takes the
    /// first and the `*` is still to cover). So `?` covers `*alth`, and `*` alone covers `*`.
    /// `false` past [`MAX_PAIRS`]: never held by a guess.
    fn covers(&self, asked: &Pattern) -> bool {
        let (held, asked) = (&self.0, &asked.0);
        let (n, m) = (held.len(), asked.len());
        if n.saturating_mul(m) > MAX_PAIRS || !afford(n * m) {
            return false;
        }
        // `below[j]`: whether `held[i + 1..]` covers `asked[j..]`.
        let mut below = vec![false; m + 1];
        below[m] = true;
        for i in (0..n).rev() {
            let mut row = vec![false; m + 1];
            for j in (0..=m).rev() {
                row[j] = match held[i] {
                    Tok::Many => below[j] || (j < m && row[j + 1]),
                    Tok::One if j < m && asked[j] == Tok::Many => below[j] && row[j + 1],
                    Tok::One => j < m && below[j + 1],
                    lit => j < m && asked[j] == lit && below[j + 1],
                };
            }
            below = row;
        }
        below[0]
    }

    /// Whether some string matches both patterns. `true` past [`MAX_PAIRS`]: what a privilege
    /// excludes is never let through by a guess.
    fn overlaps(&self, other: &Pattern) -> bool {
        let (a, b) = (&self.0, &other.0);
        let (n, m) = (a.len(), b.len());
        if n.saturating_mul(m) > MAX_PAIRS || !afford(n * m) {
            return true;
        }
        // `below[j]`: whether `a[i + 1..]` and `b[j..]` share a string.
        let mut below: Vec<bool> = (0..=m).map(|j| b[j..].iter().all(|t| *t == Tok::Many)).collect();
        for i in (0..n).rev() {
            let mut row = vec![false; m + 1];
            for j in (0..=m).rev() {
                row[j] = if a[i] == Tok::Many {
                    below[j] || (j < m && row[j + 1])
                } else if j == m {
                    false
                } else if b[j] == Tok::Many {
                    row[j + 1] || below[j]
                } else {
                    (a[i] == Tok::One || b[j] == Tok::One || a[i] == b[j]) && below[j + 1]
                };
            }
            below = row;
        }
        below[0]
    }
}

/// What a privilege is asked to grant.
#[derive(Clone, Copy)]
enum Subject<'a> {
    /// One action: authorizing a request.
    Action(&'a str),
    /// Every action of a pattern: `_has_privileges` asked about a raw action name.
    All(&'a Pattern),
}

fn named_matches(n: &Named, subject: Subject) -> bool {
    match subject {
        Subject::Action(action) => {
            let mut ok = false;
            for p in n.patterns {
                if let Some(ex) = p.strip_prefix('!') {
                    if glob(ex, action) {
                        return false;
                    }
                } else if glob(p, action) {
                    ok = true;
                }
            }
            ok
        }
        // All of it: one of the privilege's patterns covers it, and none of what the privilege
        // excludes (`!pattern`) reaches into it.
        Subject::All(asked) => {
            let (excluded, granted): (Vec<&str>, Vec<&str>) = n.patterns.iter().copied().partition(|p| p.starts_with('!'));
            granted.iter().any(|p| Pattern::stars(p).covers(asked)) && !excluded.iter().any(|ex| Pattern::stars(&ex[1..]).overlaps(asked))
        }
    }
}

/// How a role's raw action names (`cluster:monitor/health`, `indices:data/read/sear*`) match
/// an action. The named privileges are the same patterns either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Raw {
    /// Elasticsearch's: a name is a prefix. `ClusterPrivilegeResolver` and `IndexPrivilege`
    /// resolve one to the pattern `<name>*`, so `cluster:monitor/async_search/stat` grants
    /// `…/status` and `indices:data/read/search` grants `indices:data/read/search/template`
    /// (9.5.5, for a role's and an API key's descriptors alike). The pattern is a wildcard
    /// ([`Pattern::wildcard`]): `cluster:monitor/healt?` grants `…/health`, `…/heal\th` too,
    /// and `…/health?` and `…/health\` don't. The name is lowercased first ([`lowered`]).
    #[default]
    Prefix,
    /// OpenSearch Security's: a pattern matches the whole action name.
    Whole,
}

impl Raw {
    /// A privilege name as the dialect resolves it: Elasticsearch's lowercased ([`lowered`]).
    fn name(self, name: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Raw::Prefix => lowered(name),
            Raw::Whole => std::borrow::Cow::Borrowed(name),
        }
    }

    /// The pattern a raw action name `_has_privileges` asks about stands for: the name and
    /// whatever follows it, read as the dialect reads a role's.
    fn asked(self, name: &str) -> Pattern {
        match self {
            Raw::Prefix => Pattern::prefix(name),
            Raw::Whole => Pattern::stars(&format!("{name}*")),
        }
    }
}

fn raw_grants(name: &str, subject: Subject, raw: Raw) -> bool {
    match (raw, subject) {
        (Raw::Whole, Subject::Action(action)) => glob(name, action),
        (Raw::Whole, Subject::All(asked)) => Pattern::stars(name).covers(asked),
        // The usual name has no wildcard: a plain prefix, and no pattern built per check.
        (Raw::Prefix, Subject::Action(action)) if !name.contains(['*', '?', '\\']) => action.starts_with(name),
        (Raw::Prefix, Subject::Action(action)) => Pattern::prefix(name).matches(action),
        (Raw::Prefix, Subject::All(asked)) => Pattern::prefix(name).covers(asked),
    }
}

/// Whether a privilege name (or a raw action name, Elasticsearch's way: [`Raw::Prefix`]) grants
/// `action`. `manage_own_api_key` grants nothing by itself: it is conditional on the request
/// being about the caller's own keys (`api_keys::own_keys_request`), and implies no other
/// privilege.
pub fn cluster_grants(privilege: &str, action: &str) -> bool {
    cluster_grants_as(privilege, action, Raw::Prefix)
}

/// [`cluster_grants`], a raw name matching as `raw` says.
pub fn cluster_grants_as(privilege: &str, action: &str, raw: Raw) -> bool {
    cluster_grants_subject(privilege, Subject::Action(action), raw)
}

fn cluster_grants_subject(privilege: &str, subject: Subject, raw: Raw) -> bool {
    if privilege == "manage_own_api_key" {
        return false;
    }
    if let Some(n) = CLUSTER.iter().find(|n| n.name == privilege) {
        return named_matches(n, subject);
    }
    match raw {
        // Only a cluster action's name: one a role was stored with before the put refused it
        // (`indices:admin/template`, no slash) grants nothing as a prefix.
        Raw::Prefix => is_cluster_action(privilege) && raw_grants(privilege, subject, raw),
        Raw::Whole => privilege.contains(':') && raw_grants(privilege, subject, raw),
    }
}

/// A raw action name Elasticsearch takes as a cluster privilege
/// (`ClusterPrivilegeResolver.isClusterAction`): `cluster:…` and the two legacy template
/// families, with their slash (`indices:admin/template` and `indices:admin/template*` are
/// unknown privileges there). The start is read as written: `cluster?monitor/health` and
/// `cluster\:monitor/health` are unknown too.
fn is_cluster_action(name: &str) -> bool {
    name.starts_with("cluster:") || name.starts_with("indices:admin/template/") || name.starts_with("indices:admin/index_template/")
}

/// Whether an index privilege name (or a raw action name, Elasticsearch's way) grants `action`.
pub fn index_grants(privilege: &str, action: &str) -> bool {
    index_grants_as(privilege, action, Raw::Prefix)
}

/// [`index_grants`], a raw name matching as `raw` says.
pub fn index_grants_as(privilege: &str, action: &str, raw: Raw) -> bool {
    index_grants_subject(privilege, Subject::Action(action), raw)
}

fn index_grants_subject(privilege: &str, subject: Subject, raw: Raw) -> bool {
    // Following a leader index (roll's own action, `crate::xpack::ccr::FOLLOW_ACTION`): what
    // `cross_cluster_replication` is for, on a cross-cluster key and in a user's
    // `remote_indices`. (`all` grants it too, as it grants every index action.)
    if privilege == "cross_cluster_replication" {
        return matches!(subject, Subject::Action(action) if action == crate::xpack::ccr::FOLLOW_ACTION);
    }
    if let Some(n) = INDEX.iter().find(|n| n.name == privilege) {
        return named_matches(n, subject);
    }
    privilege.contains(':') && raw_grants(privilege, subject, raw)
}

/// The pattern a raw action name `_has_privileges` asks about stands for (`None` for a named
/// privilege): there too it is the wildcard `<name>*`, held only when one privilege the caller
/// holds covers all of it ([`Subject::All`]; Elasticsearch compares the automata). `monitor`
/// holds `cluster:monitor/health` and `cluster:monitor/healt?` and not
/// `indices:admin/template/get`, which it grants as that one action; `manage` holds
/// `cluster:monitor/` and not `cluster:`, `cluster:a`, `cluster:admin/xpack/securit` or
/// `cluster:admin/xpack/securit?`, part of which it excludes.
fn asked_raw(privilege: &str, raw: Raw) -> Option<Pattern> {
    privilege.contains(':').then(|| raw.asked(privilege))
}

/// The named privileges that grant an action, narrowest first ("this action is granted by").
pub fn granted_by(action: &str, cluster: bool) -> Vec<&'static str> {
    let table = if cluster { CLUSTER } else { INDEX };
    let mut out: Vec<&'static str> = table.iter().filter(|n| n.name != "manage_own_api_key" && named_matches(n, Subject::Action(action))).map(|n| n.name).collect();
    if cluster {
        // Elasticsearch's order: by how many other privileges each implies, then by name.
        out.sort_by_key(|n| CLUSTER_ERROR_ORDER.split(',').position(|x| x == *n).unwrap_or(usize::MAX));
    }
    out
}

/// Every cluster privilege name in the order Elasticsearch lists them in validation errors.
const CLUSTER_ERROR_ORDER: &str = "manage_own_api_key,manage_data_stream_global_retention,monitor_data_stream_global_retention,none,cancel_task,clone_api_key,cross_cluster_replication,cross_cluster_search,delegate_pki,grant_api_key,manage_autoscaling,manage_index_templates,manage_logstash_pipelines,manage_oidc,manage_saml,manage_search_application,manage_search_query_rules,manage_search_synonyms,manage_service_account,manage_token,manage_user_profile,monitor_connector,monitor_enrich,monitor_esql,monitor_inference,monitor_ml,monitor_reindex,monitor_rollup,monitor_snapshot,monitor_stats,monitor_text_structure,monitor_watcher,post_behavioral_analytics_event,read_ccr,read_connector_secrets,read_fleet_secrets,read_ilm,read_pipeline,read_project_routing,read_security,read_slm,transport_client,write_connector_secrets,write_fleet_secrets,create_snapshot,manage_behavioral_analytics,manage_ccr,manage_connector,manage_enrich,manage_ilm,manage_inference,manage_ml,manage_project_routing,manage_reindex,manage_rollup,manage_slm,manage_watcher,monitor_data_frame_transforms,monitor_transform,manage_ingest_pipelines,manage_pipeline,manage_api_key,manage_data_frame_transforms,manage_transform,manage_security,monitor,manage,all";

/// The index actions two names' permissions are compared on ([`super::Effective::no_wider`]):
/// the index action of every API ([`action_of`]), the actions the evaluator authorizes inside a
/// request ([`SUB_ACTIONS`]), and an action of every pattern of every named index privilege (its
/// `*` filled), so whatever a grant reaches by name, raw action or action group, one of them
/// stands for it.
pub static PROBE_ACTIONS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
    let apis = crate::routes::API_NAMES.iter().map(|api| action_of(api)).filter(|(scope, _)| *scope == Scope::Index).map(|(_, a)| a);
    let named = INDEX.iter().flat_map(|n| n.patterns.iter()).filter(|p| !p.starts_with('!')).map(|p| p.replace('*', "roll-probe"));
    let mut out: Vec<String> = apis.chain(SUB_ACTIONS.iter().map(|a| a.to_string())).chain(named).collect();
    out.sort();
    out.dedup();
    out
});

/// Index actions authorized for a part of a request rather than for an API: bulk items and the
/// per-index reads of `_mget` and `_mtermvectors`.
pub const SUB_ACTIONS: &[&str] = &[
    "indices:data/write/bulk[s]",
    "indices:data/write/index",
    "indices:data/write/delete",
    "indices:data/write/update",
    "indices:data/read/mget[shard]",
    "indices:data/read/mtv[shard]",
    "indices:admin/auto_create",
    "indices:admin/mapping/auto_put",
];

const INDEX_ERROR_ORDER: &str = "all,auto_configure,create,create_dataset,create_doc,create_index,create_view,cross_cluster_replication,cross_cluster_replication_internal,delete,delete_dataset,delete_index,delete_view,index,maintenance,manage,manage_data_stream_lifecycle,manage_dataset,manage_failure_store,manage_follow_index,manage_ilm,manage_leader_index,manage_view,monitor,none,read,read_cross_cluster,read_dataset_metadata,read_failure_store,read_view_metadata,view_index_metadata,write";

/// Whether Elasticsearch knows `p` as a cluster privilege: a name, or a cluster action's, in
/// any case ([`lowered`]).
pub fn is_cluster_privilege(p: &str) -> bool {
    let p = &*lowered(p);
    CLUSTER.iter().any(|n| n.name == p) || CLUSTER_EXTRA.contains(&p) || is_cluster_action(p)
}

/// [`is_cluster_privilege`] for an index privilege.
pub fn is_index_privilege(p: &str) -> bool {
    let p = &*lowered(p);
    INDEX.iter().any(|n| n.name == p) || INDEX_EXTRA.contains(&p) || p.starts_with("indices:") || p.starts_with("internal:transport/proxy/indices:")
}

/// `RoleDescriptor` validation's message for an unknown cluster privilege (the name as
/// Elasticsearch resolved it: lowercased).
pub fn unknown_cluster_privilege(p: &str) -> String {
    let p = lowered(p);
    format!(
        "unknown cluster privilege [{p}]. a privilege must be either one of the predefined cluster privilege names [{CLUSTER_ERROR_ORDER}] or a pattern over one of the available cluster actions"
    )
}

pub fn unknown_index_privilege(p: &str) -> String {
    let p = lowered(p);
    format!(
        "unknown index privilege [{p}]. a privilege must be either one of the predefined fixed indices privileges [{INDEX_ERROR_ORDER}] or a pattern over one of the available index actions"
    )
}

/// The scope of an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Cluster,
    /// On the indices the request targets.
    Index,
    /// Any authenticated principal (`_authenticate`, own password, `has_privileges`).
    Any,
}

/// The transport action a REST API performs: Elasticsearch's name from [`super::actions`], else
/// one built from the API's name.
pub fn action_of(api: &str) -> (Scope, String) {
    listed_action(api).unwrap_or_else(|| guessed_action(api))
}

/// [`action_of`] when it's known: Elasticsearch's name from [`super::actions`], or one of roll's
/// fixed ones. `None`: [`action_of`] would build one from the API's name, a guess (a family's
/// APIs filed as reads by a name prefix) that must never decide anything but authorization.
pub fn listed_action(api: &str) -> Option<(Scope, String)> {
    use Scope::*;
    let fixed: Option<(Scope, &str)> = match api {
        "info" | "ping" => Some((Cluster, "cluster:monitor/main")),
        "search" | "async_search.submit" | "search_mvt" | "knn_search" => Some((Index, "indices:data/read/search")),
        "msearch" | "msearch_template" => Some((Index, "indices:data/read/msearch")),
        "search_template" => Some((Index, "indices:data/read/search/template")),
        "count" => Some((Index, "indices:data/read/search")),
        "explain" => Some((Index, "indices:data/read/explain")),
        "field_caps" => Some((Index, "indices:data/read/field_caps")),
        "get" | "exists" | "get_source" | "exists_source" => Some((Index, "indices:data/read/get")),
        "mget" => Some((Index, "indices:data/read/mget")),
        "termvectors" => Some((Index, "indices:data/read/tv")),
        "mtermvectors" => Some((Index, "indices:data/read/mtv")),
        "terms_enum" => Some((Index, "indices:data/read/xpack/termsenum/list")),
        "rank_eval" => Some((Index, "indices:data/read/rank_eval")),
        "open_point_in_time" => Some((Index, "indices:data/read/open_point_in_time")),
        // Not `async_search.status`: it stays a cluster action (`super::actions`), closed to a
        // caller without it wherever `authorize_action`'s own check for it goes. A scroll's
        // page and `_all` are authorized where the request is read (`authorize_scroll_page`,
        // `authorize_clear_all_scrolls`): after its 400s, as on Elasticsearch.
        "scroll" | "clear_scroll" | "close_point_in_time" | "async_search.get" | "async_search.delete" => Some((Any, "indices:data/read/scroll")),
        "eql.search" => Some((Index, "indices:data/read/eql")),
        "graph.explore" => Some((Index, "indices:data/read/xpack/graph/explore")),
        "esql.query" | "esql.async_query" => Some((Any, "indices:data/read/esql")),
        // roll's chat (`crate::xpack::chat`): an answer reads through its search, run as the
        // caller; managing profiles checks its cluster privileges in the handler.
        "roll.chat.answer" | "roll.chat.completions" | "roll.chat.models" => Some((Any, "indices:data/read/roll/chat")),
        "roll.chat.put_profile" | "roll.chat.get_profile" | "roll.chat.delete_profile" => Some((Any, "cluster:admin/roll/chat/profile")),
        // roll's realms (`security::realms`): Elasticsearch's node settings, so `manage_security`.
        "roll.security.put_realm" => Some((Cluster, "cluster:admin/xpack/security/realm/put")),
        "roll.security.get_realm" => Some((Cluster, "cluster:admin/xpack/security/realm/get")),
        "roll.security.delete_realm" => Some((Cluster, "cluster:admin/xpack/security/realm/delete")),
        // roll's A/B tests (`crate::xpack::entsearch::experiments`): promoting a variant writes
        // the search application, as its `PUT` does.
        "roll.search_application.promote_experiment" => Some((Cluster, "cluster:admin/xpack/application/search_application/put")),
        // OTLP's intake (`crate::otlp`) writes through one `_bulk` as its client: each target
        // data stream is authorized there, as any write's.
        "roll.otlp.logs" | "roll.otlp.traces" | "roll.otlp.metrics" => Some((Any, "indices:data/write/bulk")),
        "sql.query" | "sql.translate" => Some((Any, "indices:data/read/sql")),
        // Async results and a cursor: any authenticated caller, as on Elasticsearch, because the
        // handlers check the caller opened them (`async_results::get_own`/`remove_own`, else
        // `cancel_task` to remove); an owner with only an index's `read` reaches its own. A
        // running query's status (`get_query`) checks no owner: `monitor`, as on Elasticsearch.
        // A stored result's status has an action of its own (`sql.get_async_status`,
        // `eql.get_status`, `async_search.status`: Elasticsearch's, from `super::actions`, cluster
        // actions all three; `authorize_action` also lets in whoever may submit an async search),
        // and `monitor` reads anyone's (`async_results::get_for_status`). roll's own action names.
        "esql.async_query_get" => Some((Any, "cluster:monitor/xpack/esql/async_query_get")),
        "esql.async_query_stop" => Some((Any, "cluster:monitor/xpack/esql/async_query_stop")),
        "esql.async_query_delete" => Some((Any, "cluster:monitor/xpack/esql/async_query_delete")),
        "esql.get_query" => Some((Cluster, "cluster:monitor/xpack/esql/get_query")),
        "sql.get_async" => Some((Any, "cluster:monitor/xpack/sql/get_async")),
        "sql.delete_async" => Some((Any, "cluster:monitor/xpack/sql/delete_async")),
        "sql.clear_cursor" => Some((Any, "cluster:monitor/xpack/sql/clear_cursor")),
        "eql.get" => Some((Any, "cluster:monitor/xpack/eql/get")),
        "eql.delete" => Some((Any, "cluster:monitor/xpack/eql/delete")),
        "index" | "create" => Some((Index, "indices:data/write/index")),
        "update" => Some((Index, "indices:data/write/update")),
        "delete" => Some((Index, "indices:data/write/delete")),
        "bulk" => Some((Index, "indices:data/write/bulk")),
        "delete_by_query" => Some((Index, "indices:data/write/delete/byquery")),
        "update_by_query" => Some((Index, "indices:data/write/update/byquery")),
        "reindex" => Some((Index, "indices:data/write/reindex")),
        "indices.create" => Some((Index, "indices:admin/create")),
        "indices.delete" => Some((Index, "indices:admin/delete")),
        "indices.get" | "indices.exists" => Some((Index, "indices:admin/get")),
        "indices.get_mapping" => Some((Index, "indices:admin/mappings/get")),
        "indices.get_field_mapping" => Some((Index, "indices:admin/mappings/fields/get")),
        "indices.get_settings" => Some((Index, "indices:monitor/settings/get")),
        "indices.get_alias" | "indices.exists_alias" => Some((Index, "indices:admin/aliases/get")),
        "indices.resolve_index" => Some((Index, "indices:admin/resolve/index")),
        "indices.validate_query" => Some((Index, "indices:admin/validate/query")),
        "indices.refresh" => Some((Index, "indices:admin/refresh")),
        "indices.flush" => Some((Index, "indices:admin/flush")),
        "indices.forcemerge" => Some((Index, "indices:admin/forcemerge")),
        "indices.put_mapping" => Some((Index, "indices:admin/mapping/put")),
        "indices.stats" => Some((Index, "indices:monitor/stats")),
        "indices.get_data_stream" => Some((Index, "indices:admin/data_stream/get")),
        "indices.create_data_stream" => Some((Index, "indices:admin/data_stream/create")),
        "indices.delete_data_stream" => Some((Index, "indices:admin/data_stream/delete")),
        "security.authenticate" | "security.has_privileges" | "security.get_user_privileges" | "security.change_password" => {
            Some((Any, "cluster:admin/xpack/security/user/authenticate"))
        }
        "security.create_api_key"
        | "security.get_api_key"
        | "security.invalidate_api_key"
        | "security.query_api_keys"
        | "security.update_api_key"
        | "security.bulk_update_api_keys" => Some((Cluster, "cluster:admin/xpack/security/api_key/manage")),
        "security.grant_api_key" => Some((Cluster, "cluster:admin/xpack/security/api_key/grant")),
        // OpenSearch's own APIs (the opensearch dialect), by the plugins' action names. The
        // Security plugin's REST API checks its callers itself.
        "plugins_security.internalusers"
        | "plugins_security.roles"
        | "plugins_security.rolesmapping"
        | "plugins_security.actiongroups"
        | "plugins_security.account"
        | "plugins_security.authinfo"
        | "plugins_security.dashboardsinfo"
        | "plugins_security.tenantinfo"
        | "plugins_security.health"
        | "plugins_security.tenants"
        | "plugins_security.permissionsinfo"
        | "plugins_security.whoami"
        | "plugins_security.securityconfig"
        | "plugins_security.audit"
        | "plugins_security.ssl"
        | "plugins_security.cache" => Some((Any, "cluster:admin/opendistro_security/rest")),
        "create_pit" => Some((Index, "indices:data/read/point_in_time/create")),
        "delete_pit" | "delete_all_pits" => Some((Index, "indices:data/read/point_in_time/delete")),
        "get_all_pits" => Some((Index, "indices:data/read/point_in_time/readall")),
        "ism.put_policy" => Some((Cluster, "cluster:admin/opendistro/ism/policy/write")),
        "ism.get_policy" => Some((Cluster, "cluster:admin/opendistro/ism/policy/get")),
        "ism.get_policies" => Some((Cluster, "cluster:admin/opendistro/ism/policy/search")),
        "ism.delete_policy" => Some((Cluster, "cluster:admin/opendistro/ism/policy/delete")),
        "ism.add_policy" => Some((Cluster, "cluster:admin/opendistro/ism/managedindex/add")),
        "ism.remove_policy" => Some((Cluster, "cluster:admin/opendistro/ism/managedindex/remove")),
        "ism.change_policy" => Some((Cluster, "cluster:admin/opendistro/ism/managedindex/change")),
        "ism.retry" => Some((Cluster, "cluster:admin/opendistro/ism/managedindex/retry")),
        "ism.explain" => Some((Cluster, "cluster:admin/opendistro/ism/managedindex/explain")),
        "sm.create_policy" | "sm.update_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/write")),
        "sm.get_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/get")),
        "sm.get_policies" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/search")),
        "sm.delete_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/delete")),
        "sm.explain_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/explain")),
        "sm.start_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/start")),
        "sm.stop_policy" => Some((Cluster, "cluster:admin/opensearch/snapshot_management/policy/stop")),
        // The Alerting and Notifications plugins' transport actions (`AlertingActions`,
        // `NotificationsActions`), as roles name them.
        "alerting.create_monitor" | "alerting.update_monitor" => Some((Cluster, "cluster:admin/opendistro/alerting/monitor/write")),
        "alerting.get_monitor" => Some((Cluster, "cluster:admin/opendistro/alerting/monitor/get")),
        "alerting.search_monitors" => Some((Cluster, "cluster:admin/opendistro/alerting/monitor/search")),
        "alerting.delete_monitor" => Some((Cluster, "cluster:admin/opendistro/alerting/monitor/delete")),
        "alerting.execute_monitor" => Some((Cluster, "cluster:admin/opendistro/alerting/monitor/execute")),
        "alerting.get_alerts" => Some((Cluster, "cluster:admin/opendistro/alerting/alerts/get")),
        "alerting.acknowledge_alerts" => Some((Cluster, "cluster:admin/opendistro/alerting/alerts/ack")),
        "notifications.create_config" => Some((Cluster, "cluster:admin/opensearch/notifications/configs/create")),
        "notifications.update_config" => Some((Cluster, "cluster:admin/opensearch/notifications/configs/update")),
        "notifications.get_config" | "notifications.get_configs" => Some((Cluster, "cluster:admin/opensearch/notifications/configs/get")),
        "notifications.delete_config" | "notifications.delete_configs" => Some((Cluster, "cluster:admin/opensearch/notifications/configs/delete")),
        "notifications.list_features" => Some((Cluster, "cluster:admin/opensearch/notifications/features")),
        "notifications.list_channels" => Some((Cluster, "cluster:admin/opensearch/notifications/channels/get")),
        "notifications.send_test" => Some((Cluster, "cluster:admin/opensearch/notifications/feature/send")),
        "search_relevance.put_query_sets" => Some((Cluster, "cluster:admin/opensearch/search_relevance/queryset/put")),
        "search_relevance.stats" => Some((Cluster, "cluster:admin/search_relevance_stats_action")),
        "search_relevance.post_query_sets" => Some((Cluster, "cluster:admin/opensearch/search_relevance/queryset/create")),
        "search_relevance.get_query_sets" => Some((Cluster, "cluster:admin/opensearch/search_relevance/queryset/get")),
        "search_relevance.delete_query_sets" => Some((Cluster, "cluster:admin/opensearch/search_relevance/queryset/delete")),
        "search_relevance.search_query_sets" => Some((Cluster, "cluster:admin/opensearch/search_relevance/queryset/search")),
        "search_relevance.put_search_configurations" => Some((Cluster, "cluster:admin/opensearch/search_relevance/search_configuration/create")),
        "search_relevance.get_search_configurations" => Some((Cluster, "cluster:admin/opensearch/search_relevance/search_configuration/get")),
        "search_relevance.delete_search_configurations" => Some((Cluster, "cluster:admin/opensearch/search_relevance/search_configuration/delete")),
        "search_relevance.search_search_configurations" => Some((Cluster, "cluster:admin/opensearch/search_relevance/search_configuration/search")),
        "search_relevance.put_judgments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/judgment/create")),
        "search_relevance.get_judgments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/judgment/get")),
        "search_relevance.delete_judgments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/judgment/delete")),
        "search_relevance.search_judgments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/judgment/search")),
        "search_relevance.put_experiments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/experiment/create")),
        "search_relevance.get_experiments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/experiment/get")),
        "search_relevance.delete_experiments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/experiment/delete")),
        "search_relevance.search_experiments" => Some((Cluster, "cluster:admin/opensearch/search_relevance/experiment/search")),
        "search_pipeline.put" => Some((Cluster, "cluster:admin/search/pipeline/put")),
        "search_pipeline.get" => Some((Cluster, "cluster:admin/search/pipeline/get")),
        "search_pipeline.delete" => Some((Cluster, "cluster:admin/search/pipeline/delete")),
        "knn.stats" => Some((Cluster, "cluster:admin/knn_stats_action")),
        "knn.warmup" => Some((Cluster, "cluster:admin/knn_warmup_action")),
        "knn.clear_cache" => Some((Cluster, "cluster:admin/knn_clear_cache_action")),
        "ppl" | "ppl.explain" => Some((Cluster, "cluster:admin/opensearch/ppl")),
        // ML Commons' transport actions (`MLCreateConnectorAction.NAME`, ...).
        "ml.create_connector" => Some((Cluster, "cluster:admin/opensearch/ml/create_connector")),
        "ml.get_connector" => Some((Cluster, "cluster:admin/opensearch/ml/connectors/get")),
        "ml.update_connector" => Some((Cluster, "cluster:admin/opensearch/ml/connectors/update")),
        "ml.delete_connector" => Some((Cluster, "cluster:admin/opensearch/ml/connectors/delete")),
        "ml.search_connectors" => Some((Cluster, "cluster:admin/opensearch/ml/connectors/search")),
        "ml.register_model_group" => Some((Cluster, "cluster:admin/opensearch/ml/register_model_group")),
        "ml.get_model_group" => Some((Cluster, "cluster:admin/opensearch/ml/model_groups/get")),
        "ml.update_model_group" => Some((Cluster, "cluster:admin/opensearch/ml/update_model_group")),
        "ml.delete_model_group" => Some((Cluster, "cluster:admin/opensearch/ml/model_groups/delete")),
        "ml.search_model_groups" => Some((Cluster, "cluster:admin/opensearch/ml/model_groups/search")),
        "ml.register_model" => Some((Cluster, "cluster:admin/opensearch/ml/register_model")),
        "ml.get_model" => Some((Cluster, "cluster:admin/opensearch/ml/models/get")),
        "ml.delete_model" => Some((Cluster, "cluster:admin/opensearch/ml/models/delete")),
        "ml.search_models" => Some((Cluster, "cluster:admin/opensearch/ml/models/search")),
        "ml.deploy_model" => Some((Cluster, "cluster:admin/opensearch/ml/deploy_model")),
        "ml.undeploy_model" => Some((Cluster, "cluster:admin/opensearch/ml/undeploy_models")),
        "ml.predict" => Some((Cluster, "cluster:admin/opensearch/ml/predict")),
        "ml.get_task" => Some((Cluster, "cluster:admin/opensearch/ml/tasks/get")),
        "security.get_token" | "security.invalidate_token" => Some((Cluster, "cluster:admin/xpack/security/token/manage")),
        _ => None,
    };
    let es = super::actions::action_name(api).filter(|_| api != "indices.analyze");
    if let Some((s, a)) = fixed {
        return Some((s, es.unwrap_or(a).to_string()));
    }
    let a = es?;
    let template = a.starts_with("indices:admin/template/") || a.starts_with("indices:admin/index_template/");
    Some((if a.starts_with("indices:") && !template { Index } else { Cluster }, a.to_string()))
}

/// The action [`action_of`] builds from an API's name when none is listed.
fn guessed_action(api: &str) -> (Scope, String) {
    use Scope::*;
    let (family, name) = api.split_once('.').unwrap_or(("", api));
    let read = name.starts_with("get")
        || name.starts_with("list")
        || name.starts_with("query")
        || name.contains("stats")
        || name.starts_with("exists")
        || name == "info"
        || name == "status";
    let kind = if read { "monitor" } else { "admin" };
    let action = match family {
        "cluster" | "cat" | "nodes" | "tasks" | "health_report" => {
            if read || family == "cat" || matches!(name, "health" | "state" | "pending_tasks" | "allocation_explain" | "remote_info") {
                format!("cluster:monitor/{family}/{name}")
            } else {
                format!("cluster:admin/{family}/{name}")
            }
        }
        "indices" => {
            if name.contains("template") {
                format!("indices:admin/index_template/{name}")
            } else if read || matches!(name, "segments" | "recovery" | "shard_stores" | "disk_usage" | "field_usage_stats") {
                return (Index, format!("indices:monitor/{name}"));
            } else {
                return (Index, format!("indices:admin/{name}"));
            }
        }
        "ingest" => format!("cluster:admin/ingest/pipeline/{}", if read { "get" } else { name }),
        "snapshot" => {
            if name.contains("repository") {
                format!("cluster:admin/repository/{}", if read { "get" } else { name })
            } else {
                format!("cluster:admin/snapshot/{}", if read { "get" } else { name })
            }
        }
        "security" => format!("cluster:admin/xpack/security/{name}"),
        "ml" => format!("cluster:{kind}/xpack/ml/{name}"),
        "transform" => format!("cluster:{kind}/transform/{name}"),
        "enrich" => format!("cluster:{}/xpack/enrich/{}", if name == "stats" { "monitor" } else { "admin" }, if read { "get" } else { name }),
        "ilm" => format!("cluster:admin/ilm/{}", if read { "get" } else { name }),
        "slm" => format!("cluster:admin/slm/{name}"),
        "watcher" => format!("cluster:{kind}/xpack/watcher/{name}"),
        "connector" => format!("cluster:admin/xpack/connector/{name}"),
        "search_application" => {
            if name.contains("analytics") {
                format!("cluster:admin/xpack/application/analytics/{name}")
            } else {
                format!("cluster:admin/xpack/application/search_application/{name}")
            }
        }
        "query_rules" => format!("cluster:admin/xpack/query_rules/{name}"),
        "synonyms" => format!("cluster:admin/synonyms/{name}"),
        "logstash" => format!("cluster:admin/logstash/pipeline/{name}"),
        "text_structure" => format!("cluster:monitor/text_structure/{name}"),
        "inference" => format!("cluster:admin/xpack/inference/{name}"),
        _ => format!("cluster:{kind}/xpack/{family}/{name}"),
    };
    (Cluster, action)
}

/// One `indices` entry of a role descriptor.
#[derive(Clone, Debug)]
pub struct IndexGrant {
    pub names: Vec<String>,
    pub privileges: Vec<String>,
    pub allow_restricted: bool,
    /// Field level security (`{"grant": [...], "except": [...]}`), when the entry has it.
    pub field_security: Option<Value>,
    /// The document level security query, when the entry has one.
    pub query: Option<Value>,
    /// OpenSearch Security's masked fields (`field`, `field::/regex/::replacement`,
    /// `field::SHA-256`): their values are shown hashed or rewritten.
    pub masked: Vec<String>,
    /// How its raw action names match (its descriptor's dialect).
    pub raw: Raw,
}

impl IndexGrant {
    /// Whether one of the entry's privileges grants `action` (on the names it's for).
    pub fn grants(&self, action: &str) -> bool {
        self.privileges.iter().any(|p| index_grants_as(p, action, self.raw))
    }
}

/// The permissions of one role descriptor.
#[derive(Clone, Debug, Default)]
pub struct Permission {
    pub cluster: Vec<String>,
    pub indices: Vec<IndexGrant>,
    /// `(application, privileges, resources)`.
    pub applications: Vec<(String, Vec<String>, Vec<String>)>,
    pub run_as: Vec<String>,
    /// The descriptor's `global` privileges object, when it has one.
    pub global: Option<Value>,
    /// `remote_indices` and `remote_cluster` entries (privileges on remote clusters, which a
    /// single cluster only reports).
    pub remote_indices: Vec<Value>,
    pub remote_cluster: Vec<Value>,
    /// How its raw action names match (its descriptor's dialect).
    pub raw: Raw,
}

fn strs(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Arr(a)) => a.iter().map(Value::to_es_string).collect(),
        Some(Value::Str(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

impl Permission {
    /// Reads the `cluster` / `indices` (or `index`) / `applications` / `run_as` of a stored role
    /// descriptor (Elasticsearch's: a raw action name is a prefix).
    pub fn of_descriptor(d: &Value) -> Permission {
        Permission::read(d, Raw::Prefix)
    }

    /// [`Permission::of_descriptor`] for the descriptor an OpenSearch role stands for
    /// (`opensearch::descriptor`): its action patterns match whole names.
    pub fn of_opensearch(d: &Value) -> Permission {
        Permission::read(d, Raw::Whole)
    }

    fn read(d: &Value, raw: Raw) -> Permission {
        let global = d.get("global").filter(|g| g.as_object().is_some_and(|m| !m.is_empty())).cloned();
        let entries = |k: &str| d.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        // Privilege names as the dialect resolves them, once: whatever compares or prints a
        // permission's names (`all`, the names of `_security/user/_privileges`) reads these.
        let names = |v: Option<&Value>| -> Vec<String> { strs(v).into_iter().map(|n| raw.name(&n).into_owned()).collect() };
        let mut p = Permission {
            cluster: names(d.get("cluster")),
            run_as: strs(d.get("run_as")),
            global,
            remote_indices: entries("remote_indices"),
            remote_cluster: entries("remote_cluster"),
            raw,
            ..Default::default()
        };
        for e in d.get("indices").or_else(|| d.get("index")).and_then(Value::as_array).into_iter().flatten() {
            p.indices.push(IndexGrant {
                names: strs(e.get("names")),
                privileges: names(e.get("privileges")),
                allow_restricted: e.get("allow_restricted_indices").and_then(Value::as_bool).unwrap_or(false),
                field_security: e.get("field_security").filter(|v| !v.is_null()).cloned(),
                query: e.get("query").filter(|v| !v.is_null()).cloned(),
                masked: strs(e.get("masked_fields")),
                raw,
            });
        }
        for e in d.get("applications").and_then(Value::as_array).into_iter().flatten() {
            p.applications.push((e.get("application").map(Value::to_es_string).unwrap_or_default(), strs(e.get("privileges")), strs(e.get("resources"))));
        }
        p
    }

    pub fn allows_cluster(&self, action: &str) -> bool {
        self.cluster.iter().any(|c| cluster_grants_as(c, action, self.raw))
    }

    /// Whether the role grants `action` on `index` (restricted indices need
    /// `allow_restricted_indices`).
    pub fn allows_index(&self, action: &str, index: &str, restricted: bool) -> bool {
        self.indices.iter().any(|g| (!restricted || g.allow_restricted) && grant_names(g, index) && g.grants(action))
    }

    /// Whether the role may perform `action` on the failure store of `index` (a data stream),
    /// as Elasticsearch's failure store selector privileges grant it: `read_failure_store` the
    /// actions `read` covers, `manage_failure_store` those `manage` covers (settings, mappings,
    /// rollover; never a write or a read), `all` every one. No other privilege reaches it
    /// (`read`'s patterns cover the failure store's, but `read` doesn't).
    /// A restricted data stream's needs `allow_restricted_indices`, as [`Permission::allows_index`].
    pub fn grants_failure_store(&self, action: &str, index: &str, restricted: bool) -> bool {
        self.indices.iter().any(|g| {
            (!restricted || g.allow_restricted)
                && grant_names(g, index)
                && g.privileges.iter().any(|p| match p.as_str() {
                    "all" => true,
                    "read_failure_store" => index_grants("read", action),
                    "manage_failure_store" => index_grants("manage", action),
                    _ => false,
                })
        })
    }

    /// Whether the role holds an index privilege on `index` (a name or a pattern of names,
    /// [`grant_covers`]): a named one (directly, through `all`, or through a privilege granting
    /// every action of it) or a raw action name ([`asked_raw`]). The name in any case, on
    /// Elasticsearch ([`lowered`]).
    pub fn has_index_privilege(&self, privilege: &str, index: &str) -> bool {
        let privilege = &*self.raw.name(privilege);
        let asked = asked_raw(privilege, self.raw);
        self.indices.iter().any(|g| {
            grant_covers(g, index) && g.privileges.iter().any(|p| p == privilege || p == "all" || asked.as_ref().is_some_and(|a| index_grants_subject(p, Subject::All(a), g.raw)) || implies_index(p, privilege, g.raw))
        })
    }

    /// Whether the role holds a cluster privilege (by name or raw action name, [`asked_raw`]).
    pub fn has_cluster_privilege(&self, privilege: &str) -> bool {
        let privilege = &*self.raw.name(privilege);
        let asked = asked_raw(privilege, self.raw);
        self.cluster.iter().any(|c| c == privilege || c == "all" || asked.as_ref().is_some_and(|a| cluster_grants_subject(c, Subject::All(a), self.raw)) || implies_cluster(c, privilege, self.raw))
    }
}

/// Whether every action pattern of named privilege `b` is granted by `a`.
fn implies(table: &[Named], grants: impl Fn(&str, &str) -> bool, a: &str, b: &str) -> bool {
    let Some(nb) = table.iter().find(|n| n.name == b) else { return false };
    !nb.patterns.is_empty()
        && nb.patterns.iter().filter(|p| !p.starts_with('!')).all(|p| {
            let probe = p.trim_end_matches('*');
            grants(a, if probe.is_empty() { p } else { probe })
        })
}

fn implies_index(a: &str, b: &str, raw: Raw) -> bool {
    implies(INDEX, |p, action| index_grants_as(p, action, raw), a, b)
}

fn implies_cluster(a: &str, b: &str, raw: Raw) -> bool {
    implies(CLUSTER, |p, action| cluster_grants_as(p, action, raw), a, b)
}

/// Whether a role's index name `pattern` names `index`, as its dialect reads it. An
/// Elasticsearch role's: [`super::patterns::index_name`] (a wildcard with `?` and `\`, or a
/// Lucene regular expression between slashes). An OpenSearch role's: `*` alone, or a `/regex/`
/// in the plugin's syntax (Java's, which Rust's agrees with for the patterns roles use; `~(..)`
/// is the complement).
pub fn index_pattern_matches(pattern: &str, index: &str, raw: Raw) -> bool {
    if raw == Raw::Prefix {
        return super::patterns::index_name(pattern, index);
    }
    if pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/') {
        let inner = &pattern[1..pattern.len() - 1];
        if let Some(rest) = inner.strip_prefix("~(").and_then(|r| r.strip_suffix(')')) {
            return regex::Regex::new(&format!("^(?:{rest})$")).map(|r| !r.is_match(index)).unwrap_or(false);
        }
        return regex::Regex::new(&format!("^(?:{inner})$")).map(|r| r.is_match(index)).unwrap_or(false);
    }
    glob(pattern, index)
}

/// Whether a pattern of grant `g` may name watch records: it names a dot index (`.watch*`,
/// `.watcher-history-*`, as Elasticsearch's watcher roles do) or the grant allows restricted
/// indices.
fn names_history(g: &IndexGrant, pattern: &str) -> bool {
    g.allow_restricted || pattern.starts_with('.') || pattern.starts_with("/\\.")
}

/// Whether grant `g` names `index`: one of its patterns matches it, and for watch records
/// (`.watcher-history-*`) the pattern may name them ([`names_history`]). Watch records print
/// the requests watches sent and a branch's copy holds its parent's, so a grant of `*` (an app's
/// link, a preview's data key on a branch) doesn't read them. Not a restricted index: roles that
/// name them keep working as on Elasticsearch.
pub fn grant_names(g: &IndexGrant, index: &str) -> bool {
    let history = is_watch_history(index);
    g.names.iter().any(|n| index_pattern_matches(n, index, g.raw) && (!history || names_history(g, n)))
}

/// Whether grant `g` holds every name `asked` stands for: what `_has_privileges` asks about an
/// index name, which may itself be a pattern. On Elasticsearch the asked pattern's automaton
/// must be a subset of the entry's names' ([`super::patterns::covers`]): a holder of `a*` has
/// `a?` and `/a[0-9]/`, a holder of `a?` doesn't have `a*`. An OpenSearch role's names match
/// the asked name as written, as before.
fn grant_covers(g: &IndexGrant, asked: &str) -> bool {
    if g.raw != Raw::Prefix {
        return grant_names(g, asked);
    }
    let history = is_watch_history(asked);
    let held: Vec<&str> = g.names.iter().map(String::as_str).filter(|n| !history || names_history(g, n)).collect();
    super::patterns::covers(&held, asked)
}

/// Whether `index` holds watch records ([`grant_names`]).
pub fn is_watch_history(index: &str) -> bool {
    index.starts_with(".watcher-history-")
}

/// Restricted indices: the security indices and other internal indices roles must opt into.
pub fn is_restricted(index: &str) -> bool {
    // `.synonyms-2` (`.synonyms`) holds the synonym sets: a system index, restricted in
    // Elasticsearch. `.tasks` is restricted on Elasticsearch only (`Effective::restricted`).
    index.starts_with(".security")
        || index == super::opensearch::INDEX
        || index.starts_with(".async-search")
        || index.starts_with(".fleet-")
        || index.starts_with(".connector-secrets")
        || index.starts_with(".synonyms")
        // OpenSearch's Alerting and Notifications indices (system indices there): only their
        // plugins' APIs write them, so no grant on `*` reaches a monitor, its alerts or a channel.
        || index.starts_with(".opendistro-alerting-")
        || index.starts_with(".opensearch-alerting-")
        || index.starts_with(".opensearch-notifications-")
}

#[cfg(test)]
mod tests {
    /// An API with no listed action whose name says it changes something never gets a
    /// `monitor` action from the name-built guess: an unlisted mutator fails closed until its
    /// row lands (a read-named one may stay `monitor`).
    #[test]
    fn a_guessed_action_never_lets_monitor_change_anything() {
        const WRITES: &[&str] = &["put", "post", "delete", "create", "update", "stop", "start", "set", "clear", "close", "cancel", "reset", "execute", "invalidate", "grant", "remove", "add", "bulk", "import", "migrate", "promote", "restore", "upgrade", "activate", "deactivate", "enable", "disable"];
        let wrong: Vec<String> = crate::routes::API_NAMES
            .iter()
            .filter(|api| super::listed_action(api).is_none())
            .filter(|api| {
                let name = api.split_once('.').map_or(**api, |(_, n)| n);
                let read = ["get", "list", "query", "exists"].iter().any(|r| name.starts_with(r));
                !read && name.split('_').any(|w| WRITES.contains(&w))
            })
            .map(|api| (api, super::action_of(api).1))
            .filter(|(_, a)| a.starts_with("cluster:monitor/") || a.starts_with("indices:monitor/"))
            .map(|(api, a)| format!("{api} -> {a}"))
            .collect();
        assert!(wrong.is_empty(), "unlisted APIs that change something guessed as monitor actions:\n{}", wrong.join("\n"));
    }

    use super::*;
    use crate::obj;

    #[test]
    fn cluster_privileges_grant_actions() {
        assert!(cluster_grants("monitor", "cluster:monitor/health"));
        assert!(cluster_grants("manage", "cluster:admin/settings/update"));
        assert!(!cluster_grants("manage", "cluster:admin/xpack/security/user/put"));
        assert!(cluster_grants("all", "cluster:admin/xpack/security/user/put"));
        assert!(cluster_grants("manage_security", "cluster:admin/xpack/security/user/put"));
        assert!(cluster_grants("cluster:monitor/*", "cluster:monitor/health"));
        assert_eq!(granted_by("cluster:monitor/health", true), vec!["monitor", "manage", "all"]);
    }

    /// A raw action name in an Elasticsearch role (or an API key's descriptor) is a prefix, for
    /// cluster and index actions, when authorizing and in `_has_privileges`; an OpenSearch
    /// role's pattern matches the whole name. The prefix is a wildcard (`?` one character, `\`
    /// the next one as written), and a privilege's name is lowercased before it's resolved, a
    /// named one's too. As observed on Elasticsearch 9.5.5.
    #[tokio::test]
    async fn a_raw_action_name_is_a_prefix_as_on_elasticsearch() {
        use base64::Engine;
        // `?` is any one character, `\` takes the next one as written, and the `*` the name ends
        // with is the prefix's: a name that ends in `\` escapes it and grants nothing.
        let (health, stats) = ("cluster:monitor/health", "cluster:monitor/stats");
        for (name, action, want) in [
            ("cluster:monitor/healt?", health, true),
            ("cluster:monitor/heal??", health, true),
            ("cluster:monitor/he?lth", health, true),
            ("cluster:monitor/health?", health, false),
            ("cluster:monitor/?????", stats, true),
            ("cluster:monitor/?????", "cluster:monitor/nodes/info", true),
            ("cluster:monitor/?????", "cluster:monitor/main", false),
            ("cluster:monitor/st?t", stats, true),
            ("cluster:monitor/st?t", "cluster:monitor/state", true),
            ("cluster:monitor/st?t", health, false),
            (r"cluster:monitor/heal\th", health, true),
            (r"cluster:monitor/\health", health, true),
            (r"cluster:monitor/health\", health, false),
            (r"cluster:monitor/health\", "cluster:monitor/health/x", false),
            (r"cluster:monitor/\*", health, false),
            (r"cluster:monitor/healt\?", health, false),
            (r"cluster:monitor/heal\*", health, false),
            (r"cluster:monitor/health\\", health, false),
            ("cluster:monitor/*lth", health, true),
            ("cluster:monitor/h*h", health, true),
            ("cluster:mon*/st", stats, true),
            ("cluster:mon*/st", health, false),
        ] {
            assert_eq!(cluster_grants(name, action), want, "{name} {action}");
        }
        let (search, get, mget) = ("indices:data/read/search", "indices:data/read/get", "indices:data/read/mget");
        for (name, action, want) in [
            ("indices:data/read/searc?", search, true),
            ("indices:data/read/searc?", "indices:data/read/search/template", true),
            ("indices:data/read/searc?", get, false),
            ("indices:data/read/ge?", get, true),
            ("indices:data/read/ge?", mget, false),
            ("indices:data/read/?et", get, true),
            ("indices:data/read/?et", mget, false),
            ("indices:data/read/???", get, true),
            ("indices:data/read/???", mget, true),
            ("indices:data/read/???", "indices:data/read/tv", false),
            ("indices:data/read/get?", get, false),
            (r"indices:data/read/g\et", get, true),
            (r"indices:data/read/get\", get, false),
            (r"indices:data/read/\*", get, false),
            (r"indices:data/read/ge\?", get, false),
            (r"indices:data/read/sear\*", search, false),
            ("indices:data/read/*et", mget, true),
            ("indices:data/read/*et", search, false),
            ("indices:data/*/get", get, true),
            ("indices:data/*/get", mget, false),
            ("indices:data/read/s*h", "indices:data/read/search/template", true),
            ("indices:data/read/s*h", get, false),
        ] {
            assert_eq!(index_grants(name, action), want, "{name} {action}");
        }
        // A name in any case is the one it lowercases to, in a role as it is read. An
        // OpenSearch role's are as written.
        let upper = obj! { "cluster" => crate::arr!["MONITOR", "Cluster:Admin/Xpack/Ml/Ge"], "indices" => crate::arr![obj! { "names" => "i", "privileges" => crate::arr!["READ", "Indices:Data/Write/Ind"] }] };
        let es = Permission::of_descriptor(&upper);
        assert!(es.allows_cluster(health) && es.allows_cluster("cluster:admin/xpack/ml/get") && !es.allows_cluster("cluster:admin/xpack/ml/put"));
        assert!(es.allows_index(search, "i", false) && es.allows_index("indices:data/write/index", "i", false) && !es.allows_index("indices:data/write/delete", "i", false));
        assert!(!es.allows_index(search, "I", false), "an index name is as written");
        assert!(es.has_cluster_privilege("Monitor") && es.has_index_privilege("READ", "i") && !es.has_cluster_privilege("MANAGE"));
        let os = Permission::of_opensearch(&upper);
        assert!(!os.allows_cluster(health) && !os.allows_index(search, "i", false));
        assert!(cluster_grants("cluster:monitor/async_search/stat", "cluster:monitor/async_search/status"));
        assert!(cluster_grants("cluster:*/heal", "cluster:monitor/health"));
        assert!(!cluster_grants("cluster:monitor/health", "cluster:monitor/heal") && !cluster_grants("cluster:monitor/health", "cluster:monitor/stats"));
        assert!(index_grants("indices:data/read/search", "indices:data/read/search/template") && !index_grants("indices:data/read/ge", "indices:data/read/mget"));
        // A named privilege is its patterns, no more.
        assert!(!cluster_grants("read_ilm", "cluster:admin/ilm/get_x") && !index_grants("delete_index", "indices:admin/delete_x"));
        // A cluster privilege's raw name is a cluster action's: a role stored with a legacy
        // template family's name without its slash (the put refuses it now) grants nothing by it.
        assert!(cluster_grants("indices:admin/template/ge", "indices:admin/template/get"));
        assert!(!cluster_grants("indices:admin/template", "indices:admin/template/get") && !cluster_grants("indices:admin/template*", "indices:admin/template/get"));
        assert!(!cluster_grants("indices:data/read/sear", "indices:data/read/search"));
        // OpenSearch's are whole names.
        let os = Permission::of_opensearch(&obj! { "cluster" => crate::arr!["cluster:monitor/heal", "cluster:monitor/stat*"], "indices" => crate::arr![obj! { "names" => "i", "privileges" => crate::arr!["indices:data/read/search"] }] });
        assert!(!os.allows_cluster("cluster:monitor/health") && os.allows_cluster("cluster:monitor/stats"));
        assert!(os.allows_index("indices:data/read/search", "i", false) && !os.allows_index("indices:data/read/search/template", "i", false));

        let c = crate::Cluster::in_memory("raw").await;
        let call = async |m: &str, uri: &str, body: &str, who: &str| {
            let mut req = if body.is_empty() { crate::EsRequest::new(m, uri) } else { crate::EsRequest::json(m, uri, body.to_string()) };
            if let Some(key) = who.strip_prefix("ApiKey ") {
                req.headers.push(("Authorization".into(), format!("ApiKey {key}")));
            } else if !who.is_empty() {
                req.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{who}:pw123456")))));
            }
            let r = crate::rest::handle(&c, req).await;
            (r.status, String::from_utf8_lossy(&r.body).into_owned())
        };
        for (m, uri, body) in [
            ("PUT", "/i/_doc/1?refresh=true", r#"{"n":1}"#),
            ("PUT", "/_security/role/cheal", r#"{"cluster":["cluster:monitor/heal"]}"#),
            ("PUT", "/_security/role/isear", r#"{"indices":[{"names":["i"],"privileges":["indices:data/read/sear"]}]}"#),
            ("PUT", "/_security/role/keyer", r#"{"cluster":["manage_own_api_key","monitor"],"indices":[{"names":["i"],"privileges":["read","create_doc"]}]}"#),
            ("PUT", "/_security/role/rawowner", r#"{"cluster":["manage_own_api_key","cluster:monitor/heal"],"indices":[{"names":["i"],"privileges":["indices:data/read/sear"]}]}"#),
            ("PUT", "/_security/role/ctpl", r#"{"cluster":["indices:admin/template/ge"]}"#),
            ("PUT", "/_security/role/rupd", r#"{"indices":[{"names":["i"],"privileges":["indices:data/write/update"]}]}"#),
            ("PUT", "/_security/role/rdel", r#"{"indices":[{"names":["i"],"privileges":["indices:data/write/delete"]}]}"#),
            ("PUT", "/_security/role/rupdr", r#"{"indices":[{"names":["i"],"privileges":["indices:data/write/update","read"]}]}"#),
            ("PUT", "/_security/role/rdelr", r#"{"indices":[{"names":["i"],"privileges":["indices:data/write/delete","read"]}]}"#),
            ("PUT", "/_security/user/rupd", r#"{"password":"pw123456","roles":["rupd"]}"#),
            ("PUT", "/_security/user/rdel", r#"{"password":"pw123456","roles":["rdel"]}"#),
            ("PUT", "/_security/user/rupdr", r#"{"password":"pw123456","roles":["rupdr"]}"#),
            ("PUT", "/_security/user/rdelr", r#"{"password":"pw123456","roles":["rdelr"]}"#),
            ("PUT", "/_security/role/mg", r#"{"cluster":["manage"]}"#),
            ("PUT", "/_security/role/ms", r#"{"cluster":["manage_security"]}"#),
            ("PUT", "/_security/role/mc", r#"{"cluster":["manage_connector"]}"#),
            ("PUT", "/_security/user/rawowner", r#"{"password":"pw123456","roles":["rawowner"]}"#),
            ("PUT", "/_security/user/ctpl", r#"{"password":"pw123456","roles":["ctpl"]}"#),
            ("PUT", "/_security/user/mg", r#"{"password":"pw123456","roles":["mg"]}"#),
            ("PUT", "/_security/user/ms", r#"{"password":"pw123456","roles":["ms"]}"#),
            ("PUT", "/_security/user/mc", r#"{"password":"pw123456","roles":["mc"]}"#),
            ("PUT", "/_security/user/cheal", r#"{"password":"pw123456","roles":["cheal"]}"#),
            ("PUT", "/_security/user/isear", r#"{"password":"pw123456","roles":["isear"]}"#),
            ("PUT", "/_security/user/keyer", r#"{"password":"pw123456","roles":["keyer"]}"#),
        ] {
            let (s, b) = call(m, uri, body, "").await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
        }
        let (s, b) = call("POST", "/_security/api_key", r#"{"name":"k","role_descriptors":{"r":{"cluster":["cluster:monitor/heal"],"indices":[{"names":["i"],"privileges":["indices:data/read/sear"]}]}}}"#, "keyer").await;
        assert_eq!(s, 200, "{b}");
        let key = format!("ApiKey {}", crate::json::parse(b.as_bytes()).unwrap().unwrap().get("encoded").and_then(Value::as_str).unwrap());
        // The prefixes on the owner's side, its key asking for more: what both allow, no more.
        let (s, b) = call("POST", "/_security/api_key", r#"{"name":"wide","role_descriptors":{"r":{"cluster":["monitor"],"indices":[{"names":["i"],"privileges":["read"]}]}}}"#, "rawowner").await;
        assert_eq!(s, 200, "{b}");
        let wide = format!("ApiKey {}", crate::json::parse(b.as_bytes()).unwrap().unwrap().get("encoded").and_then(Value::as_str).unwrap());
        // A legacy template family's name needs its slash, as a cluster privilege.
        for name in ["indices:admin/template", "indices:admin/template*", "indices:admin/index_template", "indices:admin/templates/x"] {
            let (s, b) = call("PUT", "/_security/role/noslash", &format!(r#"{{"cluster":["{name}"]}}"#), "").await;
            assert!(s == 400 && b.contains(&format!("unknown cluster privilege [{name}]")), "{name}: {s} {b}");
        }
        // A name in any case: put, kept as written, resolved lowercased, by a role and by an API
        // key's descriptors; one nothing resolves is refused by the name it lowercases to.
        for (m, uri, body) in [
            ("PUT", "/_security/role/upper", r#"{"cluster":["Monitor","MANAGE_OWN_API_KEY","Cluster:Admin/Xpack/Ml/Ge"],"indices":[{"names":["i"],"privileges":["Read","Create_Doc"]}]}"#),
            ("PUT", "/_security/user/upper", r#"{"password":"pw123456","roles":["upper"]}"#),
            ("PUT", "/_security/role/q1", r#"{"cluster":["cluster:monitor/healt?"],"indices":[{"names":["i"],"privileges":["indices:data/read/searc?"]}]}"#),
            ("PUT", "/_security/user/q1", r#"{"password":"pw123456","roles":["q1"]}"#),
            ("PUT", "/_security/role/q4", r#"{"cluster":["cluster:monitor/?????"],"indices":[{"names":["i"],"privileges":["indices:data/read/???"]}]}"#),
            ("PUT", "/_security/user/q4", r#"{"password":"pw123456","roles":["q4"]}"#),
            ("PUT", "/_security/role/e2", r#"{"cluster":["cluster:monitor/health\\"],"indices":[{"names":["i"],"privileges":["indices:data/read/\\*"]}]}"#),
            ("PUT", "/_security/user/e2", r#"{"password":"pw123456","roles":["e2"]}"#),
            ("PUT", "/_security/role/e1", r#"{"cluster":["cluster:monitor/heal\\th"]}"#),
            ("PUT", "/_security/user/e1", r#"{"password":"pw123456","roles":["e1"]}"#),
            ("PUT", "/_security/role/s1", r#"{"cluster":["cluster:monitor/*lth"]}"#),
            ("PUT", "/_security/user/s1", r#"{"password":"pw123456","roles":["s1"]}"#),
        ] {
            let (s, b) = call(m, uri, body, "").await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
        }
        let (s, b) = call("GET", "/_security/role/upper", "", "").await;
        assert!(s == 200 && b.contains(r#""cluster":["Monitor","MANAGE_OWN_API_KEY","Cluster:Admin/Xpack/Ml/Ge"]"#) && b.contains(r#""privileges":["Read","Create_Doc"]"#), "{b}");
        for (body, unknown) in [
            (r#"{"cluster":["BOGUS"]}"#, "unknown cluster privilege [bogus]"),
            (r#"{"cluster":["INDICES:DATA/READ/SEARCH"]}"#, "unknown cluster privilege [indices:data/read/search]"),
            (r#"{"cluster":["cluster?monitor/health"]}"#, "unknown cluster privilege [cluster?monitor/health]"),
            (r#"{"cluster":["cluster\\:monitor/health"]}"#, r"unknown cluster privilege [cluster\\:monitor/health]"),
            (r#"{"indices":[{"names":["i"],"privileges":["BOGUS"]}]}"#, "unknown index privilege [bogus]"),
            (r#"{"indices":[{"names":["i"],"privileges":["CLUSTER:MONITOR/HEALTH"]}]}"#, "unknown index privilege [cluster:monitor/health]"),
        ] {
            let (s, b) = call("PUT", "/_security/role/nope", body, "").await;
            assert!(s == 400 && b.contains(unknown), "{body}: {s} {b}");
        }
        let (s, b) = call("POST", "/_security/api_key", r#"{"name":"upper","role_descriptors":{"r":{"cluster":["Cluster:Monitor/Heal"],"indices":[{"names":["i"],"privileges":["Indices:Data/Read/Sear"]}]}}}"#, "upper").await;
        assert_eq!(s, 200, "{b}");
        let upper_key = format!("ApiKey {}", crate::json::parse(b.as_bytes()).unwrap().unwrap().get("encoded").and_then(Value::as_str).unwrap());
        let (s, b) = call("POST", "/_security/api_key", r#"{"name":"nope","role_descriptors":{"r":{"cluster":["BOGUS"]}}}"#, "upper").await;
        assert!(s == 400 && b.contains("unknown cluster privilege [bogus]"), "{s} {b}");
        // What the roles of a user come to names them as resolved.
        let (s, b) = call("GET", "/_security/user/_privileges", "", "upper").await;
        assert!(s == 200 && b.contains(r#""cluster":["cluster:admin/xpack/ml/ge","manage_own_api_key","monitor"]"#) && b.contains(r#""privileges":["create_doc","read"]"#), "{b}");
        for (who, m, uri, body, want) in [
            ("upper", "GET", "/_cluster/health", "", 200),
            ("upper", "GET", "/_cluster/stats", "", 200),
            ("upper", "POST", "/i/_search", r#"{"size":0}"#, 200),
            ("upper", "GET", "/i/_doc/1", "", 200),
            ("upper", "PUT", "/i/_doc/1", r#"{"n":2}"#, 403),
            ("upper", "PUT", "/i/_create/7", r#"{"n":7}"#, 201),
            (upper_key.as_str(), "GET", "/_cluster/health", "", 200),
            (upper_key.as_str(), "GET", "/_cluster/stats", "", 403),
            (upper_key.as_str(), "POST", "/i/_search", r#"{"size":0}"#, 200),
            (upper_key.as_str(), "GET", "/i/_doc/1", "", 403),
            // `?` and `\` in a role's raw names.
            ("q1", "GET", "/_cluster/health", "", 200),
            ("q1", "GET", "/_cluster/stats", "", 403),
            ("q1", "POST", "/i/_search", r#"{"size":0}"#, 200),
            ("q1", "GET", "/i/_doc/1", "", 403),
            ("q4", "GET", "/_cluster/stats", "", 200),
            ("q4", "GET", "/", "", 403),
            ("q4", "GET", "/i/_doc/1", "", 200),
            ("q4", "GET", "/i/_termvectors/1", "", 403),
            ("e1", "GET", "/_cluster/health", "", 200),
            ("e2", "GET", "/_cluster/health", "", 403),
            ("e2", "POST", "/i/_search", r#"{"size":0}"#, 403),
            ("s1", "GET", "/_cluster/health", "", 200),
            ("s1", "GET", "/_cluster/stats", "", 403),
            (wide.as_str(), "GET", "/_cluster/health", "", 200),
            (wide.as_str(), "GET", "/_cluster/stats", "", 403),
            (wide.as_str(), "POST", "/i/_search", r#"{"size":0}"#, 200),
            (wide.as_str(), "GET", "/i/_doc/1", "", 403),
            ("ctpl", "GET", "/_template/nope", "", 404),
            ("ctpl", "PUT", "/_template/t", r#"{"index_patterns":["zz-*"]}"#, 403),
            ("cheal", "GET", "/_cluster/health", "", 200),
            ("cheal", "GET", "/_cluster/stats", "", 403),
            ("isear", "POST", "/i/_search", r#"{"size":0}"#, 200),
            ("isear", "POST", "/i/_search/template", r#"{"source":{"size":0}}"#, 200),
            ("isear", "GET", "/i/_doc/1", "", 403),
            (key.as_str(), "GET", "/_cluster/health", "", 200),
            (key.as_str(), "GET", "/_cluster/stats", "", 403),
            (key.as_str(), "POST", "/i/_search", r#"{"size":0}"#, 200),
            (key.as_str(), "GET", "/i/_doc/1", "", 403),
        ] {
            let (s, b) = call(m, uri, body, who).await;
            assert_eq!(s, want, "{who} {m} {uri}: {b}");
        }
        // A raw write action is a prefix of its by-query action and of nothing else a by-query
        // needs: without the search it is refused on the search, and with `read` on the bulk its
        // writes are (the named `index`, `delete` and `write` hold that one).
        for (who, uri, action) in [
            ("rupd", "/i/_update_by_query", "indices:data/read/search"),
            ("rdel", "/i/_delete_by_query", "indices:data/read/search"),
            ("rupdr", "/i/_update_by_query", "indices:data/write/bulk"),
            ("rdelr", "/i/_delete_by_query", "indices:data/write/bulk"),
            ("rupd", "/i/_delete_by_query", "indices:data/write/delete/byquery"),
            ("rdel", "/i/_update_by_query", "indices:data/write/update/byquery"),
        ] {
            let (s, b) = call("POST", uri, r#"{"query":{"term":{"n":1}}}"#, who).await;
            assert!(s == 403 && b.contains(&format!("action [{action}] is unauthorized for user [{who}] with effective roles [{who}]")) && !b.contains("\"total\""), "{who} {uri}: {s} {b}");
        }
        let (s, b) = call("GET", "/i/_doc/1", "", "").await;
        assert!(s == 200 && b.contains(r#""_version":1,"#), "{b}");
        // `_has_privileges`: a raw name asked about is that prefix, held when all of it is.
        let has = async |who: &str, body: &str, kind: &str| {
            let (s, b) = call("POST", "/_security/user/_has_privileges", body, who).await;
            assert_eq!(s, 200, "{b}");
            let v = crate::json::parse(b.as_bytes()).unwrap().unwrap();
            let held = if kind == "cluster" { v.get("cluster").cloned() } else { v.pointer(&["index", "i"]).cloned() };
            let mut held: Vec<String> = held.unwrap().as_object().unwrap().iter().filter(|(_, v)| v.as_bool() == Some(true)).map(|(k, _)| k.clone()).collect();
            held.sort();
            held.join(" ")
        };
        let asked = r#"{"cluster":["cluster:monitor/heal","cluster:monitor/health","cluster:monitor/healthy","cluster:monitor/hea","cluster:monitor/heal*","monitor"]}"#;
        assert_eq!(has("cheal", asked, "cluster").await, "cluster:monitor/heal cluster:monitor/heal* cluster:monitor/health cluster:monitor/healthy");
        // `monitor` grants `indices:admin/template/get` as that one action, not the prefix.
        let asked = r#"{"cluster":["cluster:monitor/async_search/stat","cluster:monitor/","cluster:monito","cluster:monitor/*","cluster:admin/x","indices:admin/template/get"]}"#;
        assert_eq!(has("keyer", asked, "cluster").await, "cluster:monitor/ cluster:monitor/* cluster:monitor/async_search/stat");
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/read/sea","indices:data/read/sear","indices:data/read/search","indices:data/read/search/template","read"]}]}"#;
        assert_eq!(has("isear", asked, "index").await, "indices:data/read/sear indices:data/read/search indices:data/read/search/template");
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/rea","indices:data/read/sear","indices:data/write/index","indices:data/write/index[x","indices:data/write/bulk","indices:data/write/bul"]}]}"#;
        assert_eq!(has("keyer", asked, "index").await, "indices:data/read/sear indices:data/write/bulk indices:data/write/index[x");
        // A prefix a named privilege excludes part of isn't held: `manage` leaves out the
        // security actions, so nothing that reaches them (`cluster:`, `cluster:a`, …).
        let asked = r#"{"cluster":["cluster:","cluster:a","cluster:admin/xpack/","cluster:admin/xpack/securit","cluster:admin/xpack/security","cluster:admin/xpack/security/user/put","cluster:admin/xpack/securitx","cluster:admin/xpack/ml/","cluster:monitor/","cluster:admin/settings/update","indices:admin/template/","indices:admin/template/get"]}"#;
        assert_eq!(has("mg", asked, "cluster").await, "cluster:admin/settings/update cluster:admin/xpack/ml/ cluster:admin/xpack/securitx cluster:monitor/ indices:admin/template/ indices:admin/template/get");
        let asked = r#"{"cluster":["cluster:admin/xpack/security/","cluster:admin/xpack/security/d","cluster:admin/xpack/security/delegate_pki","cluster:admin/xpack/security/delegate_pkix","cluster:admin/xpack/security/user/","cluster:admin/xpack/security/api_key/get"]}"#;
        assert_eq!(has("ms", asked, "cluster").await, "cluster:admin/xpack/security/api_key/get cluster:admin/xpack/security/delegate_pkix cluster:admin/xpack/security/user/");
        let asked = r#"{"cluster":["cluster:admin/xpack/connector/","cluster:admin/xpack/connector/secret/","cluster:admin/xpack/connector/secret/get","cluster:admin/xpack/connector/s","cluster:admin/xpack/connector/get","cluster:admin/xpack/connector/sync_job/"]}"#;
        assert_eq!(has("mc", asked, "cluster").await, "cluster:admin/xpack/connector/get cluster:admin/xpack/connector/sync_job/");
        // A name asked about in any case is the one it lowercases to, answered under the name
        // as asked; one nothing resolves is refused.
        let asked = r#"{"cluster":["MONITOR","monitor","CLUSTER:MONITOR/HEALTH","cluster:monitor/health","MANAGE","ALL","Cluster:Admin/Xpack/Ml/Get"]}"#;
        assert_eq!(has("upper", asked, "cluster").await, "CLUSTER:MONITOR/HEALTH Cluster:Admin/Xpack/Ml/Get MONITOR cluster:monitor/health monitor");
        let asked = r#"{"index":[{"names":["i"],"privileges":["READ","read","INDICES:DATA/READ/SEARCH","indices:data/read/search","WRITE","Create_Doc"]}]}"#;
        assert_eq!(has("upper", asked, "index").await, "Create_Doc INDICES:DATA/READ/SEARCH READ indices:data/read/search read");
        for (asked, unknown) in [(r#"{"cluster":["BOGUS"]}"#, "unknown cluster privilege [bogus]"), (r#"{"index":[{"names":["i"],"privileges":["BOGUS"]}]}"#, "unknown index privilege [bogus]")] {
            let (s, b) = call("POST", "/_security/user/_has_privileges", asked, "upper").await;
            assert!(s == 400 && b.contains(unknown), "{asked}: {s} {b}");
        }
        // `?` and `\` in a name asked about, and in the one held: the two wildcards compared.
        // (`held` unescapes the answer's keys, which are the names as asked.)
        let asked = r#"{"cluster":["cluster:monitor/health","cluster:monitor/healt","cluster:monitor/healt?","cluster:monitor/healthy","cluster:monitor/healtx/y","cluster:monitor/heal??","cluster:monitor/healt\\?","cluster:monitor/heal*"]}"#;
        assert_eq!(has("q1", asked, "cluster").await, r"cluster:monitor/healt? cluster:monitor/healt\? cluster:monitor/health cluster:monitor/healthy cluster:monitor/healtx/y");
        let asked = r#"{"cluster":["cluster:monitor/state","cluster:monitor/stats","cluster:monitor/main","cluster:monitor/health","cluster:monitor/?????","cluster:monitor/??????","cluster:monitor/*"]}"#;
        assert_eq!(has("q4", asked, "cluster").await, "cluster:monitor/????? cluster:monitor/?????? cluster:monitor/health cluster:monitor/state cluster:monitor/stats");
        // A name ending in `\` is the action followed by a `*`, as written: only itself.
        let asked = r#"{"cluster":["cluster:monitor/health","cluster:monitor/health\\","cluster:monitor/health\\\\","cluster:monitor/health\\\\x","cluster:monitor/health\\*","cluster:monitor/healthx"]}"#;
        assert_eq!(has("e2", asked, "cluster").await, r"cluster:monitor/health\");
        let asked = r#"{"cluster":["cluster:monitor/health","cluster:monitor/heal\\th","cluster:monitor/healthy","cluster:monitor/heal"]}"#;
        assert_eq!(has("e1", asked, "cluster").await, r"cluster:monitor/heal\th cluster:monitor/health cluster:monitor/healthy");
        let asked = r#"{"cluster":["cluster:monitor/*lth","cluster:monitor/xlth","cluster:monitor/?lth","cluster:monitor/health","cluster:monitor/xlthy","cluster:monitor/*lt","cluster:monitor/a*lth","cluster:monitor/*"]}"#;
        assert_eq!(has("s1", asked, "cluster").await, "cluster:monitor/*lth cluster:monitor/?lth cluster:monitor/a*lth cluster:monitor/health cluster:monitor/xlth cluster:monitor/xlthy");
        // Named privileges against a wildcard asked about: `monitor` covers what stays under
        // `cluster:monitor/`, and `manage` nothing that reaches a security action.
        let asked = r#"{"cluster":["cluster:monitor/?","cluster:monitor/healt?","cluster:monitor/\\*","cluster:monitor/x\\","cluster:monito?","cluster:monito?/x","cluster:?onitor/x","cluster:monitor?","indices:admin/template/ge?"]}"#;
        assert_eq!(has("keyer", asked, "cluster").await, r"cluster:monitor/? cluster:monitor/\* cluster:monitor/healt? cluster:monitor/x\");
        let asked = r#"{"cluster":["cluster:admin/xpack/ml/?","cluster:monitor/?","cluster:admin/xpack/securitx","cluster:admin/xpack/s?curitx/","cluster:?","cluster:admin/xpack/security\\/x","cluster:admin/xpack/?ecurity/x","cluster:admin/xpack/securit?/x","cluster:admin/xpack/securit?"]}"#;
        assert_eq!(has("mg", asked, "cluster").await, "cluster:admin/xpack/ml/? cluster:admin/xpack/s?curitx/ cluster:admin/xpack/securitx cluster:monitor/?");
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/read/searc?","indices:data/read/search","indices:data/read/search/template","indices:data/read/sear??","indices:data/read/searc","read"]}]}"#;
        assert_eq!(has("q1", asked, "index").await, "indices:data/read/searc? indices:data/read/search indices:data/read/search/template");
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/read/???","indices:data/read/????","indices:data/read/get","indices:data/read/mget","indices:data/read/tv"]}]}"#;
        assert_eq!(has("q4", asked, "index").await, "indices:data/read/??? indices:data/read/???? indices:data/read/get indices:data/read/mget");
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/read/\\*","indices:data/read/*","indices:data/read/get"]}]}"#;
        assert_eq!(has("e2", asked, "index").await, r"indices:data/read/\*");
        // A held `?` covers an asked `*` when what follows either way is covered: the `*`
        // standing for nothing, and for a character or more.
        for (m, uri, body) in [
            ("PUT", "/_security/role/h1", r#"{"cluster":["cluster:?"]}"#),
            ("PUT", "/_security/role/h2", r#"{"cluster":["cluster:monitor/?"]}"#),
            ("PUT", "/_security/role/h3", r#"{"cluster":["cluster:monitor/*?"]}"#),
            ("PUT", "/_security/role/h4", r#"{"cluster":["cluster:monitor/?*lth"]}"#),
            ("PUT", "/_security/role/h5", r#"{"cluster":["cluster:monitor/??"]}"#),
            ("PUT", "/_security/role/h6", r#"{"cluster":["cluster:monitor/?a"]}"#),
        ] {
            let (s, b) = call(m, uri, body, "").await;
            assert!(s < 300, "{m} {uri}: {s} {b}");
            let user = uri.rsplit('/').next().unwrap();
            let (s, b) = call("PUT", &format!("/_security/user/{user}"), &format!(r#"{{"password":"pw123456","roles":["{user}"]}}"#), "").await;
            assert_eq!(s, 200, "{user}: {b}");
        }
        assert_eq!(has("h1", r#"{"cluster":["cluster:*/health","cluster:*","cluster:**x","cluster:*?"]}"#, "cluster").await, "cluster:**x cluster:*/health cluster:*?");
        let asked = r#"{"cluster":["cluster:monitor/*alth","cluster:monitor/*","cluster:monitor/*a","cluster:monitor/*ab","cluster:monitor/a*","cluster:monitor/*?","cluster:monitor/*a*b"]}"#;
        for (who, held) in [
            ("h2", "cluster:monitor/*? cluster:monitor/*a cluster:monitor/*a*b cluster:monitor/*ab cluster:monitor/*alth cluster:monitor/a*"),
            ("h3", "cluster:monitor/*? cluster:monitor/*a cluster:monitor/*a*b cluster:monitor/*ab cluster:monitor/*alth cluster:monitor/a*"),
            ("h4", "cluster:monitor/*alth"),
            ("h5", "cluster:monitor/*a*b cluster:monitor/*ab cluster:monitor/*alth"),
            ("h6", ""),
        ] {
            assert_eq!(has(who, asked, "cluster").await, held, "{who}");
        }
        // One request compares so many patterns and no more: names as long as a request can
        // make them are refused, not answered from what was left out, and the next request has
        // its own budget.
        let long = |fill: &str| format!("cluster:monitor/{}", fill.repeat(1000));
        let (s, b) = call("PUT", "/_security/role/longr", &format!(r#"{{"cluster":["manage_own_api_key","{}","{}","{}","{}","{}"]}}"#, long("a?"), long("b?"), long("c?"), long("d?"), long("e?")), "").await;
        assert!(s < 300, "{s} {b}");
        let (s, b) = call("PUT", "/_security/user/longr", r#"{"password":"pw123456","roles":["longr"]}"#, "").await;
        assert_eq!(s, 200, "{b}");
        let (s, b) = call("POST", "/_security/user/_has_privileges", &format!(r#"{{"cluster":["{}","{}","{}","{}","{}"]}}"#, long("?v"), long("?w"), long("?x"), long("?y"), long("?z")), "longr").await;
        assert!(s == 400 && b.contains("illegal_argument_exception") && b.contains("too many or too long"), "{s} {b}");
        let (s, b) = call("POST", "/_security/user/_has_privileges", &format!(r#"{{"cluster":["{}","cluster:monitor/health"]}}"#, long("a?")), "longr").await;
        assert!(s == 200 && b.contains(r#""cluster:monitor/health":false"#) && b.contains(r#""has_all_requested":false"#), "{s} {}", &b[b.len().saturating_sub(200)..]);
        // `read`: what stays under `indices:data/read/`.
        let asked = r#"{"index":[{"names":["i"],"privileges":["indices:data/read/?","indices:data/read/\\*","indices:data/read/ge?","indices:data/rea?","indices:data/rea?/x","indices:data/write/?"]}]}"#;
        assert_eq!(has("keyer", asked, "index").await, r"indices:data/read/? indices:data/read/\* indices:data/read/ge?");
    }

    /// Watch records are reached by a grant that names them (a role of the user's, Elasticsearch's
    /// `watcher_user`) or allows restricted indices, never by `*`; `_has_privileges` agrees.
    #[test]
    fn watch_history_needs_a_grant_naming_it() {
        let role = |names: &str, restricted: bool| Permission::of_descriptor(&obj! { "indices" => crate::arr![obj! { "names" => names, "privileges" => crate::arr!["read"], "allow_restricted_indices" => restricted }] });
        let history = ".watcher-history-18-2026.11.25";
        let read = "indices:data/read/search";
        assert!(!role("*", false).allows_index(read, history, false) && !role("*", false).has_index_privilege("read", history));
        assert!(role("*", false).allows_index(read, "logs-1", false));
        assert!(role("*", true).allows_index(read, history, false));
        assert!(role(".watcher-history-*", false).allows_index(read, history, false) && role(".watcher-history-*", false).has_index_privilege("read", history));
        let watcher_user = Permission::of_descriptor(&crate::xpack::security::users::reserved_roles()["watcher_user"]);
        assert!(watcher_user.allows_index(read, history, false));
    }

    #[test]
    fn index_privileges_grant_actions() {
        assert!(index_grants("read", "indices:data/read/search"));
        assert!(!index_grants("read", "indices:data/write/index"));
        assert!(index_grants("write", "indices:data/write/bulk"));
        assert_eq!(granted_by("indices:data/read/search", false), vec!["read", "all"]);
        let p = Permission::of_descriptor(&obj! { "indices" => crate::arr![obj! { "names" => "logs-*", "privileges" => crate::arr!["read"] }] });
        assert!(p.allows_index("indices:data/read/search", "logs-1", false));
        assert!(!p.allows_index("indices:data/read/search", "other", false));
        assert!(!p.allows_index("indices:data/write/index", "logs-1", false));
        assert!(p.has_index_privilege("read", "logs-1"));
        assert!(!p.has_index_privilege("write", "logs-1"));
        let all = Permission::of_descriptor(&obj! { "cluster" => crate::arr!["manage"] });
        assert!(all.has_cluster_privilege("monitor"));
        assert!(!all.has_cluster_privilege("manage_security"));
    }

    #[test]
    fn manage_own_api_key_is_conditional() {
        let own = Permission::of_descriptor(&obj! { "cluster" => crate::arr!["manage_own_api_key"] });
        assert!(!own.allows_cluster("cluster:admin/xpack/security/api_key/get"));
        assert!(!own.allows_cluster("cluster:admin/xpack/security/api_key/grant"));
        assert!(!own.has_cluster_privilege("manage_api_key"));
        assert!(own.has_cluster_privilege("manage_own_api_key"));
        let manage = Permission::of_descriptor(&obj! { "cluster" => crate::arr!["manage_api_key"] });
        assert!(manage.allows_cluster("cluster:admin/xpack/security/api_key/get"));
    }

    #[test]
    fn regex_patterns() {
        for raw in [Raw::Prefix, Raw::Whole] {
            assert!(index_pattern_matches("/~(([.]|ilm-history-).*)/", "logs", raw));
            assert!(!index_pattern_matches("/~(([.]|ilm-history-).*)/", ".kibana", raw));
            assert!(index_pattern_matches("/lo.*/", "logs", raw));
        }
    }

    /// A role's index names are read as its dialect reads them: Elasticsearch's `?` is one
    /// character and its `/…/` a Lucene regular expression (`^` and `$` are characters, there
    /// is no `(?i)`); an OpenSearch role's are as they were. `_has_privileges` asked about a
    /// pattern holds it when every name it stands for is held. The table Elasticsearch 9.5.5
    /// answered is `patterns::tests`.
    #[test]
    fn index_names_are_read_as_the_dialect_reads_them() {
        let role = |names: &str, raw: Raw| Permission::read(&crate::json::parse(format!(r#"{{"indices":[{{"names":{names},"privileges":["read"]}}]}}"#).as_bytes()).unwrap().unwrap(), raw);
        let read = "indices:data/read/search";
        for (names, index, es, os) in [
            (r#"["a?"]"#, "a1", true, false),
            (r#"["a?"]"#, "a12", false, false),
            (r#"["a\\1*"]"#, "a1", true, false),
            (r#"["a\\1"]"#, "a1", false, false),
            (r#"["/^a1$/"]"#, "a1", false, true),
            (r#"["/(?i)a1/"]"#, "A1", false, true),
            (r#"["/[[:alpha:]]1/"]"#, "a1", false, true),
            (r#"["/a&b/"]"#, "a&b", false, true),
            (r#"["/a<1-20>/"]"#, "a11", true, false),
            (r#"["A1"]"#, "a1", false, false),
            // A reserved role's name (`kibana_system`): an intersection with a complement.
            (r#"["/metrics-.*&~(metrics-endpoint\\.metadata_current_default.*)/"]"#, "metrics-x", true, false),
            (r#"["/metrics-.*&~(metrics-endpoint\\.metadata_current_default.*)/"]"#, "metrics-endpoint.metadata_current_default-1", false, false),
            (r#"["a*"]"#, "a1", true, true),
        ] {
            assert_eq!(role(names, Raw::Prefix).allows_index(read, index, false), es, "{names} names {index} on Elasticsearch");
            assert_eq!(role(names, Raw::Whole).allows_index(read, index, false), os, "{names} names {index} on OpenSearch");
        }
        for (names, asked, has) in [(r#"["a*"]"#, "a?", true), (r#"["a?"]"#, "a*", false), (r#"["a?"]"#, "/a[0-9]/", true), (r#"["/a[0-9]/"]"#, "a?", false), (r#"["a?","a??"]"#, "/a.{1,2}/", true), (r#"["*"]"#, "", false)] {
            assert_eq!(role(names, Raw::Prefix).has_index_privilege("read", asked), has, "{names} asked {asked}");
        }
    }

    #[test]
    fn actions_of_apis() {
        assert_eq!(action_of("cluster.health"), (Scope::Cluster, "cluster:monitor/health".to_string()));
        // Closed by default: never any authenticated caller's, wherever its own check goes.
        assert_eq!(action_of("async_search.status"), (Scope::Cluster, "cluster:monitor/async_search/status".to_string()));
        assert_eq!(action_of("search").0, Scope::Index);
        assert!(cluster_grants("manage_security", &action_of("security.put_user").1));
        assert!(!cluster_grants("manage", &action_of("security.put_user").1));
        assert!(cluster_grants("monitor", &action_of("cluster.health").1));
        assert!(cluster_grants("manage_ml", &action_of("ml.put_job").1));
        assert!(cluster_grants("monitor_ml", &action_of("ml.get_jobs").1));
        assert!(!cluster_grants("monitor_ml", &action_of("ml.put_job").1));
    }

    /// "granted by" lists of Elasticsearch 9.5.5's 403s (a user without roles).
    #[test]
    fn granted_by_matches_elasticsearch() {
        let cases = [
            ("cluster:admin/xpack/security/api_key/get", "read_security,manage_api_key,manage_security,all"),
            ("cluster:monitor/health", "monitor,manage,all"),
            ("cluster:admin/xpack/connector/secret/get", "read_connector_secrets,manage,all"),
            ("cluster:admin/xpack/security/user/query", "read_security,manage_security,all"),
            ("cluster:admin/xpack/security/token/invalidate", "delegate_pki,manage_saml,manage_token,manage_security,all"),
        ];
        for (action, want) in cases {
            assert_eq!(granted_by(action, true).join(","), want, "{action}");
        }
        assert_eq!(action_of("connector.secret_post"), (Scope::Cluster, "cluster:admin/xpack/connector/secret/post".to_string()));
        assert_eq!(action_of("search_application.search").0, Scope::Index);
        assert_eq!(action_of("indices.put_index_template").0, Scope::Cluster);
        assert!(!cluster_grants("manage_connector", "cluster:admin/xpack/connector/secret/get"));
    }
}

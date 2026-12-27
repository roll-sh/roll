//! Deeply nested request bodies must never overflow the stack: a stack overflow aborts the
//! process, taking every tenant on the node with it. Each scenario runs on a 2 MiB thread, the
//! size of a tokio worker's stack, in whatever profile the tests are built with.

use search_es::json::{Value, parse};
use search_es::{Cluster, EsRequest};

fn nest(open: &str, close: &str, inner: &str, n: usize) -> String {
    let mut s = String::with_capacity((open.len() + close.len()) * n + inner.len());
    for _ in 0..n {
        s.push_str(open);
    }
    s.push_str(inner);
    for _ in 0..n {
        s.push_str(close);
    }
    s
}

/// Runs the requests in order on a 2 MiB stack; returns (status, body) of each.
fn run(reqs: Vec<(&'static str, &'static str, String)>) -> Vec<(u16, Value)> {
    run_in(search_es::Dialect::Elasticsearch, reqs.into_iter().map(|(m, u, b)| (m, u.to_string(), b)).collect())
}

/// [`run`] on a cluster of `dialect`.
fn run_in(dialect: search_es::Dialect, reqs: Vec<(&'static str, String, String)>) -> Vec<(u16, Value)> {
    run_on(2 << 20, dialect, reqs)
}

/// [`run_in`] on a stack of `stack` bytes.
fn run_on(stack: usize, dialect: search_es::Dialect, reqs: Vec<(&'static str, String, String)>) -> Vec<(u16, Value)> {
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let mut cfg = search_es::ClusterConfig::new("deep");
                cfg.unsealed_secrets = true;
                cfg.dialect = dialect;
                let c = Cluster::open(cfg, std::sync::Arc::new(search_es::MemoryStore::new())).await.unwrap();
                let mut out = Vec::new();
                for (m, uri, body) in reqs {
                    let r = if body.is_empty() { EsRequest::new(m, &uri) } else { EsRequest::json(m, &uri, body) };
                    let resp = search_es::handle(&c, r).await;
                    let v = parse(&resp.body).ok().flatten().unwrap_or(Value::Null);
                    out.push((resp.status, v));
                }
                out
            })
        })
        .unwrap()
        .join()
        .expect("no stack overflow")
}

fn reason(v: &Value, path: &[&str]) -> String {
    v.pointer(path).and_then(Value::as_str).unwrap_or_default().to_string()
}

#[test]
fn values_nested_to_the_parser_limit() {
    let s = nest("{\"a\":", "}", "1", 990);
    let v = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let v = parse(s.as_bytes()).unwrap().unwrap();
            let c = v.clone();
            assert!(c == v);
            assert_eq!(v.to_json().len(), s.len());
            let _ = v.to_pretty_json();
            let _ = v.to_es_string();
            let mut cbor = Vec::new();
            search_es::xcontent::cbor::write_cbor(&mut cbor, &v);
            assert!(search_es::xcontent::cbor::read_cbor(&cbor).unwrap() == v);
            true
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(v);
}

#[test]
fn deep_settings_and_meta() {
    let deep = nest("{\"a\":", "}", "1", 990);
    let r = run(vec![
        ("PUT", "/_cluster/settings", format!("{{\"persistent\":{deep}}}")),
        ("PUT", "/_ingest/pipeline/deep-p", format!("{{\"processors\":[],\"_meta\":{deep}}}")),
        ("GET", "/_ingest/pipeline/deep-p", String::new()),
        ("PUT", "/deep-i", format!("{{\"mappings\":{{\"_meta\":{deep}}}}}")),
        ("GET", "/deep-i/_mapping?pretty", String::new()),
        ("GET", "/_cluster/state?format=yaml", String::new()),
    ]);
    assert_eq!(r[0].0, 400);
    assert!(reason(&r[0].1, &["error", "reason"]).starts_with("persistent setting [a.a.a."), "{:?}", r[0]);
    assert_eq!(r.iter().skip(1).map(|x| x.0).collect::<Vec<_>>(), vec![200, 200, 200, 200, 200]);
}

#[test]
fn mapping_depth_is_checked_while_parsing() {
    // Elasticsearch: one level past the limit is caught by validation, two by the parser
    // (`MappingParserContext.incrementMappingObjectDepth`, objects only).
    let props = |n| format!("{{\"mappings\":{}}}", nest("{\"properties\":{\"a\":", "}}", "{\"type\":\"keyword\"}", n));
    let r = run(vec![("PUT", "/deep-a", props(20)), ("PUT", "/deep-b", props(21)), ("PUT", "/deep-c", props(22)), ("PUT", "/deep-d", props(400))]);
    assert_eq!(r[0].0, 200);
    assert_eq!(r[1].0, 400);
    assert_eq!(
        reason(&r[1].1, &["error", "reason"]),
        "Limit of mapping depth [20] has been exceeded due to object field [a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a]"
    );
    for x in &r[2..] {
        assert_eq!(x.0, 400);
        assert_eq!(reason(&x.1, &["error", "type"]), "mapper_parsing_exception");
        assert_eq!(reason(&x.1, &["error", "reason"]), "Failed to parse mapping: Limit of mapping depth [20] has been exceeded");
        assert_eq!(reason(&x.1, &["error", "caused_by", "type"]), "mapper_parsing_exception");
        assert_eq!(reason(&x.1, &["error", "caused_by", "reason"]), "Limit of mapping depth [20] has been exceeded");
    }
    // Nested objects don't count while parsing; the validation catches them.
    let nested = format!("{{\"mappings\":{{{}}}}}", nest("\"properties\":{\"a\":{\"type\":\"nested\",", "}}", "\"properties\":{}", 400));
    let r = run(vec![("PUT", "/deep-n", nested)]);
    assert_eq!(r[0].0, 400);
    assert!(reason(&r[0].1, &["error", "reason"]).starts_with("Limit of mapping depth [20] has been exceeded due to object field"), "{:?}", r[0]);
}

#[test]
fn deep_alias_filters() {
    let intervals = |n| {
        format!(
            "{{\"actions\":[{{\"add\":{{\"index\":\"deep-i\",\"alias\":\"deep-a{n}\",\"filter\":{{\"intervals\":{{\"f\":{}}}}}}}}}]}}",
            nest("{\"all_of\":{\"intervals\":[", "]}}", "{\"match\":{\"query\":\"x\"}}", n)
        )
    };
    let geo = format!(
        "{{\"actions\":[{{\"add\":{{\"index\":\"deep-i\",\"alias\":\"deep-g\",\"filter\":{{\"geo_shape\":{{\"f\":{{\"shape\":{{\"type\":\"polygon\",\"coordinates\":{}}}}}}}}}}}}}]}}",
        nest("[", "]", "1", 800)
    );
    let wkt = format!(
        "{{\"actions\":[{{\"add\":{{\"index\":\"deep-i\",\"alias\":\"deep-w\",\"filter\":{{\"geo_shape\":{{\"f\":{{\"shape\":\"{}\"}}}}}}}}}}]}}",
        nest("GEOMETRYCOLLECTION (", ")", "POINT (1 2)", 5000)
    );
    let r = run(vec![
        ("PUT", "/deep-i", String::new()),
        ("POST", "/_aliases", intervals(150)),
        ("POST", "/_aliases", intervals(330)),
        ("GET", "/_alias/deep-a150", String::new()),
        ("POST", "/_aliases", geo),
        ("POST", "/_aliases", wkt),
    ]);
    assert_eq!(r.iter().take(4).map(|x| x.0).collect::<Vec<_>>(), vec![200, 200, 200, 200]);
    assert_eq!(r[4].0, 400);
    assert_eq!(r[5].0, 400);
    assert_eq!(reason(&r[5].1, &["error", "caused_by", "reason"]), "java.text.ParseException: maximum nested depth of 1000 exceeded", "{:?}", r[5]);
}

fn chain(item: &str, sep: &str, n: usize) -> String {
    vec![item; n].join(sep)
}

/// The query languages bound how deep they nest (parentheses, prefix operators, the chains an
/// operator folds, subqueries and views): far past the limit is a 400, not a stack overflow,
/// and just inside it every step that walks the tree fits a worker's stack.
#[test]
fn query_languages_bound_their_nesting() {
    let q = |s: String| Value::Str(s).to_json();
    let esql = |s: String| ("POST", "/_query".to_string(), format!("{{\"query\":{}}}", q(s)));
    let sql = |s: String| ("POST", "/_sql".to_string(), format!("{{\"query\":{}}}", q(s)));
    let eql = |s: String| ("POST", "/ql/_eql/search".to_string(), format!("{{\"query\":{}}}", q(s)));
    let search = |kind: &str, s: String| ("POST", "/ql/_search".to_string(), format!("{{\"query\":{{\"{kind}\":{{\"query\":{}}}}}}}", q(s)));
    let parens = |n, inner: &str| nest("(", ")", inner, n);
    let far: Vec<(&'static str, String, String)> = vec![
        esql(format!("ROW a = {}", parens(20_000, "1"))),
        esql(format!("ROW a = {}true", "NOT ".repeat(20_000))),
        esql(format!("ROW a = {}1", "- ".repeat(20_000))),
        esql(format!("ROW a = {}", chain("1", " + ", 100_000))),
        // An `IN` list's items don't restart the count of the chain around them.
        esql(format!("FROM ql | WHERE {}", chain("n IN (1)", " AND ", 100_000))),
        esql(format!("FROM {}", nest("(FROM ", ")", "ql", 5_000))),
        esql(format!("ROW a = 1 | {}", nest("FORK (", ")", "LIMIT 1", 20_000))),
        esql(format!("ROW a = {}", chain("1", " + ", 301))),
        esql(format!("PROMQL index=ql step=1m {}", nest("sum(", ")", "x", 20_000))),
        sql(format!("SELECT {}", parens(20_000, "1"))),
        sql(format!("SELECT {}", chain("1", " + ", 100_000))),
        eql(format!("any where {}", parens(20_000, "true"))),
        eql(format!("any where {}", parens(51, "true"))),
        sql(format!("SELECT {}", parens(151, "1"))),
        eql(format!("any where {}", chain("n == 1", " and ", 100_000))),
        search("kql", format!("{}k:a", "not ".repeat(20_000))),
        search("query_string", parens(20_000, "a")),
        search("simple_query_string", parens(20_000, "a")),
    ];
    let near: Vec<(&'static str, String, String)> = vec![
        esql(format!("ROW a = {}", parens(290, "1"))),
        esql(format!("ROW a = {}true", "NOT ".repeat(290))),
        esql(format!("ROW a = {}", chain("1", " + ", 290))),
        esql(format!("ROW a = {}", parens(140, &chain("1", " + ", 140)))),
        sql(format!("SELECT {}", parens(140, "1"))),
        sql(format!("SELECT {}", chain("1", " + ", 240))),
        eql(format!("any where {}", parens(45, "true"))),
        search("kql", format!("{}k:a", "not ".repeat(290))),
        // The limits are inclusive, and count nesting, not chains.
        esql(format!("ROW a = {}", parens(300, "1"))),
        esql(format!("ROW a = {}", chain("1", " + ", 300))),
        esql(format!("FROM ql | WHERE ({}) AND ({})", chain("n == 1", " OR ", 160), chain("k == \"a\"", " OR ", 160))),
        esql(format!("FROM ql | WHERE {} | LIMIT 1", chain("n == 1", " OR ", 299))),
        esql(format!("FROM ql | WHERE {}", parens(299, "MATCH(k, \"a\")"))),
        sql(format!("SELECT * FROM ql WHERE {}", chain("n = 1", " OR ", 251))),
        sql(format!("SELECT * FROM ql WHERE {}", chain("n = 1", " OR ", 900))),
        ("POST", "/_sql/translate".to_string(), format!("{{\"query\":{}}}", q(format!("SELECT * FROM ql WHERE {}", chain("n = 1", " OR ", 900))))),
        sql(format!("SELECT {}", parens(150, "1"))),
        eql(format!("any where {}", chain("n == 1", " or ", 251))),
        eql(format!("any where {}", parens(50, "true"))),
        search("query_string", parens(50, "a")),
        search("simple_query_string", parens(50, "a")),
    ];
    let mut reqs = vec![
        ("PUT", "/ql".to_string(), r#"{"mappings":{"properties":{"@timestamp":{"type":"date"},"k":{"type":"keyword"},"n":{"type":"long"},"event.category":{"type":"keyword"}}}}"#.to_string()),
        ("PUT", "/ql/_doc/1?refresh=true".to_string(), r#"{"@timestamp":"2026-01-01","k":"a","n":1,"event.category":"x"}"#.to_string()),
    ];
    // Views that run one another: 40 deep is refused, 10 deep runs.
    for i in (0..40).rev() {
        let from = if i == 39 { "ql".to_string() } else { format!("v{}", i + 1) };
        reqs.push(("PUT", format!("/_query/view/v{i}"), format!("{{\"query\":\"FROM {from}\"}}")));
    }
    let (n_far, n_near) = (far.len(), near.len());
    reqs.extend(far);
    reqs.extend(near);
    reqs.push(esql("FROM v0".into()));
    reqs.push(esql("FROM v30 | LIMIT 1".into()));
    let r = run_in(search_es::Dialect::Elasticsearch, reqs);
    let r = &r[42..];
    let too_deep = |v: &Value| {
        let t = v.to_json();
        t.contains("exceeded the maximum expression depth") || t.contains("deeper than") || t.contains("levels deep") || t.contains("chains more than")
    };
    for (i, (s, v)) in r[..n_far].iter().enumerate() {
        assert!((400..500).contains(s) && too_deep(v), "far #{i}: {s} {}", v.to_json());
    }
    for (i, (s, v)) in r[n_far..n_far + n_near].iter().enumerate() {
        assert!(!too_deep(v) && *s < 500, "near #{i}: {s} {}", v.to_json());
    }
    let views = &r[n_far + n_near..];
    assert!(views[0].0 == 400 && too_deep(&views[0].1), "{:?}", views[0]);
    assert_eq!(views[1].0, 200, "{}", views[1].1.to_json());

    // OpenSearch's PPL, in both its expression grammar and the `search` command's.
    let ppl = |s: String| ("POST", "/_plugins/_ppl".to_string(), format!("{{\"query\":{}}}", q(s)));
    let r = run_in(
        search_es::Dialect::OpenSearch,
        vec![
            ("PUT", "/ql".to_string(), r#"{"mappings":{"properties":{"n":{"type":"long"}}}}"#.to_string()),
            ppl(format!("source=ql | where {}", parens(20_000, "n = 1"))),
            ppl(format!("source=ql | eval x = {}", chain("n", " + ", 100_000))),
            ppl(format!("search source=ql {}n=1", "NOT ".repeat(20_000))),
            ppl(format!("source=ql | where {}", parens(51, "n = 1"))),
            ppl(format!("source=ql | where {}", parens(50, "n = 1"))),
        ],
    );
    for (s, v) in &r[1..5] {
        assert!((400..500).contains(s) && too_deep(v), "{s} {}", v.to_json());
    }
    assert_eq!(r[5].0, 200, "{:?}", r[5]);
}

/// At the limit every query language answers on half a worker's stack, planned, profiled and
/// translated too.
#[test]
fn the_deepest_conditions_leave_half_a_stack() {
    let body = |q: String| format!("{{\"query\":{}}}", Value::Str(q).to_json());
    // `and` inside `or` inside `and` …, `n` parentheses deep.
    let mixed = |n: usize, eq: &str| {
        let open: String = (0..n).map(|i| if i.is_multiple_of(2) { format!("(n {eq} 1 or ") } else { format!("(n {eq} 2 and ") }).collect();
        format!("{open}n {eq} 1{}", ")".repeat(n))
    };
    let index = || {
        [
            ("PUT", "/half".to_string(), r#"{"mappings":{"properties":{"@timestamp":{"type":"date"},"n":{"type":"long"},"event.category":{"type":"keyword"}}}}"#.to_string()),
            ("PUT", "/half/_doc/1?refresh=true".to_string(), r#"{"@timestamp":"2026-01-01","n":1,"event.category":"x"}"#.to_string()),
        ]
    };
    let answered = |what: &str, r: Vec<(u16, Value)>| {
        for (i, (s, v)) in r[2..].iter().enumerate() {
            let t = v.to_json();
            assert!(*s < 500 && !t.contains("maximum expression depth"), "{what} #{i}: {s} {t}");
        }
    };
    let es = [
        ("POST", "/half/_eql/search".to_string(), body(format!("any where {}", mixed(50, "==")))),
        ("POST", "/half/_eql/search".to_string(), body(format!("sequence [any where {}] [any where {}]", mixed(50, "=="), mixed(50, "==")))),
        ("POST", "/_sql".to_string(), body(format!("SELECT n FROM half WHERE {}", mixed(150, "=")))),
        ("POST", "/_sql/translate".to_string(), body(format!("SELECT n FROM half WHERE {}", mixed(150, "=")))),
        ("POST", "/_query".to_string(), body(format!("FROM half | WHERE {}", mixed(145, "==")))),
    ];
    answered("Elasticsearch", run_on(1 << 20, search_es::Dialect::Elasticsearch, index().into_iter().chain(es).collect()));

    let ppl = |q: String| {
        let profiled = |k: &str| ("POST", "/_plugins/_ppl".to_string(), format!("{{\"query\":{},\"{k}\":true}}", Value::Str(q.clone()).to_json()));
        [("POST", "/_plugins/_ppl".to_string(), body(q.clone())), ("POST", "/_plugins/_ppl/_explain".to_string(), body(q.clone())), profiled("profile"), profiled("analyze")]
    };
    let os = [
        ppl(format!("source=half | where {} | fields n", mixed(50, "="))),
        ppl(format!("source=half | eval a = {} | stats count() by a", mixed(50, "="))),
        ppl(format!("search source=half {} | fields n", mixed(50, "="))),
    ];
    answered("OpenSearch", run_on(1 << 20, search_es::Dialect::OpenSearch, index().into_iter().chain(os.into_iter().flatten()).collect()));
}

/// A long list of conditions without nesting is one level: EQL and PPL find what it asks for.
#[test]
fn long_flat_conditions_run() {
    let list = |op: &str, first: i64, joined: &str| (first..first + 200).map(|i| format!("n {op} {i}")).collect::<Vec<_>>().join(joined);
    let body = |q: String| format!("{{\"query\":{}}}", Value::Str(q).to_json());
    let index = || {
        [
            ("PUT", "/flat-c".to_string(), r#"{"mappings":{"properties":{"@timestamp":{"type":"date"},"n":{"type":"long"},"event.category":{"type":"keyword"}}}}"#.to_string()),
            ("PUT", "/flat-c/_doc/1".to_string(), r#"{"@timestamp":"2026-01-01","n":7,"event.category":"x"}"#.to_string()),
            ("PUT", "/flat-c/_doc/2?refresh=true".to_string(), r#"{"@timestamp":"2026-01-01","n":700,"event.category":"x"}"#.to_string()),
        ]
    };

    let eql = |c: String| ("POST", "/flat-c/_eql/search".to_string(), body(format!("any where {c}")));
    let r = run_in(search_es::Dialect::Elasticsearch, index().into_iter().chain([eql(list("==", 0, " or ")), eql(list("<", 100, " and "))]).collect());
    for (s, v) in &r[3..] {
        assert_eq!((*s, v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64)), (200, Some(1)), "{}", v.to_json());
    }

    let ppl = |q: String| ("POST", "/_plugins/_ppl".to_string(), body(q));
    let r = run_in(
        search_es::Dialect::OpenSearch,
        index()
            .into_iter()
            .chain([
                ppl(format!("source=flat-c | where {} | fields n", list("=", 0, " or "))),
                ppl(format!("source=flat-c | where {} | fields n", list("<", 100, " and "))),
                ppl(format!("search source=flat-c {} | fields n", list("=", 0, " or "))),
                ppl(format!("search source=flat-c {} | fields n", list("<", 100, " and "))),
            ])
            .collect(),
    );
    for (s, v) in &r[3..] {
        assert_eq!((*s, v.get("datarows").map(Value::to_json)), (200, Some("[[7]]".to_string())), "{}", v.to_json());
    }
}

/// An operand that stands in several conditions (`BETWEEN`'s, a list of patterns') means the same
/// in each.
#[test]
fn between_and_pattern_lists_choose_their_rows() {
    let mut reqs = vec![("PUT", "/lists".to_string(), r#"{"mappings":{"properties":{"k":{"type":"keyword"},"n":{"type":"long"}}}}"#.to_string())];
    for (n, k) in ["a1", "b2", "ab3", "c4", "d5"].iter().enumerate() {
        reqs.push(("PUT", format!("/lists/_doc/{n}?refresh=true"), format!(r#"{{"k":"{k}","n":{}}}"#, n + 1)));
    }
    let made = reqs.len();
    let sql = [
        ("n BETWEEN 2 AND 4", "[]", "[[2],[3],[4]]"),
        ("n NOT BETWEEN 2 AND 4", "[]", "[[1],[5]]"),
        ("n * 2 BETWEEN 3 AND 6", "[]", "[[2],[3]]"),
        ("n BETWEEN ? AND ?", "[2,3]", "[[2],[3]]"),
        ("(n BETWEEN 1 AND 3) = (n BETWEEN 2 AND 5)", "[]", "[[2],[3]]"),
    ];
    let esql = [
        (r#"k LIKE ("a*", "?2")"#, "[]", "[[1],[2],[3]]"),
        (r#"k NOT LIKE ("a*", "?2")"#, "[]", "[[4],[5]]"),
        (r#"k RLIKE ("a.*", "c[0-9]")"#, "[]", "[[1],[3],[4]]"),
        (r#"TO_UPPER(k) LIKE ("A*", "C4")"#, "[]", "[[1],[3],[4]]"),
        (r#"(k LIKE ("a*", "b*")) == (n < 3)"#, "[]", "[[1],[2],[4],[5]]"),
        ("k LIKE (?a, ?b) AND n != ?n AND n < ?n + 10", r#"[{"a":"a*"},{"b":"?2"},{"n":1}]"#, "[[2],[3]]"),
    ];
    let request = |path: &str, q: String, params: &str| ("POST", path.to_string(), format!("{{\"query\":{},\"params\":{params}}}", Value::Str(q).to_json()));
    reqs.extend(sql.iter().map(|(c, params, _)| request("/_sql", format!("SELECT n FROM lists WHERE {c} ORDER BY n"), params)));
    reqs.push(request("/_sql", "SELECT n % 2 AS m, COUNT(*) AS c FROM lists GROUP BY m ORDER BY m".to_string(), "[]"));
    reqs.extend(esql.iter().map(|(c, params, _)| request("/_query", format!("FROM lists | WHERE {c} | SORT n | KEEP n"), params)));
    let r = run_in(search_es::Dialect::Elasticsearch, reqs);
    let want = sql.iter().map(|x| ("rows", x.2)).chain([("rows", "[[0,2],[1,3]]")]).chain(esql.iter().map(|x| ("values", x.2)));
    for (i, ((s, v), (rows, want))) in r[made..].iter().zip(want).enumerate() {
        assert_eq!((*s, v.get(rows).map(Value::to_json)), (200, Some(want.to_string())), "#{i}: {}", v.to_json());
    }
}

/// A query at the limit runs, highlighted and explained; one level more is a 400 that names the
/// limit.
#[test]
fn text_queries_nest_to_their_limit() {
    let groups = |n: usize| {
        let (open, close) = ((0..n).map(|i| if i.is_multiple_of(2) { "(a OR " } else { "(b AND " }).collect::<String>(), ")".repeat(n));
        format!(r#"{{"query_string":{{"default_field":"t","query":"{open}c{close}"}}}}"#)
    };
    let simple = |n: usize| {
        let (open, close) = ((0..n).map(|i| if i.is_multiple_of(2) { "a | (" } else { "b + (" }).collect::<String>(), ")".repeat(n));
        format!(r#"{{"simple_query_string":{{"fields":["t"],"query":"{open}c{close}"}}}}"#)
    };
    // The innermost rule is a level of its own.
    let rules = |n: usize| format!(r#"{{"intervals":{{"t":{}}}}}"#, nest(r#"{"match":{"query":"a","filter":{"not_containing":"#, "}}}", r#"{"match":{"query":"x"}}"#, n - 1));
    let search = |q: String| ("POST", "/deep-t/_search", format!(r#"{{"explain":true,"query":{q},"highlight":{{"fields":{{"t":{{}}}}}}}}"#));
    let r = run(vec![
        ("PUT", "/deep-t", r#"{"mappings":{"properties":{"t":{"type":"text"}}}}"#.to_string()),
        ("PUT", "/deep-t/_doc/1?refresh=true", r#"{"t":"a b c"}"#.to_string()),
        search(groups(50)),
        search(simple(50)),
        search(rules(40)),
        search(groups(51)),
        search(simple(51)),
        search(rules(41)),
    ]);
    for (s, v) in &r[2..5] {
        assert_eq!((*s, v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64)), (200, Some(1)), "{}", v.to_json());
    }
    for ((s, v), says) in r[5..].iter().zip(["nests groups deeper than 50 levels", "nests deeper than 50 levels", "nest deeper than 40 levels"]) {
        let text = v.to_json();
        assert!(*s == 400 && text.contains(says) && !text.contains("stack") && !text.contains("overflow"), "{s} {text}");
    }
}

/// A long query without nesting is one level, however many words it has.
#[test]
fn long_flat_text_queries_run() {
    let words: Vec<String> = (0..200).map(|i| format!("w{i}")).collect();
    let of = |kind: &str, q: String| ("POST", "/flat-t/_search", format!(r#"{{"query":{{"{kind}":{{"fields":["t"],"query":"{q}"}}}}}}"#));
    let pairs: Vec<String> = words[..100].iter().map(|w| format!("t:{w}")).collect();
    let r = run(vec![
        ("PUT", "/flat-t", r#"{"mappings":{"properties":{"t":{"type":"text"}}}}"#.to_string()),
        ("PUT", "/flat-t/_doc/1?refresh=true", format!(r#"{{"t":"{}"}}"#, words.join(" "))),
        of("query_string", words.join(" OR ")),
        of("query_string", words.join(" AND ")),
        of("query_string", words.join(" ")),
        of("query_string", pairs.join(" AND ")),
        of("simple_query_string", words.join(" | ")),
        of("simple_query_string", words.join(" + ")),
        of("simple_query_string", words.join(" ")),
    ]);
    for (s, v) in &r[2..] {
        assert_eq!((*s, v.pointer(&["hits", "total", "value"]).and_then(Value::as_i64)), (200, Some(1)), "{}", v.to_json());
    }
}

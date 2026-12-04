//! Search applications (`_application/search_application`) and behavioral analytics
//! collections (`_application/analytics`).
//!
//! A search application is a stored search template over an alias: putting one points an
//! alias named after the application at its indices (as Elasticsearch does), `_search` renders
//! the template with the request's params over the template's defaults, checks them against the
//! application's dictionary (a JSON schema: `type`, `enum`, `required`,
//! `additionalProperties`, `properties`, `items`, with the validator's messages; `_search`
//! checks the request's params, `_render_query` the merged ones) and runs the
//! search on the alias. `_render_query` returns the rendered search body with the query in its
//! canonical form.
//!
//! An analytics collection *is* its event data stream (`behavioral_analytics-events-<name>`),
//! created from the built-in `behavioral_analytics-events-default` template (installed on first
//! use); events are validated and indexed into it.

use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xpack::{enc, internal, store};

pub const APPS: &str = "search_application";

const DEFAULT_TEMPLATE: &str = "{\n  \"query\": {\n    \"query_string\": {\n        \"query\": \"{{query_string}}\",\n        \"default_field\": \"{{default_field}}\"\n        }\n    }\n}\n";

fn not_found(name: &str) -> EsError {
    EsError::resource_not_found(name.to_string())
}

fn normalize_template(t: Option<&Value>) -> Value {
    let Some(Value::Obj(t)) = t else {
        return obj! { "script" => obj! { "source" => DEFAULT_TEMPLATE, "lang" => "mustache", "params" => obj! { "query_string" => "*", "default_field" => "*" } } };
    };
    let mut out = Map::new();
    if let Some(Value::Obj(script)) = t.get("script") {
        let mut s = Map::new();
        let source = script.get("source").cloned().unwrap_or(Value::Null);
        let is_obj = matches!(source, Value::Obj(_));
        s.insert("source".into(), source);
        s.insert("lang".into(), script.get("lang").cloned().unwrap_or_else(|| Value::from("mustache")));
        if let Some(o) = script.get("options") {
            s.insert("options".into(), o.clone());
        } else if is_obj {
            s.insert("options".into(), obj! { "content_type" => "application/json;charset=utf-8" });
        }
        if let Some(p) = script.get("params") {
            s.insert("params".into(), p.clone());
        }
        out.insert("script".into(), Value::Obj(s));
    }
    if let Some(d) = t.get("dictionary") {
        out.insert("dictionary".into(), d.clone());
    }
    Value::Obj(out)
}

/// `SearchApplicationTemplate` parsing: only inline mustache scripts, a dictionary that is a
/// valid JSON schema, and a script at all (`PutSearchApplicationAction.Request.validate`).
fn validate_template(ctx: &Ctx, t: Option<&Value>) -> EsResult<()> {
    let Some(Value::Obj(t)) = t else { return Ok(()) };
    let loc = crate::xpack::value_loc(ctx, "template");
    let wrap = |inner: EsError| EsError::x_content_parse(loc.0, loc.1, "[search_application] failed to parse field [template]").caused_by(inner);
    if let Some(Value::Obj(script)) = t.get("script") {
        let built = |cause: EsError| wrap(EsError::x_content_parse_bare("Failed to build [search_template] after last required field arrived").caused_by(cause));
        if script.get("lang").and_then(Value::as_str).is_some_and(|l| l != "mustache") {
            return Err(built(EsError::illegal_argument("only [mustache] scripting language is supported")));
        }
        if script.contains_key("id") {
            return Err(built(EsError::illegal_argument("only [inline] script type is supported")));
        }
    }
    if let Some(d) = t.get("dictionary") {
        // The dictionary is checked once it is read: the parser is at its closing brace.
        use crate::json::locate::Seg;
        let end = ctx.raw_json().and_then(|src| crate::json::locate::value_end(src, &[Seg::Key("template"), Seg::Key("dictionary")])).unwrap_or(loc);
        let dict_error = |cause: EsError| {
            EsError::x_content_parse(end.0, end.1, "[search_application] failed to parse field [template]").caused_by(EsError::x_content_parse(end.0, end.1, "[search_template] failed to parse field [dictionary]").caused_by(cause))
        };
        let mut errors = Vec::new();
        meta_schema_errors(d, "$", &mut errors);
        if !errors.is_empty() {
            return Err(dict_error(validation_exception(&errors)));
        }
        // Every `pattern` compiles when the application is saved, so a search never meets one
        // it can't run (an unsupported one fails closed here, not open there).
        if let Some((pat, why)) = bad_pattern(d) {
            let reason = format!("{why}\n{pat}");
            return Err(dict_error(EsError::java(400, "json_schema_exception", format!("java.util.regex.PatternSyntaxException: {reason}")).caused_by(EsError::java(400, "pattern_syntax_exception", reason))));
        }
    }
    if !t.contains_key("script") {
        return Err(EsError::action_request_validation(&["script required for template".into()]));
    }
    Ok(())
}

/// Elasticsearch's `ValidationException` (`validation_exception`, numbered errors): an
/// `IllegalArgumentException`, so a root cause stops above it.
fn validation_exception(errors: &[String]) -> EsError {
    let mut reason = String::from("Validation Failed: ");
    for (i, e) in errors.iter().enumerate() {
        reason.push_str(&format!("{}: {e};", i + 1));
    }
    EsError::java(400, "validation_exception", reason)
}

/// What the JSON Schema draft 7 meta-schema reports for a dictionary: `type` must name JSON
/// types (networknt's two messages per bad type).
fn meta_schema_errors(schema: &Value, path: &str, errors: &mut Vec<String>) {
    const TYPES: [&str; 7] = ["array", "boolean", "integer", "null", "number", "object", "string"];
    let Value::Obj(m) = schema else { return };
    if let Some(t) = m.get("type") {
        let bad = match t {
            Value::Str(s) => !TYPES.contains(&s.as_str()),
            Value::Arr(a) => a.iter().any(|x| x.as_str().is_none_or(|s| !TYPES.contains(&s))),
            _ => true,
        };
        if bad {
            errors.push(format!("{path}.type: does not have a value in the enumeration [{}]", TYPES.join(", ")));
            errors.push(format!("{path}.type: should be valid to any of the schemas array"));
        }
    }
    if let Some(Value::Obj(props)) = m.get("properties") {
        for (k, v) in props {
            meta_schema_errors(v, &format!("{path}.properties.{k}"), errors);
        }
    }
    if let Some(items) = m.get("items") {
        meta_schema_errors(items, &format!("{path}.items"), errors);
    }
    // Draft 7's `nonNegativeInteger` and `number` keywords.
    for k in ["maxItems", "maxLength", "maxProperties", "minItems", "minLength", "minProperties"] {
        match m.get(k) {
            Some(v @ Value::Num(n)) if json_type(v) == "integer" => {
                if n.as_f64() < 0.0 {
                    errors.push(format!("{path}.{k}: must have a minimum value of 0"));
                }
            }
            Some(v) => errors.push(format!("{path}.{k}: {} found, integer expected", json_type(v))),
            None => {}
        }
    }
    for k in ["exclusiveMaximum", "exclusiveMinimum", "maximum", "minimum", "multipleOf"] {
        match m.get(k) {
            Some(Value::Num(n)) => {
                if k == "multipleOf" && n.as_f64() <= 0.0 {
                    errors.push(format!("{path}.{k}: must have a exclusive minimum value of 0"));
                }
            }
            Some(v) => errors.push(format!("{path}.{k}: {} found, number expected", json_type(v))),
            None => {}
        }
    }
    if let Some(v) = m.get("pattern").filter(|v| !matches!(v, Value::Str(_))) {
        errors.push(format!("{path}.pattern: {} found, string expected", json_type(v)));
    }
}

/// The first `pattern` of a dictionary that doesn't compile, and why. roll compiles them with
/// Rust's `regex` (linear time): Java's lookaround, backreferences and possessive quantifiers
/// are refused rather than skipped.
fn bad_pattern(schema: &Value) -> Option<(String, String)> {
    let Value::Obj(m) = schema else { return None };
    if let Some(Value::Str(p)) = m.get("pattern")
        && let Err(e) = pattern(p)
    {
        let why = e.lines().last().unwrap_or("invalid").trim().to_string();
        return Some((p.clone(), format!("roll can't run this pattern ({why}; lookaround, backreferences and possessive quantifiers aren't supported)")));
    }
    let props = m.get("properties").and_then(Value::as_object).into_iter().flat_map(|p| p.values());
    props.chain(m.get("items")).find_map(bad_pattern)
}

/// A dictionary pattern compiled, with Java's ASCII `\d`, `\w` and `\s` (cached: a search
/// checks every value against it).
fn pattern(p: &str) -> Result<regex::Regex, String> {
    static CACHE: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, Result<regex::Regex, String>>>> = std::sync::LazyLock::new(Default::default);
    if let Some(r) = CACHE.lock().get(p) {
        return r.clone();
    }
    let r = if possessive(p) {
        Err("possessive quantifiers aren't supported".to_string())
    } else {
        regex::Regex::new(&java_classes(p)).map_err(|e| e.to_string())
    };
    let mut c = CACHE.lock();
    if c.len() >= 512 {
        c.clear();
    }
    c.insert(p.to_string(), r.clone());
    r
}

/// Whether `p` has a possessive quantifier (`a++`, `a*+`, `a?+`, `a{2}+`): Rust's `regex` reads
/// `a++` as `(a+)+`, which matches differently.
fn possessive(p: &str) -> bool {
    let (mut in_class, mut prev_quantifier, mut chars) = (false, false, p.chars());
    while let Some(c) = chars.next() {
        let quantifier = match c {
            '\\' => {
                chars.next();
                false
            }
            '[' if !in_class => {
                in_class = true;
                false
            }
            ']' if in_class => {
                in_class = false;
                false
            }
            '+' if !in_class && prev_quantifier => return true,
            '+' | '*' | '?' | '}' if !in_class => true,
            _ => false,
        };
        prev_quantifier = quantifier;
    }
    false
}

/// `\d`, `\w` and `\s` (and their negations) as Java reads them: ASCII only.
fn java_classes(p: &str) -> String {
    let (mut out, mut in_class, mut chars) = (String::with_capacity(p.len()), false, p.chars());
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('d' | 'D' | 'w' | 'W' | 's' | 'S')) => {
                    let set = match e.to_ascii_lowercase() {
                        'd' => "0-9",
                        'w' => "0-9A-Za-z_",
                        _ => " \\t\\n\\x0B\\f\\r",
                    };
                    match (in_class, e.is_ascii_uppercase()) {
                        (true, false) => out.push_str(set),
                        // A negated class inside a class: Rust's nested class.
                        (true, true) => out.push_str(&format!("[^{set}]")),
                        (false, false) => out.push_str(&format!("[{set}]")),
                        (false, true) => out.push_str(&format!("[^{set}]")),
                    }
                }
                Some(e) => {
                    out.push('\\');
                    out.push(e);
                }
                None => out.push('\\'),
            },
            '[' if !in_class => {
                in_class = true;
                out.push(c);
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub async fn put(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    let create = ctx.bool_param("create", false)?;
    let body = ctx.body_map()?.unwrap_or_default();
    for k in body.keys() {
        if !matches!(k.as_str(), "indices" | "analytics_collection_name" | "template" | "updated_at_millis" | "name" | "experiments") {
            return Err(crate::xpack::unknown_field(ctx, "search_application", k));
        }
    }
    let indices: Vec<String> = match body.get("indices") {
        Some(Value::Arr(a)) if !a.is_empty() => a.iter().map(Value::to_es_string).collect(),
        Some(Value::Str(s)) => vec![s.clone()],
        _ => return Err(EsError::action_request_validation(&["indices are missing".into()])),
    };
    validate_template(ctx, body.get("template"))?;
    if body.get("template").is_none_or(Value::is_null) {
        ctx.warn("Using default search application template which is subject to change. We recommend storing a template to avoid breaking changes.");
    }
    let st = ctx.state();
    // The application reads through an alias of its name: authorized as adding that alias over
    // the indices its expressions resolve to now (no alias wider than its indices, none over
    // document or field level security).
    let opts = crate::meta::resolve::IndicesOptions { ignore_unavailable: true, allow_no_indices: true, ..crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN };
    let targets: Vec<String> = indices
        .iter()
        .flat_map(|i| crate::meta::resolve::resolve(&st, std::slice::from_ref(i), &opts, ctx.now_ms).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| vec![i.clone()]))
        .collect();
    crate::xpack::security::AliasAuth::of(ctx).check(&st, true, &targets, std::slice::from_ref(&name))?;
    for i in &indices {
        let exists = st.metadata.indices.contains_key(i) || st.metadata.data_streams.contains_key(i) || st.metadata.indices.values().any(|x| x.aliases.contains_key(i))
            || (i.contains('*') && st.metadata.indices.keys().any(|n| crate::xcontent::filter::glob_match(i, n)));
        if !exists {
            return Err(EsError::illegal_argument(format!("no such index [{i}]")).caused_by(EsError::index_not_found(i)));
        }
    }
    if create && st.metadata.xpack.get(APPS, &name).is_some() {
        let uuid = st.metadata.indices.get(".search-app-1").map(|i| i.uuid.clone()).unwrap_or_default();
        return Err(EsError::new(409, "version_conflict_engine_exception", format!("[{name}]: version conflict, document already exists (current version [1])"))
            .with_meta("index_uuid", uuid)
            .with_meta("shard", "0")
            .with_meta("index", ".search-app-1"));
    }
    let previous: Vec<String> = st.metadata.indices.values().filter(|i| i.aliases.contains_key(&name)).map(|i| i.name.clone()).collect();
    // A/B tests (roll's extension, `super::experiments`), checked against the dictionary and
    // what's running now.
    let experiments = match body.get("experiments") {
        None | Some(Value::Null) => None,
        Some(e) => {
            let template = normalize_template(body.get("template"));
            let stored = st.metadata.xpack.get(APPS, &name).map(super::experiments::of).unwrap_or_default();
            Some(super::experiments::parse(e, template.get("dictionary"), &stored, ctx.now_ms, check)?)
        }
    };
    drop(st);
    let mut app = Map::new();
    app.insert("name".into(), name.clone().into());
    app.insert("indices".into(), Value::Arr(indices.iter().map(|i| Value::from(i.as_str())).collect()));
    if let Some(a) = body.get("analytics_collection_name") {
        app.insert("analytics_collection_name".into(), a.clone());
    }
    app.insert("updated_at_millis".into(), ctx.now_ms.into());
    app.insert("template".into(), normalize_template(body.get("template")));
    if let Some(e) = experiments {
        app.insert("experiments".into(), e);
    }
    // The alias named after the application points at exactly its indices.
    let mut actions: Vec<Value> = previous.iter().filter(|p| !indices.contains(p)).map(|p| obj! { "remove" => obj! { "index" => p.clone(), "alias" => name.clone() } }).collect();
    actions.push(obj! { "add" => obj! { "indices" => Value::Arr(indices.iter().map(|i| Value::from(i.as_str())).collect()), "alias" => name.clone() } });
    internal::call(ctx.cluster, "POST", "/_aliases", Some(&obj! { "actions" => Value::Arr(actions) })).await?;
    let now = ctx.now_ms;
    let created = ctx.cluster.update(move |st| store::put(st, APPS, &name, Value::Obj(app), now)).await?;
    Ok(Reply::Body(if created { 201 } else { 200 }, obj! { "result" => if created { "created" } else { "updated" } }))
}

pub fn get(ctx: &Ctx) -> EsResult<Reply> {
    let name = ctx.path_param("name").unwrap_or_default();
    let app = ctx.state().metadata.xpack.get(APPS, name).cloned().ok_or_else(|| not_found(name))?;
    if app.pointer(&["template", "script", "source"]).and_then(Value::as_str) == Some(DEFAULT_TEMPLATE) {
        ctx.warn("Using default search application template which is subject to change. We recommend storing a template to avoid breaking changes.");
    }
    Reply::ok(app)
}

pub fn list(ctx: &Ctx) -> EsResult<Reply> {
    let from = ctx.int_param("from", 0)?.max(0) as usize;
    let size = ctx.int_param("size", 100)?.max(0) as usize;
    let q = ctx.query("q").unwrap_or("*");
    let st = ctx.state();
    let all: Vec<Value> = st
        .metadata
        .xpack
        .iter(APPS)
        .filter(|(k, _)| crate::xcontent::filter::glob_match(q, k))
        .map(|(_, a)| {
            let mut m = Map::new();
            for k in ["name", "analytics_collection_name", "updated_at_millis"] {
                if let Some(v) = a.get(k) {
                    m.insert(k.into(), v.clone());
                }
            }
            Value::Obj(m)
        })
        .collect();
    let count = all.len();
    Reply::ok(obj! { "count" => count, "results" => Value::Arr(all.into_iter().skip(from).take(size).collect()) })
}

pub async fn delete(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    if ctx.state().metadata.xpack.get(APPS, &name).is_none() {
        return Err(not_found(&name));
    }
    let _ = internal::call(ctx.cluster, "DELETE", &format!("/_all/_alias/{}", enc(&name)), None).await;
    ctx.cluster
        .update(move |st| {
            store::remove(st, APPS, &name);
            Ok(())
        })
        .await?;
    Reply::acknowledged()
}

// --- rendering ---------------------------------------------------------------------------------

/// The template's defaults overlaid with the request's params.
fn merged_params(app: &Value, req: &Map) -> Map {
    let mut p = app.pointer(&["template", "script", "params"]).and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(Value::Obj(rp)) = req.get("params") {
        for (k, v) in rp {
            p.insert(k.clone(), v.clone());
        }
    }
    p
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Num(n) if n.is_integer() => "integer",
        Value::Num(_) => "number",
        Value::Str(_) => "string",
        Value::Arr(_) => "array",
        Value::Obj(_) => "object",
    }
}

/// A JSON schema check of the keywords dictionaries use, with networknt's messages (as
/// Elasticsearch 9.5.5 answers them). With several failures, Elasticsearch's order comes from
/// hashed sets; this one checks a value's keywords in a fixed order that agrees with it on the
/// cases compared: `additionalProperties`, `const`, `enum`, the exclusive bounds, `uniqueItems`,
/// `items`, `maxItems`, `minItems`, the string checks, the property counts, `multipleOf`,
/// `maximum`, `minimum`, `properties`, `required`, `type`. `format` isn't checked.
fn validate(schema: &Value, v: &Value, path: &str, errors: &mut Vec<String>) {
    let num = |k: &str| schema.get(k).and_then(Value::as_f64);
    // A bound as the schema wrote it (`10`, `2.5`); `multipleOf` prints as a Java double.
    let shown = |k: &str| schema.get(k).map(Value::to_es_string).unwrap_or_default();
    let props = schema.get("properties").and_then(Value::as_object);
    if let (Value::Obj(m), Some(Value::Bool(false))) = (v, schema.get("additionalProperties")) {
        for k in m.keys() {
            if props.is_none_or(|p| !p.contains_key(k)) {
                errors.push(format!("{path}.{k}: is not defined in the schema and the schema does not allow additional properties"));
            }
        }
    }
    if let Some(c) = schema.get("const")
        && c != v
    {
        errors.push(format!("{path}: must be a constant value {}", c.to_es_string()));
    }
    if let Some(Value::Arr(options)) = schema.get("enum")
        && !options.contains(v)
    {
        let list: Vec<String> = options.iter().map(Value::to_es_string).collect();
        errors.push(format!("{path}: does not have a value in the enumeration [{}]", list.join(", ")));
    }
    let x = match v {
        Value::Num(n) => Some(n.as_f64()),
        _ => None,
    };
    if let (Some(x), Some(b)) = (x, num("exclusiveMaximum"))
        && x >= b
    {
        errors.push(format!("{path}: must have a exclusive maximum value of {}", shown("exclusiveMaximum")));
    }
    if let (Some(x), Some(b)) = (x, num("exclusiveMinimum"))
        && x <= b
    {
        errors.push(format!("{path}: must have a exclusive minimum value of {}", shown("exclusiveMinimum")));
    }
    if let Value::Arr(items) = v {
        if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) && items.iter().enumerate().any(|(i, a)| items[..i].contains(a)) {
            errors.push(format!("{path}: the items in the array must be unique"));
        }
        if let Some(item_schema @ Value::Obj(_)) = schema.get("items") {
            for (i, it) in items.iter().enumerate() {
                validate(item_schema, it, &format!("{path}[{i}]"), errors);
            }
        }
        if let Some(n) = num("maxItems")
            && items.len() as f64 > n
        {
            errors.push(format!("{path}: there must be a maximum of {} items in the array", shown("maxItems")));
        }
        if let Some(n) = num("minItems")
            && (items.len() as f64) < n
        {
            errors.push(format!("{path}: there must be a minimum of {} items in the array", shown("minItems")));
        }
    }
    if let Value::Str(text) = v {
        let chars = text.chars().count() as f64;
        if let Some(n) = num("maxLength")
            && chars > n
        {
            errors.push(format!("{path}: may only be {} characters long", shown("maxLength")));
        }
        if let Some(n) = num("minLength")
            && chars < n
        {
            errors.push(format!("{path}: must be at least {} characters long", shown("minLength")));
        }
        // networknt finds the pattern anywhere in the string (`Matcher.find`). A pattern that
        // doesn't compile (saved before patterns were checked) matches nothing.
        if let Some(pat) = schema.get("pattern").and_then(Value::as_str)
            && !pattern(pat).is_ok_and(|re| re.is_match(text))
        {
            errors.push(format!("{path}: does not match the regex pattern {pat}"));
        }
    }
    if let Value::Obj(m) = v {
        if let Some(n) = num("maxProperties")
            && m.len() as f64 > n
        {
            errors.push(format!("{path}: may only have a maximum of {} properties", shown("maxProperties")));
        }
        if let Some(n) = num("minProperties")
            && (m.len() as f64) < n
        {
            errors.push(format!("{path}: should have a minimum of {} properties", shown("minProperties")));
        }
    }
    if let (Some(x), Some(d)) = (x, num("multipleOf"))
        && d > 0.0
        && ((x / d) - (x / d).round()).abs() > 1e-9
    {
        errors.push(format!("{path}: must be multiple of {}", crate::json::write::java_double(d)));
    }
    if let (Some(x), Some(b)) = (x, num("maximum"))
        && x > b
    {
        errors.push(format!("{path}: must have a maximum value of {}", shown("maximum")));
    }
    if let (Some(x), Some(b)) = (x, num("minimum"))
        && x < b
    {
        errors.push(format!("{path}: must have a minimum value of {}", shown("minimum")));
    }
    if let (Value::Obj(m), Some(p)) = (v, props) {
        for (k, sub) in p {
            match (m.get(k), sub) {
                (Some(val), Value::Obj(_)) => validate(sub, val, &format!("{path}.{k}"), errors),
                // A `false` schema rejects any value.
                (Some(_), Value::Bool(false)) => errors.push(format!("{path}.{k}: schema for '{k}' is false")),
                _ => {}
            }
        }
    }
    if let (Value::Obj(m), Some(Value::Arr(req))) = (v, schema.get("required")) {
        for r in req {
            let r = r.to_es_string();
            if !m.contains_key(&r) {
                errors.push(format!("{path}.{r}: is missing but it is required"));
            }
        }
    }
    if let Some(t) = schema.get("type") {
        let types: Vec<String> = match t {
            Value::Arr(a) => a.iter().map(Value::to_es_string).collect(),
            other => vec![other.to_es_string()],
        };
        let actual = json_type(v);
        if !types.iter().any(|t| t == actual || (t == "number" && actual == "integer")) {
            errors.push(format!("{path}: {actual} found, {} expected", types.join(", ")));
        }
    }
}

fn check(dict: Option<&Value>, params: &Map) -> EsResult<()> {
    let Some(dict) = dict else { return Ok(()) };
    let mut errors = Vec::new();
    validate(dict, &Value::Obj(params.clone()), "$", &mut errors);
    if errors.is_empty() {
        return Ok(());
    }
    let numbered: String = errors.iter().enumerate().map(|(i, e)| format!("{}: {e};", i + 1)).collect();
    Err(EsError::new(400, "validation_exception", format!("Validation Failed: {numbered}")))
}

/// Renders the template. `_render_query` validates the merged params against the dictionary,
/// `_search` only the request's (as Elasticsearch does).
pub(crate) fn render(ctx: &Ctx, app: &Value, req: &Map, validate_merged: bool) -> EsResult<Value> {
    let params = merged_params(app, req);
    let dict = app.pointer(&["template", "dictionary"]);
    if validate_merged {
        check(dict, &params)?;
    } else {
        check(dict, &req.get("params").and_then(Value::as_object).cloned().unwrap_or_default())?;
    }
    let mut tb = Map::new();
    tb.insert("source".into(), app.pointer(&["template", "script", "source"]).cloned().unwrap_or(Value::Null));
    tb.insert("params".into(), Value::Obj(params));
    // `SearchTemplateHelper.stripTrailingComma`: list sections may leave a comma before `]`.
    let text = strip_trailing_commas(&crate::search::misc::render_template_text(ctx, &tb, None)?);
    // A key rendered twice keeps its last value (the body is read as a map); a parse error never
    // shows the rendered body, which can hold the owner's own filters (Jackson 2.16's default).
    match crate::json::parse::parse_with(text.as_bytes(), true) {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Ok(Value::Obj(Map::new())),
        Err(e) => {
            let msg = format!("{}\n at [Source: REDACTED (`StreamReadFeature.INCLUDE_SOURCE_IN_LOCATION` disabled); line: {}, column: {}]", e.message, e.line, e.column);
            let kind = if e.eof { "json_e_o_f_exception" } else { "json_parse_exception" };
            Err(EsError::x_content_parse(e.line, e.column, msg.clone()).caused_by(EsError::new(400, kind, msg)))
        }
    }
}

/// Drops commas that only whitespace separates from a closing `]` or `}` (outside strings), as
/// Jackson's `ALLOW_TRAILING_COMMA` reads them.
fn strip_trailing_commas(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let (mut in_str, mut esc, mut start) = (false, false, 0);
    for (i, &c) in b.iter().enumerate() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b',' if b[i + 1..].iter().find(|x| !x.is_ascii_whitespace()).is_some_and(|x| matches!(x, b']' | b'}')) => {
                out.push_str(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push_str(&s[start..]);
    out
}

/// The search body in `SearchSourceBuilder`'s field order, with the query in canonical form.
fn canonical(body: Value) -> EsResult<Value> {
    let Value::Obj(mut m) = body else { return Ok(body) };
    if let Some(q) = m.get("query").cloned() {
        let (parsed, _) = crate::query::parse_query(&q, None, &[crate::json::locate::Seg::Key("query")])?;
        m.insert("query".into(), parsed.to_value());
    }
    if let Some(a) = m.shift_remove("aggs") {
        m.insert("aggregations".into(), a);
    }
    if let Some(s) = m.get("sort").cloned() {
        let list = match s {
            Value::Arr(a) => a,
            other => vec![other],
        };
        let norm: Vec<Value> = list
            .into_iter()
            .map(|e| match e {
                Value::Str(f) => {
                    let order = if f == "_score" { "desc" } else { "asc" };
                    let mut o = Map::new();
                    o.insert(f, obj! { "order" => order });
                    Value::Obj(o)
                }
                Value::Obj(o) => Value::Obj(
                    o.into_iter()
                        .map(|(k, v)| match v {
                            Value::Str(order) => (k, obj! { "order" => order }),
                            other => (k, other),
                        })
                        .collect(),
                ),
                other => other,
            })
            .collect();
        m.insert("sort".into(), Value::Arr(norm));
    }
    const ORDER: &[&str] = &[
        "from", "size", "timeout", "terminate_after", "query", "post_filter", "knn", "min_score", "version", "seq_no_primary_term", "explain", "_source", "stored_fields",
        "docvalue_fields", "script_fields", "fields", "sort", "track_scores", "track_total_hits", "search_after", "indices_boost", "aggregations", "highlight", "suggest", "rescore",
        "ext", "collapse", "slice", "point_in_time", "runtime_mappings", "retriever", "rank",
    ];
    let mut out = Map::new();
    for k in ORDER {
        if let Some(v) = m.shift_remove(*k) {
            out.insert(k.to_string(), v);
        }
    }
    out.extend(m);
    Ok(Value::Obj(out))
}

fn app_of(ctx: &Ctx) -> EsResult<Value> {
    let name = ctx.path_param("name").unwrap_or_default();
    ctx.state().metadata.xpack.get(APPS, name).cloned().ok_or_else(|| not_found(name))
}

pub fn render_query(ctx: &Ctx) -> EsResult<Reply> {
    let app = app_of(ctx)?;
    let req = ctx.body_map()?.unwrap_or_default();
    let body = render(ctx, &app, &req, true)?;
    Reply::ok(canonical(body)?)
}

pub async fn search(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let app = app_of(ctx)?;
    let req = ctx.body_map()?.unwrap_or_default();
    let name = ctx.path_param("name").unwrap_or_default();
    // A running experiment picks the caller's variant ([`super::experiments`]).
    let assigned = super::experiments::running(&app, ctx.now_ms).and_then(|e| super::experiments::identity(ctx, &e).map(|t| (e, t)));
    let body = match &assigned {
        Some((e, token)) => {
            // The request's params, with the variant's over them, pass the dictionary.
            let (app, req) = super::experiments::apply(&app, &req, e.assign(name, token));
            render(ctx, &app, &req, false)?
        }
        None => render(ctx, &app, &req, false)?,
    };
    let mut uri = format!("/{}/_search", enc(name));
    if ctx.bool_param("typed_keys", false)? {
        uri.push_str("?typed_keys=true");
    }
    let started = std::time::Instant::now();
    let out = internal::call(ctx.cluster, "POST", &uri, Some(&body)).await?;
    if let Some((e, token)) = &assigned {
        let hits = out.pointer(&["hits", "total", "value"]).and_then(Value::as_i64).map_or_else(|| out.pointer(&["hits", "hits"]).and_then(Value::as_array).map_or(0, Vec::len) as u64, |n| n.max(0) as u64);
        let v = e.assign(name, token);
        let query = crate::analytics::query_text(ctx.request.header(crate::analytics::QUERY_HEADER), None, Some(&body)).unwrap_or_default();
        let key = (name.to_string(), e.id.clone(), v.name.clone());
        ctx.cluster.analytics.record_variant_search(&key, super::experiments::trial_key(name, &e.id, token, &query), hits, started.elapsed());
        ctx.add_header(super::experiments::EXPERIMENT_HEADER, e.id.clone());
        ctx.add_header(super::experiments::VARIANT_HEADER, v.name.clone());
    }
    Reply::ok(out)
}

// --- behavioral analytics ----------------------------------------------------------------------

const EVENTS_PREFIX: &str = "behavioral_analytics-events-";
const EVENTS_TEMPLATE: &str = "behavioral_analytics-events-default";

/// `m` with the `first` keys (those present) in that order, then the rest.
fn reorder(m: &Map, first: &[&str]) -> Value {
    let mut out = Map::new();
    for k in first {
        if let Some(v) = m.get(*k) {
            out.insert((*k).to_string(), v.clone());
        }
    }
    for (k, v) in m {
        if !out.contains_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Obj(out)
}

/// How many analytics collections exist (their event data streams).
pub fn collection_count(st: &crate::meta::ClusterState) -> usize {
    st.metadata.data_streams.keys().filter(|k| k.starts_with(EVENTS_PREFIX)).count()
}

fn events_stream(name: &str) -> String {
    format!("{EVENTS_PREFIX}{name}")
}

/// Installs the built-in template event data streams are created from.
async fn ensure_events_template(ctx: &Ctx<'_>) -> EsResult<()> {
    if ctx.state().metadata.index_templates.contains_key(EVENTS_TEMPLATE) {
        return Ok(());
    }
    let keyword = obj! { "type" => "keyword" };
    let t = obj! {
        "index_patterns" => crate::arr!["behavioral_analytics-events-*"],
        "priority" => 100,
        "version" => 3,
        "_meta" => obj! { "managed" => true, "description" => "Built-in template applied by default to behavioral analytics event data streams." },
        "data_stream" => obj! { "hidden" => false, "allow_custom_routing" => true },
        "allow_auto_create" => false,
        "template" => obj! {
            "settings" => obj! { "index.hidden" => true },
            "mappings" => obj! {
                "dynamic" => "false",
                "properties" => obj! {
                    "@timestamp" => obj! { "type" => "date" },
                    "event" => obj! { "properties" => obj! { "action" => keyword.clone() } },
                    "session" => obj! { "properties" => obj! { "id" => keyword.clone() } },
                    "user" => obj! { "properties" => obj! { "id" => keyword.clone() } },
                    "data_stream" => obj! { "properties" => obj! {
                        "type" => obj! { "type" => "constant_keyword", "value" => "behavioral_analytics" },
                        "dataset" => obj! { "type" => "constant_keyword", "value" => "events" },
                        "namespace" => obj! { "type" => "constant_keyword" },
                    } },
                },
            },
        },
    };
    internal::call_system(ctx.cluster, "PUT", &format!("/_index_template/{EVENTS_TEMPLATE}"), Some(&t)).await.map(|_| ())
}

pub async fn put_analytics(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    if ctx.state().metadata.data_streams.contains_key(&events_stream(&name)) {
        return Err(EsError::resource_already_exists(format!("analytics collection [{name}] already exists")));
    }
    ensure_events_template(ctx).await?;
    internal::call_system(ctx.cluster, "PUT", &format!("/_data_stream/{}", enc(&events_stream(&name))), None).await?;
    Ok(Reply::Body(201, obj! { "acknowledged" => true, "name" => name }))
}

pub fn get_analytics(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let names = ctx.list_param("name").unwrap_or_default();
    let mut out = Map::new();
    for ds in st.metadata.data_streams.keys() {
        let Some(n) = ds.strip_prefix(EVENTS_PREFIX) else { continue };
        if names.is_empty() || names.iter().any(|p| crate::xcontent::filter::glob_match(p, n)) {
            out.insert(n.to_string(), obj! { "event_data_stream" => obj! { "name" => ds.clone() } });
        }
    }
    for n in &names {
        if !n.contains('*') && !out.contains_key(n) {
            return Err(EsError::resource_not_found(format!("no such analytics collection [{n}]")));
        }
    }
    Reply::ok(Value::Obj(out))
}

pub async fn delete_analytics(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    if !ctx.state().metadata.data_streams.contains_key(&events_stream(&name)) {
        return Err(EsError::resource_not_found(format!("analytics collection [{name}] does not exists")));
    }
    internal::call_system(ctx.cluster, "DELETE", &format!("/_data_stream/{}", enc(&events_stream(&name))), None).await?;
    Reply::acknowledged()
}

/// The fields each event type requires (`AnalyticsEventParser`s).
fn required_fields(event_type: &str) -> &'static [&'static str] {
    match event_type {
        "page_view" => &["session", "user", "page"],
        "search" => &["session", "user", "search"],
        "search_click" | "roll_conversion" => &["session", "user", "search"],
        _ => &[],
    }
}

pub async fn post_event(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("collection_name").unwrap_or_default().to_string();
    let ty = ctx.path_param("event_type").unwrap_or_default().to_string();
    let debug = ctx.bool_param("debug", false)?;
    // `PostAnalyticsEventAction.Request.validate` runs before the collection is looked up.
    // `roll_conversion` is roll's (`super::experiments`).
    if !matches!(ty.as_str(), "page_view" | "search" | "search_click" | "roll_conversion") {
        return Err(EsError::action_request_validation(&[format!("invalid event type: [{ty}]")]));
    }
    // A browser key's event (`limits.events`): its own, counted, never stored.
    let browser = crate::xpack::security::browser::policy(ctx);
    if let Some(p) = &browser {
        if !p.events {
            return Err(crate::xpack::security::browser::refused("posting analytics events (its limits.events is off)"));
        }
        if !matches!(ty.as_str(), "search_click" | "roll_conversion") {
            return Err(crate::xpack::security::browser::refused(format!("a [{ty}] event (only search_click and roll_conversion)")));
        }
        if ctx.body.len() > crate::xpack::security::browser::MAX_EVENT_BYTES {
            return Err(EsError::illegal_argument(format!("a browser key's event is at most [{}] bytes", crate::xpack::security::browser::MAX_EVENT_BYTES)));
        }
    }
    if !ctx.state().metadata.data_streams.contains_key(&events_stream(&name)) {
        return Err(EsError::resource_not_found(format!("no such analytics collection [{name}]")));
    }
    let body = ctx.body_map()?.unwrap_or_default();
    let optional: &[&str] = match ty.as_str() {
        "search" => &[],
        "roll_conversion" => &["document", "value", "currency"],
        _ => &["document", "page"],
    };
    if let Some(k) = body.keys().find(|k| !required_fields(&ty).contains(&k.as_str()) && !optional.contains(&k.as_str())) {
        return Err(crate::xpack::unknown_field(ctx, &format!("{ty}_event"), k));
    }
    let missing: Vec<String> = required_fields(&ty)
        .iter()
        .filter(|f| **f != "session" && !body.contains_key(**f))
        .map(|f| format!("Required one of fields [{f}], but none were specified."))
        .collect();
    if body.get("session").and_then(|s| s.get("id")).is_none() {
        return Err(EsError::illegal_argument("Required one of fields [session], but none were specified."));
    }
    if !missing.is_empty() {
        return Err(EsError::illegal_argument(missing.join(" ")));
    }
    if ty == "search_click" && !body.contains_key("document") && !body.contains_key("page") {
        return Err(EsError::illegal_argument("Required one of fields [document, page], but none were specified."));
    }
    let value = match body.get("value") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v.as_f64().filter(|n| n.is_finite() && (0.0..=1e12).contains(n)).ok_or_else(|| EsError::illegal_argument("[value] is a number from 0 to 1e12"))?,
    };
    if body.get("currency").is_some_and(|c| c.as_str().is_none_or(|c| c.is_empty() || c.len() > 8)) {
        return Err(EsError::illegal_argument("[currency] is a code of 1 to 8 characters"));
    }
    if browser.is_some() {
        // Only about what the key reaches: the document's index and the search application.
        let reach = crate::xpack::security::may_read(ctx);
        let doc_index = body.get("document").and_then(|d| d.get("index")).and_then(Value::as_str);
        let app = body.get("search").and_then(|s| s.get("search_application")).and_then(Value::as_str);
        // A document of an index the key reads, or one the application it reaches searches (its
        // alias): a page on an application only ever sees the application's hits.
        let st = ctx.state();
        let through_app = |i: &str| app.is_some_and(|a| reach(a) && st.metadata.indices.get(i).is_some_and(|idx| idx.aliases.contains_key(a)));
        if doc_index.is_some_and(|i| !reach(i) && !through_app(i)) || app.is_some_and(|a| !reach(a)) || (doc_index.is_none() && app.is_none()) {
            return Err(crate::xpack::security::browser::refused("an event about an index or search application it doesn't reach"));
        }
        let outcome = if ty == "roll_conversion" { crate::analytics::Outcome::Conversion(value) } else { crate::analytics::Outcome::Click };
        super::experiments::record_event(ctx, &body, outcome);
        record_index_event(ctx, &body, outcome);
        return Ok(Reply::Body(202, obj! { "accepted" => true }));
    }
    let mut session = body.get("session").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(ua) = ctx.request.header("user-agent") {
        session.insert("user_agent".into(), ua.into());
    }
    // The client's address: the first `X-Forwarded-For` entry when it is an address.
    if let Some(ip) = ctx.request.header("x-forwarded-for").and_then(|h| h.split(',').next()).map(str::trim).filter(|ip| ip.parse::<std::net::IpAddr>().is_ok()) {
        session.insert("ip".into(), ip.into());
    }
    let mut ev = Map::new();
    ev.insert("@timestamp".into(), ctx.now_ms.into());
    ev.insert("event".into(), obj! { "action" => ty.clone() });
    ev.insert("data_stream".into(), obj! { "type" => "behavioral_analytics", "dataset" => "events", "namespace" => name.clone() });
    // The event's own fields come out of a `HashMap` (Java's bucket order); a document is
    // `index, id`, and search filter values are always lists.
    let mut payload = Map::new();
    payload.insert("session".into(), Value::Obj(session));
    for (k, v) in &body {
        let v = match (k.as_str(), v) {
            ("document", Value::Obj(d)) => reorder(d, &["index", "id"]),
            ("search", Value::Obj(q)) => {
                let mut q = q.clone();
                if let Some(Value::Obj(f)) = q.get_mut("filters") {
                    for fv in f.values_mut() {
                        if !matches!(fv, Value::Arr(_)) {
                            *fv = Value::Arr(vec![fv.clone()]);
                        }
                    }
                }
                if let Some(Value::Obj(results)) = q.get_mut("results")
                    && let Some(Value::Arr(items)) = results.get_mut("items")
                {
                    for it in items.iter_mut() {
                        if let Some(Value::Obj(d)) = it.get("document").cloned()
                            && let Value::Obj(m) = it
                        {
                            m.insert("document".into(), reorder(&d, &["index", "id"]));
                        }
                    }
                }
                reorder(&q, &["filters", "page", "sort", "results", "query", "search_application"])
            }
            _ => v.clone(),
        };
        if k != "session" {
            payload.insert(k.clone(), v);
        }
    }
    ev.extend(crate::json::java_hash_map(payload, 16));
    let ev = Value::Obj(ev);
    // Event data streams require routing: events are routed by session.
    let session_id = ev.pointer(&["session", "id"]).map(Value::to_es_string).unwrap_or_default();
    internal::call_system(ctx.cluster, "POST", &format!("/{}/_doc?op_type=create&routing={}", enc(&events_stream(&name)), enc(&session_id)), Some(&ev)).await?;
    if ty == "search_click" {
        record_index_event(ctx, &body, crate::analytics::Outcome::Click);
        super::experiments::record_event(ctx, &body, crate::analytics::Outcome::Click);
    }
    if ty == "roll_conversion" {
        record_index_event(ctx, &body, crate::analytics::Outcome::Conversion(value));
        super::experiments::record_event(ctx, &body, crate::analytics::Outcome::Conversion(value));
    }
    let mut out = Map::new();
    out.insert("accepted".into(), true.into());
    if debug {
        out.insert("event".into(), ev);
    }
    Ok(Reply::Body(202, Value::Obj(out)))
}

/// A `search_click` (or a `roll_conversion`) on a document of an index with search analytics on
/// is a click (a conversion, with its value) on the event's search query ([`crate::analytics`]), at the document's position when the event lists
/// the search's results (`search.results.items`, after `search.page`'s earlier pages).
fn record_index_event(ctx: &Ctx, body: &Map, outcome: crate::analytics::Outcome) {
    let a = &ctx.cluster.analytics;
    if !a.on() {
        return;
    }
    let doc = body.get("document");
    let (Some(index), Some(query)) = (
        doc.and_then(|d| d.get("index")).and_then(Value::as_str),
        body.get("search").and_then(|s| s.get("query")).and_then(Value::as_str).and_then(crate::analytics::normalize),
    ) else {
        return;
    };
    // The index, or the one index an alias names.
    let index = if a.is_on(index) {
        index.to_string()
    } else {
        let names = crate::meta::resolve::resolve(&ctx.state(), &[index.to_string()], &crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN, ctx.now_ms).unwrap_or_default();
        match a.filter(&names).as_slice() {
            [one] if names.len() == 1 => one.clone(),
            _ => return,
        }
    };
    let id = doc.and_then(|d| d.get("id")).map(Value::to_es_string);
    let search = body.get("search");
    let position = id.as_ref().and_then(|id| {
        let items = search?.get("results")?.get("items")?.as_array()?;
        let at = items.iter().position(|it| it.get("document").and_then(|d| d.get("id")).map(Value::to_es_string).as_deref() == Some(id.as_str()))?;
        let page = search.and_then(|s| s.get("page"));
        let n = |k: &str| page.and_then(|p| p.get(k)).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        let before = n("current").saturating_sub(1).saturating_mul(n("size"));
        u32::try_from(before.saturating_add(at as u64 + 1)).ok()
    });
    match outcome {
        crate::analytics::Outcome::Click => a.record_click(&index, &query, id.as_deref(), position),
        crate::analytics::Outcome::Conversion(value) => a.record_conversion(&index, &query, value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_validation() {
        let schema = obj! {
            "properties" => obj! { "f" => obj! { "type" => "string", "enum" => crate::arr!["a", "b"] }, "v" => obj! { "type" => "string" } },
            "required" => crate::arr!["f"],
            "additionalProperties" => false,
        };
        let mut e = Vec::new();
        validate(&schema, &obj! { "f" => "c" }, "$", &mut e);
        assert_eq!(e, ["$.f: does not have a value in the enumeration [a, b]"]);
        e.clear();
        validate(&schema, &obj! { "f" => "a", "zz" => 1 }, "$", &mut e);
        assert_eq!(e, ["$.zz: is not defined in the schema and the schema does not allow additional properties"]);
        e.clear();
        validate(&schema, &obj! { "f" => "a", "v" => 1 }, "$", &mut e);
        assert_eq!(e, ["$.v: integer found, string expected"]);
        e.clear();
        validate(&schema, &obj! {}, "$", &mut e);
        assert_eq!(e, ["$.f: is missing but it is required"]);
    }

    #[test]
    fn patterns_fail_closed_and_read_classes_as_java() {
        let schema = |p: &str| obj! { "properties" => obj! { "p" => obj! { "type" => "string", "pattern" => p } } };
        for unsupported in ["^(?!admin).*$", "^(a)\\1$", "^a++$", "["] {
            assert!(bad_pattern(&schema(unsupported)).is_some(), "{unsupported}");
        }
        assert!(bad_pattern(&schema("^[^*?]+$")).is_none());
        let digits = pattern("^\\d+$").unwrap();
        assert!(digits.is_match("123") && !digits.is_match("\u{663}"));
        let word = pattern("^[\\w-]+$").unwrap();
        assert!(word.is_match("a_b-1") && !word.is_match("é"));
    }

    #[test]
    fn canonical_sort_and_order() {
        let v = canonical(obj! { "sort" => crate::arr!["n"], "size" => 5 }).unwrap();
        assert_eq!(v.to_json(), r#"{"size":5,"sort":[{"n":{"order":"asc"}}]}"#);
    }
}

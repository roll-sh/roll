//! The `app` preset (docs/search/guides/app-search.md; the product review's gap 8, Algolia's,
//! Typesense's and Meilisearch's first ten minutes): an index that makes any pushed JSON
//! searchable with no mapping written, and a search application over it that a page calls with
//! `{"params": {"q", "filters", "facets", "highlight", "sort", "from", "size"}}`.
//!
//! Both are Elasticsearch's own objects, so a stock client works and the owner can change them:
//!
//! - the index's dynamic templates: a string is `text` with a `keyword` subfield (facets, filters
//!   and sorting); every number is a `double` (a price first sent as `10` keeps later decimals),
//!   and a number, a boolean or a date gets a `keyword` too, so every field facets the same way.
//!   Every value is also copied into one catch-all field ([`CATCH_ALL`]), whose `index_prefixes`
//!   serve prefixes as you type from the index: `q` reads only it, so a search's clauses and cost
//!   follow its words, never the record's width. Past the index's
//!   field limit, new fields stay in `_source` unmapped (`ignore_dynamic_beyond_limit`) rather
//!   than failing the document;
//! - the application's template: every word typo-tolerant (`fuzziness: AUTO:4,8`, Algolia's 4 and
//!   8 letters for one and two typos, the first letter exact), the last word also a prefix
//!   (`match_bool_prefix`), the words near each other ranked higher (`match_phrase`, `slop` 2), and
//!   up to [`MAX_FACETS`] facets as `terms`
//!   aggregations on `<field>.keyword`, named after the field. Highlights mark every field the
//!   words match exactly or the last word prefixes, or, with typos too, up to [`MAX_HIGHLIGHT`]
//!   fields the caller names (`highlight`): a fuzzy query highlighted over every field costs the
//!   square of the field count. Mustache has no "not the last" test, so lists
//!   are rendered by position (`facets.0` … `facets.19`); the dictionary refuses a param the
//!   template doesn't read, a wrong type and a list past its cap.
//!
//! The application is `<index>-search` ([`application_name`]); putting it points an alias of
//! that name at the index, so [`Control::create_preset_index`] checks the name is free first (a
//! put moves an existing alias of that name).

use super::{Control, ControlError, Result};
use search_es::EsRequest;
use serde_json::{Value, json};

/// The presets `POST …/indices/{index}/preset` takes.
pub const PRESETS: &[&str] = &["app"];

/// The most facets one search asks for: the template renders facets by position.
pub const MAX_FACETS: usize = 20;

/// The most fields one search names to highlight.
pub const MAX_HIGHLIGHT: usize = 10;

/// The buckets each facet answers.
const FACET_SIZE: usize = 20;

/// The search application the preset puts over `index`.
pub fn application_name(index: &str) -> String {
    format!("{index}-search")
}

/// The catch-all field every string is copied into: the default search reads only it, so its
/// clauses and cost follow the words, whatever the record's width.
pub const CATCH_ALL: &str = "_app.text";

/// `PUT /<index>`'s body: the mappings ([`mappings`]), and new fields past the limit left
/// unmapped.
pub fn index_body() -> Value {
    json!({
        "settings": { "index.mapping.total_fields.ignore_dynamic_beyond_limit": true },
        "mappings": mappings(),
    })
}

/// The preset's mappings: the catch-all ([`CATCH_ALL`], its prefixes up to 10 letters indexed) and
/// the dynamic templates, every one copying into the catch-all (so `q` finds years, numeric codes
/// and `true` too). Not `search_as_you_type`: its shingles and edge n-grams of all the text made
/// an index 5.5× the size of a plain one and its indexing 7–10× the CPU (`index_prefixes`: 1.8×),
/// and a `match_phrase` with some slop ranks adjacent words as its shingles did.
pub fn mappings() -> Value {
    let keyword = json!({ "keyword": { "type": "keyword", "ignore_above": 256 } });
    let typed = |from: &str, to: &str| json!({ "match_mapping_type": from, "mapping": { "type": to, "copy_to": CATCH_ALL, "fields": { "keyword": { "type": "keyword" } } } });
    json!({
        "_meta": { "roll_preset": "app" },
        "dynamic_templates": [
            { "strings": { "match_mapping_type": "string", "mapping": { "type": "text", "copy_to": CATCH_ALL, "fields": { "keyword": keyword["keyword"] } } } },
            { "longs": typed("long", "double") },
            { "doubles": typed("double", "double") },
            { "booleans": typed("boolean", "boolean") },
            { "dates": typed("date", "date") },
        ],
        "properties": { "_app": { "properties": { "text": { "type": "text", "index_prefixes": { "min_chars": 1, "max_chars": 10 } } } } },
    })
}

/// `{{#list.0}}…{{/list.0}}{{#list.1}},…{{/list.1}}…`: `item` for each of a list's first `n`
/// items, comma-separated (Mustache can't tell the last item).
fn by_position(list: &str, n: usize, item: &str) -> String {
    (0..n).map(|i| format!("{{{{#{list}.{i}}}}}{}{item}{{{{/{list}.{i}}}}}", if i == 0 { "" } else { "," })).collect()
}

/// The template's source: a Mustache string (its lists and optional parts aren't JSON until
/// rendered).
pub fn template_source() -> String {
    // The catch-all only, however many fields records have: every word with typos, the last also
    // a prefix (from the field's `index_prefixes`), and the words near each other ranked higher.
    let words = json!({ "match": { CATCH_ALL: { "query": "{{q}}", "fuzziness": "AUTO:4,8", "prefix_length": 1 } } });
    let prefix = json!({ "match_bool_prefix": { CATCH_ALL: { "query": "{{q}}" } } });
    let near = json!({ "match_phrase": { CATCH_ALL: { "query": "{{q}}", "slop": 2, "boost": 2 } } });
    let facets = by_position("facets", MAX_FACETS, &format!("\"{{{{.}}}}\":{}", json!({ "terms": { "field": "{{.}}.keyword", "size": FACET_SIZE } })));
    // Named fields: marked by the words (typos too) and the last word as a prefix, on those
    // fields only (a match in a field's `prefix` subfield marks the field itself).
    let named = by_position("highlight", MAX_HIGHLIGHT, "\"{{.}}\":{}");
    let names = by_position("highlight", MAX_HIGHLIGHT, "\"{{.}}\"");
    let marks = format!(
        r#"{{"bool":{{"should":[{{"multi_match":{{"query":"{{{{q}}}}","fields":[{names}],"fuzziness":"AUTO:4,8","prefix_length":1,"lenient":true}}}},{{"multi_match":{{"query":"{{{{q}}}}","type":"bool_prefix","fields":[{names}],"lenient":true}}}}]}}}}"#
    );
    format!(
        concat!(
            r#"{{"query":{{"bool":{{"must":[{{{{#q}}}}{{"bool":{{"should":[{words},{prefix},{near}]}}}}{{{{/q}}}}{{{{^q}}}}{{"match_all":{{}}}}{{{{/q}}}}]"#,
            r#"{{{{#filters}}}},"filter":[{{{{#toJson}}}}filters{{{{/toJson}}}}]{{{{/filters}}}}}}}},"#,
            r#""highlight":{{"require_field_match":true,"#,
            r#"{{{{#highlight.0}}}}"fields":{{ {named}}}{{{{#q}}}},"highlight_query":{marks}{{{{/q}}}}{{{{/highlight.0}}}}"#,
            // Every field, marked by the words and the last word as a prefix, typos not: a fuzzy
            // query highlighted over every field took 10 s at 40 fields (Elasticsearch 9.5.5).
            r#"{{{{^highlight.0}}}}"fields":{{"*":{{}}}}{{{{#q}}}},"highlight_query":{{"multi_match":{{"query":"{{{{q}}}}","type":"bool_prefix","lenient":true}}}}{{{{/q}}}}{{{{/highlight.0}}}}}},"#,
            // The space keeps `{` and `{{#` apart: `{{{` opens an unescaped tag.
            r#""aggs":{{ {facets}}},"#,
            // `sort.size`, not `sort.0`: inside `{{#sort.0}}` a sort on a field named `sort`
            // would find that field's own key.
            r#""from":{{{{from}}}},"size":{{{{size}}}}{{{{#sort.size}}}},"sort":{{{{#toJson}}}}sort{{{{/toJson}}}}{{{{/sort.size}}}}}}"#,
        ),
        words = words,
        prefix = prefix,
        near = near,
        named = named,
        marks = marks,
        facets = facets,
    )
}

/// `PUT /_application/search_application/<name>`'s body.
pub fn application_body(index: &str) -> Value {
    let names = json!({ "type": "array", "items": { "type": "string" } });
    let capped = |n: usize| {
        let mut v = names.clone();
        v["maxItems"] = json!(n);
        v
    };
    json!({
        "indices": [index],
        "template": {
            "script": { "source": template_source(), "params": { "q": "", "from": 0, "size": 10 } },
            "dictionary": {
                "type": "object",
                "properties": {
                    "q": { "type": "string" },
                    "filters": { "type": "object", "minProperties": 1 },
                    "facets": capped(MAX_FACETS),
                    // Field names, never a pattern: `["*"]` would highlight every field with the
                    // fuzzy query, which grows with the square of the field count.
                    "highlight": {
                        "type": "array",
                        "items": { "type": "string", "pattern": "^[^*?]+$", "maxLength": 256 },
                        "maxItems": MAX_HIGHLIGHT,
                    },
                    "sort": { "type": "array" },
                    "from": { "type": "integer", "minimum": 0 },
                    "size": { "type": "integer", "minimum": 0 },
                },
                "additionalProperties": false,
            }
        }
    })
}

impl Control {
    /// `POST /v1/search/clusters/{id}/indices/{index}/preset`: index `index` made with `preset`,
    /// and its search application. Idempotent: an index the preset made and the application over
    /// it are kept, and a run that stopped between the two is finished; of two at once, both
    /// answer the preset. An index or `<index>-search` name made otherwise is a 409;
    /// Elasticsearch's own refusal (a bad name) a 400 with its reason. The index is deleted again
    /// when this run made it, the application can't be put, and none of that name exists.
    pub async fn create_preset_index(&self, id: &str, index: &str, preset: &str) -> Result<Value> {
        if !PRESETS.contains(&preset) {
            return Err(ControlError::Invalid(format!("no preset [{preset}]: the presets are {}", PRESETS.join(", "))));
        }
        let c = self.get(id).await?;
        if c.flavor == "opensearch" {
            return Err(ControlError::Invalid("the app preset makes a search application, which OpenSearch-flavor clusters don't have".into()));
        }
        let app = application_name(index);
        let seg = urlencoding::encode(index).into_owned();
        let app_path = format!("/_application/search_application/{}", urlencoding::encode(&app));
        let made_here = match self.preset_index(id, index, preset).await? {
            Some(()) => false,
            None => {
                self.check_application_name_free(&c, &app).await?;
                let body = bytes::Bytes::from(serde_json::to_vec(&index_body()).unwrap_or_default());
                let (status, _, answer) = self.es(id, "PUT", &format!("/{seg}"), Some(index), Some("application/json"), body).await?;
                match status {
                    200 => true,
                    // Another run made it meanwhile (a double submit): it's the preset's, or the
                    // check below says what it is.
                    400 if exists(&answer) => {
                        self.preset_index(id, index, preset).await?.ok_or_else(|| refused(status, &answer))?;
                        false
                    }
                    _ => return Err(refused(status, &answer)),
                }
            }
        };
        let existing = self.call(&c, EsRequest::new("GET", &app_path)).await;
        match existing.status {
            200 => {
                let v: Value = serde_json::from_slice(&existing.body).unwrap_or(Value::Null);
                if v["indices"] != json!([index]) {
                    return Err(ControlError::Conflict(format!("search application [{app}] exists already over other indices: delete it, or pick another index name")));
                }
            }
            404 => {
                // A preset index with no application yet (this run's, one that stopped, or one
                // racing this): the name must be free, or become the other run's application.
                let free = made_here || self.check_application_name_free(&c, &app).await.is_ok();
                let refusal = if free {
                    let put = serde_json::to_vec(&application_body(index)).unwrap_or_default();
                    let resp = self.call(&c, EsRequest::json("PUT", &format!("{app_path}?create=true"), put)).await;
                    (!(200..300).contains(&resp.status)).then(|| refused(resp.status, &resp.body))
                } else {
                    Some(ControlError::Conflict(format!("[{app}] is taken already (an index or alias): the app preset's search application needs that name")))
                };
                if let Some(refusal) = refusal {
                    // Another run may have put it meanwhile (a double submit): then the preset is
                    // whole, and the index is that application's.
                    let again = self.call(&c, EsRequest::new("GET", &app_path)).await;
                    let v: Value = serde_json::from_slice(&again.body).unwrap_or(Value::Null);
                    let ours = again.status == 200 && v["indices"] == json!([index]);
                    if !ours {
                        if made_here && again.status == 404 {
                            self.es(id, "DELETE", &format!("/{seg}"), Some(index), None, bytes::Bytes::new()).await?;
                        }
                        return Err(refusal);
                    }
                }
            }
            s => return Err(refused(s, &existing.body)),
        }
        Ok(json!({
            "preset": preset,
            "index": index,
            "application": app,
            "search": format!("POST /_application/search_application/{app}/_search"),
        }))
    }

    /// Whether `index` is one this preset made (`Some`), or doesn't exist (`None`); an index made
    /// otherwise (or by the preset before its catch-all field) is a 409: its fields' mappings can't
    /// be changed in place, so its documents need a new index.
    async fn preset_index(&self, id: &str, index: &str, preset: &str) -> Result<Option<()>> {
        let seg = urlencoding::encode(index).into_owned();
        let (status, _, mapping) = self.es(id, "GET", &format!("/{seg}/_mapping"), Some(index), None, bytes::Bytes::new()).await?;
        match status {
            404 => Ok(None),
            200 => {
                let v: Value = serde_json::from_slice(&mapping).unwrap_or(Value::Null);
                let m = v.as_object().and_then(|m| m.values().next()).map(|m| m["mappings"].clone()).unwrap_or(Value::Null);
                if m["_meta"]["roll_preset"] != preset || m["properties"]["_app"].is_null() {
                    return Err(ControlError::Conflict(format!(
                        "index [{index}] wasn't made with the {preset} preset: create a new index with it and reindex into that one"
                    )));
                }
                Ok(Some(()))
            }
            s => Err(refused(s, &mapping)),
        }
    }

    /// Refuses an application name an index or alias already has: putting the application would
    /// move that alias.
    async fn check_application_name_free(&self, c: &crate::store::SearchCluster, app: &str) -> Result<()> {
        let taken = self.call(c, EsRequest::new("HEAD", &format!("/{}", urlencoding::encode(app)))).await;
        if taken.status != 404 {
            return Err(ControlError::Conflict(format!("[{app}] is taken already (an index or alias): the app preset's search application needs that name")));
        }
        Ok(())
    }
}

/// Whether Elasticsearch refused because the index exists already.
fn exists(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).ok().and_then(|v| v["error"]["type"].as_str().map(|t| t == "resource_already_exists_exception")).unwrap_or(false)
}

/// Elasticsearch's refusal as the API's error: its reason, a conflict when the thing exists.
fn refused(status: u16, body: &[u8]) -> ControlError {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let reason = v["error"]["reason"].as_str().map(str::to_string).unwrap_or_else(|| format!("the cluster answered {status}"));
    let exists = v["error"]["type"].as_str().is_some_and(|t| t.ends_with("already_exists_exception")) || status == 409;
    match status {
        _ if exists => ControlError::Conflict(reason),
        400 => ControlError::Invalid(reason),
        404 => ControlError::NotFound(reason),
        403 => ControlError::Forbidden(reason),
        _ => ControlError::Internal(anyhow::anyhow!("making a preset index failed ({status}): {reason}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The REST fixture checked against Elasticsearch 9.5.5 (`search-es/tests/fixtures/xpack/
    /// app_preset.json`) puts what the preset puts: the same mappings, and a template that renders
    /// the same search body for every search the fixture makes.
    #[test]
    fn the_fixture_checked_against_elasticsearch_is_the_preset() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../search-es/tests/fixtures/xpack/app_preset.json");
        let fx: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let steps = fx["steps"].as_array().unwrap();
        let step = |prefix: &str| steps.iter().find(|s| s["req"].as_str().unwrap().starts_with(prefix)).unwrap_or_else(|| panic!("{prefix}"));
        assert_eq!(step("PUT /compat-xpack-products")["body"], index_body());
        let put = &step("PUT /_application/search_application/")["body"];
        let index = put["indices"][0].as_str().unwrap();
        let mut ours = application_body(index);
        let render = |src: &str, params: &Value| -> Value {
            let t = search_painless::mustache::Template::compile(src, &[]).expect("compiles");
            let out = t.render_json(params).expect("renders");
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
        };
        let theirs = put["template"]["script"]["source"].as_str().unwrap().to_string();
        let mine = ours["template"]["script"]["source"].as_str().unwrap().to_string();
        let mut searched = 0;
        for s in steps.iter().filter(|s| s["req"].as_str().unwrap().ends_with("/_search") && s["status"] == 200) {
            let mut params = put["template"]["script"]["params"].clone();
            for (k, v) in s["body"]["params"].as_object().unwrap() {
                params[k] = v.clone();
            }
            assert_eq!(render(&mine, &params), render(&theirs, &params), "{params}");
            searched += 1;
        }
        assert!(searched >= 5);
        ours["template"]["script"]["source"] = put["template"]["script"]["source"].clone();
        assert_eq!(&ours, put);
    }
}

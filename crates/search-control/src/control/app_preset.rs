//! The `app` preset (docs/search/guides/app-search.md; the product review's gap 8, Algolia's,
//! Typesense's and Meilisearch's first ten minutes): an index that makes any pushed JSON
//! searchable with no mapping written, and a search application over it that a page calls with
//! `{"params": {"q", "filters", "facets", "sort", "from", "size"}}`.
//!
//! Both are Elasticsearch's own objects, so a stock client works and the owner can change them:
//!
//! - the index's dynamic templates: a string is `text` with a `keyword` subfield (facets, filters
//!   and sorting) and a `search_as_you_type` one (`prefix`: prefixes as you type, from the index,
//!   not a query-time expansion); a number, a boolean or a date keeps its type (ranges and sorts
//!   work on it) and gets a `keyword` too, so every field facets the same way;
//! - the application's template: every word typo-tolerant (`fuzziness: AUTO:4,8`, Algolia's 4 and
//!   8 letters for one and two typos, the first letter exact), the last word also a prefix
//!   (`bool_prefix` on the `prefix` subfields), highlights on every text field (a prefix match
//!   too, through a `highlight_query`), and up to [`MAX_FACETS`] facets as `terms` aggregations
//!   on `<field>.keyword`, named after the field. Mustache has no "not the last" test, so facets
//!   are rendered by position (`facets.0` … `facets.19`); the dictionary refuses a param the
//!   template doesn't read, and a wrong type.
//!
//! The application is `<index>-search` ([`application_name`]); putting it points an alias of
//! that name at the index, which [`Control::create_preset_index`] checks is free first: a put
//! moves an existing alias of that name.

use super::{Control, ControlError, Result};
use search_es::EsRequest;
use serde_json::{Value, json};

/// The presets `POST …/indices/{index}/preset` takes.
pub const PRESETS: &[&str] = &["app"];

/// The most facets one search asks for: the template renders facets by position.
pub const MAX_FACETS: usize = 20;

/// The buckets each facet answers.
const FACET_SIZE: usize = 20;

/// The search application the preset puts over `index`.
pub fn application_name(index: &str) -> String {
    format!("{index}-search")
}

/// `PUT /<index>`'s body: the dynamic templates.
pub fn index_body() -> Value {
    let keyword = json!({ "keyword": { "type": "keyword", "ignore_above": 256 } });
    let typed = |t: &str| json!({ "match_mapping_type": t, "mapping": { "type": t, "fields": { "keyword": { "type": "keyword" } } } });
    json!({
        "mappings": {
            "_meta": { "roll_preset": "app" },
            "dynamic_templates": [
                { "strings": { "match_mapping_type": "string", "mapping": { "type": "text", "fields": { "keyword": keyword["keyword"], "prefix": { "type": "search_as_you_type" } } } } },
                { "longs": typed("long") },
                { "doubles": typed("double") },
                { "booleans": typed("boolean") },
                { "dates": typed("date") },
            ]
        }
    })
}

/// The template's source: a Mustache string (its facets and optional parts aren't JSON until
/// rendered).
pub fn template_source() -> String {
    let words = json!({ "multi_match": { "query": "{{q}}", "fuzziness": "AUTO:4,8", "prefix_length": 1, "lenient": true } });
    let prefix = json!({ "multi_match": { "query": "{{q}}", "type": "bool_prefix", "fields": ["*.prefix", "*.prefix._2gram", "*.prefix._3gram"] } });
    // `bool_prefix` on the text fields themselves: a prefix query the highlighter can mark in
    // `name` (the `prefix` subfield's matches are terms of its own index).
    let marked = json!({ "multi_match": { "query": "{{q}}", "type": "bool_prefix", "lenient": true } });
    let facets: String = (0..MAX_FACETS)
        .map(|i| {
            let terms = json!({ "terms": { "field": "{{.}}.keyword", "size": FACET_SIZE } });
            format!("{{{{#facets.{i}}}}}{}\"{{{{.}}}}\":{terms}{{{{/facets.{i}}}}}", if i == 0 { "" } else { "," })
        })
        .collect();
    format!(
        concat!(
            r#"{{"query":{{"bool":{{"must":[{{{{#q}}}}{{"bool":{{"should":[{words},{prefix}]}}}}{{{{/q}}}}{{{{^q}}}}{{"match_all":{{}}}}{{{{/q}}}}]"#,
            r#"{{{{#filters}}}},"filter":[{{{{#toJson}}}}filters{{{{/toJson}}}}]{{{{/filters}}}}}}}},"#,
            r#""highlight":{{"require_field_match":false,"fields":{{"*":{{}}}}{{{{#q}}}},"highlight_query":{{"bool":{{"should":[{words},{marked}]}}}}{{{{/q}}}}}},"#,
            // The space keeps `{` and `{{#` apart: `{{{` opens an unescaped tag.
            r#""aggs":{{ {facets}}},"#,
            r#""from":{{{{from}}}},"size":{{{{size}}}}{{{{#sort.0}}}},"sort":{{{{#toJson}}}}sort{{{{/toJson}}}}{{{{/sort.0}}}}}}"#,
        ),
        words = words,
        prefix = prefix,
        marked = marked,
        facets = facets,
    )
}

/// `PUT /_application/search_application/<name>`'s body.
pub fn application_body(index: &str) -> Value {
    json!({
        "indices": [index],
        "template": {
            "script": { "source": template_source(), "params": { "q": "", "from": 0, "size": 10 } },
            "dictionary": {
                "type": "object",
                "properties": {
                    "q": { "type": "string" },
                    "filters": { "type": "object" },
                    "facets": { "type": "array", "items": { "type": "string" } },
                    "sort": { "type": "array" },
                    "from": { "type": "integer" },
                    "size": { "type": "integer" },
                },
                "additionalProperties": false,
            }
        }
    })
}

impl Control {
    /// `POST /v1/search/clusters/{id}/indices/{index}/preset`: index `index` made with `preset`
    /// and its search application. Elasticsearch's refusal (the index exists, a bad name) is a 400
    /// with its reason; the index is deleted again when the application can't be put.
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
        let app_seg = urlencoding::encode(&app).into_owned();
        // A put points an alias named after the application at its indices, moving one of that
        // name: refuse to take an alias (or index) that's already there.
        let taken = self.call(&c, EsRequest::new("HEAD", &format!("/{app_seg}"))).await;
        if taken.status != 404 {
            return Err(ControlError::Conflict(format!("[{app}] is taken already (an index, alias or search application): the app preset's search application needs that name")));
        }
        let body = bytes::Bytes::from(serde_json::to_vec(&index_body()).unwrap_or_default());
        let (status, _, answer) = self.es(id, "PUT", &format!("/{seg}"), Some(index), Some("application/json"), body).await?;
        if status != 200 {
            return Err(refused(status, &answer));
        }
        let put = serde_json::to_vec(&application_body(index)).unwrap_or_default();
        let resp = self.call(&c, EsRequest::json("PUT", &format!("/_application/search_application/{app_seg}?create=true"), put)).await;
        if !(200..300).contains(&resp.status) {
            self.es(id, "DELETE", &format!("/{seg}"), Some(index), None, bytes::Bytes::new()).await?;
            return Err(refused(resp.status, &resp.body));
        }
        Ok(json!({
            "preset": preset,
            "index": index,
            "application": app,
            "search": format!("POST /_application/search_application/{app}/_search"),
        }))
    }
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

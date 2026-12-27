//! `.env` files in and out (bulk paste, `roll secrets import`, `…/values?format=`).
//!
//! Read with `roll_secrets_ref::parse_dotenv` and written with `roll_secrets_ref::dotenv_value`
//! (docs/secrets.md, "Quoting"), the one reader and writer every roll product uses.

use crate::{Problem, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub value: Value,
    /// The comment on the line before, if any.
    pub comment: String,
    /// Tag it `sensitive` (a JSON array item's `sensitive: true`).
    pub sensitive: bool,
}

/// The entries of a `.env` file in order (a key set twice keeps its first place and its last
/// value), or the first bad line (1-based) and why.
pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for read in roll_secrets_ref::parse_dotenv(text) {
        let e = read.map_err(|e| e.to_string())?;
        crate::names::value(&e.value).map_err(|why| format!("line {}: {why}", e.line))?;
        let entry = Entry { key: e.key, value: Value::new(e.value), comment: e.comment, sensitive: false };
        match at.get(&entry.key) {
            Some(&i) => out[i] = entry,
            None => {
                at.insert(entry.key.clone(), out.len());
                out.push(entry);
            }
        }
    }
    Ok(out)
}

/// Entries from JSON: an object of `KEY: value` (numbers and booleans as their text), or an array
/// of `{key, value, comment?}` (Infisical's and Doppler's exports have one or the other shape). A
/// key given twice is there once, at its last place, with its last value.
pub fn from_json(j: &serde_json::Value) -> Result<Vec<Entry>, String> {
    use serde_json::Value as J;
    let text = |k: &str, v: &J| -> Result<String, String> {
        match v {
            J::String(s) => Ok(s.clone()),
            J::Number(n) => Ok(n.to_string()),
            J::Bool(b) => Ok(b.to_string()),
            J::Null => Ok(String::new()),
            _ => Err(format!("{k}: a value is a string, a number or a boolean")),
        }
    };
    let mut out: Vec<Entry> = vec![];
    let mut push = |key: &str, value: String, comment: String, sensitive: bool| -> Result<(), String> {
        crate::names::key(key).map_err(|e| e.to_string())?;
        crate::names::value(&value).map_err(|e| format!("{key}: {e}"))?;
        out.push(Entry { key: key.to_string(), value: Value::new(value), comment, sensitive });
        Ok(())
    };
    match j {
        J::Object(o) => {
            for (k, v) in o {
                push(k, text(k, v)?, String::new(), false)?;
            }
        }
        J::Array(a) => {
            for (n, item) in a.iter().enumerate() {
                let key = item.get("key").and_then(J::as_str).ok_or_else(|| format!("item {n}: needs a key"))?;
                let value = text(key, item.get("value").unwrap_or(&J::Null))?;
                let comment = item.get("comment").and_then(J::as_str).unwrap_or_default().to_string();
                let sensitive = item.get("sensitive").and_then(J::as_bool).unwrap_or(false);
                push(key, value, comment, sensitive)?;
            }
        }
        _ => return Err("json is an object of KEY: value or an array of {key, value}".into()),
    }
    // Each key at its last place: keep an entry only where its key isn't given again later.
    let mut last: HashMap<&str, usize> = HashMap::with_capacity(out.len());
    for (i, e) in out.iter().enumerate() {
        last.insert(e.key.as_str(), i);
    }
    let keep: Vec<bool> = out.iter().enumerate().map(|(i, e)| last[e.key.as_str()] == i).collect();
    let mut keep = keep.into_iter();
    out.retain(|_| keep.next().unwrap_or(false));
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Dotenv,
    Shell,
    Json,
    Yaml,
    /// Docker's `--env-file`: `KEY=value`, taken literally, one line each.
    Docker,
    /// A Kubernetes Secret manifest (`kubectl apply -f -`).
    Kubernetes,
}

/// What a Kubernetes Secret is called and where (`name`, `namespace`).
#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub name: String,
    pub namespace: Option<String>,
}

/// A DNS-1123 subdomain (a Secret's name) or label (a namespace).
pub fn k8s_name(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || (max > 63 && *c == b'.'))
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        Some(match s {
            "dotenv" | "env" => Format::Dotenv,
            "shell" | "sh" => Format::Shell,
            "json" => Format::Json,
            "yaml" | "yml" => Format::Yaml,
            "docker" => Format::Docker,
            "kubernetes" | "k8s" => Format::Kubernetes,
            _ => return None,
        })
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Format::Json => "application/json",
            Format::Yaml | Format::Kubernetes => "application/yaml",
            _ => "text/plain; charset=utf-8",
        }
    }
}

/// The problems whose key has no value here (a type rule's misfit has one).
pub fn left_out<'a>(values: &'a BTreeMap<String, Value>, problems: &'a [Problem]) -> impl Iterator<Item = &'a Problem> {
    problems.iter().filter(move |p| !values.contains_key(&p.key))
}

/// Values written out in `f`, and after them, where `f` has comments, a line for each of `problems`
/// whose key isn't among them (last, so no key read back takes one as its comment). JSON has none:
/// the route names those keys in a header. The result holds values: callers zeroize or drop it promptly.
/// Fails, naming the keys (never a value), when `f` can't carry a value: Docker's env file has no
/// quoting, so a line break can't be in one.
pub fn format(values: &BTreeMap<String, Value>, problems: &[Problem], f: Format, manifest: &Manifest) -> Result<zeroize::Zeroizing<String>, String> {
    let mut out = zeroize::Zeroizing::new(String::new());
    match f {
        Format::Docker => {
            let bad: Vec<&str> = values.iter().filter(|(_, v)| v.expose().contains(['\n', '\r'])).map(|(k, _)| k.as_str()).collect();
            if !bad.is_empty() {
                return Err(format!("a Docker env file can't hold a line break, and {} has one: use dotenv or json", bad.join(", ")));
            }
            for (k, v) in values {
                out.push_str(&format!("{k}={}\n", v.expose()));
            }
        }
        Format::Kubernetes => {
            use base64::Engine;
            out.push_str("apiVersion: v1\nkind: Secret\nmetadata:\n");
            out.push_str(&format!("  name: {}\n", manifest.name));
            if let Some(ns) = &manifest.namespace {
                out.push_str(&format!("  namespace: {ns}\n"));
            }
            out.push_str("  labels:\n    app.kubernetes.io/managed-by: roll-secrets\ntype: Opaque\n");
            if values.is_empty() {
                out.push_str("data: {}\n");
            } else {
                out.push_str("data:\n");
                for (k, v) in values {
                    let b = zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(v.expose()));
                    out.push_str(&format!("  {k}: {}\n", b.as_str()));
                }
            }
        }
        Format::Json => {
            let m: BTreeMap<&str, &str> = values.iter().map(|(k, v)| (k.as_str(), v.expose())).collect();
            out.push_str(&serde_json::to_string_pretty(&m).expect("JSON"));
            out.push('\n');
        }
        Format::Dotenv => {
            for (k, v) in values {
                out.push_str(&format!("{k}={}\n", roll_secrets_ref::dotenv_value(v.expose())));
            }
        }
        Format::Shell => {
            for (k, v) in values {
                out.push_str(&format!("export {k}={}\n", roll_secrets_ref::shell_value(v.expose())));
            }
        }
        Format::Yaml => {
            for (k, v) in values {
                out.push_str(&format!("{k}: {}\n", serde_json::to_string(v.expose()).expect("JSON")));
            }
        }
    }
    if f != Format::Json {
        for p in left_out(values, problems) {
            out.push_str(&roll_secrets_ref::left_out_comment(&p.key, &p.problem));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_and_kubernetes_exports() {
        let mut v = BTreeMap::new();
        v.insert("A".to_string(), Value::new("x y=\"z\" $HOME"));
        let m = Manifest { name: "web-prod".into(), namespace: Some("shop".into()) };
        // Docker takes the line literally: no quotes, no expansion.
        assert_eq!(format(&v, &[], Format::Docker, &m).unwrap().as_str(), "A=x y=\"z\" $HOME\n");
        let k = format(&v, &[], Format::Kubernetes, &m).unwrap();
        assert!(k.contains("kind: Secret\nmetadata:\n  name: web-prod\n  namespace: shop\n"), "{}", k.as_str());
        assert!(k.ends_with("data:\n  A: eCB5PSJ6IiAkSE9NRQ==\n"), "{}", k.as_str());
        // A line break can't be carried: the error names the key, never the value.
        v.insert("PEM".to_string(), Value::new("-----BEGIN-----\nsecretbody"));
        let e = format(&v, &[], Format::Docker, &m).unwrap_err();
        assert!(e.contains("PEM") && !e.contains("secretbody"), "{e}");
        assert!(k8s_name("web-prod.v2", 253) && !k8s_name("Web", 253) && !k8s_name("a.b", 63) && !k8s_name("-a", 63));
    }

    /// A key that didn't resolve is a comment naming it and why, on one line whatever the reason
    /// holds, never `KEY=`; one saved empty is still written empty.
    #[test]
    fn a_key_left_out_is_a_comment_and_an_empty_one_stays() {
        let v = BTreeMap::from([("EMPTY".to_string(), Value::new("")), ("TYPED".to_string(), Value::new("x"))]);
        let problem = |key: &str, why: &str| Problem { key: key.into(), problem: why.into() };
        let problems = [problem("DB_URL", "postgres db_1 isn't in this project any more\nEVIL=1\r\u{2028}EVIL=2"), problem("TYPED", "isn't a number")];
        for (f, empty) in [(Format::Dotenv, "EMPTY=''\n"), (Format::Shell, "export EMPTY=''\n"), (Format::Docker, "EMPTY=\n"), (Format::Yaml, "EMPTY: \"\"\n"), (Format::Kubernetes, "  EMPTY: \n")] {
            let text = format(&v, &problems, f, &Manifest { name: "web".into(), namespace: None }).unwrap();
            assert!(text.contains(empty), "{f:?}: {}", text.as_str());
            assert!(text.ends_with("\n# DB_URL left out: postgres db_1 isn't in this project any more EVIL=1  EVIL=2\n"), "{f:?}: {}", text.as_str());
        }
        assert_eq!(format(&v, &problems, Format::Json, &Manifest::default()).unwrap().as_str(), "{\n  \"EMPTY\": \"\",\n  \"TYPED\": \"x\"\n}\n");
        // Read back, no key takes the line as its comment.
        assert!(parse(&format(&v, &problems, Format::Dotenv, &Manifest::default()).unwrap()).unwrap().iter().all(|e| e.comment.is_empty()));
    }

    #[test]
    fn dotenv_round_trips() {
        let text = "# the database\nexport DATABASE_URL=postgres://u:p@h/db # prod\nNAME='it' # why\nKEY=\"line1\\nline2 \\\"q\\\"\"\nPEM=\"-----BEGIN-----\nabc\n-----END-----\"\n\nEMPTY=\n";
        let e = parse(text).unwrap();
        let got: Vec<(&str, &str, &str)> = e.iter().map(|e| (e.key.as_str(), e.value.expose(), e.comment.as_str())).collect();
        assert_eq!(
            got,
            [
                ("DATABASE_URL", "postgres://u:p@h/db", "the database"),
                ("NAME", "it", ""),
                ("KEY", "line1\nline2 \"q\"", ""),
                ("PEM", "-----BEGIN-----\nabc\n-----END-----", ""),
                ("EMPTY", "", "")
            ]
        );
        let values: BTreeMap<String, Value> = e.into_iter().map(|e| (e.key, e.value)).collect();
        let again = parse(&format(&values, &[], Format::Dotenv, &Manifest::default()).unwrap()).unwrap();
        assert_eq!(again.into_iter().map(|e| (e.key, e.value)).collect::<BTreeMap<_, _>>(), values);
        assert!(parse("1BAD=x").unwrap_err().starts_with("line 1"));
        assert!(parse("A=\"open").is_err());
    }

    /// A 2 MB body holds about 200k keys: reading one is linear (it was quadratic, minutes on an
    /// async worker), and a key set twice keeps the same place and value as before.
    #[test]
    fn a_large_file_reads_in_linear_time() {
        const N: usize = 200_000;
        let mut text: String = (0..N).map(|i| format!("FAKE_KEY_{i:06}=fake-value-{i}\n")).collect();
        text.push_str("FAKE_KEY_000000=fake-again\n");
        let started = std::time::Instant::now();
        let e = parse(&text).unwrap();
        // Quadratic took minutes here; linear takes well under a second even unoptimised.
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
        assert_eq!(e.len(), N);
        assert_eq!((e[0].key.as_str(), e[0].value.expose()), ("FAKE_KEY_000000", "fake-again"));
        assert_eq!(e[N - 1].key, format!("FAKE_KEY_{:06}", N - 1));

        let mut items: Vec<serde_json::Value> = (0..N).map(|i| serde_json::json!({ "key": format!("FAKE_KEY_{i:06}"), "value": "fake" })).collect();
        items.push(serde_json::json!({ "key": "FAKE_KEY_000000", "value": "fake-again" }));
        let started = std::time::Instant::now();
        let e = from_json(&serde_json::Value::Array(items)).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
        // JSON's twice-given key moves to its last place.
        assert_eq!(e.len(), N);
        assert_eq!(e[0].key, "FAKE_KEY_000001");
        assert_eq!((e[N - 1].key.as_str(), e[N - 1].value.expose()), ("FAKE_KEY_000000", "fake-again"));
    }
}

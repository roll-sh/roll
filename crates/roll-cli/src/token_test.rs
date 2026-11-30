//! `roll token test <file>`: a file of assertions about what tokens may do, each decided by
//! `POST /v1/access/check` (docs/permissions.md, "Testing access as code"). The evaluator is the
//! only judge: nothing here matches a rule, a route or a resource.

use crate::Api;
use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The file: YAML (so JSON too), every key known.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    /// Tokens nobody made yet, by a name the tests use: their rules are checked as they'd decide.
    #[serde(default)]
    tokens: BTreeMap<String, Proposed>,
    tests: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposed {
    /// roll's rules, as `POST /v1/access/tokens` takes them: roll reads them, not this command.
    rules: Value,
    #[serde(default)]
    ask_otherwise: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    #[serde(default)]
    name: Option<String>,
    /// `self` (the credential this runs with), a token's id (`tok_…`), or a name under `tokens`.
    token: String,
    method: String,
    path: String,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    expect: Decision,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        }
    }
}

/// The file's text as a suite whose every test names a token there is a way to check.
fn parse(text: &str) -> anyhow::Result<Suite> {
    let suite: Suite = serde_yaml_ng::from_str(text)?;
    if suite.tests.is_empty() {
        bail!("no tests: a file that asserts nothing would always pass");
    }
    if let Some(name) = suite.tokens.keys().find(|n| *n == "self" || n.starts_with("tok_")) {
        bail!("tokens: {name:?} can't name rules to try (self is this credential, tok_… a token's id)");
    }
    for (i, t) in suite.tests.iter().enumerate() {
        if t.token != "self" && !t.token.starts_with("tok_") && !suite.tokens.contains_key(&t.token) {
            bail!("test {} ({} {}): token {:?} is neither self, a token's id (tok_…) nor a name under tokens", i + 1, t.method, t.path, t.token);
        }
    }
    Ok(suite)
}

/// What `/v1/access/check` is asked for one test.
fn request(suite: &Suite, t: &Case) -> Value {
    let mut body = json!({ "method": t.method, "path": t.path });
    if let Some(b) = &t.body {
        body["body"] = b.clone();
    }
    if !t.headers.is_empty() {
        body["headers"] = json!(t.headers);
    }
    match suite.tokens.get(&t.token) {
        Some(p) => {
            body["rules"] = p.rules.clone();
            if p.ask_otherwise {
                body["ask_otherwise"] = json!(true);
            }
        }
        None if t.token != "self" => body["token"] = json!(t.token),
        None => {}
    }
    body
}

pub async fn run(api: &Api, json_out: bool, file: &std::path::Path) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let suite = parse(&text).with_context(|| file.display().to_string())?;
    let mut rows = Vec::new();
    for t in &suite.tests {
        let mut row = json!({ "name": t.name, "token": t.token, "method": t.method.to_ascii_uppercase(), "path": t.path, "expect": t.expect.as_str() });
        match api.answer(reqwest::Method::POST, "/v1/access/check", Some(request(&suite, t))).await? {
            Ok(got) => {
                for k in ["decision", "product", "action", "resource", "route", "why"] {
                    row[k] = got[k].clone();
                }
                row["pass"] = json!(got["decision"] == t.expect.as_str());
            }
            // roll refused the question itself (no such token, rules it can't read, rules wider
            // than this credential's): the test fails, saying so.
            Err((status, message)) => {
                row["error"] = json!(format!("{message} ({})", status.as_u16()));
                row["pass"] = json!(false);
            }
        }
        rows.push(row);
    }
    let failed = rows.iter().filter(|r| r["pass"] != true).count();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "passed": rows.len() - failed, "failed": failed, "tests": rows }))?);
    } else {
        print_table(&rows);
        println!("\n{} passed, {failed} failed", rows.len() - failed);
    }
    if failed > 0 {
        bail!("{failed} of {} access tests failed", rows.len());
    }
    Ok(())
}

fn print_table(rows: &[Value]) {
    let text = |v: &Value| v.as_str().map_or_else(|| "-".to_string(), str::to_string);
    let cells: Vec<[String; 7]> = rows
        .iter()
        .map(|r| {
            let case = r["name"].as_str().map_or_else(|| format!("{} {}", text(&r["method"]), text(&r["path"])), str::to_string);
            let got = if r["error"].is_null() { text(&r["decision"]) } else { "error".to_string() };
            [if r["pass"] == true { "pass" } else { "FAIL" }.to_string(), case, text(&r["token"]), text(&r["expect"]), got, text(&r["route"]), text(&r["resource"])]
        })
        .collect();
    let head = ["", "TEST", "TOKEN", "EXPECT", "GOT", "ROUTE", "RESOURCE"];
    let width = |i: usize| cells.iter().map(|c| c[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0);
    let widths: Vec<usize> = (0..head.len()).map(width).collect();
    let line = |c: &[&str]| c.iter().zip(widths.iter().copied()).map(|(s, w)| format!("{s:<w$}")).collect::<Vec<_>>().join("  ").trim_end().to_string();
    println!("{}", line(&head));
    for (c, r) in cells.iter().zip(rows) {
        println!("{}", line(&c.each_ref().map(String::as_str)));
        // Why a failed test went as it did: roll's reason, or its refusal of the question.
        if r["pass"] != true
            && let Some(why) = r["error"].as_str().or(r["why"].as_str())
        {
            println!("      {why}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file is strict: a key it doesn't know, a token it can't check and an empty file are
    /// errors before anything is asked; a name under `tokens` sends its rules, an id the id.
    #[test]
    fn the_file_is_read_strictly() {
        let suite = parse("tokens:\n  ci:\n    rules: [{ product: postgres, resources: '*', actions: { read: allow } }]\ntests:\n  - { token: ci, method: GET, path: /v1/projects, expect: allow }\n  - { token: tok_1, method: GET, path: /v1/projects, expect: deny }\n  - { token: self, method: GET, path: /v1/projects, expect: ask }\n").unwrap();
        let sent: Vec<Value> = suite.tests.iter().map(|t| request(&suite, t)).collect();
        assert_eq!(sent[0]["rules"][0]["actions"]["read"], "allow");
        assert_eq!((sent[1]["token"].as_str(), sent[1]["rules"].is_null()), (Some("tok_1"), true));
        assert!(sent[2]["token"].is_null() && sent[2]["rules"].is_null());
        for bad in [
            "tests: []",
            "tests:\n  - { token: self, method: GET, path: /v1/projects, expect: allow, expects: deny }",
            "tests:\n  - { token: self, method: GET, path: /v1/projects, expect: maybe }",
            "tests:\n  - { token: nightly, method: GET, path: /v1/projects, expect: allow }",
            "tokens:\n  self: { rules: [] }\ntests:\n  - { token: self, method: GET, path: /v1/projects, expect: allow }",
            "token: {}\ntests:\n  - { token: self, method: GET, path: /v1/projects, expect: allow }",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}

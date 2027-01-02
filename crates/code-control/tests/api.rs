//! The /v1/code API: owners and names, repos, landing, changes, work items, READMEs, events.

mod common;

use axum::http::StatusCode;
use common::app;
use serde_json::json;

#[tokio::test]
async fn names_and_owners() {
    let a = app(None);
    let v = a.ok("GET", "/v1/code/names/Acme", None).await;
    assert_eq!(v["available"], true);
    let o = a.ok("POST", "/v1/code/owners", Some(json!({ "name": "Acme", "kind": "org", "display_name": "Acme Inc" }))).await;
    assert_eq!(o["name"], "acme");
    assert_eq!(o["kind"], "org");
    assert_eq!(o["display_name"], "Acme Inc");

    let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "ACME" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "dashboard" })), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "a--b" })), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    for (name, reason) in [("acme", "taken"), ("ACME", "taken"), ("settings", "reserved"), ("-x", "invalid"), ("x_y", "invalid")] {
        let v = a.ok("GET", &format!("/v1/code/names/{name}"), None).await;
        assert_eq!(v["available"], false, "{name}");
        assert_eq!(v["reason"], reason, "{name}");
        assert!(v["message"].is_string());
    }

    let v = a.ok("PATCH", "/v1/code/owners/acme", Some(json!({ "bio": "We build things", "url": "https://acme.dev" }))).await;
    assert_eq!(v["bio"], "We build things");
    let v = a.ok("GET", "/v1/code/owners/ACME", None).await;
    assert_eq!(v["repos"], json!([]));
    assert_eq!(v["repos_count"], 0);
}

#[tokio::test]
async fn repos_rename_and_visibility() {
    let a = app(Some("admin-secret"));
    let admin = Some("admin-secret");
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme" })), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "no token: sign in");
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), admin).await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, t) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "ci" })), admin).await;
    let token = t["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("rlc_"));
    let tok = Some(token.as_str());

    let (s, r) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "Web", "description": "The site" })), tok).await;
    assert_eq!(s, StatusCode::CREATED, "{r}");
    assert_eq!(r["full_name"], "acme/Web");
    assert_eq!(r["visibility"], "public");
    assert_eq!(r["default_branch"], "main");
    assert_eq!(r["head"], serde_json::Value::Null);
    assert_eq!(r["clone_url"], "http://127.0.0.1:7070/git/acme/Web.git");
    assert_eq!(r["web_url"], "https://roll.sh/acme/Web");
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), tok).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "x.git" })), tok).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "anon" })), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "bad" })), Some("rlc_nope")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    for (name, available, reason) in [("web", false, "taken"), ("WEB", false, "taken"), ("x.git", false, "invalid"), ("api", true, "")] {
        let v = a.ok("GET", &format!("/v1/code/names/acme/{name}"), None).await;
        assert_eq!(v["available"], available, "{name}");
        if !reason.is_empty() {
            assert_eq!(v["reason"], reason, "{name}");
        }
    }
    let (s, _) = a.req("GET", "/v1/code/names/nobody/x", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Any case reads it; anonymous readers see public repos.
    let (s, v) = a.req("GET", "/v1/code/repos/ACME/web", None, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["name"], "Web");

    // Rename keeps a redirect.
    let (s, v) = a.req("PATCH", "/v1/code/repos/acme/web", Some(json!({ "name": "site" })), tok).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["full_name"], "acme/site");
    let site = v["id"].as_str().unwrap().to_string();
    let (s, v) = a.req("GET", "/v1/code/repos/acme/Web", None, None).await;
    assert_eq!(s, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(v["redirect"], "acme/site");
    // Not while a project's required previews rules hold the repo: a canvas follows the old name
    // to it, and a new repo there would take those rules off its changes.
    a.code.db.set_preview_rules("prj_shop", std::slice::from_ref(&site), &["visual".into()]).unwrap();
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), tok).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("acme/site's old name"), "{v}");
    a.code.db.set_preview_rules("prj_shop", &[], &[]).unwrap();
    // A new repo can take the old name back; the redirect goes away.
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), tok).await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = a.req("GET", "/v1/code/repos/acme/web", None, None).await;
    assert_eq!(s, StatusCode::OK);

    // Private: invisible without the owner's token.
    let (s, _) = a.req("PATCH", "/v1/code/repos/acme/site", Some(json!({ "visibility": "private" })), tok).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = a.req("GET", "/v1/code/repos/acme/site", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = a.req("GET", "/v1/code/repos/acme/site", None, tok).await;
    assert_eq!(s, StatusCode::OK);
    let (_, list) = a.req("GET", "/v1/code/repos?owner=acme", None, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, list) = a.req("GET", "/v1/code/repos?owner=acme", None, admin).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    let (_, o) = a.req("GET", "/v1/code/owners/acme", None, None).await;
    assert_eq!(o["repos_count"], 1);
    assert_eq!(o["merges_yearly"].as_array().unwrap().len(), 365);
    // Renaming a private repo doesn't tell outsiders its new name.
    let (s, _) = a.req("PATCH", "/v1/code/repos/acme/site", Some(json!({ "name": "secret-plans" })), tok).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = a.req("GET", "/v1/code/repos/acme/site", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    assert!(!v.to_string().contains("secret-plans"), "{v}");
    let (s, v) = a.req("GET", "/v1/code/repos/acme/site/tree/main", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    let (s, v) = a.req("GET", "/v1/code/repos/acme/site", None, tok).await;
    assert_eq!((s, v["redirect"].clone()), (StatusCode::MOVED_PERMANENTLY, json!("acme/secret-plans")));

    // Writes need a token.
    let (s, _) = a.req("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "x", "files": { "a": { "content": "a" } } })), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = a.req("DELETE", "/v1/code/repos/acme/web", None, tok).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = a.req("GET", "/v1/code/repos/acme/web", None, tok).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn land_merge_and_conflict() {
    let a = app(None);
    a.repo("acme", "api").await;
    let p = "/v1/code/repos/acme/api";
    let text = (0..20).map(|i| format!("line {i}\n")).collect::<String>();

    let v = a
        .ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": {
            "README.md": { "content": "# api\n" },
            "src/main.rs": { "content": "fn main() {}\n" },
            "notes.txt": { "content": text },
            "run.sh": { "content": "#!/bin/sh\n", "mode": "100755" },
        } })))
        .await;
    assert_eq!(v["status"], "landed");
    assert_eq!(v["ref"], "main");
    let base = v["changeset"].as_str().unwrap().to_string();
    assert!(base.starts_with("cs_") && base.len() == 67, "{base}");
    assert_eq!(v["git_commit"].as_str().unwrap().len(), 40);

    // Two agents on the same base: different files, then the same file on different lines.
    let v = a.ok("POST", &format!("{p}/land"), Some(json!({ "base": base, "message": "a", "files": { "a.txt": { "content": "a\n" } } }))).await;
    assert_eq!(v["status"], "landed");
    let edited = text.replace("line 1\n", "line one\n");
    let v = a.ok("POST", &format!("{p}/land"), Some(json!({ "base": base, "message": "b", "files": { "notes.txt": { "content": edited } } }))).await;
    assert_eq!(v["status"], "landed");
    let edited = text.replace("line 18\n", "line eighteen\n");
    let v = a.ok("POST", &format!("{p}/land"), Some(json!({ "base": base, "message": "c", "files": { "notes.txt": { "content": edited } } }))).await;
    assert_eq!(v["status"], "landed", "{v}");
    assert_eq!(v["merged_paths"], json!(["notes.txt"]));

    // Same line from the old base: a conflict, with the paths and the head to rebase onto.
    let edited = text.replace("line 1\n", "line uno\n");
    let (s, v) = a.req("POST", &format!("{p}/land"), Some(json!({ "base": base, "message": "d", "files": { "notes.txt": { "content": edited } } })), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["status"], "conflict");
    assert_eq!(v["paths"], json!(["notes.txt"]));
    assert_eq!(v["ref"], "main");
    assert!(v["head"].as_str().unwrap().starts_with("cs_"));
    assert!(v["error"].as_str().unwrap().contains("notes.txt"));

    // Reads.
    let raw = a.raw("GET", &format!("{p}/blob/main/notes.txt"), None, None).await;
    let s = String::from_utf8(raw.1).unwrap();
    assert!(s.contains("line one\n") && s.contains("line eighteen\n"));
    let tree = a.ok("GET", &format!("{p}/tree/main"), None).await;
    let names: Vec<&str> = tree["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["src", "README.md", "a.txt", "notes.txt", "run.sh"]);
    let notes = tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == "notes.txt").unwrap();
    assert_eq!(notes["last_change"]["message"], "c");
    assert_eq!(notes["kind"], "file");
    let run = tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == "run.sh").unwrap();
    assert_eq!(run["mode"], "100755");
    let src = a.ok("GET", &format!("{p}/tree/main/src"), None).await;
    assert_eq!(src["entries"][0]["path"], "src/main.rs");
    let (s, _) = a.req("GET", &format!("{p}/tree/main/nope"), None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let log = a.ok("GET", &format!("{p}/log?limit=2"), None).await;
    assert_eq!(log["items"].as_array().unwrap().len(), 2);
    assert_eq!(log["items"][0]["message"], "c");
    let cursor = log["cursor"].as_str().unwrap();
    let more = a.ok("GET", &format!("{p}/log?limit=10&cursor={cursor}"), None).await;
    assert_eq!(more["items"].as_array().unwrap().len(), 2);
    assert_eq!(more["cursor"], serde_json::Value::Null);
    let hist = a.ok("GET", &format!("{p}/log?path=notes.txt"), None).await;
    assert_eq!(hist["items"].as_array().unwrap().len(), 3);
    // Filtered by the message (any case), the author's name, a time; history read to its end: no cursor.
    let messages = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|i| i["message"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(messages(&a.ok("GET", &format!("{p}/log?q=IN"), None).await), ["init"]);
    let name = log["items"][0]["author"]["name"].as_str().unwrap().to_uppercase();
    assert_eq!(messages(&a.ok("GET", &format!("{p}/log?author={}", &name[..2.min(name.len())]), None).await), ["c", "b", "a", "init"]);
    let after = log["items"][0]["author"]["time"].as_i64().unwrap() + 1;
    let none = a.ok("GET", &format!("{p}/log?since={after}&author=x"), None).await;
    assert_eq!((none["items"].as_array().unwrap().len(), &none["cursor"]), (0, &serde_json::Value::Null));
    assert_eq!(messages(&a.ok("GET", &format!("{p}/log?until={after}&q=b"), None).await), ["b"]);

    let head = a.ok("GET", p, None).await;
    let head_id = head["head"].as_str().unwrap().to_string();
    let cs = a.ok("GET", &format!("{p}/changesets/{}", &head_id[..15]), None).await;
    assert_eq!(cs["id"], head_id);
    assert_eq!(cs["files"][0]["path"], "notes.txt");
    assert_eq!(cs["files"][0]["change"], "modified");
    assert_eq!(cs["files"][0]["additions"], 1);
    assert_eq!(cs["files"][0]["deletions"], 1);
    assert!(cs["files"][0]["patch"].as_str().unwrap().contains("+line eighteen"));
    let cmp = a.ok("GET", &format!("{p}/compare/{base}...main"), None).await;
    assert_eq!(cmp["changesets"].as_array().unwrap().len(), 3);
    assert_eq!(cmp["files"].as_array().unwrap().len(), 2);

    let refs = a.ok("GET", &format!("{p}/refs"), None).await;
    assert_eq!(refs[0]["name"], "main");
    assert_eq!(refs[0]["changeset"], head_id);
    let paths = a.ok("GET", &format!("{p}/paths/main"), None).await;
    assert_eq!(paths["paths"], json!(["README.md", "a.txt", "notes.txt", "run.sh", "src/main.rs"]));

    // Stats and languages.
    assert_eq!(head["stats"]["merges_today"], 4);
    assert!(head["stats"]["changesets"].as_u64().unwrap() >= 4);
    assert_eq!(head["stats"]["merges_daily"].as_array().unwrap().len(), 30);
    assert!(head["languages"]["Rust"].as_u64().unwrap() > 0);
    assert_eq!(head["readme"], "README.md");
    assert_eq!(head["generation"], 3, "the root is generation 0");
    let info = a.ok("GET", "/v1/code", None).await;
    assert_eq!(info["repos"], 1);
    assert_eq!(info["stats"]["merges_today"], 4);

    // Writes on a branch.
    let v = a.ok("POST", &format!("{p}/land"), Some(json!({ "ref": "release", "base": base, "message": "r", "files": { "r.txt": { "content": "r" } } }))).await;
    assert_eq!(v["ref"], "release");
    let raw = a.raw("GET", &format!("{p}/blob/release/r.txt"), None, None).await;
    assert_eq!(raw.1, b"r");
    // Compared with main, which moved on since: only what the branch did since it left (the
    // three-dot compare), never main's own changes listed as removed.
    let cmp = a.ok("GET", &format!("{p}/compare/main...release"), None).await;
    assert_eq!(cmp["merge_base"], base.as_str());
    assert_eq!(cmp["behind"], 3, "main's a, b and c since");
    assert_eq!(cmp["changesets"].as_array().unwrap().len(), 1);
    let files: Vec<&str> = cmp["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(files, ["r.txt"]);
    assert_eq!((cmp["merge_base_missing"].clone(), cmp["changesets_truncated"].clone(), cmp["files_total"].clone()), (json!(null), json!(false), json!(1)));
    // Two dots: base's files against head's, main's own changes coming back as removed.
    let trees = a.ok("GET", &format!("{p}/compare/main..release"), None).await;
    let files: Vec<&str> = trees["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(files, ["a.txt", "notes.txt", "r.txt"]);
    assert_eq!(trees["changesets"].as_array().unwrap().len(), 1);
    let back = a.ok("GET", &format!("{p}/compare/release...{base}"), None).await;
    assert_eq!((back["merge_base"].as_str(), back["files"].as_array().unwrap().len()), (Some(base.as_str()), 0));

    // A move is one renamed file (the same bytes under a new name), in the JSON and the patch text,
    // and blame's way back follows it to the old name.
    let moved = a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "move", "files": { "a.txt": { "delete": true }, "docs/a.txt": { "content": "a\n" } } }))).await;
    let cs = a.ok("GET", &format!("{p}/changesets/{}", moved["changeset"].as_str().unwrap()), None).await;
    assert_eq!(cs["files"], json!([{ "path": "docs/a.txt", "old_path": "a.txt", "change": "renamed", "mode": "100644", "old_mode": "100644", "binary": false, "additions": 0, "deletions": 0, "patch": "" }]));
    let (_, text) = a.raw("GET", &format!("{p}/compare/{head_id}...main?format=diff"), None, None).await;
    assert!(String::from_utf8(text).unwrap().contains("diff --git a/a.txt b/docs/a.txt\nsimilarity index 100%\nrename from a.txt\nrename to docs/a.txt\n"));
    let b = a.ok("GET", &format!("{p}/blame/main/docs/a.txt"), None).await;
    assert_eq!((b["ranges"][0]["message"].clone(), b["ranges"][0]["before_path"].clone()), (json!("move"), json!("a.txt")));
    assert!(b["ranges"][0]["before"].as_str().unwrap().starts_with("cs_"));
}

#[tokio::test]
async fn changes_and_work() {
    let a = app(None);
    a.repo("acme", "api").await;
    let p = "/v1/code/repos/acme/api";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "x.txt": { "content": "x\n" } } }))).await;

    let w1 = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "Fix login", "labels": ["auth", "bug"], "priority": 1 }))).await;
    let w0 = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "Outage", "priority": 0 }))).await;
    assert_eq!(w1["number"], 1);
    assert_eq!(w0["number"], 2);
    assert_eq!(w1["state"], "open");
    assert_eq!(w1["source"], "native");
    let (s, _) = a.req("POST", &format!("{p}/work"), Some(json!({ "title": "x", "priority": 7 })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Highest priority first; labels filter.
    let c = a.ok("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "agent-1" }))).await;
    assert_eq!(c["id"], w0["id"]);
    assert_eq!(c["state"], "claimed");
    assert_eq!(c["claimed_by"], "agent-1");
    let (s, _) = a.req("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "agent-2", "labels": ["nope"] })), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let c2 = a.ok("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "agent-2", "labels": ["auth"], "lease_s": 1 }))).await;
    assert_eq!(c2["id"], w1["id"]);
    let (s, _) = a.req("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "agent-3" })), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // A lease that runs out goes back to open.
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let w = a.ok("GET", &format!("/v1/code/work/{}", w1["id"].as_str().unwrap()), None).await;
    assert_eq!(w["state"], "open");
    assert_eq!(w["claimed_by"], serde_json::Value::Null);
    let c3 = a.ok("POST", &format!("{p}/work/claim"), Some(json!({ "agent": "agent-3" }))).await;
    assert_eq!(c3["id"], w1["id"]);
    let wid = c3["id"].as_str().unwrap().to_string();
    let (s, _) = a.req("POST", &format!("/v1/code/work/{wid}/heartbeat"), Some(json!({ "agent": "agent-9" })), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let hb = a.ok("POST", &format!("/v1/code/work/{wid}/heartbeat"), Some(json!({ "agent": "agent-3", "lease_s": 3600 }))).await;
    assert!(hb["lease_until"].as_i64().unwrap() > c3["lease_until"].as_i64().unwrap_or(0));
    // A heartbeat without lease_s renews by the lease's length, not the default.
    let hb2 = a.ok("POST", &format!("/v1/code/work/{wid}/heartbeat"), Some(json!({ "agent": "agent-3" }))).await;
    assert!(hb2["lease_until"].as_i64().unwrap() >= hb["lease_until"].as_i64().unwrap());

    // A change for the work item: the item moves to review, landing finishes it.
    let ch = a
        .ok("POST", &format!("{p}/changes"), Some(json!({
            "title": "Fix login redirect", "body": "Closes the loop", "work_item": wid,
            "message": "fix login", "files": { "login.rs": { "content": "fn login() {}\n" } }
        })))
        .await;
    assert_eq!(ch["number"], 3);
    assert_eq!(ch["state"], "open");
    assert_eq!(ch["repo"], "acme/api");
    assert_eq!(ch["revision"], 1);
    assert_eq!(ch["work_item"], wid);
    let w = a.ok("GET", &format!("{p}/work/1"), None).await;
    assert_eq!(w["state"], "review");
    assert_eq!(w["changes"], json!([ch["id"]]));
    let id = ch["id"].as_str().unwrap().to_string();

    // Required checks gate queueing (`required_checks` is the queue's old name and maps to it).
    let r = a.ok("PATCH", p, Some(json!({ "land_policy": "required_checks", "required_checks": ["test"] }))).await;
    assert_eq!(r["land_policy"], "queue");
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["blockers"][0]["kind"], "checks", "{v}");
    assert!(v["blockers"][0]["message"].as_str().unwrap().contains("test (not run)"), "{v}");
    let v = a.ok("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "running" }))).await;
    assert_eq!(v["checks"][0]["status"], "running");
    // A check's link is an http(s) URL with a host: anything else is refused, and one stored
    // before the rule reads back without it.
    let (s, body) = a.req("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "running", "url": "javascript:alert(document.cookie)" })), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("http:// or https://"), "{body}");
    let v = a.ok("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "running", "url": "https://ci.example.com/b/1" }))).await;
    assert_eq!(v["checks"][0]["url"], "https://ci.example.com/b/1");
    a.code.db.sql().execute("UPDATE check_reports SET url = 'data:text/html,<script>1</script>' WHERE name = 'test'", ()).unwrap();
    let v = a.ok("GET", &format!("/v1/code/changes/{id}"), None).await;
    assert_eq!((v["checks"][0]["name"].as_str(), &v["checks"][0]["url"]), (Some("test"), &serde_json::Value::Null), "{v}");
    let v = a.ok("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "success", "summary": "42 passed" }))).await;
    assert_eq!(v["checks"][0]["status"], "success");
    assert!(v["checks"][0]["finished_at"].is_i64());
    assert!(v["checks"][0]["started_at"].is_i64());

    // A revision resets checks.
    let first_head = v["head"].clone();
    let v = a.ok("POST", &format!("/v1/code/changes/{id}/revise"), Some(json!({ "message": "fix login v2", "files": { "login.rs": { "content": "fn login() { /* v2 */ }\n" } } }))).await;
    assert_eq!(v["revision"], 2);
    assert_eq!(v["checks"], json!([]));
    // Each revision's head and base, newest first (the dashboard's revisions list).
    let revs = a.ok("GET", &format!("/v1/code/changes/{id}/revisions"), None).await;
    assert_eq!((revs[0]["revision"].clone(), revs[0]["head"].clone(), revs[1]["revision"].clone(), revs[1]["head"].clone()), (json!(2), v["head"].clone(), json!(1), first_head.clone()), "{revs}");
    assert!(revs[1]["base"].is_string() && revs[1]["created_at"].is_i64(), "{revs}");
    assert_eq!((revs[0]["summary"].as_str(), revs[0]["outside"].as_bool()), (Some("fix login v2"), Some(false)), "{revs}");
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{id}/revisions?before=2"), None).await.as_array().unwrap().len(), 1);
    let (s, _) = a.req("GET", "/v1/code/changes/chg_missing/revisions", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // CI finishing on the first revision can't pass the second.
    let (s, body) = a.req("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "success", "head": first_head })), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    let (s, body) = a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the stale success didn't count: {body}");
    let v2 = v["head"].as_str().unwrap();
    let short = &v2[..v2.len().min(15)];
    a.ok("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "running", "head": short }))).await;
    a.ok("POST", &format!("/v1/code/changes/{id}/checks"), Some(json!({ "name": "test", "status": "success" }))).await;

    // Landing queues it (202); the queue (no runner here: nothing to test) lands it.
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["status"], "queued");
    assert_eq!(v["position"], 1);
    assert_eq!(v["change"]["state"], "queued");
    assert_eq!(v["change"]["queue"]["state"], "waiting");
    a.code.start_queues().unwrap();
    let c = a.wait_change(&id, "landed").await;
    assert!(c["landed_as"].as_str().unwrap().starts_with("cs_"));
    // When it ended (the timeline's last line), kept apart from `updated_at`, which edits move.
    assert!(c["ended_at"].is_i64(), "{c}");
    // Its changeset names the change it landed from (GitHub's "merged in #N").
    let cs = a.ok("GET", &format!("{p}/changesets/{}", c["landed_as"].as_str().unwrap()), None).await;
    assert_eq!((cs["change"]["number"].clone(), cs["change"]["title"].clone()), (c["number"].clone(), c["title"].clone()));
    assert_eq!(c["queue"]["state"], "landed");
    assert_eq!(c["queue"]["position"], serde_json::Value::Null);
    let w = a.ok("GET", &format!("/v1/code/work/{wid}"), None).await;
    assert_eq!(w["state"], "done");
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let by_number = a.ok("GET", &format!("{p}/changes/3"), None).await;
    assert_eq!(by_number["id"], id);
    let (s, _) = a.req("GET", "/v1/code/changes/chg_missing", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A conflicting change records the conflict.
    a.ok("PATCH", p, Some(json!({ "land_policy": "post_merge" }))).await;
    let x = a.ok("GET", &format!("{p}/log?limit=100"), None).await;
    let first = x["items"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_string();
    let ch = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "old", "base": first, "message": "old", "files": { "login.rs": { "content": "other\n" } } }))).await;
    let cid = ch["id"].as_str().unwrap();
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{cid}/land"), None, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let c = a.ok("GET", &format!("/v1/code/changes/{cid}"), None).await;
    assert_eq!(c["state"], "conflict");
    assert_eq!(c["conflict"]["paths"], json!(["login.rs"]));
    assert!(c.get("ended_at").is_none(), "an open change hasn't ended: {c}");
    // Its title, draft and labels as they change, kept on its timeline with closing and reopening.
    let title = c["title"].clone();
    a.ok("PATCH", &format!("/v1/code/changes/{cid}"), Some(json!({ "title": "Fix login properly", "draft": true, "labels": ["bug"] }))).await;
    a.ok("PATCH", &format!("/v1/code/changes/{cid}"), Some(json!({ "title": title, "draft": false, "labels": [] }))).await;
    let c = a.ok("POST", &format!("/v1/code/changes/{cid}/close"), None).await;
    assert_eq!(c["state"], "closed");
    assert!(c["ended_at"].is_i64(), "{c}");
    assert!(c.get("ended_by").is_none(), "the admin is nobody: {c}");
    // A writer reopens it (GitHub's Reopen): open again, no longer ended; an open one can't be.
    let c = a.ok("POST", &format!("/v1/code/changes/{cid}/reopen"), None).await;
    assert_eq!(c["state"], "open");
    assert!(c.get("ended_at").is_none(), "{c}");
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{cid}/reopen"), None, None).await.0, StatusCode::CONFLICT);
    a.ok("POST", &format!("/v1/code/changes/{cid}/close"), None).await;
    let events = a.ok("GET", &format!("/v1/code/changes/{cid}/events"), None).await;
    let kinds: Vec<&str> = events.as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["renamed", "draft", "labeled", "renamed", "ready", "unlabeled", "closed", "reopened", "closed"], "{events}");
    assert_eq!((&events[0]["data"]["from"], &events[0]["data"]["to"], &events[2]["data"]["label"]), (&title, &json!("Fix login properly"), &json!("bug")), "{events}");
    assert!(events[0].get("by").is_none(), "the admin is nobody: {events}");
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{cid}/events?after=7"), None).await.as_array().unwrap().len(), 2);

    let open = a.ok("GET", &format!("{p}/changes?state=landed"), None).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    // Several states at once, a page at a time, and a title search (`%` is only a character).
    let numbers = |v: serde_json::Value| v.as_array().unwrap().iter().map(|c| c["number"].as_i64().unwrap()).collect::<Vec<_>>();
    let done = numbers(a.ok("GET", &format!("{p}/changes?state=landed,closed"), None).await);
    assert_eq!(done.len(), 2);
    assert!(done[0] > done[1], "newest first: {done:?}");
    assert_eq!(numbers(a.ok("GET", &format!("{p}/changes?state=landed,closed&limit=1"), None).await), done[..1]);
    assert_eq!(numbers(a.ok("GET", &format!("{p}/changes?state=landed,closed&before={}", done[0]), None).await), done[1..]);
    assert_eq!(numbers(a.ok("GET", &format!("{p}/changes?q=OLD"), None).await), vec![ch["number"].as_i64().unwrap()]);
    assert!(a.ok("GET", &format!("{p}/changes?q=%25"), None).await.as_array().unwrap().is_empty());
    // By author, label and draft (the search box's author:, label: and is:draft), any case.
    let old = vec![ch["number"].as_i64().unwrap()];
    a.ok("PATCH", &format!("/v1/code/changes/{cid}"), Some(json!({ "draft": true, "labels": ["Bug"] }))).await;
    let by = ch["author"].as_str().unwrap().to_uppercase();
    assert_eq!(numbers(a.ok("GET", &format!("{p}/changes?author={by}&label=bug&draft=true"), None).await), old);
    assert!(!numbers(a.ok("GET", &format!("{p}/changes?draft=false"), None).await).contains(&old[0]));
    assert!(a.ok("GET", &format!("{p}/changes?label=feature"), None).await.as_array().unwrap().is_empty());
    assert!(a.ok("GET", &format!("{p}/changes?author=nobody"), None).await.as_array().unwrap().is_empty());
    // `@me` is nobody's for the operator.
    for bad in ["state=open,nope", "limit=0", "limit=201", "author=@me", "draft=maybe"] {
        let (s, _) = a.req("GET", &format!("{p}/changes?{bad}"), None, None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A label in any case (the issue list's label:).
    let list = a.ok("GET", &format!("{p}/work?label=AUTH"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let w = a.ok("PATCH", &format!("/v1/code/work/{}", w0["id"].as_str().unwrap()), Some(json!({ "state": "open", "labels": ["ops"] }))).await;
    assert_eq!(w["state"], "open");
    assert_eq!(w["claimed_by"], serde_json::Value::Null);
    assert_eq!(w["labels"], json!(["ops"]));
    let w = a.ok("POST", &format!("/v1/code/work/{}/complete", w0["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(w["state"], "done");

    // Several states, finished ones newest first, a page at a time, and a title search.
    let w3 = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "Docs" }))).await;
    a.ok("PATCH", &format!("/v1/code/work/{}", w3["id"].as_str().unwrap()), Some(json!({ "state": "closed" }))).await;
    let numbers = |v: serde_json::Value| v.as_array().unwrap().iter().map(|w| w["number"].as_i64().unwrap()).collect::<Vec<_>>();
    // Issues share the repo's numbers with its pull requests: each by its own.
    let n = |w: &serde_json::Value| w["number"].as_i64().unwrap();
    assert_eq!(numbers(a.ok("GET", &format!("{p}/work?state=done,closed"), None).await), vec![n(&w3), n(&w0), n(&w1)]);
    assert_eq!(numbers(a.ok("GET", &format!("{p}/work?state=done,closed&limit=1"), None).await), vec![n(&w3)]);
    assert_eq!(numbers(a.ok("GET", &format!("{p}/work?before={}", n(&w0)), None).await), vec![n(&w1)]);
    assert_eq!(numbers(a.ok("GET", &format!("{p}/work?q=OUT"), None).await), vec![n(&w0)]);
    for bad in ["state=open,nope", "limit=0", "limit=501", "assignee=@me"] {
        let (s, _) = a.req("GET", &format!("{p}/work?{bad}"), None, None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_changes_asks_the_same_for_fifty_as_for_five() {
    let a = app(None);
    a.repo("acme", "api").await;
    let p = "/v1/code/repos/acme/api";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "x.txt": { "content": "x\n" } } }))).await;
    // What a view says of a change, spread over the list: checks, reviews, threads, the queue.
    for n in 0..50 {
        let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": format!("Change {n}"), "message": "m", "files": { format!("f{n}.txt"): { "content": "f\n" } } }))).await;
        let id = c["id"].as_str().unwrap();
        let at = format!("/v1/code/changes/{id}");
        match n % 5 {
            0 => drop(a.ok("POST", &format!("{at}/checks"), Some(json!({ "name": "test", "status": "success" }))).await),
            1 => drop(a.ok("POST", &format!("{at}/reviews"), Some(json!({ "verdict": "request_changes", "body": "no", "comments": [{ "path": format!("f{n}.txt"), "line": 1, "body": "why?" }] }))).await),
            2 => drop(a.ok("POST", &format!("{at}/land"), None).await),
            3 => drop(a.ok("POST", &format!("{at}/close"), None).await),
            _ => (),
        }
    }
    a.ok("PATCH", p, Some(json!({ "land_policy": "queue", "required_checks": ["test"] }))).await;
    a.ok("PATCH", &format!("{p}/review-settings"), Some(json!({ "require_resolved_threads": true }))).await;
    for c in a.ok("GET", &format!("{p}/changes?state=open&limit=30"), None).await.as_array().unwrap().iter().filter(|c| c["checks"][0]["status"] == "success") {
        a.req("POST", &format!("/v1/code/changes/{}/enqueue", c["id"].as_str().unwrap()), None, None).await;
    }

    let list = |limit: u32| format!("{p}/changes?limit={limit}");
    let all = a.ok("GET", &list(50), None).await;
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 50);
    assert!(all.iter().any(|c| c["queue"]["position"] == 3) && all.iter().any(|c| c["blockers"].to_string().contains("1 unresolved thread")), "{all:?}");
    // Each is as its own page shows it.
    for c in all {
        assert_eq!(*c, a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await);
    }

    let reads = || a.code.db.sql().reads() + a.code.store.db().reads();
    let mut asked = Vec::new();
    for limit in [5, 50] {
        let before = reads();
        a.ok("GET", &list(limit), None).await;
        asked.push(reads() - before);
    }
    assert_eq!(asked[0], asked[1], "reads for 5 changes and for 50");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_issues_asks_the_same_for_fifty_as_for_five() {
    let a = app(None);
    a.repo("acme", "api").await;
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "ada", "kind": "user" }))).await;
    let p = "/v1/code/repos/acme/api";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "x.txt": { "content": "x\n" } } }))).await;
    // What an issue's row says, spread over the list: its people, its pull requests, what it waits on.
    for n in 0..50 {
        let w = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": format!("Issue {n}") }))).await;
        let (id, number) = (w["id"].as_str().unwrap(), &w["number"]);
        match n % 5 {
            0 => drop(a.ok("PATCH", &format!("/v1/code/work/{id}"), Some(json!({ "assignee": "ada" }))).await),
            1 => drop(a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "It", "work_item": id, "body": format!("Fixes #{number}"), "message": "m", "files": { "f.txt": { "content": "f\n" } } }))).await),
            2 => drop(a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "It too", "body": format!("Fixes #{number}"), "message": "m", "files": { "f.txt": { "content": "f\n" } } }))).await),
            3 => drop(a.ok("PUT", &format!("/v1/code/work/{id}/blockers"), Some(json!({ "blocked_by": [1] }))).await),
            _ => (),
        }
    }

    let list = |limit: u32| format!("{p}/work?limit={limit}");
    let all = a.ok("GET", &list(50), None).await;
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 50);
    let some = |f: fn(&serde_json::Value) -> bool| all.iter().filter(|w| f(w)).count();
    assert_eq!((some(|w| w["assignee"]["name"] == "ada"), some(|w| w["changes"].as_array().is_some_and(|c| c.len() == 1)), some(|w| w["blocked"] == 1)), (10, 20, 10), "{all:?}");
    // Each is as its own page shows it.
    for w in all {
        assert_eq!(*w, a.ok("GET", &format!("/v1/code/work/{}", w["id"].as_str().unwrap()), None).await);
    }

    let mut asked = Vec::new();
    for limit in [5, 50] {
        let before = a.code.db.sql().reads();
        a.ok("GET", &list(limit), None).await;
        asked.push(a.code.db.sql().reads() - before);
    }
    assert_eq!(asked[0], asked[1], "reads for 5 issues and for 50");
}

#[tokio::test]
async fn history_follows_a_renamed_file() {
    let a = app(None);
    a.repo("acme", "moves").await;
    let p = "/v1/code/repos/acme/moves";
    let land = format!("{p}/land");
    for (message, files) in [
        ("start", json!({ "old/name.rs": { "content": "fn a() {}\n" } })),
        ("edit", json!({ "old/name.rs": { "content": "fn a() { 1 }\n" } })),
        ("move", json!({ "old/name.rs": { "delete": true }, "new/name.rs": { "content": "fn a() { 1 }\n" } })),
        ("after", json!({ "new/name.rs": { "content": "fn a() { 2 }\n" } })),
    ] {
        a.ok("POST", &land, Some(json!({ "message": message, "files": files }))).await;
    }
    let messages = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|i| (i["message"].as_str().unwrap().to_string(), i["path"].as_str().map(str::to_string))).collect::<Vec<_>>();
    // Without follow, the history starts at the move; with it, it goes on under the old name.
    let plain = a.ok("GET", &format!("{p}/log?path=new/name.rs"), None).await;
    assert_eq!(messages(&plain), [("after".to_string(), None), ("move".to_string(), None)]);
    let followed = a.ok("GET", &format!("{p}/log?path=new/name.rs&follow=1"), None).await;
    let old = Some("old/name.rs".to_string());
    assert_eq!(messages(&followed), [("after".into(), None), ("move".into(), None), ("edit".into(), old.clone()), ("start".into(), old)]);
    // Paged, the cursor says which name the next page goes on with.
    let first = a.ok("GET", &format!("{p}/log?path=new/name.rs&follow=1&limit=2"), None).await;
    assert_eq!(first["cursor_path"], "old/name.rs");
    let next = a.ok("GET", &format!("{p}/log?path=old/name.rs&follow=1&cursor={}", first["cursor"].as_str().unwrap()), None).await;
    assert_eq!(messages(&next).iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["edit", "start"]);
    // A history page's marks: only the refs at its changesets.
    let head = followed["items"][0]["id"].as_str().unwrap();
    let at = a.ok("GET", &format!("{p}/refs?at={head},cs_nothere"), None).await;
    assert_eq!(at.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), ["main"]);
    let older = followed["items"][1]["id"].as_str().unwrap();
    assert_eq!(a.ok("GET", &format!("{p}/refs?at={older}"), None).await, serde_json::json!([]));
    // A rename with edits (half its lines kept, git's similarity) is followed too; a file that
    // shares less with the one deleted beside it starts its own history.
    let lines = |n: std::ops::Range<u32>| n.map(|i| format!("line {i}\n")).collect::<String>();
    for (message, files) in [
        ("lib", json!({ "src/lib.rs": { "content": lines(0..10) }, "src/old.rs": { "content": lines(100..110) } })),
        ("tweak", json!({ "src/lib.rs": { "content": lines(0..11) } })),
        ("split", json!({
            "src/lib.rs": { "delete": true }, "src/core.rs": { "content": format!("{}changed\n", lines(0..8)) },
            "src/old.rs": { "delete": true }, "src/new.rs": { "content": lines(200..210) },
        })),
    ] {
        a.ok("POST", &land, Some(json!({ "message": message, "files": files }))).await;
    }
    let core = a.ok("GET", &format!("{p}/log?path=src/core.rs&follow=1"), None).await;
    let lib = Some("src/lib.rs".to_string());
    assert_eq!(messages(&core)[..3], [("split".into(), None), ("tweak".into(), lib.clone()), ("lib".into(), lib)], "{core}");
    // Its changeset shows it as one rename with its edits; the file sharing nothing is a delete and an add.
    let split = core["items"][0]["id"].as_str().unwrap();
    let files = a.ok("GET", &format!("{p}/changesets/{split}"), None).await["files"].clone();
    let by = |path: &str| files.as_array().unwrap().iter().find(|f| f["path"] == path).cloned().unwrap_or_default();
    let moved = by("src/core.rs");
    assert_eq!((&moved["change"], &moved["old_path"], &moved["additions"], &moved["deletions"]), (&json!("renamed"), &json!("src/lib.rs"), &json!(1), &json!(3)), "{files}");
    assert!(moved["patch"].as_str().unwrap().contains("+changed"), "{moved}");
    assert_eq!((&by("src/new.rs")["change"], &by("src/old.rs")["change"], &by("src/lib.rs")), (&json!("added"), &json!("deleted"), &serde_json::Value::Null), "{files}");
    let new = a.ok("GET", &format!("{p}/log?path=src/new.rs&follow=1"), None).await;
    assert_eq!(messages(&new), [("split".to_string(), None)], "{new}");
    // A page of one stops at the rename, its cursor under the old name.
    let one = a.ok("GET", &format!("{p}/log?path=src/core.rs&follow=1&limit=1"), None).await;
    assert_eq!((messages(&one).len(), &one["cursor_path"]), (1, &json!("src/lib.rs")), "{one}");

    // A pasted address's path: the refs it starts with at a slash, at any depth.
    a.ok("POST", &format!("{p}/releases"), Some(json!({ "tag": "rel/a/b/c/d/e" }))).await;
    let names = |v: serde_json::Value| v.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(a.ok("GET", &format!("{p}/refs?within=rel/a/b/c/d/e/src/x.rs"), None).await), ["refs/tags/rel/a/b/c/d/e"]);
    assert_eq!(names(a.ok("GET", &format!("{p}/refs?within=main/src"), None).await), ["main"]);
    assert!(names(a.ok("GET", &format!("{p}/refs?within=rel/a/b/c/d/ex"), None).await).is_empty());
}

#[tokio::test]
async fn a_folder_holding_only_a_folder_folds() {
    let a = app(None);
    a.repo("acme", "deep").await;
    let files = json!({ "src/main/java/A.java": { "content": "a\n" }, "src/main/java/B.java": { "content": "b\n" }, "docs/a.md": { "content": "a\n" }, "docs/more/b.md": { "content": "b\n" } });
    a.ok("POST", "/v1/code/repos/acme/deep/land", Some(json!({ "message": "m", "files": files }))).await;
    let tree = a.ok("GET", "/v1/code/repos/acme/deep/tree/main?fold=1", None).await;
    let fold = |name: &str| tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap()["fold"].clone();
    // `src` holds only `main`, which holds only `java`; `docs` holds a file too.
    assert_eq!((fold("src"), fold("docs")), (json!("main/java"), serde_json::Value::Null));
    // Only when asked (the file table): the rest of the tree's readers don't pay for it.
    let plain = a.ok("GET", "/v1/code/repos/acme/deep/tree/main", None).await;
    assert!(plain["entries"].as_array().unwrap().iter().all(|e| e.get("fold").is_none()), "{plain}");
}

#[tokio::test]
async fn a_submodule_names_its_commit_and_where_it_lives() {
    use code_store::{Edit, Mode, NewChangeset, Oid, RepoPath, Signature};
    let a = app(None);
    a.repo("acme", "mods").await;
    let repo = a.code.find_repo("acme", "mods").unwrap().id;
    let pinned = Oid::hash_object("commit", b"pinned");
    let write = |p: &str, c: &str| (RepoPath::new(p).unwrap(), Edit::Write { content: c.to_string().into(), mode: Mode::Regular });
    let edits = vec![
        (RepoPath::new("vendor/lib").unwrap(), Edit::Blob { oid: pinned, mode: Mode::Gitlink }),
        (RepoPath::new("vendor/near").unwrap(), Edit::Blob { oid: pinned, mode: Mode::Gitlink }),
        write(".gitmodules", "[submodule \"lib\"]\n\tpath = vendor/lib\n\turl = git@github.com:acme/lib.git\n[submodule \"near\"]\n\tpath = vendor/near\n\turl = ../near\n"),
    ];
    let new = NewChangeset { base: None, other_parents: vec![], author: Signature::now("A", "a@example.org"), committer: None, message: "mods".into(), edits };
    let cs = a.code.store.create_changeset(&repo, new).await.unwrap();
    a.code.store.land(&repo, "main", cs).await.unwrap();
    let tree = a.ok("GET", "/v1/code/repos/acme/mods/tree/main/vendor", None).await;
    let module = |name: &str| tree["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap()["submodule"].clone();
    let p = pinned.hex();
    assert_eq!(module("lib"), json!({ "commit": p, "url": "https://github.com/acme/lib", "at": format!("https://github.com/acme/lib/tree/{p}") }));
    // A relative address names a roll repo beside this one.
    assert_eq!(module("near"), json!({ "commit": p, "url": "https://roll.sh/acme/near", "at": format!("https://roll.sh/acme/near/tree/{p}") }));
}

#[tokio::test]
async fn readme_is_rendered_and_sanitized() {
    let a = app(None);
    a.repo("acme", "docs").await;
    let p = "/v1/code/repos/acme/docs";
    let md = "# Docs\n\n<script>alert('x')</script>\n\n<img src=\"x\" onerror=\"alert(1)\">\n\nSee [guide](guide/start.md) and ![shot](img/s.png).\n";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "docs", "files": { "README.md": { "content": md }, "lib.ts": { "content": "export {}\n" } } }))).await;
    let v = a.ok("GET", &format!("{p}/readme/main"), None).await;
    assert_eq!(v["path"], "README.md");
    let html = v["html"].as_str().unwrap();
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("onerror"), "{html}");
    assert!(html.contains("<h1"), "{html}");
    assert!(html.contains("href=\"https://roll.sh/acme/docs/blob/main/guide/start.md\""), "{html}");
    assert!(html.contains("src=\"https://api.roll.sh/v1/code/repos/acme/docs/blob/main/img/s.png\""), "{html}");
    let (s, _) = a.req("GET", &format!("{p}/readme/main?path=lib.ts"), None, None).await;
    assert_eq!(s, StatusCode::OK);
    // None at the root: `.github/`'s, else `docs/`'s, its links from its own folder.
    a.repo("acme", "tucked").await;
    let t = "/v1/code/repos/acme/tucked";
    a.ok("POST", &format!("{t}/land"), Some(json!({ "message": "m", "files": { "docs/README.md": { "content": "[setup](setup.md)\n" }, "src/a.rs": { "content": "\n" } } }))).await;
    let v = a.ok("GET", &format!("{t}/readme/main"), None).await;
    assert_eq!(v["path"], "docs/README.md");
    assert!(v["html"].as_str().unwrap().contains("/blob/main/docs/setup.md\""), "{v}");
    assert_eq!(a.ok("GET", t, None).await["readme"], "docs/README.md");
    // `.github/`'s comes before the root's, as on GitHub.
    a.ok("POST", &format!("{t}/land"), Some(json!({ "message": "m", "files": { "README.md": { "content": "root\n" }, ".github/README.md": { "content": "github\n" } } }))).await;
    assert_eq!(a.ok("GET", &format!("{t}/readme/main"), None).await["path"], ".github/README.md");

    // A notebook's markdown cells, as a README's: their math, their pictures (attached or beside it).
    let nb = json!({ "cells": [
        { "cell_type": "markdown", "source": ["# Fit\n", "$y = x^2$ ![p](attachment:p.png) ![q](q.png)"],
          "attachments": { "p.png": { "image/png": "iVBORw0K\nGgo=" } } },
        "not a cell",
        { "cell_type": "code", "source": "plot()", "outputs": [] },
    ] });
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "nb", "files": { "nb/fit.ipynb": { "content": nb.to_string() } } }))).await;
    let v = a.ok("GET", &format!("{p}/notebook/main?path=nb/fit.ipynb"), None).await;
    let cells = v["cells"].as_array().unwrap();
    assert_eq!((cells.len(), &cells[1]), (2, &serde_json::Value::Null), "{v}");
    let html = cells[0].as_str().unwrap();
    assert!(html.contains("<math") && html.contains("<msup>"), "{html}");
    assert!(html.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""), "{html}");
    assert!(html.contains("src=\"https://api.roll.sh/v1/code/repos/acme/docs/blob/main/nb/q.png\""), "{html}");
    // The revision as it resolves: ` main` is `main` (one rendering, not one per spelling).
    assert_eq!(a.ok("GET", &format!("{p}/notebook/%20main?path=nb/fit.ipynb"), None).await, v);
    let (s, _) = a.req("GET", &format!("{p}/notebook/main?path=lib.ts"), None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Raw files are never served as HTML.
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "page", "files": { "x.html": { "content": "<script>1</script>" } } }))).await;
    let resp = a.router.clone();
    use tower::ServiceExt;
    let r = resp
        .oneshot(axum::http::Request::get(format!("{p}/blob/main/x.html")).body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert!(r.headers()["content-security-policy"].to_str().unwrap().contains("sandbox"));
    assert!(r.headers()["x-roll-changeset"].to_str().unwrap().starts_with("cs_"));
    // An SVG keeps its type (README images) but downloads when opened.
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "logo", "files": { "x.svg": { "content": "<svg onload=\"alert(1)\"/>" } } }))).await;
    let r = a.router.clone().oneshot(axum::http::Request::get(format!("{p}/blob/main/x.svg")).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.headers()["content-type"], "image/svg+xml");
    assert_eq!(r.headers()["content-disposition"], "attachment");
    // A range of a file (a video seeking): 206 with its bytes, 416 past its end, the whole file
    // when `If-Range` names another version.
    let get = |range: &str, if_range: Option<&str>| {
        let mut b = axum::http::Request::get(format!("{p}/blob/main/x.html")).header("range", range);
        if let Some(v) = if_range {
            b = b.header("if-range", v);
        }
        a.router.clone().oneshot(b.body(axum::body::Body::empty()).unwrap())
    };
    let r = get("bytes=1-6", None).await.unwrap();
    assert_eq!((r.status(), r.headers()["content-range"].to_str().unwrap(), r.headers()["accept-ranges"].to_str().unwrap()), (StatusCode::PARTIAL_CONTENT, "bytes 1-6/18", "bytes"));
    assert_eq!(&axum::body::to_bytes(r.into_body(), 1024).await.unwrap()[..], b"script");
    assert_eq!(get("bytes=99-", None).await.unwrap().status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(get("bytes=1-6", Some("\"elsewhere\"")).await.unwrap().status(), StatusCode::OK);
}

/// Postgres text can't hold NUL characters (SQLite's can): there, text with one is the caller's
/// mistake, a 400 that leaves nothing half-written; SQLite keeps it, as it always did.
#[tokio::test]
async fn nul_in_text_is_a_400_on_postgres() {
    let a = app(None);
    a.repo("acme", "app").await;
    let postgres = a.code.db.sql().pg_schema().is_some();
    let (s, v) = a.req("POST", "/v1/code/repos/acme/app/work", Some(json!({ "title": "a\u{0}b", "body": "x" })), None).await;
    let (s2, list) = a.req("GET", "/v1/code/repos/acme/app/work?label=a%00b", None, None).await;
    if postgres {
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("NUL"), "{v}");
        assert_eq!(s2, StatusCode::BAD_REQUEST, "{list}");
    } else {
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["title"], "a\u{0}b");
        assert_eq!((s2, list), (StatusCode::OK, json!([])));
    }
    // Nothing was half-written: the next item gets the next number.
    let w = a.ok("POST", "/v1/code/repos/acme/app/work", Some(json!({ "title": "fine", "labels": ["b\u{0}ug", "\u{0}"] }))).await;
    assert_eq!(w["number"], if postgres { 1 } else { 2 });
    // A label has none anywhere: it's in a list that is looked through for others' labels too.
    assert_eq!(w["labels"], json!(["bug"]));
    let list = a.ok("GET", "/v1/code/repos/acme/app/work?label=bug", None).await;
    assert_eq!(list.as_array().map(Vec::len), Some(1), "{list}");
}

/// Orgs (docs/orgs.md): a signed-in person's reach into an org's owner is what rolld's
/// [`code_control::OrgReach`] answers on that request. Ada, the org's owner, moves her private
/// repo into it (her old URL answers 301); Bob, a member with the base permission `read`, reads it
/// but neither writes nor moves it, nor moves his own repo into an org he doesn't manage; a base
/// of `none` takes the repo away on his next request; a renamed org's old URLs answer 301.
#[tokio::test]
async fn an_orgs_roles_reach_its_repos_per_request_and_a_repo_moves_in() {
    use code_control::{OrgAccess, OrgReach, Orgs, RepoPermission};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    struct Reach(Mutex<BTreeMap<String, Orgs>>);
    impl OrgReach for Reach {
        fn orgs(&self, user: &str) -> Result<Orgs, String> {
            Ok(self.0.lock().unwrap().get(user).cloned().unwrap_or_default())
        }
    }
    let a = app(None);
    let ada = a.code.create_user_owner("ada", "Ada").unwrap().unwrap();
    let bob = a.code.create_user_owner("bob", "Bob").unwrap().unwrap();
    let acme = a.code.create_org_owner("acme", "Acme", false).unwrap();
    let reach = Arc::new(Reach(Mutex::new(BTreeMap::new())));
    let set = |user: &str, repos: Option<RepoPermission>, manages: bool| {
        reach.0.lock().unwrap().insert(user.into(), Orgs(Arc::new(BTreeMap::from([(acme.clone(), OrgAccess { repos, manages })]))));
    };
    set("usr_ada", Some(RepoPermission::Admin), true);
    set("usr_bob", Some(RepoPermission::Read), false);
    a.code.set_org_reach(reach.clone());
    let as_person = |user: &'static str, method: &'static str, path: String, body: Option<serde_json::Value>| {
        let owner = if user == "ada" { ada.clone() } else { bob.clone() };
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{user}"), handle: user.into(), admin: false, code_owner: Some(owner), fresh_until: 0, session: format!("ses_{user}") });
        let a = &a;
        async move {
            let r = a.send(req).await;
            let (s, to) = (r.status(), r.headers().get("location").map(|l| l.to_str().unwrap().to_string()));
            let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            (s, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default(), to)
        }
    };
    for (who, name) in [("ada", "notes"), ("bob", "mine")] {
        let (s, v, _) = as_person(who, "POST", "/v1/code/repos".into(), Some(json!({ "owner": who, "name": name, "visibility": "private" }))).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    // The dashboard reads each person's reach by owner name, to show the actions the API will take.
    let (_, info, _) = as_person("bob", "GET", "/v1/code".into(), None).await;
    assert_eq!(info["auth"]["caller"]["orgs"], json!({ "acme": { "repos": "read", "manages": false } }), "{info}");
    let (s, v, _) = as_person("bob", "POST", "/v1/code/repos/bob/mine/transfer".into(), Some(json!({ "owner": "acme" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member doesn't move a repo into the org: {v}");
    let (s, v, _) = as_person("ada", "POST", "/v1/code/repos/ada/notes/transfer".into(), Some(json!({ "owner": "acme" }))).await;
    assert_eq!((s, v["full_name"].as_str()), (StatusCode::OK, Some("acme/notes")), "{v}");
    let (s, _, to) = as_person("ada", "GET", "/v1/code/repos/ada/notes".into(), None).await;
    assert_eq!((s, to.as_deref()), (StatusCode::MOVED_PERMANENTLY, Some("/v1/code/repos/acme/notes")));
    let notes = "/v1/code/repos/acme/notes".to_string();
    assert_eq!(as_person("bob", "GET", notes.clone(), None).await.0, StatusCode::OK, "a member reads with the base permission");
    let (s, v, _) = as_person("bob", "POST", format!("{notes}/work"), Some(json!({ "title": "t" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "read isn't write: {v}");
    assert_eq!(as_person("bob", "POST", format!("{notes}/transfer"), Some(json!({ "owner": "bob" }))).await.0, StatusCode::FORBIDDEN, "nor admin");
    set("usr_bob", Some(RepoPermission::Admin), false);
    assert_eq!(as_person("bob", "POST", format!("{notes}/transfer"), Some(json!({ "owner": "bob" }))).await.0, StatusCode::FORBIDDEN, "admin on the org's repos doesn't take one out of it");
    set("usr_bob", None, false);
    assert_eq!(as_person("bob", "GET", notes.clone(), None).await.0, StatusCode::NOT_FOUND, "base none, on the next request");
    let (_, page, _) = as_person("bob", "GET", "/v1/code/owners/acme".into(), None).await;
    assert_eq!(page["repos"], json!([]), "{page}");
    a.code.rename_owner(&acme, "acme-inc", false).unwrap();
    let (s, _, to) = as_person("ada", "GET", "/v1/code/owners/acme".into(), None).await;
    assert_eq!((s, to.as_deref()), (StatusCode::MOVED_PERMANENTLY, Some("/v1/code/owners/acme-inc")));
    let (s, _, to) = as_person("ada", "GET", notes.clone(), None).await;
    assert_eq!((s, to.as_deref()), (StatusCode::MOVED_PERMANENTLY, Some("/v1/code/repos/acme-inc/notes")));
}

/// What keeps an org's name (docs/orgs.md, "Names"): code in a repo or a bot, never an empty repo.
#[tokio::test]
async fn an_owner_is_in_use_with_code_or_a_bot() {
    let a = app(None);
    a.repo("acme", "web").await;
    a.repo("beta", "web").await;
    let id = |name: &str| a.code.db.owner(name).unwrap().unwrap().id;
    let (acme, beta) = (id("acme"), id("beta"));
    assert!(!a.code.owner_in_use(&acme).unwrap());
    a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "init", "files": { "README.md": { "content": "# web\n" } } }))).await;
    assert!(a.code.owner_in_use(&acme).unwrap());
    assert!(!a.code.owner_in_use(&beta).unwrap());
    a.bot("beta", "rev", &[], None).await;
    assert!(a.code.owner_in_use(&beta).unwrap());
}

/// roll's own names (`roll`, `rollsh`, `roll-sh`) are reserved for everyone but the operator, whose
/// org takes one and leads the others to it.
#[tokio::test]
async fn roll_own_names_are_the_operators_and_lead_to_its_org() {
    let a = app(Some(PROFILE_ADMIN));
    let (_, v) = a.req("GET", "/v1/code/names/roll", None, None).await;
    assert_eq!((v["available"].as_bool(), v["reason"].as_str()), (Some(false), Some("reserved")), "{v}");
    let (_, v) = a.req("GET", "/v1/code/names/roll", None, Some(PROFILE_ADMIN)).await;
    assert_eq!(v["available"].as_bool(), Some(true), "{v}");
    assert!(a.code.create_org_owner("roll", "roll", false).is_err(), "not someone else's org");
    a.code.create_org_owner("roll", "roll", true).unwrap();
    for old in ["roll-sh", "rollsh"] {
        let (s, v) = a.req("GET", &format!("/v1/code/owners/{old}"), None, None).await;
        assert_eq!((s, v["redirect"].as_str()), (StatusCode::MOVED_PERMANENTLY, Some("roll")), "{old}: {v}");
    }
}

// ── profiles ──

const PROFILE_ADMIN: &str = "admin-secret";

/// A token-mode daemon with two people (`ada`, `bob`: owners of kind `user`) and an org (`acme`):
/// each one's own token, by name.
async fn people() -> (common::App, std::collections::HashMap<&'static str, String>) {
    let a = app(Some(PROFILE_ADMIN));
    let mut tokens = std::collections::HashMap::new();
    for (name, kind) in [("ada", "user"), ("bob", "user"), ("acme", "org")] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": name, "kind": kind })), Some(PROFILE_ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let (s, t) = a.req("POST", &format!("/v1/code/owners/{name}/tokens"), Some(json!({ "name": "mine" })), Some(PROFILE_ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        tokens.insert(name, t["token"].as_str().unwrap().to_string());
    }
    (a, tokens)
}

/// roll accounts as [`code_control::authors::Addresses`]: (address, owner id).
struct Known(Vec<(&'static str, String)>);

impl code_control::authors::Addresses for Known {
    fn owners(&self, emails: &[String]) -> anyhow::Result<std::collections::HashMap<String, String>> {
        Ok(self.0.iter().filter(|(e, _)| emails.iter().any(|x| x == e)).map(|(e, o)| (e.to_string(), o.clone())).collect())
    }
    fn of(&self, owner_id: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.0.iter().filter(|(_, o)| o == owner_id).map(|(e, _)| e.to_string()).collect())
    }
}

/// roll's admin (this owner id) in roll's own org (this one), as rolld answers for them: no member of
/// it, and its owner only where roll's admin counts.
struct RollsOwn(String, String);

impl code_control::OrgReach for RollsOwn {
    fn orgs(&self, _: &str) -> Result<code_control::Orgs, String> {
        Ok(code_control::Orgs::default())
    }
    fn bot_orgs_of_owner(&self, owner: &str) -> Result<code_control::Orgs, String> {
        let own = code_control::OrgAccess { repos: Some(code_control::RepoPermission::Admin), manages: true };
        Ok(code_control::Orgs(std::sync::Arc::new((owner == self.0).then(|| (self.1.clone(), own)).into_iter().collect())))
    }
}

/// A commit's author is the roll person whose address it is, everywhere a commit is read, and the
/// log finds them by it; a stranger to the repo is never named, whatever address a commit says.
#[tokio::test]
async fn a_commits_author_is_the_person_whose_address_it_is() {
    let (a, t) = people().await;
    let ada = Some(t["ada"].as_str());
    let id = |name: &str| a.code.db.owner(name).unwrap().unwrap().id;
    a.code.set_addresses(std::sync::Arc::new(Known(vec![("ada@home.dev", id("ada")), ("bob@home.dev", id("bob"))])));
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ada", "name": "app", "visibility": "public" })), ada).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let p = "/v1/code/repos/ada/app";
    let mut landed = Vec::new();
    for (name, email) in [("Ada Lovelace", "ada@home.dev"), ("Bob B", "bob@home.dev"), ("bob", "bob@users.roll.sh"), ("Eve", "eve@else.dev"), ("acme", "acme@users.roll.sh")] {
        let file = email.replace('@', "-");
        let (s, v) = a.req("POST", &format!("{p}/land"), Some(json!({ "message": email, "author": { "name": name, "email": email }, "files": { file: { "content": "x\n" } } })), ada).await;
        assert_eq!((s, v["status"].as_str()), (StatusCode::OK, Some("landed")), "{v}");
        landed.push(v["changeset"].as_str().unwrap().to_string());
    }
    let handles = |v: &serde_json::Value| v.as_array().unwrap().iter().rev().map(|i| i["author"]["handle"].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>();
    let log = |q: &'static str| {
        let a = &a;
        async move { a.req("GET", &format!("{p}/log{q}"), None, None).await.1["items"].clone() }
    };

    // bob has nothing to do with the repo yet: a commit saying his address tells nobody it's him.
    assert_eq!(handles(&log("").await), ["ada", "-", "-", "-", "-"]);
    assert_eq!(log("?author=ada").await.as_array().unwrap().len(), 1);

    let signed_in = |who: &'static str, method: &'static str, path: String| {
        let mut req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(axum::body::Body::from("{}")).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: Some(id(who)), fresh_until: 0, session: format!("ses_{who}") });
        a.send(req)
    };
    assert!(signed_in("ada", "PUT", format!("{p}/collaborators/bob")).await.status().is_success());
    assert_eq!(handles(&log("").await)[1], "-", "invited, but not in it");
    assert!(signed_in("bob", "POST", format!("{p}/collaborators/bob/accept")).await.status().is_success());
    let all = log("").await;
    assert_eq!(handles(&all), ["ada", "bob", "bob", "-", "-"], "and an organisation is no author");
    assert_eq!(all[4]["author"]["name"], "Ada Lovelace", "what git wrote stays");

    let cs = a.req("GET", &format!("{p}/changesets/{}", landed[1]), None, None).await.1;
    assert_eq!(cs["author"]["handle"], "bob", "{cs}");
    let cmp = a.req("GET", &format!("{p}/compare/{}...main", landed[0]), None, None).await.1;
    assert_eq!(handles(&cmp["changesets"]), ["bob", "bob", "-", "-"]);
    let blame = a.req("GET", &format!("{p}/blame/main/ada-home.dev"), None, None).await.1;
    assert_eq!(blame["ranges"][0]["author"]["handle"], "ada", "{blame}");

    // roll's own org has no members: its admin works there all the same, and bob doesn't.
    a.code.set_org_reach(std::sync::Arc::new(RollsOwn(id("ada"), id("acme"))));
    let admin = Some(PROFILE_ADMIN);
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "site", "visibility": "public" })), admin).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    for email in ["ada@home.dev", "bob@home.dev"] {
        let (s, v) = a.req("POST", "/v1/code/repos/acme/site/land", Some(json!({ "message": email, "author": { "name": "Someone", "email": email }, "files": { email: { "content": "x\n" } } })), admin).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    assert_eq!(handles(&a.req("GET", "/v1/code/repos/acme/site/log", None, None).await.1["items"]), ["ada", "-"]);
}

/// A person follows people and orgs, once each; the counts and lists are public, newest first;
/// only a person follows (not the admin, an org's token or an agent's), and nobody themselves.
#[tokio::test]
async fn people_follow_owners_and_the_lists_are_public() {
    let (a, t) = people().await;
    let (ada, bob, acme) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()), Some(t["acme"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;
    let follow = |who: &'static str| format!("/v1/code/owners/{who}/follow");
    for _ in 0..2 {
        assert_eq!(a.req("PUT", &follow("bob"), None, ada).await.0, StatusCode::NO_CONTENT, "following twice is following");
    }
    // A follow's time is in milliseconds and two in the same one tie (then by owner id, which is
    // random): the next follow is a millisecond later, as a person's are, so "newest first" is one order.
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    assert_eq!(a.req("PUT", &follow("acme"), None, ada).await.0, StatusCode::NO_CONTENT, "a person follows an org");
    assert_eq!(a.req("PUT", &follow("ada"), None, bob).await.0, StatusCode::NO_CONTENT);
    for (who, token, want) in [
        ("yourself", ada, StatusCode::BAD_REQUEST),
        ("anonymous", None, StatusCode::UNAUTHORIZED),
        ("the admin", Some(PROFILE_ADMIN), StatusCode::FORBIDDEN),
        ("an org's token", acme, StatusCode::FORBIDDEN),
        ("an agent's token", agent["token"].as_str(), StatusCode::FORBIDDEN),
    ] {
        let (s, v) = a.req("PUT", &follow("ada"), None, token).await;
        assert_eq!(s, want, "{who}: {v}");
        assert!(v["error"].is_string(), "{who}: {v}");
    }
    assert_eq!(a.req("PUT", &follow("nobody"), None, ada).await.0, StatusCode::NOT_FOUND);

    let names = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (s, v) = a.req("GET", "/v1/code/owners/ada/following", None, None).await;
    assert_eq!((s, names(&v)), (StatusCode::OK, vec!["acme".to_string(), "bob".to_string()]), "newest first: {v}");
    assert_eq!(v["items"][0]["kind"], "org");
    let (_, v) = a.req("GET", "/v1/code/owners/bob/followers", None, None).await;
    assert_eq!(names(&v), ["ada"]);
    let (_, p) = a.req("GET", "/v1/code/owners/bob/profile", None, ada).await;
    assert_eq!((&p["followers"], &p["following"], &p["viewer_follows"]), (&json!(1), &json!(1), &json!(true)), "{p}");
    let (_, p) = a.req("GET", "/v1/code/owners/bob/profile", None, None).await;
    assert_eq!((&p["followers"], &p["viewer_follows"]), (&json!(1), &json!(false)), "anonymous follows nobody: {p}");

    for _ in 0..2 {
        assert_eq!(a.req("DELETE", &follow("bob"), None, ada).await.0, StatusCode::NO_CONTENT);
    }
    let (_, p) = a.req("GET", "/v1/code/owners/bob/profile", None, ada).await;
    assert_eq!((&p["followers"], &p["viewer_follows"]), (&json!(0), &json!(false)), "{p}");
    assert_eq!(a.req("DELETE", &follow("bob"), None, None).await.0, StatusCode::UNAUTHORIZED);
}

/// What a person does counts on their profile, a day: landings over the API and git, their
/// agent's landings apart, changes opened, reviews submitted. Everyone sees the counts; a private
/// repo's name only who reads it (the rest is summed under `repo: null`). The admin, an org's
/// token and roll itself count for nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contributions_count_for_the_person_and_private_repos_stay_unnamed() {
    let (a, t) = people().await;
    let (ada, bob, acme) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()), Some(t["acme"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;
    let agent = agent["token"].as_str();
    for (owner, name, visibility, token) in [("ada", "open", "public", ada), ("ada", "secret", "private", ada), ("bob", "pub", "public", bob), ("acme", "site", "public", acme)] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "visibility": visibility })), token).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["owner_kind"], if owner == "acme" { "org" } else { "user" }, "a repo says what its owner is: {v}");
    }
    let (_, list) = a.req("GET", "/v1/code/repos", None, None).await;
    let kinds: std::collections::BTreeSet<(&str, &str)> = list.as_array().unwrap().iter().map(|r| (r["owner"].as_str().unwrap(), r["owner_kind"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("acme", "org"), ("ada", "user"), ("bob", "user")].into(), "in a list too: {list}");
    let (s, v) = a.req("PUT", "/v1/code/agents/ada/bots/bot/access", Some(json!([{ "repo": "ada/open", "level": "write" }])), Some(PROFILE_ADMIN)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let land = |file: &'static str| Some(json!({ "message": file, "files": { file: { "content": "x\n" } } }));
    // Ada lands once in the open and twice in private; her automation lands once in the open (an
    // automation's caller carries `automation:<id>`: a token so named stands in for one). Her bot
    // never lands (docs/code/bots.md §4.2).
    let (_, auto) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "automation:nightly" })), Some(PROFILE_ADMIN)).await;
    let auto = auto["token"].as_str();
    let (s, v) = a.req("POST", "/v1/code/repos/ada/open/land", land("bot.txt"), agent).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("bot_land")), "{v}");
    for (repo, file, token) in [("open", "a.txt", ada), ("secret", "b.txt", ada), ("secret", "c.txt", ada), ("open", "d.txt", auto)] {
        let (s, v) = a.req("POST", &format!("/v1/code/repos/ada/{repo}/land"), land(file), token).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    // The admin and an org's own token are nobody's contributions.
    assert_eq!(a.req("POST", "/v1/code/repos/ada/open/land", land("e.txt"), Some(PROFILE_ADMIN)).await.0, StatusCode::OK);
    assert_eq!(a.req("POST", "/v1/code/repos/acme/site/land", land("f.txt"), acme).await.0, StatusCode::OK);
    assert_eq!(a.req("POST", "/v1/code/repos/bob/pub/land", land("z.txt"), bob).await.0, StatusCode::OK);
    // A git push that lands is the pusher's: two commits, two landings.
    let base = a.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let url = format!("{}/git/ada/open.git", base.replace("http://", &format!("http://x:{}@", t["ada"])));
    common::git(home, home, &["clone", "-q", &url, "w"]);
    let w = home.join("w");
    for f in ["g.txt", "h.txt"] {
        common::write(&w, f, "x\n");
        common::git(home, &w, &["add", "-A"]);
        common::git(home, &w, &["commit", "-qm", f]);
    }
    common::git(home, &w, &["push", "-q", "origin", "main"]);
    // A change opened (in private), by the API and by a pushed branch; a review of Bob's change.
    let change = Some(json!({ "title": "c", "message": "c", "files": { "c2.txt": { "content": "c\n" } } }));
    assert_eq!(a.req("POST", "/v1/code/repos/ada/secret/changes", change.clone(), ada).await.0, StatusCode::CREATED);
    common::git(home, &w, &["checkout", "-qb", "topic"]);
    common::write(&w, "i.txt", "x\n");
    common::git(home, &w, &["add", "-A"]);
    common::git(home, &w, &["commit", "-qm", "topic"]);
    common::git(home, &w, &["push", "-q", "origin", "topic"]);
    // A second push revises it, as hers (the timeline's "ada pushed revision 2"; a push writes as the server).
    common::write(&w, "j.txt", "x\n");
    common::git(home, &w, &["add", "-A"]);
    common::git(home, &w, &["commit", "-qm", "topic 2"]);
    common::git(home, &w, &["push", "-q", "origin", "topic"]);
    let (_, open) = a.req("GET", "/v1/code/repos/ada/open/changes", None, ada).await;
    let topic = open.as_array().unwrap().iter().find(|c| c["branch"] == "topic").unwrap()["id"].as_str().unwrap().to_string();
    let (_, revs) = a.req("GET", &format!("/v1/code/changes/{topic}/revisions"), None, ada).await;
    assert_eq!((&revs[0]["revision"], &revs[0]["by"]), (&json!(2), &json!({ "name": "ada", "agent": false })), "{revs}");
    // She closes it: it says who ended it (the admin's close, above, names nobody).
    let (_, closed) = a.req("POST", &format!("/v1/code/changes/{topic}/close"), None, ada).await;
    assert_eq!((closed["state"].as_str(), closed["ended_by"].as_str()), (Some("closed"), Some("ada")), "{closed}");
    let (s, c) = a.req("POST", "/v1/code/repos/bob/pub/changes", change, bob).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let reviews = format!("/v1/code/changes/{}/reviews", c["id"].as_str().unwrap());
    let (s, v) = a.req("POST", &reviews, Some(json!({ "verdict": "comment", "body": "looks right" })), ada).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    // Her agent's change and review aren't hers.
    assert_eq!(a.req("POST", "/v1/code/repos/ada/open/changes", Some(json!({ "title": "bot", "message": "bot", "files": { "bot.txt": { "content": "b\n" } } })), agent).await.0, StatusCode::CREATED);
    assert_eq!(a.req("POST", &reviews, Some(json!({ "verdict": "comment", "body": "beep" })), agent).await.0, StatusCode::CREATED);

    let today = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / 86_400) as i64;
    let at = format!("/v1/code/owners/ada/profile?day={today}");
    let (s, own) = a.req("GET", &at, None, ada).await;
    assert_eq!(s, StatusCode::OK, "{own}");
    let c = &own["contributions"];
    assert_eq!(c["start"], today - 364);
    for (kind, n) in [("landings", 5), ("agent_landings", 1), ("changes", 2), ("reviews", 1)] {
        let days = c[kind].as_array().unwrap();
        assert_eq!((days.len(), days[364].as_u64(), days[..364].iter().all(|d| d == 0)), (365, Some(n), true), "{kind}: today is the last day");
        assert_eq!(own["totals"][kind], n, "{kind}");
    }
    assert_eq!(own["years"].as_array().unwrap().len(), 1);
    assert_eq!(own["activity"].as_array().unwrap().len(), 1);
    let month = &own["activity"][0];
    assert_eq!(month["month"].as_str().unwrap().len(), 7, "{month}");
    assert_eq!(month["landings"], json!([{ "repo": "ada/open", "count": 4 }, { "repo": "ada/secret", "count": 2 }]), "agent landings included");
    assert_eq!(month["changes"], json!([{ "repo": "ada/open", "count": 1 }, { "repo": "ada/secret", "count": 1 }]));
    assert_eq!(month["reviews"], json!([{ "repo": "bob/pub", "count": 1 }]));
    assert_eq!(own["day"]["landings"], json!([{ "repo": "ada/open", "count": 3 }, { "repo": "ada/secret", "count": 2 }]), "the day's own, without her agent's");
    assert_eq!(own["day"]["agent_landings"], json!([{ "repo": "ada/open", "count": 1 }]));
    let contributed = |p: &serde_json::Value| p["contributed"].as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(contributed(&own), ["bob/pub"], "what she did in others' repos, never her own: {own}");

    // Bob and anonymous get the same counts, and no name for the private repo.
    for token in [bob, None] {
        let (_, p) = a.req("GET", &at, None, token).await;
        assert_eq!((&p["contributions"], &p["totals"]), (&own["contributions"], &own["totals"]), "counts are public");
        assert_eq!(p["activity"][0]["landings"], json!([{ "repo": "ada/open", "count": 4 }, { "repo": null, "count": 2 }]), "{p}");
        assert_eq!(p["activity"][0]["changes"], json!([{ "repo": "ada/open", "count": 1 }, { "repo": null, "count": 1 }]));
        assert_eq!(p["day"], json!({ "day": today, "landings": [{ "repo": "ada/open", "count": 3 }, { "repo": null, "count": 2 }], "agent_landings": [{ "repo": "ada/open", "count": 1 }], "changes": [{ "repo": "ada/open", "count": 1 }, { "repo": null, "count": 1 }], "reviews": [{ "repo": "bob/pub", "count": 1 }] }));
        assert!(!p.to_string().contains("secret"), "a private repo's name never leaves: {p}");
    }
    // Another day and another year are empty; without `day` there's no day.
    let (_, p) = a.req("GET", &format!("/v1/code/owners/ada/profile?year=2020&day={}", today - 1), None, None).await;
    assert_eq!((p["contributions"]["start"].as_i64(), p["contributions"]["landings"].as_array().unwrap().len()), (Some(18_262), 366), "2020-01-01, a leap year");
    assert!(p["contributions"]["landings"].as_array().unwrap().iter().all(|d| d == 0));
    assert_eq!(p["day"]["landings"], json!([]));
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, None).await;
    assert!(p.get("day").is_none(), "{p}");
    for bad in ["year=soon", "year=12", "day=today"] {
        let (s, v) = a.req("GET", &format!("/v1/code/owners/ada/profile?{bad}"), None, None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    // Bob landed once and opened one change; an org has no contributions of its own.
    let (_, p) = a.req("GET", "/v1/code/owners/bob/profile", None, None).await;
    assert_eq!(p["totals"], json!({ "landings": 1, "agent_landings": 0, "changes": 1, "reviews": 0 }));
    let (_, p) = a.req("GET", "/v1/code/owners/acme/profile", None, None).await;
    assert_eq!((&p["totals"], &p["years"], &p["activity"], &p["orgs"]), (&json!({ "landings": 0, "agent_landings": 0, "changes": 0, "reviews": 0 }), &json!([]), &json!([]), &json!([])), "{p}");
    assert_eq!(p["contributed"], json!([]));
}

/// An owner's managers pin up to six repos: the owner's own, or, for a person, public ones they
/// contributed to. A visitor sees the pins they can read, in order.
#[tokio::test]
async fn an_owners_managers_pin_repos_and_visitors_see_the_ones_they_read() {
    let (a, t) = people().await;
    let (ada, bob) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;
    for (owner, name, visibility, token) in [("ada", "open", "public", ada), ("ada", "secret", "private", ada), ("bob", "pub", "public", bob), ("bob", "other", "public", bob), ("bob", "hidden", "private", bob)] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "visibility": visibility })), token).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    // Ada reviewed a change in bob/pub: a repo she contributed to, which bob/other isn't.
    assert_eq!(a.req("POST", "/v1/code/repos/bob/pub/land", Some(json!({ "message": "init", "files": { "a.txt": { "content": "a\n" } } })), bob).await.0, StatusCode::OK);
    let (s, c) = a.req("POST", "/v1/code/repos/bob/pub/changes", Some(json!({ "title": "c", "message": "c", "files": { "c.txt": { "content": "c\n" } } })), bob).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/reviews", c["id"].as_str().unwrap()), Some(json!({ "verdict": "comment", "body": "looks right" })), ada).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let pins = "/v1/code/owners/ada/pins";
    let body = Some(json!({ "repos": ["ada/secret", "bob/pub", "ada/open", "bob/pub"] }));
    for (who, token, want) in [("anonymous", None, StatusCode::UNAUTHORIZED), ("another person", bob, StatusCode::FORBIDDEN), ("her agent", agent["token"].as_str(), StatusCode::FORBIDDEN)] {
        assert_eq!(a.req("PUT", pins, body.clone(), token).await.0, want, "{who}");
    }
    let names = |v: &serde_json::Value| v.as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (s, v) = a.req("PUT", pins, body, ada).await;
    assert_eq!((s, names(&v["pins"])), (StatusCode::OK, vec!["ada/secret".to_string(), "bob/pub".into(), "ada/open".into()]), "in order, once each: {v}");
    for (why, repos) in [
        ("a repo that isn't there", json!(["ada/nope"])),
        ("someone else's private repo", json!(["bob/hidden"])),
        ("a public repo she did nothing in", json!(["bob/other"])),
        ("not a full name", json!(["open"])),
        ("more than six", json!(["ada/open", "ada/open", "ada/open", "ada/open", "ada/open", "ada/open", "ada/open"])),
        ("not a list", json!("ada/open")),
    ] {
        let (s, v) = a.req("PUT", pins, Some(json!({ "repos": repos })), ada).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}: {v}");
    }
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, ada).await;
    assert_eq!(names(&p["pins"]), ["ada/secret", "bob/pub", "ada/open"], "a refused pin changed nothing");
    assert_eq!(names(&p["contributed"]), ["bob/pub"], "what the pin editor offers beside her own");
    // An org pins its own only.
    let (s, v) = a.req("PUT", "/v1/code/owners/acme/pins", Some(json!({ "repos": ["ada/open"] })), Some(t["acme"].as_str())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    for token in [bob, None] {
        let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, token).await;
        assert_eq!(names(&p["pins"]), ["bob/pub", "ada/open"], "the private pin shows only to who reads it");
    }
    // A deleted repo leaves the page; an empty list unpins everything.
    assert_eq!(a.req("DELETE", "/v1/code/repos/bob/pub", None, bob).await.0, StatusCode::NO_CONTENT);
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, None).await;
    assert_eq!(names(&p["pins"]), ["ada/open"]);
    let (s, v) = a.req("PUT", pins, Some(json!({ "repos": [] })), ada).await;
    assert_eq!((s, &v["pins"]), (StatusCode::OK, &json!([])));
}

/// An owner's usage (its agents' runs and tokens a day, the models) shows on its profile only to
/// its managers, until the owner turns `show_usage` on.
#[tokio::test]
async fn usage_is_hidden_unless_the_owner_shows_it() {
    let (a, t) = people().await;
    let (ada, bob) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()));
    // A run ada's machine mirrored, completed now, and one from long ago.
    let ada_id: String = a.code.db.sql().query_row("SELECT id FROM owners WHERE name = 'ada'", (), |r| r.get(0)).unwrap();
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    for (n, (id, at, model)) in [("run_new", now_ms, "claude-opus-5-5"), ("run_old", now_ms - 90 * 86_400_000, "gpt-old"), ("run_going", 0, "claude-opus-5-5")].into_iter().enumerate() {
        let mut run = json!({ "kind": "run", "id": id, "thread": "thr_1", "ordinal": 1, "provider": "claude", "model": model, "status": "completed", "prompt": "p", "requested_at": at, "usage": { "input_tokens": 100, "output_tokens": 20, "cached_tokens": 7 } });
        if at > 0 {
            run["completed_at"] = json!(at);
        }
        a.code
            .db
            .sql()
            .execute(
                "INSERT INTO agent_entities (owner_id, machine_id, kind, id, thread, scope, seq, cursor, json) VALUES (?, 'mch_1', 'run', ?, 'thr_1', 'detail', ?, ?, ?)",
                code_sql::params![ada_id, id, n as i64 + 1, n as i64 + 1, run.to_string()],
            )
            .unwrap();
    }
    for token in [bob, None] {
        let (s, p) = a.req("GET", "/v1/code/owners/ada/profile", None, token).await;
        assert_eq!((s, &p["usage"]), (StatusCode::OK, &serde_json::Value::Null), "{p}");
    }
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, ada).await;
    let days = p["usage"]["days"].as_array().unwrap();
    assert_eq!((p["usage"]["public"].as_bool(), days.len()), (Some(false), 30), "{p}");
    assert_eq!(days[29], json!({ "runs": 1, "input_tokens": 100, "output_tokens": 20, "cached_tokens": 7 }), "today is last; the old run and the unfinished one aren't in it");
    assert!(days[..29].iter().all(|d| d["runs"] == 0));
    assert_eq!(p["usage"]["models"], json!([{ "model": "claude-opus-5-5", "tokens": 120 }]));

    let (s, v) = a.req("PATCH", "/v1/code/owners/ada", Some(json!({ "show_usage": "yes" })), ada).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(a.req("PATCH", "/v1/code/owners/ada", Some(json!({ "show_usage": true })), bob).await.0, StatusCode::FORBIDDEN);
    let (s, v) = a.req("PATCH", "/v1/code/owners/ada", Some(json!({ "show_usage": true })), ada).await;
    assert_eq!((s, &v["show_usage"]), (StatusCode::OK, &json!(true)), "{v}");
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, None).await;
    assert_eq!((&p["usage"]["public"], &p["usage"]["days"][29]["runs"]), (&json!(true), &json!(1)), "{p}");
    let (_, o) = a.req("GET", "/v1/code/owners/ada", None, None).await;
    assert_eq!(o["show_usage"], true);
}

/// A person stars the repos they read, once each; every `Repo` says how many did and whether the
/// asker has; who starred a repo is for whoever reads it; what a person starred lists only the
/// repos its asker reads (a private one is left out, and out of the profile's count); a deleted
/// repo's stars go with it. Only a person stars.
#[tokio::test]
async fn people_star_repos_they_read_and_the_lists_hide_the_rest() {
    let (a, t) = people().await;
    let (ada, bob, acme) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()), Some(t["acme"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;
    for (owner, name, visibility, token) in [("ada", "open", "public", ada), ("ada", "secret", "private", ada), ("bob", "tool", "public", bob)] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "visibility": visibility })), token).await;
        assert_eq!((s, &v["stars_count"], &v["viewer_starred"], &v["topics"]), (StatusCode::CREATED, &json!(0), &json!(false), &json!([])), "{v}");
    }
    let star = |repo: &'static str| format!("/v1/code/repos/{repo}/star");
    for _ in 0..2 {
        assert_eq!(a.req("PUT", &star("ada/open"), None, bob).await.0, StatusCode::NO_CONTENT, "starring twice is starring");
    }
    for (who, repo, token, want) in [
        ("a repo he can't read", "ada/secret", bob, StatusCode::NOT_FOUND),
        ("a repo that isn't there", "ada/nope", bob, StatusCode::NOT_FOUND),
        ("anonymous", "ada/open", None, StatusCode::UNAUTHORIZED),
        ("the admin", "ada/open", Some(PROFILE_ADMIN), StatusCode::FORBIDDEN),
        ("an org's token", "ada/open", acme, StatusCode::FORBIDDEN),
        ("an agent's token", "ada/open", agent["token"].as_str(), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(a.req("PUT", &star(repo), None, token).await.0, want, "{who}");
    }
    // Ada stars her private repo, her public one, then Bob's: a moment apart, so newest is newest.
    for repo in ["ada/secret", "ada/open", "bob/tool"] {
        assert_eq!(a.req("PUT", &star(repo), None, ada).await.0, StatusCode::NO_CONTENT);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let (_, r) = a.req("GET", "/v1/code/repos/ada/open", None, bob).await;
    assert_eq!((&r["stars_count"], &r["viewer_starred"]), (&json!(2), &json!(true)), "{r}");
    let (_, r) = a.req("GET", "/v1/code/repos/ada/open", None, None).await;
    assert_eq!((&r["stars_count"], &r["viewer_starred"]), (&json!(2), &json!(false)), "anonymous starred nothing: {r}");
    // A list says the same of each of its repos.
    let (_, list) = a.req("GET", "/v1/code/repos?owner=ada", None, ada).await;
    let seen = |list: &serde_json::Value| {
        let mut rows: Vec<(String, u64, bool)> = list.as_array().unwrap().iter().map(|r| (r["name"].as_str().unwrap().to_string(), r["stars_count"].as_u64().unwrap(), r["viewer_starred"].as_bool().unwrap())).collect();
        rows.sort();
        rows
    };
    assert_eq!(seen(&list), [("open".to_string(), 2, true), ("secret".to_string(), 1, true)], "{list}");
    let (_, list) = a.req("GET", "/v1/code/repos?owner=ada", None, bob).await;
    assert_eq!(seen(&list), [("open".to_string(), 2, true)], "{list}");
    let (_, page) = a.req("GET", "/v1/code/owners/ada", None, None).await;
    assert_eq!(seen(&page["repos"]), [("open".to_string(), 2, false)], "{page}");

    let owners = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let repos = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (s, v) = a.req("GET", "/v1/code/repos/ada/open/stargazers", None, None).await;
    assert_eq!((s, owners(&v)), (StatusCode::OK, vec!["ada".to_string(), "bob".into()]), "newest first: {v}");
    assert_eq!(a.req("GET", "/v1/code/repos/ada/secret/stargazers", None, bob).await.0, StatusCode::NOT_FOUND, "who starred a private repo is its readers' to see");
    let (_, v) = a.req("GET", "/v1/code/repos/ada/secret/stargazers", None, ada).await;
    assert_eq!(owners(&v), ["ada"]);

    // What Ada starred: her private repo only to her.
    let (s, v) = a.req("GET", "/v1/code/owners/ada/starred", None, ada).await;
    assert_eq!((s, repos(&v)), (StatusCode::OK, vec!["bob/tool".to_string(), "ada/open".into(), "ada/secret".into()]), "newest first: {v}");
    assert_eq!(v["items"][0]["viewer_starred"], true);
    for token in [bob, None] {
        let (_, v) = a.req("GET", "/v1/code/owners/ada/starred", None, token).await;
        assert_eq!(repos(&v), ["bob/tool", "ada/open"], "{v}");
        assert!(!v.to_string().contains("secret"), "a private repo's name never leaves: {v}");
        let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, token).await;
        assert_eq!(p["stars"], 2, "{p}");
    }
    let (_, p) = a.req("GET", "/v1/code/owners/ada/profile", None, ada).await;
    assert_eq!(p["stars"], 3, "{p}");

    // Unstarring, twice; a deleted repo's stars go with it.
    for _ in 0..2 {
        assert_eq!(a.req("DELETE", &star("ada/open"), None, bob).await.0, StatusCode::NO_CONTENT);
    }
    let (_, r) = a.req("GET", "/v1/code/repos/ada/open", None, bob).await;
    assert_eq!((&r["stars_count"], &r["viewer_starred"]), (&json!(1), &json!(false)), "{r}");
    assert_eq!(a.req("DELETE", &star("ada/open"), None, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(a.req("DELETE", "/v1/code/repos/bob/tool", None, bob).await.0, StatusCode::NO_CONTENT);
    let (_, v) = a.req("GET", "/v1/code/owners/ada/starred", None, ada).await;
    assert_eq!(repos(&v), ["ada/open", "ada/secret"]);
}

/// A repo's topics are its admins' to set: lowercased, once each, sorted, replaced as a set; a
/// word that isn't a topic or more than 20 of them changes nothing; `?topic=` lists the repos
/// filed under one, among the ones the asker reads.
#[tokio::test]
async fn a_repos_topics_are_set_validated_and_filter_the_list() {
    let (a, t) = people().await;
    let (ada, bob) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;
    for (name, visibility) in [("open", "public"), ("secret", "private"), ("plain", "public")] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ada", "name": name, "visibility": visibility })), ada).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (s, v) = a.req("PATCH", "/v1/code/repos/ada/open", Some(json!({ "topics": ["Rust", "cli", " rust ", "web-2"] })), ada).await;
    assert_eq!((s, &v["topics"]), (StatusCode::OK, &json!(["cli", "rust", "web-2"])), "{v}");
    let (s, v) = a.req("PATCH", "/v1/code/repos/ada/secret", Some(json!({ "topics": ["rust"] })), ada).await;
    assert_eq!((s, &v["topics"]), (StatusCode::OK, &json!(["rust"])), "{v}");
    for (why, topics) in [
        ("starts with -", json!(["-rust"])),
        ("a space", json!(["two words"])),
        ("not a-z0-9-", json!(["c++"])),
        ("empty", json!([""])),
        ("36 characters", json!(["a".repeat(36)])),
        ("21 of them", json!((0..21).map(|i| format!("t{i}")).collect::<Vec<_>>())),
        ("not a list", json!("rust")),
        ("not names", json!([1])),
    ] {
        let (s, v) = a.req("PATCH", "/v1/code/repos/ada/open", Some(json!({ "topics": topics, "description": "changed" })), ada).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}: {v}");
        assert!(v["error"].is_string(), "{why}: {v}");
    }
    for (who, token, want) in [("another person", bob, StatusCode::FORBIDDEN), ("her agent", agent["token"].as_str(), StatusCode::FORBIDDEN), ("anonymous", None, StatusCode::UNAUTHORIZED)] {
        assert_eq!(a.req("PATCH", "/v1/code/repos/ada/open", Some(json!({ "topics": ["mine"] })), token).await.0, want, "{who}");
    }
    // 20 topics of 35 characters are fine, and another setting leaves them alone.
    let most: Vec<String> = (0..20).map(|i| format!("{i:02}{}", "a".repeat(33))).collect();
    let (s, v) = a.req("PATCH", "/v1/code/repos/ada/plain", Some(json!({ "topics": most })), ada).await;
    assert_eq!((s, v["topics"].as_array().map(Vec::len)), (StatusCode::OK, Some(20)), "{v}");
    let (_, v) = a.req("PATCH", "/v1/code/repos/ada/open", Some(json!({ "description": "a tool" })), ada).await;
    assert_eq!((&v["topics"], &v["description"]), (&json!(["cli", "rust", "web-2"]), &json!("a tool")), "a refused patch changed nothing, and a description isn't topics: {v}");

    let names = |v: &serde_json::Value| {
        let mut n: Vec<String> = v.as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap().to_string()).collect();
        n.sort();
        n
    };
    for (query, token, want) in [
        ("?topic=rust", None, vec!["ada/open"]),
        ("?topic=rust", bob, vec!["ada/open"]),
        ("?topic=rust", ada, vec!["ada/open", "ada/secret"]),
        ("?topic=Rust", ada, vec!["ada/open", "ada/secret"]),
        ("?owner=ada&topic=cli", None, vec!["ada/open"]),
        ("?owner=bob&topic=rust", ada, vec![]),
        ("?topic=nothing", ada, vec![]),
        ("?topic=not%20a%20topic", ada, vec![]),
        ("?topic=", None, vec!["ada/open", "ada/plain"]),
    ] {
        let (s, v) = a.req("GET", &format!("/v1/code/repos{query}"), None, token).await;
        assert_eq!((s, names(&v)), (StatusCode::OK, want.into_iter().map(String::from).collect::<Vec<_>>()), "{query} {token:?}");
    }
    let (_, list) = a.req("GET", "/v1/code/repos?topic=rust", None, ada).await;
    assert!(list.as_array().unwrap().iter().all(|r| r["topics"].as_array().unwrap().contains(&json!("rust"))), "a list carries each repo's topics: {list}");
    // An empty list clears them; a deleted repo's go with it.
    let (s, v) = a.req("PATCH", "/v1/code/repos/ada/open", Some(json!({ "topics": [] })), ada).await;
    assert_eq!((s, &v["topics"]), (StatusCode::OK, &json!([])));
    assert_eq!(a.req("DELETE", "/v1/code/repos/ada/secret", None, ada).await.0, StatusCode::NO_CONTENT);
    let (_, v) = a.req("GET", "/v1/code/repos?topic=rust", None, ada).await;
    assert_eq!(v, json!([]));
}

/// An org's page says how many people it has and names the ones who chose to be named: to someone
/// in the org, every member (they see each other already), owners first; to anyone else, only the
/// members who made their membership public, never the rest. A person's page lists the orgs they
/// show, and has no `people`.
#[tokio::test]
async fn an_orgs_page_names_only_the_members_who_chose_to_be_named() {
    use code_control::{OrgAccess, OrgPeople, OrgPerson, OrgReach, Orgs, PublicOrg, RepoPermission};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    /// The workspace's side, as rolld answers it: acme's members as `(user, code owner, owner, public)`.
    struct Reach {
        acme: String,
        members: Vec<(&'static str, String, bool, bool)>,
    }
    impl OrgReach for Reach {
        fn orgs(&self, user: &str) -> Result<Orgs, String> {
            let inside = self.members.iter().any(|m| m.0 == user);
            Ok(Orgs(Arc::new(if inside { BTreeMap::from([(self.acme.clone(), OrgAccess { repos: Some(RepoPermission::Read), manages: false })]) } else { BTreeMap::new() })))
        }
        fn public_orgs(&self, code_owner: &str) -> Result<Vec<PublicOrg>, String> {
            let shown = self.members.iter().any(|m| m.1 == code_owner && m.3);
            Ok(if shown { vec![PublicOrg { code_owner: self.acme.clone(), members: self.members.len() as u64 }] } else { Vec::new() })
        }
        fn people(&self, code_owner: &str, all: bool, limit: usize) -> Result<OrgPeople, String> {
            if code_owner != self.acme {
                return Ok(OrgPeople::default());
            }
            let members = self.members.iter().filter(|m| all || m.3).take(limit).map(|m| OrgPerson { code_owner: m.1.clone(), owner: m.2 }).collect();
            Ok(OrgPeople { count: self.members.len() as u64, members })
        }
    }
    let a = app(None);
    let owner = |name: &str| a.code.create_user_owner(name, name).unwrap().unwrap();
    let (zed, bob, cat, dan) = (owner("zed"), owner("bob"), owner("cat"), owner("dan"));
    let acme = a.code.create_org_owner("acme", "Acme", false).unwrap();
    // Zed owns the org and Cat is in it, both privately; Bob shows he's in it. Dan isn't in it.
    let members = vec![("usr_cat", cat.clone(), false, false), ("usr_bob", bob.clone(), false, true), ("usr_zed", zed.clone(), true, false)];
    a.code.set_org_reach(Arc::new(Reach { acme: acme.clone(), members }));
    let page = |who: Option<(&'static str, String)>, owner: &'static str| {
        let mut req = axum::http::Request::builder().uri(format!("/v1/code/owners/{owner}/profile")).body(axum::body::Body::empty()).unwrap();
        if let Some((user, code_owner)) = who {
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{user}"), handle: user.into(), admin: false, code_owner: Some(code_owner), fresh_until: 0, session: format!("ses_{user}") });
        }
        let a = &a;
        async move {
            let r = a.send(req).await;
            assert_eq!(r.status(), StatusCode::OK);
            serde_json::from_slice::<serde_json::Value>(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap()
        }
    };
    let named = |p: &serde_json::Value| p["people"]["items"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    // Someone outside, signed in or not: the count, and only Bob.
    for who in [None, Some(("dan", dan.clone()))] {
        let p = page(who.clone(), "acme").await;
        assert_eq!((&p["people"]["count"], named(&p)), (&json!(3), vec!["bob".to_string()]), "{who:?}: {p}");
        let text = p["people"].to_string();
        assert!(!text.contains("zed") && !text.contains("cat"), "a private membership is nobody else's to read: {text}");
    }
    // Someone inside: everyone, the owner first, then by name.
    for who in [("cat", cat.clone()), ("bob", bob.clone())] {
        let p = page(Some(who.clone()), "acme").await;
        assert_eq!((&p["people"]["count"], named(&p)), (&json!(3), vec!["zed".to_string(), "bob".into(), "cat".into()]), "{who:?}: {p}");
        assert_eq!(p["people"]["items"][0]["kind"], "user");
    }
    // A person's page: the orgs they show, and no people.
    let p = page(None, "bob").await;
    assert_eq!(p["orgs"], json!([{ "name": "acme", "display_name": "Acme", "bio": null, "repos_count": 0, "members_count": 3 }]), "{p}");
    assert!(p.get("people").is_none(), "{p}");
    assert_eq!(page(Some(("cat", cat.clone())), "zed").await["orgs"], json!([]), "a private membership isn't on its member's page, even to a fellow member");
}

// ── milestones ──

/// Milestones (GitHub's): a repo's numbered goals that issues and pull requests are put in, each
/// counting how many of them are open and finished; listed, filtered on, renamed, closed and
/// deleted (which takes them off their items; a number isn't given again).
#[tokio::test]
async fn milestones_gather_issues_and_pull_requests() {
    let a = app(None);
    a.repo("acme", "ms").await;
    let p = "/v1/code/repos/acme/ms";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "hi\n" } } }))).await;
    let (s, v1) = a.req("POST", &format!("{p}/milestones"), Some(json!({ "title": "v1", "due_on": "2027-01-31" })), None).await;
    assert_eq!(s, StatusCode::CREATED, "{v1}");
    assert_eq!((v1["number"].as_i64(), v1["state"].as_str(), v1["due_on"].as_str(), v1["open_issues"].as_i64()), (Some(1), Some("open"), Some("2027-01-31"), Some(0)), "{v1}");
    let (s, v) = a.req("POST", &format!("{p}/milestones"), Some(json!({ "title": "V1" })), None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::CONFLICT, Some("milestone_exists")), "one title a repo, any case: {v}");
    for due in ["2027-02-30", "2027-+1-+1"] {
        assert_eq!(a.req("POST", &format!("{p}/milestones"), Some(json!({ "title": "x", "due_on": due })), None).await.0, StatusCode::BAD_REQUEST, "{due}");
    }
    a.ok("POST", &format!("{p}/milestones"), Some(json!({ "title": "later" }))).await;
    // An issue and a pull request in v1; another issue in none.
    let issue = a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "in v1" }))).await;
    let wid = issue["id"].as_str().unwrap();
    let w = a.ok("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "milestone": 1 }))).await;
    assert_eq!(w["milestone"], json!({ "number": 1, "title": "v1" }), "{w}");
    a.ok("POST", &format!("{p}/work"), Some(json!({ "title": "in none" }))).await;
    assert_eq!(a.req("PATCH", &format!("/v1/code/work/{wid}"), Some(json!({ "milestone": 9 })), None).await.0, StatusCode::BAD_REQUEST);
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Ship it", "message": "m", "files": { "a": { "content": "a\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    // A PATCH that's refused for another field leaves the milestone as it was.
    assert_eq!(a.req("PATCH", &format!("/v1/code/changes/{cid}"), Some(json!({ "milestone": 1, "assignee": "nobody" })), None).await.0, StatusCode::BAD_REQUEST);
    assert!(a.ok("GET", &format!("/v1/code/changes/{cid}"), None).await.get("milestone").is_none());
    let c = a.ok("PATCH", &format!("/v1/code/changes/{cid}"), Some(json!({ "milestone": 1 }))).await;
    assert_eq!(c["milestone"]["title"], "v1", "{c}");
    let events = a.ok("GET", &format!("/v1/code/changes/{cid}/events"), None).await;
    assert!(events.as_array().unwrap().iter().any(|e| e["kind"] == "milestoned" && e["data"]["milestone"] == "v1"), "{events}");
    // Open ones soonest due first (an undated one last), with their counts.
    let list = a.ok("GET", &format!("{p}/milestones"), None).await;
    let titles: Vec<&str> = list.as_array().unwrap().iter().map(|m| m["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["v1", "later"], "{list}");
    assert_eq!((list[0]["open_issues"].as_i64(), list[0]["open_changes"].as_i64()), (Some(1), Some(1)), "{list}");
    a.ok("POST", &format!("/v1/code/changes/{cid}/land"), None).await;
    assert_eq!(a.ok("GET", &format!("{p}/milestones/1"), None).await["closed_changes"].as_i64(), Some(1));
    // Lists narrow to a milestone, to none, or to any.
    let n = async |path: String| a.ok("GET", &path, None).await.as_array().unwrap().len();
    assert_eq!(n(format!("{p}/work?milestone=1")).await, 1);
    assert_eq!(n(format!("{p}/work?milestone=none")).await, 1);
    assert_eq!(n(format!("{p}/changes?milestone=*")).await, 1);
    assert_eq!(n(format!("{p}/changes?milestone=2")).await, 0);
    // Renamed and closed: its items show the new title; only open ones list by default.
    let closed = a.ok("PATCH", &format!("{p}/milestones/1"), Some(json!({ "title": "v1.0", "state": "closed", "due_on": null }))).await;
    assert_eq!((closed["state"].as_str(), closed["due_on"].is_null(), closed["closed_at"].is_i64()), (Some("closed"), true, true), "{closed}");
    assert_eq!(a.ok("GET", &format!("/v1/code/work/{wid}"), None).await["milestone"]["title"], "v1.0");
    assert_eq!(n(format!("{p}/milestones")).await, 1);
    assert_eq!(n(format!("{p}/milestones?state=all")).await, 2);
    // Deleted: off its items, and its number isn't given again.
    assert_eq!(a.req("DELETE", &format!("{p}/milestones/1"), None, None).await.0, StatusCode::NO_CONTENT);
    assert!(a.ok("GET", &format!("/v1/code/work/{wid}"), None).await.get("milestone").is_none());
    assert_eq!(a.req("GET", &format!("{p}/milestones/1"), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.ok("POST", &format!("{p}/milestones"), Some(json!({ "title": "v2" }))).await["number"].as_i64(), Some(3));
}

// ── merge methods ──

/// A repo's merge methods (GitHub's "Allow squash merging", "Allow rebase merging"): which ways its
/// pull requests may land, and the one they land by unless they chose another. A pull request
/// asked to land another way is refused; one that chose a way since taken away lands by the
/// default.
#[tokio::test]
async fn a_repos_merge_methods_decide_how_its_pull_requests_land() {
    let a = app(None);
    a.repo("acme", "mm").await;
    let p = "/v1/code/repos/acme/mm";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "hi\n" } } }))).await;
    let r = a.ok("GET", p, None).await;
    assert_eq!((&r["land_methods"], r["default_land_method"].as_str()), (&json!(["rebase", "squash"]), Some("rebase")), "{r}");
    for bad in [json!({ "land_methods": [] }), json!({ "land_methods": ["merge"] }), json!({ "land_methods": ["rebase"], "default_land_method": "squash" })] {
        assert_eq!(a.req("PATCH", p, Some(bad.clone()), None).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Squash only: the default goes with it.
    let r = a.ok("PATCH", p, Some(json!({ "land_methods": ["squash"] }))).await;
    assert_eq!((&r["land_methods"], r["default_land_method"].as_str()), (&json!(["squash"]), Some("squash")), "{r}");
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Two", "message": "one", "files": { "a": { "content": "a\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    assert_eq!(c["land_method"].as_str(), Some("squash"), "it lands by the repo's default: {c}");
    a.ok("POST", &format!("/v1/code/changes/{cid}/revise"), Some(json!({ "message": "two", "files": { "b": { "content": "b\n" } } }))).await;
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{cid}/land"), Some(json!({ "method": "rebase" })), None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("method_not_allowed")), "{v}");
    a.ok("POST", &format!("/v1/code/changes/{cid}/land"), None).await;
    let log = a.ok("GET", &format!("{p}/log?limit=3"), None).await;
    let subjects: Vec<String> = log["items"].as_array().unwrap().iter().map(|c| c["message"].as_str().unwrap_or_default().to_string()).collect();
    assert!(subjects[0].starts_with("Two (#"), "one squashed commit: {subjects:?}");
    assert_eq!(subjects[1], "init", "{subjects:?}");
}

// ── list order ──

/// Lists sort as GitHub's do (`sort=created|updated|comments`, `direction=asc|desc`), the number
/// breaking ties, a page at a time (`page`); `before` pages only the newest-first order.
#[tokio::test]
async fn lists_sort_by_created_updated_and_comments() {
    let (a, t) = people().await;
    let (ada, bob) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()));
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ada", "name": "sorted" })), ada).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let p = "/v1/code/repos/ada/sorted";
    a.req("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "hi\n" } } })), ada).await;
    let mut ids = Vec::new();
    for n in 1..=3 {
        let (s, c) = a.req("POST", &format!("{p}/changes"), Some(json!({ "title": format!("c{n}"), "message": "m", "files": { format!("f{n}"): { "content": "x\n" } } })), ada).await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
        ids.push(c["id"].as_str().unwrap().to_string());
        a.req("POST", &format!("{p}/work"), Some(json!({ "title": format!("w{n}") })), ada).await;
    }
    // #1 has the most comments; #2 was updated last.
    for body in ["one", "two"] {
        let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/comments", ids[0]), Some(json!({ "body": body })), bob).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    a.req("POST", &format!("/v1/code/changes/{}/comments", ids[2]), Some(json!({ "body": "three" })), bob).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    a.req("PATCH", &format!("/v1/code/changes/{}", ids[1]), Some(json!({ "title": "c2 again" })), ada).await;
    let titles = async |q: &str| -> Vec<String> {
        let (s, v) = a.req("GET", &format!("{p}/changes?{q}"), None, None).await;
        assert_eq!(s, StatusCode::OK, "{q}: {v}");
        v.as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap().trim_end_matches(" again").to_string()).collect()
    };
    assert_eq!(titles("").await, ["c3", "c2", "c1"]);
    assert_eq!(titles("sort=comments").await, ["c1", "c3", "c2"]);
    assert_eq!(titles("sort=updated").await[0], "c2");
    assert_eq!(titles("sort=created&direction=asc").await, ["c1", "c2", "c3"]);
    assert_eq!(titles("sort=created&direction=asc&limit=1&page=2").await, ["c2"]);
    assert_eq!(a.req("GET", &format!("{p}/changes?sort=updated&before=3"), None, None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(a.req("GET", &format!("{p}/changes?sort=hearts"), None, None).await.0, StatusCode::BAD_REQUEST);
    let (_, w) = a.req("GET", &format!("{p}/work?sort=created&direction=asc"), None, None).await;
    let titles: Vec<&str> = w.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["w1", "w2", "w3"], "{w}");
}

// ── pictures in comments ──

/// Pictures in comments: anyone signed in who reads the repo uploads one (told by its bytes,
/// never an SVG), anyone who reads it gets it back as only an image; a private repo's stay its
/// readers', and they go with the repo.
#[tokio::test]
async fn comment_pictures_are_the_repos_own() {
    let (a, t) = people().await;
    let (ada, bob) = (t["ada"].as_str(), t["bob"].as_str());
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ada", "name": "pics" })), Some(ada)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let upload = async |repo: &str, token: Option<&str>, bytes: Vec<u8>| {
        let mut b = axum::http::Request::builder().method("POST").uri(format!("/v1/code/repos/{repo}/attachments?name=shot%20%5B1%5D.png"));
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        let res = a.send(b.body(axum::body::Body::from(bytes)).unwrap()).await;
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
    };
    let png = b"\x89PNG\r\n\x1a\n-a-picture".to_vec();
    // Bob doesn't write the repo but reads it: he may comment, so he may upload.
    let (s, pic) = upload("ada/pics", Some(bob), png.clone()).await;
    assert_eq!(s, StatusCode::CREATED, "{pic}");
    assert_eq!((pic["content_type"].as_str(), pic["size"].as_i64(), pic["name"].as_str()), (Some("image/png"), Some(png.len() as i64), Some("shot [1].png")));
    let url = pic["url"].as_str().unwrap();
    assert!(pic["markdown"].as_str().unwrap() == format!("![shot 1.png]({url})"), "{pic}");
    let path = &url[url.find("/v1/").unwrap()..];
    // Anyone reads a public repo's, as an image and nothing else.
    let res = a.send(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    let h = res.headers().clone();
    assert_eq!((h["content-type"].to_str().unwrap(), h["x-content-type-options"].to_str().unwrap()), ("image/png", "nosniff"));
    assert!(h["content-security-policy"].to_str().unwrap().contains("sandbox"));
    assert_eq!(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec(), png);
    // Nobody signed in uploads, nor the operator (nobody to post it as); an SVG (or anything
    // else) isn't a picture; 10 MiB is the most.
    assert_eq!(upload("ada/pics", None, png.clone()).await.0, StatusCode::UNAUTHORIZED);
    let (s, v) = upload("ada/pics", Some(PROFILE_ADMIN), png.clone()).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("not_a_person")), "{v}");
    let (s, v) = upload("ada/pics", Some(bob), b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>".to_vec()).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::UNSUPPORTED_MEDIA_TYPE, Some("not_an_image")), "{v}");
    let mut big = png.clone();
    big.resize(code_control::attachments::MAX_IMAGE + 1, 0);
    assert_eq!(upload("ada/pics", Some(bob), big).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    // Taken down by whoever uploaded it or a writer of the repo; nobody else who reads it.
    let (_, hers) = upload("ada/pics", Some(ada), png.clone()).await;
    let (_, his) = upload("ada/pics", Some(bob), png.clone()).await;
    let at = |v: &serde_json::Value| format!("/v1/code/repos/ada/pics/attachments/{}", v["id"].as_str().unwrap());
    assert_eq!(a.req("DELETE", &at(&hers), None, Some(bob)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(a.req("DELETE", &at(&his), None, Some(bob)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.req("DELETE", &at(&hers), None, Some(ada)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.req("GET", &at(&hers), None, None).await.0, StatusCode::NOT_FOUND);
    // Someone who doesn't write the repo has a small share of it a day.
    let mut took = Vec::new();
    loop {
        let (s, v) = upload("ada/pics", Some(bob), png.clone()).await;
        if s != StatusCode::CREATED {
            assert_eq!((s, v["code"].as_str()), (StatusCode::PAYLOAD_TOO_LARGE, Some("attachments_quota")), "{v}");
            break;
        }
        took.push(v);
    }
    assert_eq!(took.len() as i64 + 1, code_control::attachments::MAX_OUTSIDE_DAY_COUNT, "his first one counts too");
    assert_eq!(upload("ada/pics", Some(ada), png.clone()).await.0, StatusCode::CREATED, "a writer's share is her own");
    // A day on, what nothing links goes; what a comment links stays, and counts against the repo.
    let (_, issue) = a.req("POST", "/v1/code/repos/ada/pics/work", Some(json!({ "title": "look" })), Some(ada)).await;
    let (s, v) = a.req("POST", &format!("/v1/code/work/{}/comments", issue["id"].as_str().unwrap()), Some(json!({ "body": pic["markdown"] })), Some(bob)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let gone = a.code.sweep_attachments(i64::MAX).await.unwrap();
    assert_eq!(gone, took.len() + 1, "his unlinked ones and hers");
    assert_eq!(a.req("GET", &at(&took[0]), None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.raw("GET", path, None, None).await, (StatusCode::OK, png.clone()));
    assert_eq!(a.code.sweep_attachments(i64::MAX).await.unwrap(), 0, "a linked one stays");
    // Its writers list the repo's pictures (who uploaded each, linked or not); nobody else does.
    let list = a.req("GET", "/v1/code/repos/ada/pics/attachments", None, Some(ada)).await.1;
    let mine = list["items"].as_array().unwrap().iter().find(|i| i["id"] == pic["id"]).cloned().unwrap_or_default();
    assert_eq!((mine["linked"].as_bool(), mine["by"].as_str(), mine["outside"].as_bool()), (Some(true), Some("bob"), Some(true)), "{list}");
    assert_eq!(a.req("GET", "/v1/code/repos/ada/pics/attachments", None, Some(bob)).await.0, StatusCode::FORBIDDEN);
    // Its comment edited away, a picture stops counting at the next look, and waits a week from then.
    let cid = v["id"].as_str().unwrap();
    let (s, e) = a.req("PATCH", &format!("/v1/code/work/{}/comments/{cid}", issue["id"].as_str().unwrap()), Some(json!({ "body": "never mind" })), Some(bob)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    assert_eq!(a.code.sweep_attachments_at(code_store::now_ms(), i64::MAX, 0).await.unwrap(), 0, "unlinked, not gone yet");
    let list = a.req("GET", "/v1/code/repos/ada/pics/attachments", None, Some(ada)).await.1;
    assert_eq!(list["items"].as_array().unwrap().iter().find(|i| i["id"] == pic["id"]).unwrap()["linked"], false, "{list}");
    // Linked again before the week is out: it counts again.
    a.req("PATCH", &format!("/v1/code/work/{}/comments/{cid}", issue["id"].as_str().unwrap()), Some(json!({ "body": pic["markdown"] })), Some(bob)).await;
    assert_eq!(a.code.sweep_attachments(i64::MAX).await.unwrap(), 0);
    // Renamed, the repo's pictures still answer where comments link them, and a browser's copy
    // is still good.
    a.req("PATCH", "/v1/code/repos/ada/pics", Some(json!({ "name": "photos" })), Some(ada)).await;
    let res = a.send(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).unwrap()).await;
    let moved = path.replace("/ada/pics/", "/ada/photos/");
    assert_eq!((res.status(), res.headers()["location"].to_str().unwrap()), (StatusCode::MOVED_PERMANENTLY, moved.as_str()));
    let path = moved.as_str();
    let res = a.send(axum::http::Request::builder().uri(path).header("if-none-match", h["etag"].clone()).body(axum::body::Body::empty()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
    // Private: its readers' alone (a 404 for anyone else, as the repo is).
    a.req("PATCH", "/v1/code/repos/ada/photos", Some(json!({ "visibility": "private" })), Some(ada)).await;
    assert_eq!(a.req("GET", path, None, Some(bob)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.req("GET", path, None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.raw("GET", path, None, Some(ada)).await, (StatusCode::OK, png));
    assert_eq!(upload("ada/photos", Some(bob), b"GIF89a..".to_vec()).await.0, StatusCode::NOT_FOUND);
    // With the repo, its pictures go.
    let (s, _) = a.req("DELETE", "/v1/code/repos/ada/photos", None, Some(ada)).await;
    assert!(s.is_success(), "{s}");
    let left: i64 = a.code.db.sql().query_row("SELECT COUNT(*) FROM attachments WHERE id = ?", [pic["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

// ── closing keywords ──

/// "Fixes #12" (GitHub's closing keywords): a pull request that says it closes an issue is linked
/// to it as soon as it says so, and landing it closes the issue; another repo's issue only while
/// the person landing it can write there. Words in code don't count.
#[tokio::test]
async fn closing_keywords_close_issues_when_the_pull_request_lands() {
    let (a, t) = people().await;
    let (ada, bob) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()));
    for (owner, name, token) in [("ada", "app", ada), ("ada", "lib", ada), ("bob", "other", bob)] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name })), token).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let issue = async |repo: &str, token| {
        let (s, v) = a.req("POST", &format!("/v1/code/repos/{repo}/work"), Some(json!({ "title": "a bug" })), token).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        (v["id"].as_str().unwrap().to_string(), v["number"].as_i64().unwrap())
    };
    let (app, app_n) = issue("ada/app", ada).await;
    let (lib, lib_n) = issue("ada/lib", ada).await;
    let (other, other_n) = issue("bob/other", bob).await;
    let (code_only, code_n) = issue("ada/app", ada).await;
    let body = format!("Fixes #{app_n}, closes ada/lib#{lib_n} and resolves bob/other#{other_n}. Not `fixes #{code_n}`.");
    let (s, c) = a
        .req("POST", "/v1/code/repos/ada/app/changes", Some(json!({ "title": "Fix the bug", "body": body, "message": "fix", "files": { "f.txt": { "content": "f\n" } } })), ada)
        .await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let cid = c["id"].as_str().unwrap();
    let work = async |id: &str| a.req("GET", &format!("/v1/code/work/{id}"), None, ada).await.1;
    // Linked as soon as it says so (the issue lists it).
    assert_eq!(work(&app).await["linked"][0]["id"].as_str(), Some(cid));
    assert!(work(&code_only).await["linked"].as_array().unwrap().is_empty());
    // Another repo's issue never lists it: its readers aren't this repo's (a private one's title).
    assert!(work(&lib).await["linked"].as_array().unwrap().is_empty());
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{cid}/land"), None, ada).await;
    assert!(s.is_success(), "{s} {v}");
    let state = async |id: &str| a.req("GET", &format!("/v1/code/work/{id}"), None, Some(PROFILE_ADMIN)).await.1["state"].clone();
    assert_eq!(state(&app).await, "done");
    assert_eq!(state(&lib).await, "done", "ada writes ada/lib");
    assert_eq!(state(&other).await, "open", "ada can't write bob/other");
    assert_eq!(state(&code_only).await, "open");
}

// ── squash and land ──

/// Squash and land (GitHub's "Squash and merge"): a pull request of two commits lands on a moved
/// main as one commit, its title and number the message and its description the body, and says
/// how it landed; a bad method is a 400.
#[tokio::test]
async fn a_pull_request_squashes_into_one_commit_when_it_lands() {
    let a = app(None);
    a.repo("acme", "sq").await;
    let p = "/v1/code/repos/acme/sq";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "hi\n" } } }))).await;
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Add a and b", "body": "Two steps.", "message": "one", "files": { "a": { "content": "a\n" } } }))).await;
    let (cid, repo_id) = (c["id"].as_str().unwrap(), c["repo_id"].as_str().unwrap());
    // A second commit on it.
    let head = a.code.store.resolve(repo_id, c["head"].as_str().unwrap()).unwrap().unwrap();
    let edit = (code_store::RepoPath::new("b").unwrap(), code_store::Edit::Write { content: "b\n".into(), mode: code_store::Mode::Regular });
    let two = a
        .code
        .store
        .create_changeset(repo_id, code_store::NewChangeset { base: Some(head), other_parents: vec![], author: code_store::Signature::now("ana", "ana@x.dev"), committer: None, message: "two".into(), edits: vec![edit] })
        .await
        .unwrap();
    a.ok("POST", &format!("/v1/code/changes/{cid}/revise"), Some(json!({ "changeset": code_control::cs_id(&two) }))).await;
    // Main moves meanwhile.
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "z", "files": { "z": { "content": "z\n" } } }))).await;
    let before = a.code.store.get_ref(repo_id, "main").unwrap().unwrap();
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{cid}/land"), Some(json!({ "method": "fast" })), None).await.0, StatusCode::BAD_REQUEST);
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{cid}/land"), Some(json!({ "method": "squash" })), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let landed = a.ok("GET", &format!("/v1/code/changes/{cid}"), None).await;
    assert_eq!((landed["state"].as_str(), landed["land_method"].as_str()), (Some("landed"), Some("squash")), "{landed}");
    let tip = a.code.store.get_ref(repo_id, "main").unwrap().unwrap();
    assert_eq!(landed["landed_as"].as_str(), Some(code_control::cs_id(&tip).as_str()));
    let cs = a.code.store.changeset(repo_id, &tip).unwrap().unwrap();
    assert_eq!(cs.parents, vec![before], "one commit on main");
    let number = landed["number"].as_i64().unwrap();
    // The last commit's author; the other's a co-author (GitHub's trailer).
    assert_eq!(cs.author.name(), "ana");
    let first = a.code.store.changeset(repo_id, &head).unwrap().unwrap().author;
    assert_eq!(String::from_utf8_lossy(&cs.message), format!("Add a and b (#{number})\n\nTwo steps.\n\nCo-authored-by: {} <{}>\n", first.name(), first.email()));
    assert_eq!(cs.files.keys().map(|p| p.to_string()).collect::<Vec<_>>(), ["a", "b"]);

    // A branch that merged main (its merge base on the merge's other side) squashes to its own files.
    let c2 = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Add c", "message": "c", "files": { "c": { "content": "c\n" } } }))).await;
    let c2id = c2["id"].as_str().unwrap();
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "y", "files": { "y": { "content": "y\n" } } }))).await;
    let main = a.code.store.get_ref(repo_id, "main").unwrap().unwrap();
    let c2head = a.code.store.resolve(repo_id, c2["head"].as_str().unwrap()).unwrap().unwrap();
    let y = (code_store::RepoPath::new("y").unwrap(), code_store::Edit::Write { content: "y\n".into(), mode: code_store::Mode::Regular });
    let merged = a
        .code
        .store
        .create_changeset(repo_id, code_store::NewChangeset { base: Some(c2head), other_parents: vec![main], author: code_store::Signature::now("ana", "ana@x.dev"), committer: None, message: "merge main".into(), edits: vec![y] })
        .await
        .unwrap();
    a.ok("POST", &format!("/v1/code/changes/{c2id}/revise"), Some(json!({ "changeset": code_control::cs_id(&merged) }))).await;
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{c2id}/land"), Some(json!({ "method": "squash" })), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let tip = a.code.store.get_ref(repo_id, "main").unwrap().unwrap();
    let cs = a.code.store.changeset(repo_id, &tip).unwrap().unwrap();
    assert_eq!((cs.parents.clone(), cs.files.keys().map(|p| p.to_string()).collect::<Vec<_>>()), (vec![main], vec!["c".to_string()]));
}

// ── reverting a landed pull request ──

/// Revert (GitHub's button on a merged pull request): a new pull request that undoes every file a
/// landed one's commits touched, opened (not landed), on its own head so landing it keeps what
/// landed since on other files; one that hasn't landed can't be reverted.
#[tokio::test]
async fn a_landed_pull_request_is_reverted_by_a_new_one() {
    let a = app(None);
    a.repo("acme", "rv").await;
    let p = "/v1/code/repos/acme/rv";
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "hi\n" }, "keep": { "content": "1\n" } } }))).await;
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Add a", "message": "one", "files": { "a": { "content": "a\n" }, "keep": { "content": "2\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{cid}/revert"), None, None).await.0, StatusCode::CONFLICT, "not landed yet");
    a.ok("POST", &format!("/v1/code/changes/{cid}/land"), None).await;
    // Main moves on another file.
    a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "z", "files": { "z": { "content": "z\n" } } }))).await;
    let (s, rv) = a.req("POST", &format!("/v1/code/changes/{cid}/revert"), None, None).await;
    assert_eq!(s, StatusCode::CREATED, "{rv}");
    assert_eq!((rv["state"].as_str(), rv["title"].as_str()), (Some("open"), Some("Revert \"Add a\"")), "{rv}");
    assert_eq!(rv["body"].as_str(), Some(format!("Reverts #{}.", c["number"]).as_str()));
    let rid = rv["id"].as_str().unwrap();
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{rid}/land"), None, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let read = async |path: &str| a.raw("GET", &format!("{p}/blob/main/{path}"), None, None).await;
    assert_eq!(read("a").await.0, StatusCode::NOT_FOUND, "its file is gone");
    assert_eq!(read("keep").await, (StatusCode::OK, b"1\n".to_vec()), "its edit is undone");
    assert_eq!(read("z").await, (StatusCode::OK, b"z\n".to_vec()), "what landed since stays");

    // What landed is undone, not the pull request's own head: two commits on one file, rebased
    // onto a main that moved, then squashed.
    for method in ["rebase", "squash"] {
        let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Twice", "message": "f1", "files": { "f": { "content": "1\n" } } }))).await;
        let cid = c["id"].as_str().unwrap();
        a.ok("POST", &format!("/v1/code/changes/{cid}/revise"), Some(json!({ "message": "f2", "files": { "f": { "content": "2\n" } } }))).await;
        a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "y", "files": { "y": { "content": "y\n" } } }))).await;
        let (s, v) = a.req("POST", &format!("/v1/code/changes/{cid}/land"), Some(json!({ "method": method })), None).await;
        assert_eq!(s, StatusCode::OK, "{method}: {v}");
        let rv = a.ok("POST", &format!("/v1/code/changes/{cid}/revert"), None).await;
        let rid = rv["id"].as_str().unwrap().to_string();
        let cmp = a.ok("GET", &format!("{p}/compare/{}...{}", rv["base"].as_str().unwrap(), rv["head"].as_str().unwrap()), None).await;
        assert!(cmp["files"].to_string().contains("\"f\""), "{method}: the revert shows the file it undoes: {cmp}");
        let (s, v) = a.req("POST", &format!("/v1/code/changes/{rid}/land"), None, None).await;
        assert_eq!(s, StatusCode::OK, "{method}: {v}");
        assert_eq!(read("f").await.0, StatusCode::NOT_FOUND, "{method}");
        assert_eq!(read("y").await, (StatusCode::OK, b"y\n".to_vec()), "{method}");
        // The revert reverted brings it back.
        let again = a.ok("POST", &format!("/v1/code/changes/{rid}/revert"), None).await;
        let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/land", again["id"].as_str().unwrap()), None, None).await;
        assert_eq!(s, StatusCode::OK, "{method}: {v}");
        assert_eq!(read("f").await, (StatusCode::OK, b"2\n".to_vec()), "{method}");
        a.ok("POST", &format!("{p}/land"), Some(json!({ "message": "rm f", "files": { "f": { "delete": true } } }))).await;
    }

    // Its commits on the branch before it landed (pushed there, or a stack's): the landing added
    // nothing onto anything, and its own head over its base is what's undone.
    let c = a.ok("POST", &format!("{p}/changes"), Some(json!({ "title": "Pushed", "message": "g", "files": { "g": { "content": "g\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    a.ok("POST", &format!("{p}/land"), Some(json!({ "changeset": c["head"] }))).await;
    a.ok("POST", &format!("/v1/code/changes/{cid}/land"), None).await;
    let rv = a.ok("POST", &format!("/v1/code/changes/{cid}/revert"), None).await;
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{}/land", rv["id"].as_str().unwrap()), None, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(read("g").await.0, StatusCode::NOT_FOUND);
}

/// Explore (docs/code/feed.md). A person's feed is what the people they follow did, only in repos
/// they read; what they hide stays out; a page continues the one before. Trending is everyone's:
/// public repos starred by real accounts, never by their own owner, and the recently active ones
/// while there's little to rank. A repo that goes private leaves at once.
#[tokio::test]
async fn the_feed_is_a_persons_own_and_trending_is_everyones() {
    let (a, mut t) = people().await;
    let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "cy", "kind": "user" })), Some(PROFILE_ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (_, v) = a.req("POST", "/v1/code/owners/cy/tokens", Some(json!({ "name": "mine" })), Some(PROFILE_ADMIN)).await;
    t.insert("cy", v["token"].as_str().unwrap().to_string());
    // A star is worth little from an account made today: these are a month old.
    a.code.db.sql().execute("UPDATE owners SET created_at = created_at - 2592000", ()).unwrap();
    let (ada, bob, cy, acme) = (Some(t["ada"].as_str()), Some(t["bob"].as_str()), Some(t["cy"].as_str()), Some(t["acme"].as_str()));
    a.bot("ada", "bot", &[], Some(PROFILE_ADMIN)).await;
    let (_, agent) = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "agent:bot" })), Some(PROFILE_ADMIN)).await;

    for (owner, name, visibility, token) in [("ada", "open", "public", ada), ("ada", "secret", "private", ada), ("bob", "tool", "public", bob), ("cy", "new", "public", cy)] {
        assert_eq!(a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name, "visibility": visibility })), token).await.0, StatusCode::CREATED);
        let (s, v) = a.req("POST", &format!("/v1/code/repos/{owner}/{name}/land"), Some(json!({ "message": "start", "files": { "src/main.rs": { "content": "fn main() {}\n" } } })), token).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    for repo in ["open", "secret"] {
        let (s, v) = a.req("POST", &format!("/v1/code/repos/ada/{repo}/changes"), Some(json!({ "title": format!("Try {repo}"), "message": "try", "files": { "b.txt": { "content": "b\n" } } })), ada).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    for (path, token) in [
        ("owners/ada/follow", bob),
        ("owners/ada/follow", cy),
        ("owners/cy/follow", ada),
        ("repos/cy/new/star", ada),
        ("repos/cy/new/star", bob),
        ("repos/ada/open/star", ada),
        ("repos/ada/secret/star", ada),
    ] {
        assert_eq!(a.req("PUT", &format!("/v1/code/{path}"), None, token).await.0, StatusCode::NO_CONTENT, "{path}");
    }

    for (who, token, want) in [("anonymous", None, StatusCode::UNAUTHORIZED), ("the admin", Some(PROFILE_ADMIN), StatusCode::FORBIDDEN), ("an org's token", acme, StatusCode::FORBIDDEN), ("an agent's token", agent["token"].as_str(), StatusCode::FORBIDDEN)] {
        assert_eq!(a.req("GET", "/v1/code/feed", None, token).await.0, want, "{who}");
        assert_eq!(a.req("GET", "/v1/code/feed/suggestions", None, token).await.0, want, "{who}");
        assert_eq!(a.req("POST", "/v1/code/feed/hide", Some(json!({ "owner": "ada" })), token).await.0, want, "{who}");
    }

    // Bob's: what Ada did, by kind, with what a reader needs beside it.
    let get = |path: &'static str, token| a.req("GET", path, None, token);
    let (s, feed) = get("/v1/code/feed", bob).await;
    assert_eq!((s, &feed["cold"]), (StatusCode::OK, &json!(false)), "{feed}");
    let items = feed["items"].as_array().unwrap().clone();
    let of = |kind: &str| items.iter().find(|i| i["kind"] == kind).unwrap_or_else(|| panic!("no {kind}: {feed}"));
    assert_eq!((&of("starred")["repos"][0]["full_name"], &of("starred")["actors"][0]["name"]), (&json!("cy/new"), &json!("ada")), "her own repos she starred aren't news");
    assert_eq!((&of("created")["repos"][0]["full_name"], &of("created")["count"]), (&json!("ada/open"), &json!(1)));
    assert_eq!((&of("landed")["repos"][0]["full_name"], &of("landed")["count"]), (&json!("ada/open"), &json!(1)));
    assert_eq!(of("opened")["changes"], json!([{ "number": 1, "title": "Try open" }]));
    assert_eq!(of("followed")["owners"][0]["name"], "cy");
    assert_eq!(of("opened")["reason"], json!({ "kind": "following", "detail": "ada" }));
    assert!(!feed.to_string().contains("secret"), "a private repo's name never leaves: {feed}");

    // One at a time, the pages are the same list.
    let ids = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (mut paged, mut path) = (Vec::new(), "/v1/code/feed?limit=1".to_string());
    loop {
        let (s, page) = a.req("GET", &path, None, bob).await;
        assert_eq!(s, StatusCode::OK, "{page}");
        paged.extend(ids(&page));
        let Some(next) = page["next"].as_str() else { break };
        path = format!("/v1/code/feed?limit=1&cursor={next}");
    }
    assert_eq!(paged, ids(&feed));
    assert_eq!(get("/v1/code/feed?cursor=1.0", bob).await.0, StatusCode::BAD_REQUEST);

    let (_, v) = get("/v1/code/feed/suggestions", bob).await;
    assert_eq!((&v["people"][0]["owner"]["name"], &v["people"][0]["reason"]), (&json!("cy"), &json!({ "kind": "following", "detail": "ada" })), "{v}");
    assert!(v["repos"].as_array().unwrap().iter().all(|r| r["repo"]["full_name"] == "ada/open"), "not his own, nor one he starred: {v}");

    // Hidden is gone, for him alone.
    let hide = |body: serde_json::Value| a.req("POST", "/v1/code/feed/hide", Some(body), bob);
    for _ in 0..2 {
        assert_eq!(hide(json!({ "repo": "cy/new" })).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(hide(json!({ "repo": "ada/secret" })).await.0, StatusCode::NOT_FOUND);
    assert_eq!(hide(json!({ "repo": "cy/new", "owner": "cy" })).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(hide(json!({})).await.0, StatusCode::BAD_REQUEST);
    let (_, v) = get("/v1/code/feed", bob).await;
    assert!(!v["items"].as_array().unwrap().iter().any(|i| i["kind"] == "starred"), "{v}");
    assert_eq!(hide(json!({ "owner": "ada" })).await.0, StatusCode::NO_CONTENT);
    let (_, v) = get("/v1/code/feed", bob).await;
    assert!(v["items"].as_array().unwrap().iter().all(|i| i["actors"] == json!([])), "{v}");

    // Trending, the same for everyone.
    let names = |v: &serde_json::Value| v.as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap_or_default().to_string()).collect::<std::collections::BTreeSet<_>>();
    let (s, v) = get("/v1/code/trending?window=month", None).await;
    assert_eq!((s, v["items"].as_array().unwrap().len()), (StatusCode::OK, 1), "one star, or only its owner's, isn't trending: {v}");
    let top = &v["items"][0];
    assert_eq!((&top["rank"], &top["repo"]["full_name"], &top["stars_gained"], &top["daily"].as_array().unwrap().len()), (&json!(1), &json!("cy/new"), &json!(2), &30), "{v}");
    assert_eq!((&top["people"][0]["name"], &v["languages"]), (&json!("cy"), &json!(["Rust"])), "{v}");
    assert_eq!(names(&v["recent"]), ["ada/open".to_string(), "bob/tool".into()].into(), "a quiet month fills with what's active: {v}");
    let (_, v) = get("/v1/code/trending?window=month&language=rust", None).await;
    assert_eq!((v["items"].as_array().unwrap().len(), &v["recent"]), (1, &json!([])), "{v}");
    let (_, v) = get("/v1/code/trending?window=month&language=Go", None).await;
    assert_eq!(v["items"], json!([]), "{v}");
    let (_, v) = get("/v1/code/trending/people?window=month", bob).await;
    assert_eq!((&v["items"][0]["owner"]["name"], &v["items"][0]["followers_gained"], &v["items"][0]["viewer_follows"]), (&json!("ada"), &json!(2), &json!(true)), "{v}");
    // Private since it was ranked: gone at once.
    assert_eq!(a.req("PATCH", "/v1/code/repos/cy/new", Some(json!({ "visibility": "private" })), cy).await.0, StatusCode::OK);
    let (_, v) = get("/v1/code/trending?window=month", bob).await;
    assert_eq!(v["items"], json!([]), "{v}");
    assert!(!v.to_string().contains("cy/new"), "{v}");
}

/// A page of history, a folder and a search while somebody has all the places they may: whatever everybody asks for is answered, what reads on
/// waits for a place and hears to come again, and somebody else goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_takes_long_has_places() {
    let a = app(Some("admin-secret"));
    let admin = async |method: &str, path: &str, body: Option<serde_json::Value>| {
        let (s, v) = a.req(method, path, body, Some("admin-secret")).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    };
    let anybody = async |path: &str| a.req("GET", path, None, None).await;
    admin("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    admin("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web", "visibility": "public" }))).await;
    let p = "/v1/code/repos/acme/web";
    admin("POST", &format!("{p}/land"), Some(json!({ "message": "the oldest", "files": { "old/a.txt": { "content": "a" }, "roll.toml": { "content": "[checks.unit]\nimage = \"busybox\"\nrun = \"true\"\npaths = [\"old/*/x.rs\"]\n" } } }))).await;
    // 2,300 more, landed as one line.
    let r = a.code.find_repo("acme", "web").unwrap();
    let mut base = a.code.head(&r).unwrap();
    for i in 0..2_300 {
        let edit = (code_store::RepoPath::new("n.txt").unwrap(), code_store::Edit::Write { content: format!("{i}\n").into(), mode: code_store::Mode::Regular });
        let new = code_store::NewChangeset { base, other_parents: vec![], author: code_store::Signature::now("octo", "octo@example.com"), committer: None, message: format!("step {i}"), edits: vec![edit] };
        base = Some(a.code.store.create_changeset(&r.id, new).await.unwrap());
    }
    a.code.land(&r, None, base.unwrap(), None).await.unwrap();
    let deep = format!("{p}/log?path=old&limit=10");
    let messages = |v: &serde_json::Value| v["items"].as_array().unwrap().iter().map(|i| i["message"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(messages(&admin("GET", &deep, None).await), ["the oldest"], "in steps, to the end");

    // Somebody at no address (this harness has none) has both of theirs.
    let held = (a.code.look_place(&code_control::Caller::Anonymous, None).await.unwrap(), a.code.look_place(&code_control::Caller::Anonymous, None).await.unwrap());
    let began = std::time::Instant::now();
    for path in [format!("{p}/log"), format!("{p}/log?q=step%202299&limit=1"), format!("{p}/log?limit=500"), p.to_string()] {
        let (s, v) = anybody(&path).await;
        assert!(s.is_success(), "{path}: {s} {v}");
    }
    assert!(began.elapsed() < std::time::Duration::from_secs(3), "none of them waits: {:?}", began.elapsed());
    let (s, tree) = anybody(&format!("{p}/tree/main/")).await;
    assert_eq!((s.as_u16(), &tree["last_change_limit"]), (200, &json!("busy")));
    let (s, ci) = anybody(&format!("{p}/ci")).await;
    assert!(s.is_success() && !ci["problems"].to_string().contains("matches no file"), "{s} {ci}");
    let (s, said) = anybody(&deep).await;
    assert_eq!((s.as_u16(), &said["code"]), (429, &json!("busy")), "{said}");
    // The operator goes on, and so do they once a place is free.
    assert_eq!(messages(&admin("GET", &deep, None).await), ["the oldest"]);
    drop(held);
    assert_eq!(messages(&anybody(&deep).await.1), ["the oldest"]);
    assert_eq!(anybody(&format!("{p}/tree/main/")).await.1["last_change_limit"], serde_json::Value::Null);
    assert!(anybody(&format!("{p}/ci")).await.1["problems"].to_string().contains("matches no file"));
}

/// The pages of a fork far behind: all its changesets are marked, those that landed aren't, and that takes one walk, however many they
/// show and whoever asks. Where nobody can know, they count as the fork's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forks_pages_take_one_walk() {
    let a = app(Some("admin-secret"));
    let admin = async |method: &str, path: &str, body: serde_json::Value| {
        let (s, v) = a.req(method, path, Some(body), Some("admin-secret")).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    };
    admin("POST", "/v1/code/owners", json!({ "name": "acme", "kind": "org" })).await;
    admin("POST", "/v1/code/repos", json!({ "owner": "acme", "name": "web", "visibility": "public" })).await;
    let p = "/v1/code/repos/acme/web";
    admin("POST", &format!("{p}/land"), json!({ "message": "first", "files": { "a.txt": { "content": "a\n" } } })).await;
    let r = a.code.find_repo("acme", "web").unwrap();
    let root = a.code.head(&r).unwrap();
    let line = async |mut base: Option<code_store::ChangesetId>, dir: &str, n: usize| {
        let mut made = Vec::new();
        for i in 0..n {
            let edit = (code_store::RepoPath::new(format!("{dir}/{}", i % 20)).unwrap(), code_store::Edit::Write { content: format!("{i}\n").into(), mode: code_store::Mode::Regular });
            let new = code_store::NewChangeset { base, other_parents: vec![], author: code_store::Signature::now("octo", "octo@example.com"), committer: None, message: format!("{dir} {i}"), edits: vec![edit] };
            base = Some(a.code.store.create_changeset(&r.id, new).await.unwrap());
            made.push(base.unwrap());
        }
        made
    };
    let fork = line(root, "fork", 200).await;
    let main = line(root, "main", 1_000).await;
    a.code.land(&r, None, *main.last().unwrap(), None).await.unwrap();
    let ids: Vec<String> = fork.iter().map(code_control::cs_id).collect();
    a.code.db.mark_outside(&r.id, &ids).unwrap();
    // (One that did land is known as the fork's too.)
    a.code.db.mark_outside(&r.id, &[code_control::cs_id(&root.unwrap())]).unwrap();
    let tip = ids.last().unwrap();
    let get = async |path: String| {
        let (s, v) = a.req("GET", &path, None, None).await;
        assert_eq!(s.as_u16(), 200, "{path}: {v}");
        v
    };
    let before = a.code.walks_apart();
    let log = get(format!("{p}/log?rev={tip}&limit=200")).await;
    let marked = |v: &serde_json::Value, list: &str| v[list].as_array().unwrap().iter().filter(|i| i["outside"] == true).count();
    assert_eq!((log["outside"] == true, marked(&log, "items")), (true, 200));
    let rest = get(format!("{p}/log?rev={tip}&limit=200&cursor={}", log["cursor"].as_str().unwrap())).await;
    assert_eq!((rest["items"].as_array().unwrap().len(), marked(&rest, "items")), (1, 0), "what landed isn't the fork's");
    for path in [format!("{p}/tree/{tip}/"), format!("{p}/changesets/{tip}"), format!("{p}/blame/{tip}/fork/1"), format!("{p}/compare/main...{tip}"), format!("{p}/compare/{tip}...main"), format!("{p}/statuses/{tip}")] {
        assert_eq!(get(path.clone()).await["outside"], true, "{path}");
    }
    assert_eq!(a.req("GET", &format!("{p}/log?limit=500"), None, None).await.1["outside"], serde_json::Value::Null);
    // (The short look, and the whole one with a place.)
    assert_eq!(a.code.walks_apart() - before, 2);

    // A page that goes on from a changeset of another fork's shows that fork's, whatever it was asked about.
    let other: Vec<String> = line(root, "other", 3).await.iter().map(code_control::cs_id).collect();
    a.code.db.mark_outside(&r.id, &other).unwrap();
    for rev in ["".to_string(), "rev=main&".into(), format!("rev={tip}&"), format!("rev={}&", other[2])] {
        let v = get(format!("{p}/log?{rev}cursor={}", other[2])).await;
        let shown: Vec<(&str, bool)> = v["items"].as_array().unwrap().iter().map(|i| (i["id"].as_str().unwrap(), i["outside"] == true)).collect();
        assert_eq!(shown, [(other[1].as_str(), true), (other[0].as_str(), true), (code_control::cs_id(&root.unwrap()).as_str(), false)], "{rev}");
        assert_eq!(v["outside"], true, "{rev}");
    }
    assert_eq!(get(format!("{p}/log?rev=&cursor=")).await["items"][0]["id"], code_control::cs_id(main.last().unwrap()).as_str(), "empty ones are none");
    let v = get(format!("{p}/log?cursor={}", code_control::cs_id(&main[99]))).await;
    assert_eq!((&v["outside"], marked(&v, "items")), (&serde_json::Value::Null, 0), "the default branch's own pages");
}

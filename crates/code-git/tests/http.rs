//! Smart HTTP at the wire level: advertisements (v0 and v2), ls-refs arguments, gzip request
//! bodies, protocol errors as ERR packets, auth statuses, request limits, paths, and push options
//! reaching the backend.

mod common;

use code_git::{Limits, ServerConfig};
use common::{Mem, git, git_raw, serve, serve_with};
use std::io::Write;

fn pkt(s: &str) -> String {
    format!("{:04x}{s}", s.len() + 4)
}

/// The data lines of a pkt-line stream (flush/delim dropped).
fn lines(body: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= body.len() {
        let Ok(len) = usize::from_str_radix(std::str::from_utf8(&body[i..i + 4]).unwrap_or("zzzz"), 16) else { break };
        if len < 4 {
            i += 4;
            continue;
        }
        if i + len > body.len() {
            break;
        }
        out.push(String::from_utf8_lossy(&body[i + 4..i + len]).trim_end_matches('\n').to_string());
        i += len;
    }
    out
}

async fn get(url: &str, v2: bool) -> reqwest::Response {
    let mut r = reqwest::Client::new().get(url);
    if v2 {
        r = r.header("git-protocol", "version=2");
    }
    r.send().await.unwrap()
}

async fn post(url: &str, body: Vec<u8>, gzip: bool) -> (u16, Vec<u8>) {
    let mut r = reqwest::Client::new()
        .post(url)
        .header("git-protocol", "version=2")
        .header("content-type", "application/x-git-upload-pack-request");
    if gzip {
        r = r.header("content-encoding", "gzip");
    }
    let resp = r.body(body).send().await.unwrap();
    (resp.status().as_u16(), resp.bytes().await.unwrap().to_vec())
}

/// A repo with two commits on main, a feature branch and an annotated tag.
async fn populated() -> (std::sync::Arc<Mem>, String, tempfile::TempDir) {
    let mem = Mem::with_repo("acme/app");
    let url = serve(mem.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = home.join("w");
    std::fs::create_dir(&w).unwrap();
    git(home, &w, &["init", "-q"]);
    std::fs::write(w.join("a.txt"), "a\n").unwrap();
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "one"]);
    std::fs::write(w.join("b.txt"), "b\n").unwrap();
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "two"]);
    git(home, &w, &["branch", "feature"]);
    git(home, &w, &["tag", "-a", "v1", "-m", "v1"]);
    git(home, &w, &["push", "-q", &format!("{url}/acme/app.git"), "main", "feature", "v1"]);
    (mem, url, tmp)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn advertisements() {
    let mem = Mem::with_repo("acme/empty");
    let url = serve(mem.clone()).await;

    // v2: capabilities only, no refs.
    let r = get(&format!("{url}/acme/empty.git/info/refs?service=git-upload-pack"), true).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "application/x-git-upload-pack-advertisement");
    assert!(r.headers()["cache-control"].to_str().unwrap().contains("no-cache"));
    let l = lines(&r.bytes().await.unwrap());
    assert_eq!(l[0], "# service=git-upload-pack");
    for want in ["version 2", "ls-refs=unborn", "fetch=shallow filter sideband-all", "object-format=sha1"] {
        assert!(l.iter().any(|x| x == want), "{want} in {l:?}");
    }
    assert!(l.iter().any(|x| x.starts_with("agent=roll-code/")), "{l:?}");

    // v0 on an empty repo: the capabilities^{} placeholder carries the capabilities.
    let r = get(&format!("{url}/acme/empty/info/refs?service=git-upload-pack"), false).await;
    let l = lines(&r.bytes().await.unwrap());
    let first = &l[1];
    assert!(first.starts_with("0000000000000000000000000000000000000000 capabilities^{}\0"), "{first:?}");
    for cap in ["side-band-64k", "shallow", "include-tag", "filter", "symref=HEAD:refs/heads/main"] {
        assert!(first.contains(cap), "{cap} in {first:?}");
    }

    // receive-pack advertises what pushes can use.
    let r = get(&format!("{url}/acme/empty.git/info/refs?service=git-receive-pack"), false).await;
    assert_eq!(r.headers()["content-type"], "application/x-git-receive-pack-advertisement");
    let l = lines(&r.bytes().await.unwrap());
    for cap in ["report-status", "delete-refs", "side-band-64k", "quiet", "atomic", "push-options"] {
        assert!(l[1].contains(cap), "{cap} in {:?}", l[1]);
    }

    // Statuses.
    assert_eq!(get(&format!("{url}/acme/empty.git/info/refs"), false).await.status(), 403, "dumb HTTP");
    assert_eq!(get(&format!("{url}/acme/empty.git/info/refs?service=git-frob"), false).await.status(), 403);
    assert_eq!(get(&format!("{url}/acme/nope.git/info/refs?service=git-upload-pack"), false).await.status(), 404);
    assert_eq!(get(&format!("{url}/acme/../x.git/info/refs?service=git-upload-pack"), false).await.status(), 404);
    assert_eq!(get(&format!("{url}/acme/empty.git/HEAD"), false).await.status(), 404);
    let r = reqwest::Client::new().post(format!("{url}/acme/empty.git/info/refs")).send().await.unwrap();
    assert_eq!(r.status(), 405);

    mem.update("acme/empty", |r| r.password = Some("s3cret".into()));
    let r = get(&format!("{url}/acme/empty.git/info/refs?service=git-upload-pack"), false).await;
    assert_eq!(r.status(), 401);
    assert!(r.headers()["www-authenticate"].to_str().unwrap().starts_with("Basic"));
    let r = reqwest::Client::new()
        .get(format!("{url}/acme/empty.git/info/refs?service=git-upload-pack"))
        .basic_auth("agent", Some("s3cret"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = reqwest::Client::new()
        .get(format!("{url}/acme/empty.git/info/refs?service=git-upload-pack"))
        .bearer_auth("s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "a bearer token is the password");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_refs_arguments() {
    let (_mem, url, _tmp) = populated().await;
    let up = format!("{url}/acme/app.git/git-upload-pack");
    let req = |args: &[&str]| {
        let mut b = pkt("command=ls-refs\n") + &pkt("agent=test\n") + "0001";
        for a in args {
            b += &pkt(&format!("{a}\n"));
        }
        b + "0000"
    };
    let (s, body) = post(&up, req(&[]).into_bytes(), false).await;
    assert_eq!(s, 200);
    let all = lines(&body);
    assert_eq!(all.len(), 4, "HEAD, two branches and a tag: {all:?}");
    assert!(all[0].ends_with(" HEAD"), "{all:?}");

    let (_, body) = post(&up, req(&["symrefs", "peel", "ref-prefix refs/tags/"]).into_bytes(), false).await;
    let tags = lines(&body);
    assert_eq!(tags.len(), 1, "{tags:?}");
    assert!(tags[0].contains("refs/tags/v1") && tags[0].contains("peeled:"), "{tags:?}");

    let (_, body) = post(&up, req(&["symrefs", "ref-prefix HEAD"]).into_bytes(), false).await;
    let head = lines(&body);
    assert_eq!(head.len(), 1);
    assert!(head[0].contains("symref-target:refs/heads/main"), "{head:?}");

    // An empty repo with `unborn` names the unborn HEAD.
    let mem = Mem::with_repo("e");
    let url = serve(mem).await;
    let (_, body) = post(&format!("{url}/e.git/git-upload-pack"), req(&["symrefs", "unborn"]).into_bytes(), false).await;
    assert_eq!(lines(&body), ["unborn HEAD symref-target:refs/heads/main"]);
    let (_, body) = post(&format!("{url}/e.git/git-upload-pack"), req(&["symrefs"]).into_bytes(), false).await;
    assert!(lines(&body).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gzip_bodies_and_protocol_errors() {
    let (mem, url, _tmp) = populated().await;
    let up = format!("{url}/acme/app.git/git-upload-pack");
    let main = mem.ref_of("acme/app", "refs/heads/main").unwrap();
    let fetch = |args: &[String]| {
        let mut b = pkt("command=fetch\n") + "0001";
        for a in args {
            b += &pkt(&format!("{a}\n"));
        }
        b + "0000"
    };

    // git gzips large requests; the server inflates them.
    let body = fetch(&[format!("want {main}"), "no-progress".into(), "done".into()]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(body.as_bytes()).unwrap();
    let (s, resp) = post(&up, gz.finish().unwrap(), true).await;
    assert_eq!(s, 200);
    let text = String::from_utf8_lossy(&resp);
    assert!(text.contains("packfile") && text.contains("PACK"), "{}", &text[..text.len().min(200)]);
    let (s, _) = post(&up, b"not gzip".to_vec(), true).await;
    assert_eq!(s, 400);

    // Haves without done: acknowledgments only.
    let (_, resp) = post(&up, fetch(&[format!("want {main}"), format!("have {main}")]).into_bytes(), false).await;
    let l = lines(&resp);
    assert_eq!(l[0], "acknowledgments");
    assert!(l.contains(&format!("ACK {main}")) && l.contains(&"ready".to_string()), "{l:?}");
    let unknown = "1".repeat(40);
    let (_, resp) = post(&up, fetch(&[format!("want {main}"), format!("have {unknown}")]).into_bytes(), false).await;
    assert_eq!(lines(&resp), ["acknowledgments", "NAK"]);

    // Errors come back as ERR packets the git client prints.
    for (args, msg) in [
        (vec![format!("want {main}"), "deepen-since 1700000000".into(), "done".into()], "deepen-since is not supported"),
        (vec![format!("want {main}"), "filter sparse:oid=abc".into(), "done".into()], "unsupported filter"),
        (vec!["want zzzz".into(), "done".into()], "invalid object id"),
        (vec![format!("want {main}"), "frobnicate".into(), "done".into()], "unexpected fetch argument"),
        (vec![format!("want {main}"), "deepen x".into(), "done".into()], "invalid deepen"),
        (vec!["x".repeat(65_000)], "unexpected fetch argument xxx"),
    ] {
        let (s, resp) = post(&up, fetch(&args).into_bytes(), false).await;
        assert_eq!(s, 200);
        let l = lines(&resp);
        assert!(l.len() == 1 && l[0].starts_with("ERR ") && l[0].contains(msg), "{args:?}: {l:?}");
    }
    let (_, resp) = post(&up, (pkt("command=destroy\n") + "0000").into_bytes(), false).await;
    assert!(lines(&resp)[0].contains("unknown command"), "{:?}", lines(&resp));
    let (_, resp) = post(&up, b"zzzzgarbage".to_vec(), false).await;
    assert!(lines(&resp).first().is_some_and(|l| l.starts_with("ERR ")), "{:?}", String::from_utf8_lossy(&resp));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_limits() {
    let mem = Mem::with_repo("r");
    let url = serve_with(mem, ServerConfig { max_request_bytes: 64, limits: Limits { max_pack_bytes: 512, ..Limits::default() }, ..ServerConfig::default() }).await;
    let big = pkt("command=ls-refs\n") + &"0001".repeat(40) + "0000";
    let (s, _) = post(&format!("{url}/r.git/git-upload-pack"), big.into_bytes(), false).await;
    assert_eq!(s, 413);
    // A gzip bomb is cut at the limit, not inflated whole.
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&vec![b'0'; 1 << 20]).unwrap();
    let (s, _) = post(&format!("{url}/r.git/git-upload-pack"), gz.finish().unwrap(), true).await;
    assert_eq!(s, 413);
    // Pushes are bounded by the pack limit. The server answers without reading the rest of the
    // body and closes the connection, so the client sees either the 413 or the connection closed
    // under it while it was still sending; either way nothing was accepted.
    match reqwest::Client::new().post(format!("{url}/r.git/git-receive-pack")).body(vec![b'0'; 4 << 20]).send().await {
        Ok(r) => assert_eq!(r.status(), 413),
        Err(e) => {
            let mut cause: Option<&dyn std::error::Error> = Some(&e);
            let mut closed = false;
            while let Some(c) = cause {
                let text = c.to_string().to_lowercase();
                closed |= ["reset", "broken pipe", "closed", "canceled"].iter().any(|w| text.contains(w));
                cause = c.source();
            }
            assert!(closed, "{e:?}");
        }
    }
    // And the server is still there.
    let (s, _) = post(&format!("{url}/r.git/git-upload-pack"), (pkt("command=ls-refs\n") + "0000").into_bytes(), false).await;
    assert_eq!(s, 200);
}

/// What git sends at once is answered: 20,000 commits a client has, and 100,000 files that a partial clone lacks. Beyond what one request
/// may name, git prints why; commits a client has are left out then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_names_so_many_objects_and_no_more() {
    let mem = Mem::with_repo("r");
    let blob = code_git::Object::new(code_git::Kind::Blob, b"small\n".to_vec());
    let want = pkt(&format!("want {}\n", blob.id));
    let known = blob.id;
    mem.update("r", |r| { r.objects.insert(blob.id, blob); });
    let url = serve(mem.clone()).await;
    let up = format!("{url}/r.git/git-upload-pack");
    let fetch = |lines: String| (pkt("command=fetch\n") + "0001" + &lines + "0000").into_bytes();
    let many = |what: &str, n: usize| (0..n).map(|i| pkt(&format!("{what} {i:040x}\n"))).collect::<String>();

    let (s, resp) = post(&up, fetch(want.clone() + &many("have", 20_000) + &pkt(&format!("have {known}\n"))), false).await;
    let l = lines(&resp);
    assert!(s == 200 && l[..3] == ["acknowledgments".to_string(), format!("ACK {known}"), "ready".into()], "{:?}", &l[..l.len().min(3)]);
    let (s, resp) = post(&up, fetch(want.clone() + &many("have", 128 << 10) + &pkt(&format!("have {known}\n"))), false).await;
    assert_eq!((s, lines(&resp)), (200, vec!["acknowledgments".to_string(), "NAK".into()]));

    let files: Vec<_> = (0..100_000).map(|i| code_git::Object::new(code_git::Kind::Blob, format!("{i}\n").into_bytes())).collect();
    let wants: String = files.iter().map(|f| pkt(&format!("want {}\n", f.id))).collect();
    mem.update("r", |r| r.objects.extend(files.into_iter().map(|f| (f.id, f))));
    // (Each asked for twice.)
    let (s, resp) = post(&up, fetch(wants.repeat(2) + &pkt("done\n")), false).await;
    assert!(s == 200 && resp.ends_with(b"0000") && lines(&resp)[0] == "packfile", "{:?}", String::from_utf8_lossy(&resp[..resp.len().min(200)]));
    assert_eq!(mem.last_plan(), 100_000);

    for (what, n, why) in [("want", 512 << 10, "objects it wants"), ("shallow", 128 << 10, "commits at which its history ends")] {
        let (s, resp) = post(&up, fetch(many(what, n + 1)), false).await;
        let l = lines(&resp);
        assert!(s == 200 && l.len() == 1 && l[0].starts_with(&format!("ERR this fetch names more than {n} {why}")), "{what}: {l:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_options_and_pusher_reach_the_backend() {
    let mem = Mem::with_repo("r");
    let url = serve(mem.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = home.join("w");
    std::fs::create_dir(&w).unwrap();
    git(home, &w, &["init", "-q"]);
    std::fs::write(w.join("a"), "a").unwrap();
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "a"]);
    let authed = url.replace("http://", "http://deploy-bot:pw@");
    let out = git_raw(home, &w, &["push", "-q", "-o", "ci.skip", "-o", "reviewer=ada", &format!("{authed}/r.git"), "main"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let pushes = mem.pushes.lock().unwrap().clone();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].0, ["ci.skip", "reviewer=ada"]);
    // Without a password the server never asks, so git pushes anonymously.
    assert!(pushes[0].1.is_none() || pushes[0].1.as_deref() == Some("deploy-bot"), "{pushes:?}");
    mem.update("r", |r| r.password = Some("pw".into()));
    std::fs::write(w.join("b"), "b").unwrap();
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "b"]);
    git(home, &w, &["push", "-q", &format!("{authed}/r.git"), "main"]);
    assert_eq!(mem.pushes.lock().unwrap()[1].1.as_deref(), Some("deploy-bot"), "the authorized identity is the pusher");
}

#[tokio::test]
async fn clone_streams_before_the_history_walk_finishes() {
    // One runtime thread. Even with both pack workers stuck in synchronous
    // storage calls the HTTP server must send progress and answer health checks.
    let mem = Mem::with_repo("r");
    // (Each clone asks for something else, or they'd share a plan.)
    let blobs = [1, 2, 3].map(|n| code_git::Object::new(code_git::Kind::Blob, vec![n; 1 << 20]));
    let ids = blobs.each_ref().map(|b| b.id);
    mem.update("r", |r| r.objects.extend(blobs.into_iter().map(|b| (b.id, b))));
    let app = code_git::router(mem.clone(), ServerConfig::default())
        .route("/healthz", axum::routing::get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let fetch = |n: usize| client.post(format!("{base}/git/r.git/git-upload-pack"))
        .header("git-protocol", "version=2").body(whole(&ids[n].to_string())).send();
    let mut held = Vec::new();
    for n in 0..2 {
        let (resume, pause) = std::sync::mpsc::channel();
        let (started, waiting) = tokio::sync::oneshot::channel();
        *mem.pause_plan.lock().unwrap() = Some((started, pause));
        let mut r = fetch(n).await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.contains(&2) {
            bytes.extend_from_slice(&r.chunk().await.unwrap().unwrap());
        }
        assert!(bytes.starts_with(pkt("packfile\n").as_bytes()));
        waiting.await.unwrap();
        held.push((resume, r));
    }
    assert_eq!(get(&format!("{base}/healthz"), false).await.status(), 200);
    // And another clone goes through beside them.
    assert!(fetch(2).await.unwrap().bytes().await.unwrap().ends_with(b"0000"));
    for (resume, r) in held {
        resume.send(()).unwrap();
        let pack = r.bytes().await.unwrap();
        assert!(pack.windows(4).any(|w| w == b"PACK") && pack.ends_with(b"0000"));
    }
}

/// git leaves a server that sends too little for too long, if it's told to, as people do for connections that hang. A clone that waits for its plan
/// hears enough, and prints nothing of that, also if it's quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_hears_of_its_server_while_its_clone_is_planned() {
    let (mem, tip) = history(20, |i| i.checked_sub(1).into_iter().collect());
    mem.update("r", |r| r.refs.insert("refs/heads/main".into(), tip.parse().unwrap()));
    let (go_on, held) = std::sync::mpsc::channel();
    let (began, begins) = tokio::sync::oneshot::channel();
    *mem.pause_plan.lock().unwrap() = Some((began, held));
    let url = serve(mem.clone()).await;
    let home = std::sync::Arc::new(tempfile::tempdir().unwrap());
    let clones = ["--progress", "-q"].map(|how| {
        let (url, home) = (format!("{url}/r.git"), home.clone());
        tokio::task::spawn_blocking(move || git_raw(home.path(), home.path(), &["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=2", "clone", how, "--bare", &url, &format!("c{how}")]))
    });
    begins.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert!(clones.iter().all(|c| !c.is_finished()), "they stay");
    go_on.send(()).unwrap();
    for c in clones {
        let out = c.await.unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert!(said.lines().all(|l| !l.trim_start_matches("remote:").trim().is_empty()), "{said:?}");
    }
}

#[tokio::test]
async fn cold_fetch_streams_the_plan_when_delta_search_stalls() {
    let mem = Mem::with_repo("r");
    let mut body = pkt("command=fetch\n") + "0001";
    // Every revision changes both ends. Streaming should still reuse the
    // unchanged interior even when the same lines repeat throughout it.
    let middle = b"a long line of shared content\n".repeat(512);
    let mut ids = std::collections::HashSet::new();
    for i in 0..64 {
        let data = [&[i][..], &middle, &[i]].concat();
        let blob = code_git::Object::new(code_git::Kind::Blob, data);
        ids.insert(blob.id);
        body += &pkt(&format!("want {}\n", blob.id));
        mem.update("r", |r| { r.objects.insert(blob.id, blob); });
    }
    body += &(pkt("done\n") + "0000");
    let (started, waiting) = tokio::sync::oneshot::channel();
    *mem.stall_search.lock().unwrap() = Some(started);
    let url = serve(mem).await;
    let response = reqwest::Client::new().post(format!("{url}/r.git/git-upload-pack"))
        .header("git-protocol", "version=2").body(body).send().await.unwrap();
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(6), response.bytes()).await.unwrap().unwrap();
    waiting.await.unwrap();
    let mut reader = code_git::pktline::Reader::new(&bytes);
    assert_eq!(reader.expect_pkt().unwrap().text(), Some(b"packfile".as_slice()));
    let pack = code_git::pktline::demux(&mut reader, 2 << 20).unwrap().data;
    let limits = Limits::default();
    assert!(code_git::pack::parse(&pack, &limits).unwrap().stats().ref_deltas > 50);
    for o in code_git::pack::read(&pack, &limits).unwrap() {
        assert!(ids.remove(&o.id));
    }
    assert!(ids.is_empty());
}

/// A repo with more in it than fits on the way to a client, the request for all of it, and one for a small object.
fn much() -> (std::sync::Arc<Mem>, String, String) {
    let mem = Mem::with_repo("r");
    let mut x = 1u64;
    let mut noise = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    };
    let mut wants = String::new();
    for _ in 0..31 {
        let blob = code_git::Object::new(code_git::Kind::Blob, (0..1 << 20).map(|_| noise()).collect::<Vec<_>>());
        wants += &pkt(&format!("want {}\n", blob.id));
        mem.update("r", |r| { r.objects.insert(blob.id, blob); });
    }
    let small = code_git::Object::new(code_git::Kind::Blob, b"small\n".to_vec());
    let want = pkt(&format!("want {}\n", small.id));
    mem.update("r", |r| { r.objects.insert(small.id, small); });
    let body = |wants: &str| pkt("command=fetch\n") + "0001" + wants + &pkt("done\n") + "0000";
    (mem, body(&wants), body(&want))
}

async fn fetch(url: &str, body: &str) -> reqwest::Response {
    reqwest::Client::new().post(format!("{url}/r.git/git-upload-pack")).header("git-protocol", "version=2").body(body.to_string()).send().await.unwrap()
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let began = std::time::Instant::now();
    while !is() {
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "not {what}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Two clients that stop reading hold up nobody, and after a while they're given up, with all that was held for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_stops_reading_is_given_up() {
    let (mem, big, small) = much();
    let budget = ServerConfig::default().budget();
    let config = ServerConfig { memory_budget: Some(budget.clone()), reader_wait: std::time::Duration::from_secs(8), ..ServerConfig::default() };
    let url = serve_with(mem, config).await;
    let mut stopped = [fetch(&url, &big).await, fetch(&url, &big).await];
    for r in &mut stopped {
        r.chunk().await.unwrap().unwrap();
    }
    let began = std::time::Instant::now();
    for _ in 0..3 {
        assert!(fetch(&url, &small).await.bytes().await.unwrap().ends_with(b"0000"));
    }
    assert!(began.elapsed() < std::time::Duration::from_secs(6), "{:?}", began.elapsed());
    assert_eq!(budget.gate().sends.count().0, 2);
    until("given up", || budget.gate().sends.count().0 == 0 && budget.used() == 0).await;
    let [r, _] = stopped;
    assert!(r.bytes().await.is_err(), "it hears that this wasn't all");
}

/// A long list of refs is counted until the client took it all; one that takes nothing is given up, and hears that this wasn't all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_of_refs_is_counted_until_it_is_taken() {
    let mem = Mem::with_repo("r");
    let blob = code_git::Object::new(code_git::Kind::Blob, b"x".to_vec());
    // (More than the system keeps on the way to a client.)
    mem.update("r", |r| r.refs.extend((0..300_000).map(|i| (format!("refs/heads/{i:0100}"), blob.id))));
    let budget = ServerConfig::default().budget();
    let config = ServerConfig { memory_budget: Some(budget.clone()), takes_within: std::time::Duration::from_secs(2), ..ServerConfig::default() };
    let url = serve_with(mem, config).await;
    let refs = format!("{url}/r.git/info/refs?service=git-upload-pack");
    let whole = get(&refs, false).await.bytes().await.unwrap();
    assert!(whole.len() > 40 << 20 && whole.ends_with(b"0000"));
    until("given back", || budget.used() == 0).await;
    let stopped = get(&refs, false).await;
    until("counted", || budget.used() > 40 << 20).await;
    until("given up", || budget.used() == 0).await;
    assert!(stopped.bytes().await.is_err());
}

/// Whoever finds no place waits for one, for as long as the line lasts. A client that goes away in line, while its pack is prepared, or
/// while it's sent leaves nothing behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_waits_in_line_for_a_place() {
    let (mem, big, small) = much();
    let budget = ServerConfig::default().budget();
    let config = ServerConfig { memory_budget: Some(budget.clone()), line_wait: std::time::Duration::from_secs(2), ..ServerConfig::default() };
    let url = serve_with(mem.clone(), config).await;
    let mut sent = Vec::new();
    // As many as callers that aren't known may have.
    while budget.gate().sends.count().0 < 10 {
        let mut r = fetch(&url, &big).await;
        r.chunk().await.unwrap().unwrap();
        sent.push(r);
    }
    let began = std::time::Instant::now();
    let busy = fetch(&url, &small).await;
    assert_eq!((busy.status().as_u16(), busy.headers()["retry-after"].to_str().unwrap()), (503, "5"));
    assert!(began.elapsed() >= std::time::Duration::from_secs(2), "{:?}", began.elapsed());

    let waits = |url: String, small: String| tokio::spawn(async move { fetch(&url, &small).await.status().as_u16() });
    let gone = waits(url.clone(), small.clone());
    until("in line", || budget.gate().sends.count().1 == 1).await;
    gone.abort();
    until("out of the line", || budget.gate().sends.count().1 == 0).await;
    let next = waits(url.clone(), small.clone());
    until("in line", || budget.gate().sends.count().1 == 1).await;
    drop(sent.pop());
    assert_eq!(next.await.unwrap(), 200);
    sent.clear();
    until("all gone", || budget.gate().sends.count() == (0, 0) && budget.used() == 0).await;

    let (started, preparing) = tokio::sync::oneshot::channel();
    *mem.stall_search.lock().unwrap() = Some(started);
    let both = big.replace(&(pkt("done\n") + "0000"), &small[small.find("0032want").unwrap()..]);
    let r = fetch(&url, &both).await;
    preparing.await.unwrap();
    let began = std::time::Instant::now();
    drop(r);
    until("gone", || budget.gate().sends.count().0 == 0 && budget.used() == 0).await;
    assert!(began.elapsed() < std::time::Duration::from_secs(1), "{:?}", began.elapsed());
}

/// A repo whose history is `n` commits, each with its place before its parents, and the last one.
fn history(n: usize, parents: impl Fn(usize) -> Vec<usize>) -> (std::sync::Arc<Mem>, String) {
    let mem = Mem::with_repo("r");
    let tree = code_git::Object::new(code_git::Kind::Tree, Vec::new());
    let mut ids: Vec<String> = Vec::new();
    mem.update("r", |r| {
        for i in 0..n {
            let from: String = parents(i).into_iter().map(|p| format!("parent {}\n", ids[p])).collect();
            let c = code_git::Object::new(code_git::Kind::Commit, format!("tree {}\n{from}author a <a@x.dev> {i} +0000\ncommitter a <a@x.dev> {i} +0000\n\n{i}\n", tree.id).into_bytes());
            ids.push(c.id.to_string());
            r.objects.insert(c.id, c);
        }
        r.objects.insert(tree.id, tree);
    });
    (mem, ids.pop().unwrap())
}

fn whole(tip: &str) -> String {
    pkt("command=fetch\n") + "0001" + &pkt(&format!("want {tip}\n")) + &pkt("done\n") + "0000"
}

/// A plan reads commits a line at a time, and hardly any of them twice: on a straight history, and on one of small merges, where each side
/// branch runs into what was read already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_reads_each_commit_about_once() {
    // (Of three: one on main, one beside it, and their merge.)
    let merges = |i: usize| match (i, i % 3) {
        (0, _) => vec![],
        (_, 0) => vec![i - 1],
        (_, 1) => vec![i - 1],
        _ => vec![i - 2, i - 1],
    };
    let (straight, merged) = (history(1500, |i| i.checked_sub(1).into_iter().collect()), history(1500, merges));
    for (mem, tip) in [straight, merged] {
        let url = serve(mem.clone()).await;
        assert!(fetch(&url, &whole(&tip)).await.bytes().await.unwrap().ends_with(b"0000"));
        assert_eq!(mem.last_plan(), 1501);
        let read = mem.in_lines.load(std::sync::atomic::Ordering::Relaxed);
        assert!((1400..=1510).contains(&read), "{read} read of 1500");
    }
}

/// Clones of the same at once wait for one plan, in one place, and it goes on when the one that asked first goes away. Another clone has
/// its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clones_of_the_same_share_a_plan() {
    let (mem, tip) = history(2000, |i| i.checked_sub(1).into_iter().collect());
    let budget = ServerConfig::default().budget();
    let url = serve_with(mem.clone(), ServerConfig { memory_budget: Some(budget.clone()), ..ServerConfig::default() }).await;
    let body = whole(&tip);
    // The plan is held until all of them have asked.
    let (go_on, held) = std::sync::mpsc::channel();
    let (began, begins) = tokio::sync::oneshot::channel();
    *mem.pause_plan.lock().unwrap() = Some((began, held));
    let first = fetch(&url, &body).await;
    begins.await.unwrap();
    let same = futures::future::join_all((0..5).map(|_| fetch(&url, &body))).await;
    until("all have asked", || budget.gate().sends.count().0 == 6).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(budget.gate().plans.count(), (1, 0));
    drop(first);
    let short = fetch(&url, &body.replace(&pkt("done\n"), &(pkt("deepen 1\n") + &pkt("done\n")))).await;
    assert!(short.bytes().await.unwrap().ends_with(b"0000"));
    go_on.send(()).unwrap();
    for r in same {
        assert!(r.bytes().await.unwrap().ends_with(b"0000"));
    }
    assert_eq!(*mem.plans.lock().unwrap(), [2, 2001]);

    // When all of them are gone, so is the plan.
    mem.read_ms.store(300, std::sync::atomic::Ordering::Relaxed);
    let all = futures::future::join_all((0..3).map(|_| fetch(&url, &body))).await;
    until("being planned", || budget.gate().plans.count().0 == 1).await;
    drop(all);
    until("ended", || budget.gate().plans.count().0 == 0 && budget.used() == 0).await;
    assert_eq!(mem.plans.lock().unwrap().len(), 2);
}

/// A server that's told who asks, as its host does: a name in `x-who` is an address if it begins with a digit, or else a token's.
async fn serve_whom(mem: std::sync::Arc<Mem>, config: ServerConfig) -> String {
    use code_git::Who;
    let app = code_git::router(mem, config).layer(axum::middleware::from_fn(|mut req: axum::extract::Request, next: axum::middleware::Next| {
        let who = req.headers()["x-who"].to_str().unwrap();
        let who = if who.starts_with(|c: char| c.is_ascii_digit()) { Who::Address(who.into()) } else { Who::Token(who.into()) };
        req.extensions_mut().insert(who);
        next.run(req)
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/git/r.git/git-upload-pack", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn fetch_as(url: &str, who: &'static str, body: String) -> tokio::task::JoinHandle<bytes::Bytes> {
    let sent = reqwest::Client::new().post(url).header("git-protocol", "version=2").header("x-who", who).body(body).send();
    tokio::spawn(async move { sent.await.unwrap().bytes().await.unwrap() })
}

/// While every place to plan is had by what takes long, a small clone gets one, with a token and without: the last of the long ones is told
/// to come again, the others are done. When it comes again it's known, and leaves the last place to others.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_small_clone_gets_through_beside_long_ones() {
    use code_git::{Most, Who};
    use std::time::Duration;
    let (mem, tip) = history(20_000, |i| i.checked_sub(1).into_iter().collect());
    mem.whole_is_long.store(true, std::sync::atomic::Ordering::Relaxed);
    let asks = |what: String| whole(&tip).replace(&pkt("done\n"), &(pkt(&what) + &pkt("done\n")));
    let all_up_to = |n: usize| asks(format!("filter blob:limit={n}\n"));
    for small in ["d", "9"] {
        mem.read_ms.store(50, std::sync::atomic::Ordering::Relaxed);
        let budget = ServerConfig::default().budget();
        let plans = &budget.gate().plans;
        let most = Most { patience: Duration::from_millis(300), ..Most::default() };
        let url = serve_whom(mem.clone(), ServerConfig { memory_budget: Some(budget.clone()), plans: most, ..ServerConfig::default() }).await;
        let mut long = Vec::new();
        for (i, who) in ["a", "b", "e", "c"].into_iter().enumerate() {
            long.push(fetch_as(&url, who, all_up_to(i)));
            until("being planned", || plans.count().0 == i + 1).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let got = fetch_as(&url, small, asks("deepen 1\n".into())).await.unwrap();
        assert!(got.ends_with(b"0000"), "{}", String::from_utf8_lossy(&got));
        assert_eq!(plans.count(), (3, 0), "the long ones that are left");
        let last = long.pop().unwrap().await.unwrap();
        assert!(String::from_utf8_lossy(&last).contains("try again"), "{}", String::from_utf8_lossy(&last));
        let again = fetch_as(&url, "c", all_up_to(3));
        until("in line", || plans.count() == (3, 1)).await;
        drop(plans.enter(&Who::Token("f".into()), 1, tokio::time::Instant::now()).await.expect("for others"));
        mem.read_ms.store(0, std::sync::atomic::Ordering::Relaxed);
        for all in long.into_iter().chain([again]) {
            assert!(all.await.unwrap().ends_with(b"0000"));
        }
    }
}

/// Of whole clones that are known to take long before they're planned, strangers have two places together, and the others wait for those: a
/// small clone that comes after them all has a place at once. Those that find none in time hear what to ask for instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_small_clone_goes_past_large_ones_in_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let (mem, tip) = history(20_000, |i| i.checked_sub(1).into_iter().collect());
    mem.known_long.store(true, Relaxed);
    // (Of a large one that's some twenty seconds.)
    mem.read_ms.store(250, Relaxed);
    let asks = |what: String| whole(&tip).replace(&pkt("done\n"), &(pkt(&what) + &pkt("done\n")));
    let budget = ServerConfig::default().budget();
    let plans = &budget.gate().plans;
    let url = serve_whom(mem.clone(), ServerConfig { memory_budget: Some(budget.clone()), memory_wait: std::time::Duration::from_secs(5), ..ServerConfig::default() }).await;
    let mut long = Vec::new();
    for (i, (who, places)) in [("1", (1, 0)), ("2", (2, 0)), ("3", (2, 1)), ("4", (2, 2))].into_iter().enumerate() {
        long.push(fetch_as(&url, who, asks(format!("filter blob:limit={i}\n"))));
        until("planned or in line", || plans.count() == places).await;
    }
    let got = fetch_as(&url, "5", asks("deepen 1\n".into())).await.unwrap();
    assert!(got.ends_with(b"0000"), "{}", String::from_utf8_lossy(&got));
    assert_eq!(plans.count(), (2, 2), "the large ones are where they were");
    for late in long.split_off(2) {
        let said = late.await.unwrap();
        assert!(String::from_utf8_lossy(&said).contains("or ask for less (git clone --filter"), "{}", String::from_utf8_lossy(&said));
    }
    mem.read_ms.store(0, Relaxed);
    for all in long {
        assert!(all.await.unwrap().ends_with(b"0000"));
    }
}

/// A clone that waits for a place to plan holds up nobody who asks for the same: whoever has a place begins, and it's the plan of both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_has_a_place_plans_for_all() {
    use code_git::Who;
    let (mem, tip) = history(2000, |i| i.checked_sub(1).into_iter().collect());
    let (go_on, held) = std::sync::mpsc::channel();
    let (began, begins) = tokio::sync::oneshot::channel();
    *mem.pause_plan.lock().unwrap() = Some((began, held));
    let budget = ServerConfig::default().budget();
    let url = serve_whom(mem.clone(), ServerConfig { memory_budget: Some(budget.clone()), ..ServerConfig::default() }).await;
    let clone = |who: &'static str| fetch_as(&url, who, whole(&tip));
    let plans = &budget.gate().plans;
    let soon = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut has = vec![plans.enter(&Who::Token("a".into()), 2, soon).await.unwrap(), plans.enter(&Who::Token("a".into()), 2, soon).await.unwrap()];
    let waits = clone("a");
    until("in line", || plans.count() == (2, 1)).await;
    let b = clone("b");
    begins.await.unwrap();
    // And it's out of the line then: a place that comes free is nobody's.
    until("out of the line", || plans.count() == (3, 0)).await;
    has.pop();
    assert_eq!(plans.count(), (2, 0));
    go_on.send(()).unwrap();
    let (a, b) = (waits.await.unwrap(), b.await.unwrap());
    assert!(a.ends_with(b"0000") && b.ends_with(b"0000"));
    assert_eq!(*mem.plans.lock().unwrap(), [2001]);
}

/// A fetch that's being planned ends when its client goes away, however long the history is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plan_ends_with_its_client() {
    let (mem, tip) = history(5000, |i| i.checked_sub(1).into_iter().collect());
    mem.read_ms.store(200, std::sync::atomic::Ordering::Relaxed);
    let budget = ServerConfig::default().budget();
    let url = serve_with(mem.clone(), ServerConfig { memory_budget: Some(budget.clone()), ..ServerConfig::default() }).await;
    let r = fetch(&url, &whole(&tip)).await;
    until("being planned", || budget.gate().plans.count().0 == 1).await;
    let began = std::time::Instant::now();
    drop(r);
    until("ended", || budget.gate().plans.count().0 == 0 && budget.used() == 0).await;
    assert!(began.elapsed() < std::time::Duration::from_secs(2) && mem.plans.lock().unwrap().is_empty(), "{:?}", began.elapsed());
}

/// A client that takes next to nothing keeps its place while there's room, and gives it to whoever waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_client_makes_room_when_others_wait() {
    let (mem, big, small) = much();
    let budget = ServerConfig::default().budget();
    let config = ServerConfig { memory_budget: Some(budget.clone()), slowest: (8 << 10, std::time::Duration::from_secs(1)), line_wait: std::time::Duration::from_secs(60), ..ServerConfig::default() };
    let url = serve_with(mem, config).await;
    let mut sent = Vec::new();
    while budget.gate().sends.count().0 < 10 {
        let mut r = fetch(&url, &big).await;
        r.chunk().await.unwrap().unwrap();
        // It was quick at first: that counts for nothing once it takes nothing any more.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let mut took = 0;
        while took < 1 << 20 {
            took += r.chunk().await.unwrap().unwrap().len();
        }
        sent.push(r);
    }
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    assert_eq!(budget.gate().sends.count(), (10, 0), "nobody needs the room");
    assert!(fetch(&url, &small).await.bytes().await.unwrap().ends_with(b"0000"));
    assert!(budget.gate().sends.count().0 < 10);
}

//! `shot.js`, a screenshot run's browser, in Playwright's image (the one previews' screenshots
//! use) against a small shop this test serves: what a flow's replay does to a real page
//! (docs/previews.md, "Flows: recorded sessions as regression tests"). Skips without Docker or
//! without the image pulled (`docker pull mcr.microsoft.com/playwright:v1.64.1-noble`), unless
//! `ROLL_PREVIEWS_BROWSER_REQUIRED` is set.

use roll_previews::flows::FlowStep::{self, *};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The shop: "Place order" posts an order (counted) and says it was placed, at `/orders`; "Check
/// stock" asks `/stock`, which answers after 8 s, and says what it answered.
const SHOP: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Shop</title></head><body>
<h1>Shop</h1><button id="order">Place order</button><button id="stock">Check stock</button><p id="done"></p><p data-testid="error" style="display:none">Out of stock</p>
<script>
document.getElementById("order").onclick = async () => {
  const n = await (await fetch("/order", { method: "POST" })).text();
  document.getElementById("done").textContent = "Order " + n + " placed";
  history.pushState({}, "", "/orders");
};
document.getElementById("stock").onclick = async () => {
  document.getElementById("done").textContent = await (await fetch("/stock")).text();
};
</script></body></html>"#;

/// Whether the browser image is here to run (Docker answering, the image pulled).
fn browser_or_skip() -> bool {
    let here = std::process::Command::new("docker").args(["image", "inspect", "-f", "ok", roll_previews::runtime::SCREENSHOT_IMAGE]).output().is_ok_and(|o| o.status.success());
    assert!(here || std::env::var_os("ROLL_PREVIEWS_BROWSER_REQUIRED").is_none(), "docker or {} isn't here", roll_previews::runtime::SCREENSHOT_IMAGE);
    if !here {
        eprintln!("skipping: docker or {} isn't here", roll_previews::runtime::SCREENSHOT_IMAGE);
    }
    here
}

/// `flows` (name → steps, each from `/`) replayed by `shot.js` as a flows' run takes them, every
/// checkpoint a page: what it said of each page (`pages.json`), and how many orders were placed.
async fn replay(flows: &[(&str, Vec<FlowStep>)]) -> (Vec<serde_json::Value>, usize) {
    replay_pages(flows, None).await
}

/// [`replay`], asked for `pages` (else every checkpoint, in order).
async fn replay_pages(flows: &[(&str, Vec<FlowStep>)], pages: Option<Vec<String>>) -> (Vec<serde_json::Value>, usize) {
    let orders = Arc::new(AtomicUsize::new(0));
    let placed = orders.clone();
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { axum::response::Html(SHOP) }))
        .route(
            "/stock",
            axum::routing::get(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                "In stock"
            }),
        )
        .route(
            "/order",
            axum::routing::post(move || {
                let placed = placed.clone();
                async move { (placed.fetch_add(1, Ordering::SeqCst) + 1).to_string() }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let runs: Vec<roll_previews::flows::FlowRun> = flows.iter().map(|(name, steps)| roll_previews::flows::FlowRun::of(name, "/", steps)).collect();
    let pages: Vec<String> = pages.unwrap_or_else(|| runs.iter().flat_map(|f| f.pages()).collect());
    let given: serde_json::Map<String, serde_json::Value> = runs.iter().map(|f| (f.name.clone(), json!({ "page": f.page, "steps": f.steps, "stop": f.stop }))).collect();
    let out = tempfile::tempdir().unwrap();
    let uid = String::from_utf8(std::process::Command::new("id").args(["-u"]).output().unwrap().stdout).unwrap();
    let gid = String::from_utf8(std::process::Command::new("id").args(["-g"]).output().unwrap().stdout).unwrap();
    let name = format!("roll-previews-shottest-{}-{port}", std::process::id());
    let run = tokio::process::Command::new("docker")
        .args(["run", "--rm", "--name", &name, "--network", "host", "--user", &format!("{}:{}", uid.trim(), gid.trim())])
        .args(["-v", &format!("{}:/o", out.path().display()), "-e", &format!("URL=http://127.0.0.1:{port}/"), "-e", "OUT=/o/s.png", "-e", "PAGES_ONLY=1", "-e", "HOME=/tmp"])
        .args(["-e", &format!("PAGES={}", serde_json::to_string(&pages).unwrap()), "-e", &format!("FLOWS={}", serde_json::Value::Object(given))])
        .args(["-e", "ROLL_SHOT_JS", roll_previews::runtime::SCREENSHOT_IMAGE, "sh", "-c", roll_previews::runtime::SCREENSHOT_COMMAND])
        .env("ROLL_SHOT_JS", include_str!("../src/shot.js"))
        .kill_on_drop(true)
        .output();
    let ran = tokio::time::timeout(std::time::Duration::from_secs(300), run).await;
    let _ = std::process::Command::new("docker").args(["rm", "-fv", &name]).output();
    server.abort();
    let ran = ran.expect("the browser's run took over 300 s").unwrap();
    assert!(ran.status.success(), "shot.js failed: {}", String::from_utf8_lossy(&ran.stderr));
    let said = std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap();
    (serde_json::from_str(&said).unwrap(), orders.load(Ordering::SeqCst))
}

/// What a page's run said of a flow's checkpoint: the step it failed at, and why.
fn failed(pages: &[serde_json::Value], page: &str) -> (Option<u64>, Option<String>) {
    let p = pages.iter().find(|p| p["path"] == page).unwrap_or_else(|| panic!("{page} wasn't taken: {pages:?}"));
    (p["step_at"].as_u64(), p["step"].as_str().map(str::to_string))
}

/// A flow with several checkpoints is replayed once, each checkpoint taken on the way: its order
/// is placed once, not once a checkpoint, and the assertions that hold pass it.
#[tokio::test(flavor = "multi_thread")]
async fn a_flow_with_several_checkpoints_replays_once() {
    if !browser_or_skip() {
        return;
    }
    let steps = vec![Click("#order".into()), Shot, Text("Order 1 placed".into()), Present("#done".into()), Absent("[data-testid=\"error\"]".into()), Shot, Path("/orders".into()), Shot];
    let (pages, orders) = replay(&[("checkout", steps)]).await;
    assert_eq!(orders, 1, "its order placed once: {pages:?}");
    for k in 1..=3 {
        assert_eq!(failed(&pages, &format!("flow:checkout.{k}")), (None, None), "checkpoint {k}");
    }
}

/// An assertion that doesn't hold fails its flow at its step, as a step that can't run does; the
/// checkpoints before it pass, the ones after are taken where it stopped.
#[tokio::test(flavor = "multi_thread")]
async fn an_assertion_that_doesnt_hold_fails_the_flow_at_its_step() {
    if !browser_or_skip() {
        return;
    }
    let sold_out = vec![Click("#order".into()), Shot, Text("Sold out".into()), Shot, Path("/orders".into()), Shot];
    let missing = vec![Click("#gone".into()), Shot];
    let (pages, _) = replay(&[("sold-out", sold_out), ("missing", missing)]).await;
    assert_eq!(failed(&pages, "flow:sold-out.1"), (None, None));
    let at_text = (Some(3), Some("text \"Sold out\" isn't on the page".to_string()));
    assert_eq!(failed(&pages, "flow:sold-out.2"), at_text);
    assert_eq!(failed(&pages, "flow:sold-out.3"), at_text, "taken where it stopped");
    assert_eq!(failed(&pages, "flow:missing.1"), (Some(1), Some("click #gone: nothing matched".to_string())));
}

/// A project at its flow limits (5 flows of 3 checkpoints) has every checkpoint taken in its flows'
/// run: 15 pages, past the 10 a screenshot run's other pages are cut at.
#[tokio::test(flavor = "multi_thread")]
async fn a_flows_run_takes_every_checkpoint_at_the_limits() {
    if !browser_or_skip() {
        return;
    }
    use roll_previews::flows::{MAX_CHECKPOINTS, MAX_FLOWS};
    let names: Vec<String> = (1..=MAX_FLOWS).map(|n| format!("f{n}")).collect();
    let flows: Vec<(&str, Vec<FlowStep>)> = names.iter().map(|n| (n.as_str(), vec![Present("#order".into()), Shot, Shot, Shot])).collect();
    let (pages, _) = replay(&flows).await;
    assert_eq!(pages.len(), MAX_FLOWS * MAX_CHECKPOINTS, "{pages:?}");
    for n in &names {
        for k in 1..=MAX_CHECKPOINTS {
            assert_eq!(failed(&pages, &format!("flow:{n}.{k}")), (None, None));
        }
    }
}

/// A page the browser refuses mid-run (here a width past what it emulates) is said as broken, and
/// the run goes on: the flows after it are replayed and pass, never dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_breaks_doesnt_drop_the_flows_after_it() {
    if !browser_or_skip() {
        return;
    }
    let before = vec![Present("#order".into()), Shot];
    let after = vec![Click("#order".into()), Shot, Text("Order 1 placed".into()), Shot];
    let asked = ["flow:before.1", "@99999999", "flow:after.1", "flow:after.2"].map(String::from).to_vec();
    let (pages, orders) = replay_pages(&[("before", before), ("after", after)], Some(asked)).await;
    assert_eq!(failed(&pages, "flow:before.1"), (None, None));
    let broke = pages.iter().find(|p| p["path"] == "@99999999").unwrap_or_else(|| panic!("the broken page is said: {pages:?}"));
    assert!(broke["step"].as_str().is_some_and(|s| s.starts_with("the page broke while it was taken")), "{broke}");
    assert_eq!(failed(&pages, "flow:after.1"), (None, None), "the flow after it runs");
    assert_eq!(failed(&pages, "flow:after.2"), (None, None));
    assert_eq!(orders, 1);
}

/// A wait that runs out while the page is still loading (here an assertion, while the click's
/// request is still unanswered) is a timing failure, which roll tries once more; one that runs out
/// on a page at rest (an element that isn't there) is a step that can't run, never tried again.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_runs_out_while_the_page_loads_is_timing() {
    if !browser_or_skip() {
        return;
    }
    let gone = vec![Click("#gone".into()), Shot];
    let slow = vec![Click("#stock".into()), Text("In stock".into()), Shot];
    let (pages, _) = replay(&[("gone", gone), ("slow", slow)]).await;
    let timing = |page: &str| pages.iter().find(|p| p["path"] == page).map(|p| p["timing"] == true);
    assert_eq!(failed(&pages, "flow:gone.1"), (Some(1), Some("click #gone: nothing matched".to_string())));
    assert_eq!(timing("flow:gone.1"), Some(false), "a page at rest: {pages:?}");
    assert_eq!(failed(&pages, "flow:slow.1"), (Some(2), Some("text \"In stock\" isn't on the page".to_string())));
    assert_eq!(timing("flow:slow.1"), Some(true), "its request still out: {pages:?}");
}

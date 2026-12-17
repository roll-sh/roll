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
/// stock" asks `/stock`, which answers after 8 s, and says what it answered. At `/?poll` it keeps
/// a long poll open from its load (`/poll` answers after a minute). Its cart link is shown only
/// at a desktop's width.
const SHOP: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Shop</title>
<meta name="viewport" content="width=device-width"><style>@media (max-width: 600px) { .wide { display: none } }</style></head><body>
<nav class="wide"><a id="cart" href="/">Cart</a></nav><h1>Shop</h1><button id="order">Place order</button><button id="stock">Check stock</button><p id="done"></p><p data-testid="error" style="display:none">Out of stock</p>
<script>
document.getElementById("order").onclick = async () => {
  const n = await (await fetch("/order", { method: "POST" })).text();
  document.getElementById("done").textContent = "Order " + n + " placed";
  history.pushState({}, "", "/orders");
};
document.getElementById("stock").onclick = async () => {
  document.getElementById("done").textContent = await (await fetch("/stock")).text();
};
if (location.search === "?poll") fetch("/poll");
</script></body></html>"#;

/// What the shop's `/admin` answers signed out: 401, and its sign-in form.
const ADMIN_SIGN_IN: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Sign in</title></head><body>
<form><input id="email"><input id="password" type="password"><button>Sign in</button></form></body></html>"#;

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
    replay_pages(flows, None, "/").await
}

/// [`replay`], asked for `pages` (else every checkpoint, in order), each flow from `page`.
async fn replay_pages(flows: &[(&str, Vec<FlowStep>)], pages: Option<Vec<String>>, page: &str) -> (Vec<serde_json::Value>, usize) {
    let (app, orders) = shop();
    let runs: Vec<roll_previews::flows::FlowRun> = flows.iter().map(|(name, steps)| roll_previews::flows::FlowRun::of(name, page, steps)).collect();
    let pages: Vec<String> = pages.unwrap_or_else(|| runs.iter().flat_map(|f| f.pages()).collect());
    let env = [("PAGES_ONLY", "1".to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs))];
    let out = shot(app, &env).await;
    let said = std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap();
    (serde_json::from_str(&said).unwrap(), orders.load(Ordering::SeqCst))
}

/// `flows` (name → steps, each from `/`) replayed by `browsers.js` in `engine` as a flows' run
/// there takes them (`runtime::flows_in_engine`), in the other browsers' image rolld builds: what
/// it said of each checkpoint, how many orders were placed, and what its pages served (path, body).
async fn replay_in(engine: &str, flows: &[(&str, Vec<FlowStep>)]) -> (Vec<serde_json::Value>, usize, Vec<(String, String)>) {
    let (app, orders) = shop();
    let runs: Vec<roll_previews::flows::FlowRun> = flows.iter().map(|(name, steps)| roll_previews::flows::FlowRun::of(name, "/", steps)).collect();
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages_in(Some(engine))).collect();
    let env = [("BROWSERS", json!([engine]).to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs)), ("OUT", "/o/f".to_string())];
    let out = run_in(app, roll_previews::runtime::BROWSERS_IMAGE, r#"node -e "$ROLL_BROWSERS_JS""#, ("ROLL_BROWSERS_JS", include_str!("../src/browsers.js")), &env).await;
    let said = std::fs::read_to_string(out.path().join("f.pages.json")).unwrap();
    let served: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("f.bodies.json")).unwrap()).unwrap();
    use base64::Engine as _;
    let served = served.iter().map(|b| (b["path"].as_str().unwrap().to_string(), String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(b["b64"].as_str().unwrap()).unwrap()).to_string())).collect();
    (serde_json::from_str(&said).unwrap(), orders.load(Ordering::SeqCst), served)
}

/// What a flows' run is given of `runs` (`$FLOWS`): name → {page, steps, stop}.
fn flows_env(runs: &[roll_previews::flows::FlowRun]) -> String {
    let given: serde_json::Map<String, serde_json::Value> = runs.iter().map(|f| (f.name.clone(), json!({ "page": f.page, "steps": f.steps, "stop": f.stop }))).collect();
    serde_json::Value::Object(given).to_string()
}

/// The shop, and how many orders it took.
fn shop() -> (axum::Router, Arc<AtomicUsize>) {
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
            "/poll",
            axum::routing::get(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                "nothing new"
            }),
        )
        .route("/admin", axum::routing::get(|| async { (axum::http::StatusCode::UNAUTHORIZED, axum::response::Html(ADMIN_SIGN_IN)) }))
        .route(
            "/order",
            axum::routing::post(move || {
                let placed = placed.clone();
                async move { (placed.fetch_add(1, Ordering::SeqCst) + 1).to_string() }
            }),
        );
    (app, orders)
}

/// `shot.js` run in Playwright's image against `app` (at `http://127.0.0.1:<port>/`) with `env`
/// besides its own: the directory it wrote its output to.
async fn shot(app: axum::Router, env: &[(&str, String)]) -> tempfile::TempDir {
    run_in(app, roll_previews::runtime::SCREENSHOT_IMAGE, roll_previews::runtime::SCREENSHOT_COMMAND, ("ROLL_SHOT_JS", include_str!("../src/shot.js")), env).await
}

/// `command` in `image` against `app`, with `js` (the script's variable and its source) and `env`:
/// the directory it wrote to (`/o`).
async fn run_in(app: axum::Router, image: &str, command: &str, js: (&str, &str), env: &[(&str, String)]) -> tempfile::TempDir {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let out = tempfile::tempdir().unwrap();
    let uid = String::from_utf8(std::process::Command::new("id").args(["-u"]).output().unwrap().stdout).unwrap();
    let gid = String::from_utf8(std::process::Command::new("id").args(["-g"]).output().unwrap().stdout).unwrap();
    let name = format!("roll-previews-shottest-{}-{port}", std::process::id());
    let mut run = tokio::process::Command::new("docker");
    run.args(["run", "--rm", "--name", &name, "--network", "host", "--user", &format!("{}:{}", uid.trim(), gid.trim())])
        .args(["-v", &format!("{}:/o", out.path().display()), "-e", &format!("URL=http://127.0.0.1:{port}/"), "-e", "OUT=/o/s.png", "-e", "HOME=/tmp"]);
    for (k, v) in env {
        run.args(["-e", &format!("{k}={v}")]);
    }
    let run = run
        .args(["-e", js.0, image, "sh", "-c", command])
        .env(js.0, js.1)
        .kill_on_drop(true)
        .output();
    let ran = tokio::time::timeout(std::time::Duration::from_secs(300), run).await;
    let _ = std::process::Command::new("docker").args(["rm", "-fv", &name]).output();
    server.abort();
    let ran = ran.expect("the browser's run took over 300 s").unwrap();
    assert!(ran.status.success(), "{image} failed: {}", String::from_utf8_lossy(&ran.stderr));
    out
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

/// A flows' run that may keep recordings (`RECORD`) hands back a failed flow's, taken where it
/// stopped (docs/previews.md, "A failed flow's run as a replay"): the page as session replay's
/// recorder kept it, its uncaught error and its requests among it, and when each step up to there
/// started on its clock, which roll keeps with why it failed on that step. A flow that passed
/// hands back none.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_flows_run_comes_back_with_its_recording_and_a_passing_ones_without() {
    if !browser_or_skip() {
        return;
    }
    const PAY: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Pay</title></head><body><h1>Pay</h1><button id="pay">Pay</button><p id="done"></p>
<script>document.getElementById("pay").onclick = () => { fetch("/charge", { method: "POST" }); throw new Error("card declined"); };</script></body></html>"#;
    let app = axum::Router::new().route("/", axum::routing::get(|| async { axum::response::Html(PAY) })).route("/charge", axum::routing::post(|| async { "no" }));
    let runs = [roll_previews::flows::FlowRun::of("declined", "/", &[Click("#pay".into()), Text("Paid".into()), Shot]), roll_previews::flows::FlowRun::of("shown", "/", &[Present("#pay".into()), Shot])];
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages()).collect();
    let env = [
        ("PAGES_ONLY", "1".to_string()),
        ("PAGES", serde_json::to_string(&pages).unwrap()),
        ("FLOWS", flows_env(&runs)),
        ("ROLL_RECORDER_JS", include_str!("../src/recorder.js").to_string()),
        ("RECORD", "1".to_string()),
    ];
    let out = shot(app, &env).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap()).unwrap();
    let why = "text \"Paid\" isn't on the page";
    assert_eq!(failed(&said, "flow:declined.1"), (Some(2), Some(why.to_string())));
    assert_eq!(failed(&said, "flow:shown.1"), (None, None));
    let takes = roll_previews::recording::flow_takes(&std::fs::read_to_string(out.path().join("s.png.recordings.json")).unwrap());
    assert_eq!(takes.iter().map(|t| t.flow.as_str()).collect::<Vec<_>>(), ["declined"], "only the failed flow's");
    let steps: Vec<u32> = takes[0].steps.iter().map(|s| s.n).collect();
    assert_eq!(steps, [1, 2]);
    assert!(takes[0].steps[0].t < takes[0].steps[1].t, "{:?}", takes[0].steps);
    let kept = roll_previews::recording::flow_run(&takes[0], &roll_previews::flows::FlowFailure { step: 2, why: why.into() }, Some(&[])).expect("cleaned as a session's");
    let v: serde_json::Value = serde_json::from_str(&kept).unwrap();
    let events = v["events"].as_array().unwrap();
    let at = |k: &str, of: &dyn Fn(&serde_json::Value) -> bool| events.iter().find(|e| e["k"] == k && of(e)).and_then(|e| e["t"].as_u64()).unwrap_or_else(|| panic!("no {k}: {v}"));
    let (step1, step2) = (at("step", &|e| e["n"] == 1), at("step", &|e| e["n"] == 2 && e["why"] == why));
    let error = at("error", &|e| e["m"].as_str().is_some_and(|m| m.contains("card declined")));
    let charge = at("res", &|e| e["u"] == "/charge");
    assert!(step1 <= charge && charge <= step2 && step1 <= error && error <= step2, "the click's error and request between its steps: {v}");
}

/// A flows' run at its page budget (8 flows of 5 checkpoints, its share of a project's) has every
/// checkpoint taken: 40 pages, past the 10 a screenshot run's other pages are cut at.
#[tokio::test(flavor = "multi_thread")]
async fn a_flows_run_takes_every_checkpoint_at_the_limits() {
    if !browser_or_skip() {
        return;
    }
    use roll_previews::flows::{MAX_CHECKPOINTS, RUN_PAGES};
    let names: Vec<String> = (1..=RUN_PAGES / MAX_CHECKPOINTS).map(|n| format!("f{n}")).collect();
    let flows: Vec<(&str, Vec<FlowStep>)> = names.iter().map(|n| (n.as_str(), std::iter::once(Present("#order".into())).chain(std::iter::repeat_n(Shot, MAX_CHECKPOINTS)).collect())).collect();
    let (pages, _) = replay(&flows).await;
    assert_eq!(pages.len(), RUN_PAGES, "{pages:?}");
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
    let (pages, orders) = replay_pages(&[("before", before), ("after", after)], Some(asked), "/").await;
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

/// A page that keeps a request open from its load (a long poll) is at rest for a step that can't
/// run two steps on: a missing element there is never timing, so it isn't tried again.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_poll_doesnt_make_a_missing_element_timing() {
    if !browser_or_skip() {
        return;
    }
    let gone = vec![Present("#order".into()), Present("#stock".into()), Click("#gone".into()), Shot];
    let (pages, _) = replay_pages(&[("gone", gone)], None, "/?poll").await;
    assert_eq!(failed(&pages, "flow:gone.1"), (Some(3), Some("click #gone: nothing matched".to_string())));
    let p = pages.iter().find(|p| p["path"] == "flow:gone.1").unwrap();
    assert_ne!(p["timing"], true, "only the poll was out: {pages:?}");
}

/// Whether the other browsers' image (which rolld builds once from the screenshot image) is here.
fn browsers_or_skip() -> bool {
    let here = std::process::Command::new("docker").args(["image", "inspect", "-f", "ok", roll_previews::runtime::BROWSERS_IMAGE]).output().is_ok_and(|o| o.status.success());
    assert!(here || std::env::var_os("ROLL_PREVIEWS_BROWSER_REQUIRED").is_none(), "docker or {} isn't here", roll_previews::runtime::BROWSERS_IMAGE);
    if !here {
        eprintln!("skipping: docker or {} isn't here", roll_previews::runtime::BROWSERS_IMAGE);
    }
    here
}

/// A replay's photo past 1 MiB is shrunk in the browsers image with no network, as rolld asks
/// (`runtime::shrink_in`): Chromium decodes it and draws it at twice the size it was shown at, a
/// WebP within 1 MiB that roll's own reading of its header accepts; a picture that doesn't decode
/// comes back with why, never bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_past_1_mib_is_shrunk_in_the_browsers_image_to_its_shown_size() {
    use roll_previews::recording::assets::{PICTURE_MAX, big_picture, dimensions, shrunk_ok};
    if !browsers_or_skip() {
        return;
    }
    // Like a photo: a gradient with grain, 2000×1500 pixels, past 1 MiB as a PNG.
    let mut img = image::RgbImage::new(2000, 1500);
    let mut seed = 0x2545_f491_u32;
    for (x, y, p) in img.enumerate_pixels_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let grain = (seed % 32) as u8;
        *p = image::Rgb([(x / 8) as u8 ^ grain, (y / 6) as u8 ^ grain, grain.wrapping_mul(7)]);
    }
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    assert!(png.len() > PICTURE_MAX, "{} bytes", png.len());
    let photo = big_picture("image/png", &png, (400, 300)).unwrap();
    // Whole by its header and its last chunk, with no pixels in it.
    let empty = [&png[..33], b"\0\0\0\0IEND\xae\x42\x60\x82".as_slice()].concat();
    let empty = big_picture("image/png", &empty, (400, 300)).unwrap();
    let out = roll_previews::runtime::shrink_in(roll_previews::runtime::BROWSERS_IMAGE, &[photo.clone(), empty]).await.unwrap();
    let webp = out[0].as_ref().unwrap();
    assert!(shrunk_ok(&photo, webp), "{} bytes", webp.len());
    assert_eq!(dimensions("image/webp", webp), Some((800, 600)));
    assert_eq!(out[1], Err("it doesn't decode".to_string()));
}

/// A flow replays in Firefox and WebKit as in Chromium (`checks.flow_browsers`): its order placed
/// once, its checkpoints passing where its assertions hold, and a step that can't run failing at
/// its step with why, each checkpoint a page of its own in that engine; what its pages served is
/// read back for roll's look for the preview's secrets, as Chromium's is.
#[tokio::test(flavor = "multi_thread")]
async fn a_flow_replays_in_firefox_and_webkit_as_in_chromium() {
    if !browsers_or_skip() {
        return;
    }
    for engine in ["firefox", "webkit"] {
        let checkout = vec![Click("#order".into()), Shot, Text("Order 1 placed".into()), Path("/orders".into()), Shot];
        let missing = vec![Present("#order".into()), Click("#gone".into()), Shot];
        let (pages, orders, served) = replay_in(engine, &[("checkout", checkout), ("missing", missing)]).await;
        assert_eq!(orders, 1, "{engine}: its order placed once: {pages:?}");
        // What its pages served, for roll to look for the preview's secrets in: the page, and the
        // order's answer, each once.
        let paths: Vec<&str> = served.iter().map(|(p, _)| p.as_str()).collect();
        assert!(served.iter().any(|(p, b)| p == "/" && b.contains("Place order")) && paths.contains(&"/order"), "{engine}: {paths:?}");
        assert_eq!(paths.iter().filter(|p| **p == "/").count(), 1, "{engine}: each path once: {paths:?}");
        assert_eq!(failed(&pages, &format!("flow:checkout.1@{engine}")), (None, None), "{engine}");
        assert_eq!(failed(&pages, &format!("flow:checkout.2@{engine}")), (None, None), "{engine}");
        assert_eq!(failed(&pages, &format!("flow:missing.1@{engine}")), (Some(2), Some("click #gone: nothing matched".to_string())), "{engine}");
    }
}

/// A flow recorded at a desktop's width replays in WebKit at a phone's size (`webkit-phone`): its
/// checkpoints are pictures at a phone's width, a step on what's shown there passes, and a click on
/// what only a desktop's width shows (the shop's cart link, there but hidden) fails at its step,
/// saying so, never clicked through.
#[tokio::test(flavor = "multi_thread")]
async fn a_flow_at_a_phones_size_fails_where_a_step_needs_a_desktops_width() {
    if !browsers_or_skip() {
        return;
    }
    let checkout = vec![Click("#order".into()), Text("Order 1 placed".into()), Shot];
    let cart = vec![Present("#order".into()), Click("#cart".into()), Shot];
    let (app, _) = shop();
    let runs: Vec<roll_previews::flows::FlowRun> = [("checkout", checkout), ("cart", cart)].iter().map(|(n, s)| roll_previews::flows::FlowRun::of(n, "/", s)).collect();
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages_in(Some("webkit-phone"))).collect();
    let env = [("BROWSERS", json!(["webkit-phone"]).to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs)), ("OUT", "/o/f".to_string())];
    let out = run_in(app, roll_previews::runtime::BROWSERS_IMAGE, r#"node -e "$ROLL_BROWSERS_JS""#, ("ROLL_BROWSERS_JS", include_str!("../src/browsers.js")), &env).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("f.pages.json")).unwrap()).unwrap();
    assert_eq!(failed(&said, "flow:checkout.1@webkit-phone"), (None, None), "{said:?}");
    let (at, why) = failed(&said, "flow:cart.1@webkit-phone");
    assert_eq!(at, Some(2), "{said:?}");
    assert!(why.as_deref().is_some_and(|w| w.starts_with("click #cart: it isn't shown at a phone's size")), "{why:?}");
    let (w, _) = image::image_dimensions(out.path().join("f.0.png")).unwrap();
    assert_eq!(w, 390 * 2, "a phone's width, at twice its density");
}

/// A kept session's console and error lines never carry what a person typed, nor what a
/// `[data-roll-mask]` region holds: the page logs a card number typed into a field and a masked
/// name, as `console.warn`'s argument, inside `console.error`'s words and in an uncaught error,
/// and the recording the recorder sends has the lines without them.
#[tokio::test(flavor = "multi_thread")]
async fn a_console_or_error_line_never_carries_what_was_typed() {
    if !browser_or_skip() {
        return;
    }
    const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Pay</title><script src="/recorder.js"></script></head><body>
<input id="card"><p data-roll-mask>Ada Lovelace</p><button id="pay">Pay</button>
<script>
document.getElementById("pay").onclick = () => {
  const v = document.getElementById("card").value;
  console.warn("invalid card", v);
  console.error("card " + v + " refused for Ada Lovelace");
  setTimeout(() => { throw new Error("bad card " + v); }, 0);
  setTimeout(async () => {
    const b = window.__rec.take("/");
    await fetch("/got", { method: "POST", body: b ? await b.text() : "none" });
  }, 800);
};
</script></body></html>"#;
    let got = Arc::new(parking_lot::Mutex::new(String::new()));
    let kept = got.clone();
    let recorder = format!("window.__rec = ({}\n)(null, false, true);", include_str!("../src/recorder.js"));
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { axum::response::Html(PAGE) }))
        .route(
            "/recorder.js",
            axum::routing::get(move || {
                let js = recorder.clone();
                async move { ([(axum::http::header::CONTENT_TYPE, "text/javascript")], js) }
            }),
        )
        .route(
            "/got",
            axum::routing::post(move |body: String| {
                let kept = kept.clone();
                async move { *kept.lock() = body }
            }),
        );
    let tried = json!({ "path": "/", "steps": [{ "wait": 1500 }, { "type": ["#card", "4242 4242 4242 4242"] }, { "click": "#pay" }, { "wait": 2500 }] });
    shot(app, &[("TRY", tried.to_string())]).await;
    let rec = got.lock().clone();
    let v: serde_json::Value = serde_json::from_str(&rec).unwrap_or_else(|_| panic!("the page sent no recording: {rec}"));
    let lines: Vec<String> = v["events"].as_array().unwrap().iter().filter(|e| e["k"] == "console" || e["k"] == "error").map(|e| e["m"].as_str().unwrap_or("").to_string()).collect();
    assert!(lines.iter().any(|m| m.starts_with("invalid card")) && lines.iter().any(|m| m.contains("bad card")) && lines.iter().any(|m| m.contains("refused for")), "{lines:?}");
    for m in &lines {
        assert!(!m.contains("4242") && !m.contains("Lovelace"), "a line holds what was typed or masked: {m}");
    }
}

/// A kept session's recording has every request its page made as the browser timed it: its own
/// origin's by path, another host's by its origin and path, never a query, and a segment of it that
/// looks like a credential as `…`; each with its phases where the browser gave them, and another
/// host's that didn't allow its timing to be read (`Timing-Allow-Origin`) without any, none made
/// up; and the id of roll's line of it where its answer's `Server-Timing` named one.
#[tokio::test(flavor = "multi_thread")]
async fn a_sessions_recording_has_every_request_its_browser_timed() {
    if !browser_or_skip() {
        return;
    }
    const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Shop</title><script src="/recorder.js"></script></head><body><p>Shop</p>
<script>
const far = "http://localhost:" + location.port;
setTimeout(async () => {
  await fetch("/data?token=sk_live_page");
  await fetch(far + "/timed?q=sk_live_far");
  await fetch(far + "/untimed?q=sk_live_far");
  await fetch(far + "/files/s--SIG--/pic.jpg");
}, 1500);
setTimeout(async () => {
  const b = window.__rec.take("/");
  await fetch("/got", { method: "POST", body: b ? await b.text() : "none" });
}, 3500);
</script></body></html>"#;
    let got = Arc::new(parking_lot::Mutex::new(String::new()));
    let kept = got.clone();
    let recorder = format!("window.__rec = ({}\n)(null, false, true);", include_str!("../src/recorder.js"));
    let far = |timed: bool| {
        move || async move {
            let mut h = axum::http::HeaderMap::new();
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
            if timed {
                h.insert("timing-allow-origin", "*".parse().unwrap());
            }
            (h, "far")
        }
    };
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { axum::response::Html(PAGE) }))
        .route("/data", axum::routing::get(|| async { ([("server-timing", r#"app;dur=1, roll;desc="0123456789abcdef""#)], "data") }))
        .route("/timed", axum::routing::get(far(true)))
        .route("/files/{sig}/pic.jpg", axum::routing::get(far(false)))
        .route("/untimed", axum::routing::get(far(false)))
        .route(
            "/recorder.js",
            axum::routing::get(move || {
                let js = recorder.clone();
                async move { ([(axum::http::header::CONTENT_TYPE, "text/javascript")], js) }
            }),
        )
        .route(
            "/got",
            axum::routing::post(move |body: String| {
                let kept = kept.clone();
                async move { *kept.lock() = body }
            }),
        );
    let tried = json!({ "path": "/", "steps": [{ "wait": 5000 }] });
    shot(app, &[("TRY", tried.to_string())]).await;
    let rec = got.lock().clone();
    let v: serde_json::Value = serde_json::from_str(&rec).unwrap_or_else(|_| panic!("the page sent no recording: {rec}"));
    let timed: Vec<&serde_json::Value> = v["events"].as_array().unwrap().iter().filter(|e| e["k"] == "res").collect();
    let of = |end: &str| *timed.iter().find(|e| e["u"].as_str().is_some_and(|u| u.ends_with(end))).unwrap_or_else(|| panic!("no {end}: {timed:?}"));
    assert!(!rec.contains("sk_live"), "no query kept: {timed:?}");
    let page = of("/data");
    assert_eq!((&page["u"], &page["i"]), (&json!("/data"), &json!("fetch")), "its own origin's by its path");
    assert!(page["p"].as_array().is_some_and(|p| p.len() == 6 && p[4][1].as_u64().is_some()), "with its phases: {page}");
    assert_eq!(page["r"], "0123456789abcdef", "roll's line of it, as its Server-Timing named it: {page}");
    assert!(of("/pic.jpg")["u"].as_str().unwrap().ends_with("/files/…/pic.jpg"), "{timed:?}");
    let far_timed = of("/timed");
    assert!(far_timed["u"].as_str().unwrap().starts_with("http://localhost:") && far_timed["p"].is_array(), "another host by its origin, with the phases it allowed: {far_timed}");
    let untimed = of("/untimed");
    assert!(untimed["u"].as_str().unwrap().starts_with("http://localhost:") && untimed["p"].is_null(), "no phases where its host gave none: {untimed}");
    assert!(timed.iter().any(|e| e["i"] == "navigation" && e["u"] == "/"), "the page's own load: {timed:?}");
}

/// A page's own fonts go in its recording by URL, made whole, for roll to keep (once a preview)
/// instead of as `data:` URLs inside the recorder's budget; another host's that's past that budget
/// goes by URL too, for roll to keep when the host is one of the preview's. Only the families the
/// page loaded: a face nothing uses isn't sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_pages_own_fonts_are_recorded_by_url() {
    if !browser_or_skip() {
        return;
    }
    const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Type</title><script src="/recorder.js"></script>
<style>@font-face{font-family:Own;src:url(/own.ttf) format("truetype")}@font-face{font-family:Unused;src:url(/unused.ttf)}.own{font-family:Own}.far{font-family:Far}</style>
<script>document.head.insertAdjacentHTML("beforeend", '<style>@font-face{font-family:Far;src:url(http://localhost:' + location.port + '/far.ttf)}</style>');</script>
</head><body><p class="own">Own type</p><p class="far">Far type</p>
<script>
setTimeout(async () => {
  const b = window.__rec.take("/");
  await fetch("/got", { method: "POST", body: b ? await b.text() : "none" });
}, 4500);
</script></body></html>"#;
    const FONT: &[u8] = include_bytes!("../../../apps/dashboard/src/assets/Geist-Regular.ttf");
    let got = Arc::new(parking_lot::Mutex::new(String::new()));
    let kept = got.clone();
    let recorder = format!("window.__rec = ({}\n)(null, false, true);", include_str!("../src/recorder.js"));
    let font = |cors: bool| {
        move || async move {
            let mut h = axum::http::HeaderMap::new();
            h.insert(axum::http::header::CONTENT_TYPE, "font/ttf".parse().unwrap());
            if cors {
                h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
            }
            (h, FONT)
        }
    };
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { axum::response::Html(PAGE) }))
        .route("/own.ttf", axum::routing::get(font(false)))
        .route("/unused.ttf", axum::routing::get(font(false)))
        .route("/far.ttf", axum::routing::get(font(true)))
        .route(
            "/recorder.js",
            axum::routing::get(move || {
                let js = recorder.clone();
                async move { ([(axum::http::header::CONTENT_TYPE, "text/javascript")], js) }
            }),
        )
        .route(
            "/got",
            axum::routing::post(move |body: String| {
                let kept = kept.clone();
                async move { *kept.lock() = body }
            }),
        );
    let tried = json!({ "path": "/", "steps": [{ "wait": 6000 }] });
    shot(app, &[("TRY", tried.to_string())]).await;
    let rec = got.lock().clone();
    let v: serde_json::Value = serde_json::from_str(&rec).unwrap_or_else(|_| panic!("the page sent no recording: {rec}"));
    let css: String = v["events"][0]["nodes"].as_array().unwrap().iter().filter_map(|n| n["x"].as_str()).filter(|x| x.contains("@font-face")).collect();
    assert!(css.contains("url(\"http://127.0.0.1:") && css.contains("/own.ttf\")"), "the page's own font by its whole URL: {css}");
    assert!(css.contains("url(\"http://localhost:") && css.contains("/far.ttf\")"), "another host's past the budget by its URL: {css}");
    assert!(!css.contains("data:font") && !css.contains("unused.ttf"), "{css}");
}

/// A flow that fails at a page asking to sign in (here the shop's `/admin`, 401 and a password
/// field, signed out) says so, in Chromium and in another engine alike, so roll can say it needs a
/// sign-in rather than call it broken; one that fails on a page that asks nothing doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn a_flow_that_fails_at_a_sign_in_says_so() {
    if !browser_or_skip() || !browsers_or_skip() {
        return;
    }
    let runs = vec![roll_previews::flows::FlowRun::of("admin", "/admin", &[Click("#users".into()), Shot]), roll_previews::flows::FlowRun::of("missing", "/", &[Click("#gone".into()), Shot])];
    let signin = |pages: &[serde_json::Value], page: &str| pages.iter().find(|p| p["path"] == page).unwrap_or_else(|| panic!("{page}: {pages:?}"))["signin"] == true;
    let (app, _) = shop();
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages()).collect();
    let out = shot(app, &[("PAGES_ONLY", "1".to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs))]).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap()).unwrap();
    assert_eq!(failed(&said, "flow:admin.1"), (Some(1), Some("click #users: nothing matched".to_string())));
    assert!(signin(&said, "flow:admin.1") && !signin(&said, "flow:missing.1"), "{said:?}");
    let (app, _) = shop();
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages_in(Some("firefox"))).collect();
    let env = [("BROWSERS", json!(["firefox"]).to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs)), ("OUT", "/o/f".to_string())];
    let out = run_in(app, roll_previews::runtime::BROWSERS_IMAGE, r#"node -e "$ROLL_BROWSERS_JS""#, ("ROLL_BROWSERS_JS", include_str!("../src/browsers.js")), &env).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("f.pages.json")).unwrap()).unwrap();
    assert!(signin(&said, "flow:admin.1@firefox") && !signin(&said, "flow:missing.1@firefox"), "{said:?}");
}

/// A page whose `/app.js` names its sources in a source map it serves, and whose "More" button
/// imports `/lazy.js` (its map inline, as a data: URL), which imports `/plain.js` (no map at all).
const MAPPED: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Mapped</title></head><body>
<button id="more">More</button><script src="/app.js"></script></body></html>"#;

/// What main's flows' run says each flow's page ran (`$COVERAGE`, docs/previews.md, "Flows picked
/// by what a change's code reaches"): the files each script's source map names, a flow's own (one
/// that never asked for `/lazy.js` doesn't name it), with a bundler's runtime and `node_modules`
/// left out, and a script with no map said by its path; and, where a map's mappings place the
/// code and carry the file's content, which of its lines hold code of functions that ran in the
/// flow (`more` only once clicked; `never` in neither) and which of ones that never did.
#[tokio::test(flavor = "multi_thread")]
async fn a_flows_coverage_names_the_files_its_scripts_maps_name() {
    use base64::Engine as _;
    if !browser_or_skip() {
        return;
    }
    let map = |sources: &[&str]| json!({ "version": 3, "sources": sources, "names": [], "mappings": "AAAA" }).to_string();
    let lazy_map = base64::engine::general_purpose::STANDARD.encode(map(&["webpack://shop/./src/lazy.ts"]));
    let lazy = format!("import(\"/plain.js\").then(() => {{ const p = document.createElement(\"p\"); p.id = \"lazy\"; document.body.append(p); }});\n//# sourceMappingURL=data:application/json;base64,{lazy_map}\n");
    // src/main.ts's two functions and the line that wires one to the button, minified a line each.
    let main_ts = "function more() {\n  import(\"/lazy.js\");\n}\nfunction never() {\n  console.log(\"x\");\n}\ndocument.getElementById(\"more\").onclick = more;\n";
    let app_js = "function more(){import(\"/lazy.js\")}\nfunction never(){console.log(\"x\")}\ndocument.getElementById(\"more\").onclick=more;\n//# sourceMappingURL=app.js.map\n";
    let app_map = json!({ "version": 3, "sources": ["webpack://shop/./src/main.ts", "webpack://shop/webpack/runtime/define property getters", "webpack://shop/../node_modules/react/index.js"], "sourcesContent": [main_ts], "names": [], "mappings": "AAAA,gBACA;AAEA,iBACA;AAEA" }).to_string();
    let js = |body: String| ([(axum::http::header::CONTENT_TYPE, "text/javascript")], body);
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { axum::response::Html(MAPPED) }))
        .route("/app.js", axum::routing::get(move || async move { js(app_js.into()) }))
        .route("/app.js.map", axum::routing::get(move || async move { app_map }))
        .route("/lazy.js", axum::routing::get(move || async move { js(lazy) }))
        .route("/plain.js", axum::routing::get(move || async move { js("export const plain = 1;\n".into()) }));
    let runs = vec![roll_previews::flows::FlowRun::of("home", "/", &[Shot]), roll_previews::flows::FlowRun::of("more", "/", &[Click("#more".into()), Present("#lazy".into()), Shot])];
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages()).collect();
    let out = shot(app, &[("PAGES_ONLY", "1".to_string()), ("COVERAGE", "1".to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs))]).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap()).unwrap();
    assert!(said.iter().all(|p| p.get("step").is_none()), "both flows passed: {said:?}");
    let ran = roll_previews::coverage::from_browser(&std::fs::read_to_string(out.path().join("s.png.coverage.json")).unwrap());
    let of = |flow: &str| ran.iter().find(|r| r.flow == flow).cloned().unwrap_or_else(|| panic!("{flow}: {ran:?}"));
    assert!(of("home").whole && of("more").whole, "{ran:?}");
    let lines = |states: &str| [("src/main.ts".to_string(), format!("{}:{states}", roll_previews::coverage::digest(main_ts.as_bytes())))].into();
    assert_eq!(of("home").covered, roll_previews::coverage::Covered { sources: vec!["src/main.ts".into()], lines: lines("2m1.2m1.1r"), ..Default::default() });
    // src/lazy.ts's map carries no content: its lines aren't said.
    assert_eq!(of("more").covered, roll_previews::coverage::Covered { sources: vec!["src/lazy.ts".into(), "src/main.ts".into()], unmapped: vec!["/plain.js".into()], lines: lines("2r1.2m1.1r"), off: None });
}

/// src/worker.ts as the merge base has it: `answer` runs when the page asks, `never` never does.
const WORKER_TS: &str = "function answer(n) {\n  return n * 2;\n}\nfunction never() {\n  console.log(\"x\");\n}\nonmessage = (e) => postMessage(answer(e.data));\n";

/// A page whose "Go" starts a dedicated worker (`/worker.js`, its source `worker_js` and its map
/// `worker_map`, if any) and shows its answer; the page's own script maps to src/app.ts, content
/// and all.
fn worker_page(worker_js: &str, worker_map: Option<String>) -> axum::Router {
    let app_ts = "document.getElementById(\"go\").onclick = go;\n";
    let app_js = "document.getElementById(\"go\").onclick=()=>{const w=new Worker(\"/worker.js\");w.onmessage=(e)=>{document.getElementById(\"out\").textContent=\"got \"+e.data};w.postMessage(21)};\n//# sourceMappingURL=app.js.map\n";
    let app_map = json!({ "version": 3, "sources": ["webpack://shop/./src/app.ts"], "sourcesContent": [app_ts], "names": [], "mappings": "AAAA" }).to_string();
    let page = r#"<!doctype html><html><head><meta charset="utf-8"><title>Worker</title></head><body><button id="go">Go</button><p id="out"></p><script src="/app.js"></script></body></html>"#;
    let js = |body: String| ([(axum::http::header::CONTENT_TYPE, "text/javascript")], body);
    let worker_js = worker_js.to_string();
    let mut app = axum::Router::new()
        .route("/", axum::routing::get(move || async move { axum::response::Html(page) }))
        .route("/app.js", axum::routing::get(move || async move { js(app_js.into()) }))
        .route("/app.js.map", axum::routing::get(move || async move { app_map }))
        .route("/worker.js", axum::routing::get(move || async move { js(worker_js) }));
    if let Some(map) = worker_map {
        app = app.route("/worker.js.map", axum::routing::get(move || async move { map }));
    }
    app
}

/// `flows` replayed on `app` by main's flows' run (`$COVERAGE`): what it said each flow ran.
async fn covered(app: axum::Router, flows: &[(&str, Vec<FlowStep>)]) -> Vec<roll_previews::coverage::Ran> {
    let runs: Vec<roll_previews::flows::FlowRun> = flows.iter().map(|(name, steps)| roll_previews::flows::FlowRun::of(name, "/", steps)).collect();
    let pages: Vec<String> = runs.iter().flat_map(|f| f.pages()).collect();
    let out = shot(app, &[("PAGES_ONLY", "1".to_string()), ("COVERAGE", "1".to_string()), ("PAGES", serde_json::to_string(&pages).unwrap()), ("FLOWS", flows_env(&runs))]).await;
    let said: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(out.path().join("s.png.pages.json")).unwrap()).unwrap();
    assert!(said.iter().all(|p| p.get("step").is_none()), "every flow passed: {said:?}");
    roll_previews::coverage::from_browser(&std::fs::read_to_string(out.path().join("s.png.coverage.json")).unwrap())
}

/// A dedicated worker's coverage is taken in its own isolate from before its first line, and
/// folded into the flow that ran it by its script's map, as the page's are: its file's lines are
/// said for that flow (and not for the next, which started none, though roll's navigation took
/// the first one's page and worker away on the way), so a change inside a worker function no flow
/// ran keeps the run, and one inside a function a flow ran replays it (docs/previews.md, "Flows
/// picked by what a change's code reaches").
#[tokio::test(flavor = "multi_thread")]
async fn a_flows_coverage_says_the_lines_of_a_worker_it_started() {
    if !browser_or_skip() {
        return;
    }
    // Minified a line each: `answer`, `never`, then the handler.
    let worker_js = "function answer(n){return n*2}\nfunction never(){console.log(\"x\")}\nonmessage=(e)=>postMessage(answer(e.data));\n//# sourceMappingURL=worker.js.map\n";
    let worker_map = json!({ "version": 3, "sources": ["webpack://shop/./src/worker.ts"], "sourcesContent": [WORKER_TS], "names": [], "mappings": "AAAA,mBACE;AAEF,iBACE;AAEF" }).to_string();
    let ran = covered(worker_page(worker_js, Some(worker_map)), &[("work", vec![Click("#go".into()), Text("got 42".into()), Shot]), ("idle", vec![Shot])]).await;
    let of = |flow: &str| ran.iter().find(|r| r.flow == flow).unwrap_or_else(|| panic!("{flow}: {ran:?}"));
    assert!(of("work").whole && of("idle").whole, "{ran:?}");
    let lines = format!("{}:2r1.2m1.1r", roll_previews::coverage::digest(WORKER_TS.as_bytes()));
    assert_eq!(of("work").covered.lines.get("src/worker.ts"), Some(&lines), "{ran:?}");
    assert!(!of("idle").covered.sources.contains(&"src/worker.ts".to_string()), "{ran:?}");
    let work = &of("work").covered;
    let browser: Vec<_> = ["src/**"].iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
    let pick = |to: &str| {
        let shape = roll_previews::coverage::shape("src/worker.ts", WORKER_TS.as_bytes(), &[to.as_bytes()]).unwrap();
        roll_previews::coverage::pick(&[("work", Some(work))], &[work], Some(&[("src/worker.ts".to_string(), true)]), &browser, &[("src/worker.ts".to_string(), shape)].into())
    };
    assert_eq!(pick(&WORKER_TS.replace("\"x\"", "\"y\"")), Ok(()));
    assert!(pick(&WORKER_TS.replace("n * 2", "n * 3")).is_err());
}

/// Where a worker's coverage can't be taken soundly, the run's flows don't say what it ran: a
/// worker script with no map leaves every flow's lines unsaid, and a worker that ends between
/// two of roll's takes (it closed itself after answering: what it ran last was never taken) leaves
/// the flows no coverage at all, so they replay; each says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_roll_cant_cover_soundly_says_no_lines() {
    if !browser_or_skip() {
        return;
    }
    let go = || vec![Click("#go".into()), Text("got 42".into()), Wait(300), Shot];
    let unmapped = "onmessage=(e)=>postMessage(e.data*2);\n";
    let ran = covered(worker_page(unmapped, None), &[("work", go())]).await;
    assert_eq!(ran.len(), 1);
    assert!(ran[0].whole, "{ran:?}");
    use roll_previews::coverage::{Covered, Off};
    assert_eq!(ran[0].covered, Covered { sources: vec!["src/app.ts".into()], unmapped: vec!["/worker.js".into()], off: Some(Off::WorkerUnmapped), ..Default::default() });
    let closes = "onmessage=(e)=>{postMessage(e.data*2);close()};\n//# sourceMappingURL=worker.js.map\n";
    let map = json!({ "version": 3, "sources": ["webpack://shop/./src/worker.ts"], "names": [], "mappings": "AAAA" }).to_string();
    let ran = covered(worker_page(closes, Some(map)), &[("work", go())]).await;
    assert_eq!(ran.len(), 1);
    assert!(!ran[0].whole, "{ran:?}");
    assert_eq!(ran[0].covered, Covered { off: Some(Off::WorkerEnded), ..Default::default() });
}

/// Where roll's browser is a task of its own it comes in through roll's proxy as a visitor does
/// (docs/previews.md, "Checks on the fleet"): the run's key, from `$COOKIES_FILE`, is a cookie of
/// the preview's host that the gate sees on the page and on what the page asks for, that no
/// page's script reads, and whose file is gone once read. Real Chromium, against a gate that
/// serves the page only to the key.
#[tokio::test(flavor = "multi_thread")]
async fn the_runs_key_is_a_cookie_the_gate_sees_and_no_page_reads() {
    if !browser_or_skip() {
        return;
    }
    const KEY: &str = "roll_browser_pv_1=rpb_r1_0123456789abcdef";
    const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>In</title></head><body><h1>Inside</h1><p id="c"></p>
<script>document.cookie = "theme=dark"; fetch("/api").then((r) => r.text()).then((t) => { document.getElementById("c").textContent = "page reads [" + document.cookie + "] api says [" + t + "]"; });</script></body></html>"#;
    let has_key = |h: &axum::http::HeaderMap| h.get("cookie").and_then(|v| v.to_str().ok()).is_some_and(|c| c.split(';').any(|c| c.trim() == KEY));
    let app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(move |h: axum::http::HeaderMap| async move {
                if has_key(&h) { (axum::http::StatusCode::OK, axum::response::Html(PAGE)) } else { (axum::http::StatusCode::UNAUTHORIZED, axum::response::Html("<h1>Outside</h1>")) }
            }),
        )
        .route("/api", axum::routing::get(move |h: axum::http::HeaderMap| async move { if has_key(&h) { "with the key" } else { "without it" } }));
    // The file as roll's runtime writes it, for the host this run is given.
    let (name, value) = KEY.split_once('=').unwrap();
    let command = format!(r#"printf '[{{"name":"{name}","value":"{value}","url":"%s"}}]' "$URL" > /o/cookies.json; {}"#, roll_previews::runtime::SCREENSHOT_COMMAND);
    let out = run_in(app, roll_previews::runtime::SCREENSHOT_IMAGE, &command, ("ROLL_SHOT_JS", include_str!("../src/shot.js")), &[("COOKIES_FILE", "/o/cookies.json".to_string())]).await;
    let said = std::fs::read_to_string(out.path().join("s.png.json")).unwrap();
    let text = roll_previews::page_text(&said).unwrap_or_default();
    assert!(text.contains("Inside") && text.contains("page reads [theme=dark] api says [with the key]"), "the gate saw it on the page and its request, and the page's script didn't: {said}");
    assert!(!said.contains(value) && !out.path().join("cookies.json").exists(), "nothing of it in what the run said, and its file is gone");
}

//! Durable workflows over HTTP.
//!
//! An *app* (one deployment of the SDK) serves functions at a URL. Events start runs. A run is
//! executed by calling the app repeatedly; each call gets the memoised results of the steps so
//! far, re-runs the function, and reports what it reached next:
//!
//! ```text
//! request:  { function_id, run_id, attempt, event, events, steps: { <id>: {data} | {error} } }
//! response: { status: "done", output }
//!         | { status: "error", error, retriable }
//!         | { status: "steps", steps: [op…] }
//! op:       { op: "run", id, name?, data } | { op: "run", id, error, retriable? }
//!         | { op: "sleep", id, until | duration_ms }
//!         | { op: "wait_for_event", id, event, match?, if?, timeout_ms }
//!         | { op: "invoke", id, function, data, timeout_ms? }
//!         | { op: "send_event", id, events: [...] }
//! ```
//!
//! Each call is a message in the function's queue, so retries, leases, concurrency, throttling
//! and failover come from the delivery engine. One call per run is queued or in flight at a time.

use crate::dispatch::{Done, json_body};
use crate::engine::{KIND_APP, NewMessage, OWN_IDS, Once, QueueUpdate, Result, TaskError, Tasks, invalid, own_id};
use crate::expr;
use crate::ids::new_id;
use crate::model::*;
use crate::store::{self, Expect, RunQuery, Write};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::warn;

pub const EVENT_FINISHED: &str = "roll/function.finished";
pub const EVENT_FAILED: &str = "roll/function.failed";
pub const EVENT_CANCELED: &str = "roll/function.canceled";
pub const EVENT_INVOKED: &str = "roll/function.invoked";
const DAY: i64 = 86_400_000;
/// How the ids start of the schedules functions bring (`fn-<function>-<n>`): a sync makes and
/// deletes them, so nobody else takes one.
pub(crate) const FUNCTION_SCHEDULES: &str = "fn-";

#[derive(Default)]
pub struct Registry {
    pub apps: BTreeMap<String, App>,
    functions: HashMap<String, (String, FunctionDef)>,
    triggers: Vec<(String, String, Option<String>)>,
}

impl Registry {
    pub fn build(apps: Vec<App>) -> Self {
        let mut r = Registry::default();
        for app in apps {
            for f in &app.functions {
                r.functions.insert(f.id.clone(), (app.id.clone(), f.clone()));
                for t in &f.triggers {
                    if let Some(ev) = &t.event {
                        r.triggers.push((ev.clone(), f.id.clone(), t.if_.clone()));
                    }
                }
            }
            r.apps.insert(app.id.clone(), app);
        }
        r
    }

    pub fn function(&self, id: &str) -> Option<(&App, &FunctionDef)> {
        let (app, f) = self.functions.get(id)?;
        Some((self.apps.get(app)?, f))
    }

    pub fn functions(&self) -> impl Iterator<Item = (&App, &FunctionDef)> {
        self.apps.values().flat_map(|a| a.functions.iter().map(move |f| (a, f)))
    }

    /// Functions an event starts: exact names, or `prefix/*` patterns.
    fn matching(&self, name: &str) -> Vec<(String, Option<String>)> {
        self.triggers
            .iter()
            .filter(|(pat, _, _)| pat == name || pat.strip_suffix('*').is_some_and(|p| name.starts_with(p)) || pat == "*")
            .map(|(_, f, cond)| (f.clone(), cond.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EventIn {
    pub name: String,
    #[serde(default)]
    pub data: Value,
    /// Deduplication id: a repeat within 24h is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<Ms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Value>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SyncRequest {
    /// Without one, the address the app `id` was synced from.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    /// Without functions, they're fetched from `GET url`.
    #[serde(default)]
    pub functions: Option<Vec<FunctionDef>>,
    #[serde(default)]
    pub sdk: Option<String>,
    /// An app that's already here may move to `url` (`true`), or whoever asks is asked first
    /// (`false`). Left out, somebody signed in is asked, and a key or a token isn't.
    #[serde(default, rename = "move")]
    pub move_: Option<bool>,
}

/// An app of this id is at another address, and nobody said it moves.
#[derive(Debug)]
pub struct Elsewhere {
    pub id: String,
    /// Scheme and host, both.
    pub from: String,
    pub to: String,
    /// What the app at the new address no longer has: functions, and the schedules of any.
    pub functions: Vec<String>,
    pub schedules: Vec<GoneSchedule>,
}

#[derive(Debug, Serialize)]
pub struct GoneSchedule {
    pub function: String,
    pub cron: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
}

impl std::fmt::Display for Elsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is at {} today. To move it to {}, sync it again and say it moves (\"move\": true, or roll tasks sync --move)", self.id, self.from, self.to)
    }
}

/// The same address, whatever login or query goes with it.
fn same_address(a: &str, b: &str) -> bool {
    let at = |u: &str| reqwest::Url::parse(u).ok().map(|u| (u.scheme().to_string(), u.host_str().map(str::to_string), u.port_or_known_default(), u.path().trim_end_matches('/').to_string()));
    a == b || at(a).is_some_and(|x| at(b) == Some(x))
}

/// Scheme and host: a login, a path and a query can each be a key.
pub(crate) fn plain(url: &str) -> String {
    reqwest::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
}

/// What goes when `now` takes the place of `before`.
fn gone(before: &App, now: &[FunctionDef]) -> (Vec<String>, Vec<GoneSchedule>) {
    let crons = |f: &FunctionDef| f.triggers.iter().filter_map(|t| Some((t.cron.clone()?, t.tz.clone()))).collect::<Vec<_>>();
    let mut out = (Vec::new(), Vec::new());
    for f in &before.functions {
        let new = now.iter().find(|n| n.id == f.id);
        if new.is_none() {
            out.0.push(f.id.clone());
        }
        let kept = new.map(crons).unwrap_or_default();
        out.1.extend(crons(f).into_iter().filter(|c| !kept.contains(c)).map(|(cron, tz)| GoneSchedule { function: f.id.clone(), cron, tz }));
    }
    out
}

#[derive(Deserialize)]
struct Introspection {
    #[serde(alias = "app_id")]
    id: String,
    functions: Vec<FunctionDef>,
    #[serde(default)]
    sdk: Option<String>,
}

fn fn_queue(id: &str) -> String {
    format!("fn:{id}")
}

fn eval_key(src: &str, event: &Value) -> Result<String> {
    expr::parse(src).and_then(|e| e.key(&[("event", event)])).map_err(|e| TaskError::Invalid(format!("key {}: {e}", expr::quoted(src))))
}

/// Whether every key `def` makes of `event` can be made. Asked before the event takes anything (a place in a
/// batch, a debounce, a rate limit's token), so one that can't holds up none of the others.
async fn check_keys(def: &FunctionDef, event: &Value) -> Result<()> {
    let keys = [
        def.rate_limit.as_ref().and_then(|r| r.key.as_ref()),
        def.idempotency.as_ref(),
        def.singleton.as_ref().and_then(|s| s.key.as_ref()),
        def.debounce.as_ref().and_then(|d| d.key.as_ref()),
        def.batch.as_ref().and_then(|b| b.key.as_ref()),
        def.throttle.as_ref().and_then(|t| t.key.as_ref()),
    ];
    let mut turn = Turn::begins();
    for key in keys.into_iter().flatten().chain(def.concurrency.iter().filter_map(|c| c.key.as_ref())) {
        eval_key(key, event)?;
        turn.rest().await;
    }
    Ok(())
}

/// For a loop over as many functions, keys, runs or queues as somebody has: others get the thread whenever it went on
/// for a few milliseconds, however little each round takes.
pub(crate) struct Turn(std::time::Instant);

impl Turn {
    pub(crate) fn begins() -> Self {
        Turn(std::time::Instant::now())
    }

    pub(crate) async fn rest(&mut self) {
        if self.0.elapsed() > std::time::Duration::from_millis(5) {
            tokio::task::yield_now().await;
            *self = Self::begins();
        }
    }
}

fn validate_function(f: &FunctionDef) -> Result<()> {
    if f.id.is_empty() || f.id.len() > 128 || !f.id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return invalid(format!("function ids use letters, digits, - _ . (max 128): {:?}", f.id));
    }
    let check = |src: &Option<String>, what: &str| -> Result<()> {
        if let Some(s) = src {
            expr::parse(s).map_err(|e| TaskError::Invalid(format!("{}: {what} {}: {e}", f.id, expr::quoted(s))))?;
        }
        Ok(())
    };
    if let Some(b) = &f.backoff {
        b.validate().map_err(|e| TaskError::Invalid(format!("{}: {e}", f.id)))?;
    }
    for t in &f.triggers {
        match (&t.event, &t.cron) {
            (Some(_), None) => check(&t.if_, "trigger if")?,
            (None, Some(c)) => {
                crate::schedule::parse(c, t.tz.as_deref()).map_err(|e| TaskError::Invalid(format!("{}: {e}", f.id)))?;
            }
            _ => return invalid(format!("{}: each trigger needs an event or a cron", f.id)),
        }
    }
    for c in &f.concurrency {
        if c.limit == 0 {
            return invalid(format!("{}: concurrency limit must be positive", f.id));
        }
        check(&c.key, "concurrency key")?;
    }
    if f.concurrency.iter().filter(|c| c.key.is_none()).count() > 1 {
        return invalid(format!("{}: at most one concurrency limit without a key", f.id));
    }
    for r in [&f.rate_limit, &f.throttle].into_iter().flatten() {
        if r.limit == 0 || r.period_ms <= 0 {
            return invalid(format!("{}: limits need a positive limit and period", f.id));
        }
        check(&r.key, "key")?;
    }
    if let Some(d) = &f.debounce {
        if d.period_ms <= 0 {
            return invalid(format!("{}: debounce period must be positive", f.id));
        }
        check(&d.key, "debounce key")?;
    }
    if let Some(b) = &f.batch {
        if b.max_size == 0 || b.max_size > 1000 || b.timeout_ms <= 0 {
            return invalid(format!("{}: batch needs max_size 1–1000 and a positive timeout", f.id));
        }
        check(&b.key, "batch key")?;
    }
    check(&f.idempotency, "idempotency key")?;
    check(&f.priority, "priority")?;
    if let Some(s) = &f.singleton {
        check(&s.key, "singleton key")?;
    }
    for c in &f.cancel_on {
        check(&c.if_, "cancel_on if")?;
        if let Some(m) = &c.match_ {
            expr::parse_match_path(m).map_err(|e| TaskError::Invalid(format!("{}: cancel_on match: {e}", f.id)))?;
        }
    }
    Ok(())
}

impl Tasks {
    // --- apps and functions ---

    pub async fn apps(&self) -> Vec<App> {
        self.cache.read().unwrap().registry.apps.values().cloned().collect()
    }

    pub async fn sync_app(&self, req: SyncRequest) -> Result<App> {
        Ok(self.sync_app_as(req, false).await?.0)
    }

    /// Production and a copy of it say the same id, and only one of them is meant: somebody
    /// `signed_in` who brings an id at a new address is told where it is now ([`Elsewhere`]) unless
    /// they said it moves. No key's or token's sync (a deploy, CI, the SDK) is asked unless it says
    /// so itself: an app that moved says it did this way. With the host it was at, when it moved.
    pub(crate) async fn sync_app_as(&self, req: SyncRequest, signed_in: bool) -> Result<(App, Option<String>)> {
        for _ in 0..5 {
            if let Some(app) = self.sync_once(req.clone(), signed_in).await? {
                return Ok(app);
            }
        }
        Err(TaskError::Conflict(format!("app {} is moving; try again", req.id.unwrap_or_default())))
    }

    /// `None`: read again by its id, the app moved while it was asked for its functions. What was
    /// read is the old address's, so nothing was written.
    async fn sync_once(&self, req: SyncRequest, signed_in: bool) -> Result<Option<(App, Option<String>)>> {
        let by_id = req.url.is_none();
        let asks = req.move_.map_or(signed_in, |go| !go);
        let url = match (req.url, &req.id) {
            (Some(url), _) => url,
            (None, Some(id)) => store::get_doc::<App>(&*self.store, KIND_APP, id).await?.ok_or_else(|| TaskError::NotFound(format!("app {id}")))?.value.url,
            (None, None) => return invalid("give the app's url, or the id of one synced before"),
        };
        crate::engine::check_url(&url, self.config.block_private_urls)?;
        // Whoever syncs it again needn't know the rest of the address.
        let said = plain(&url);
        let (id, functions, sdk) = match req.functions {
            Some(f) => (req.id.ok_or_else(|| TaskError::Invalid("give the app id".into()))?, f, req.sdk),
            None => {
                let body = b"";
                let mut r = self.http.get(&url).timeout(std::time::Duration::from_secs(15)).header("roll-sync", "1");
                for (k, v) in self.sign_headers(&new_id("sync"), body) {
                    r = r.header(k, v);
                }
                let resp = r.send().await.map_err(|e| TaskError::Invalid(format!("couldn't reach {said}: {}", crate::dispatch::why(&e.without_url()))))?;
                if !resp.status().is_success() {
                    return invalid(format!("{said} answered {}", resp.status()));
                }
                let intro: Introspection =
                    resp.json().await.map_err(|e| TaskError::Invalid(format!("{said} didn't describe its functions: {}", e.without_url())))?;
                (req.id.unwrap_or(intro.id), intro.functions, intro.sdk.or(req.sdk))
            }
        };
        if id.is_empty() || id.len() > 128 || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
            return invalid(format!("app ids use letters, digits, - _ . : {id:?}"));
        }
        let mut seen = std::collections::HashSet::new();
        for f in &functions {
            validate_function(f)?;
            if !seen.insert(f.id.as_str()) {
                return invalid(format!("function {} is defined twice", f.id));
            }
        }
        let mut tries = 0;
        let (app, previous) = loop {
            let before = store::get_doc::<App>(&*self.store, KIND_APP, &id).await?;
            let expect = before.as_ref().map_or(Expect::Absent, |b| Expect::Version(b.version));
            let previous = before.map(|b| b.value);
            if by_id {
                match &previous {
                    None => return Err(TaskError::NotFound(format!("app {id}"))),
                    Some(p) if p.url != url => return Ok(None),
                    _ => {}
                }
            }
            if let Some(p) = previous.as_ref().filter(|p| asks && !same_address(&p.url, &url)) {
                let (functions, schedules) = gone(p, &functions);
                return Err(TaskError::Elsewhere(Box::new(Elsewhere { id, from: plain(&p.url), to: said, functions, schedules })));
            }
            let others: Vec<App> = store::list_docs(&*self.store, KIND_APP).await?;
            for other in others.iter().filter(|a| a.id != id) {
                if let Some(f) = other.functions.iter().find(|f| seen.contains(f.id.as_str())) {
                    return Err(TaskError::Conflict(format!("function {} belongs to app {}", f.id, other.id)));
                }
            }
            let now = now_ms();
            let mut by_hand = previous.as_ref().map(|p| p.by_hand.clone()).unwrap_or_default();
            by_hand.retain(|f, _| seen.contains(f.as_str()));
            let mut functions = functions.clone();
            for f in &mut functions {
                f.paused = by_hand.get(&f.id).copied().unwrap_or(f.paused);
            }
            let app = App {
                id: id.clone(),
                url: url.clone(),
                functions,
                sdk: sdk.clone(),
                synced_at: now,
                created_at: previous.as_ref().map(|a| a.created_at).unwrap_or(now),
                by_hand,
            };
            if store::put_doc(&*self.store, KIND_APP, &id, &app, expect).await? {
                break (app, previous);
            }
            tries += 1;
            if tries == 10 {
                return Err(TaskError::Conflict(format!("app {id} is changing; try again")));
            }
        };
        let from = previous.as_ref().filter(|p| !same_address(&p.url, &app.url)).map(|p| plain(&p.url));
        for f in &app.functions {
            self.apply_function_queue(f).await?;
        }
        self.refresh().await?;
        // Cron triggers become schedules; drop the ones that went away.
        let mut wanted = std::collections::HashSet::new();
        for f in &app.functions {
            for (i, t) in f.triggers.iter().enumerate() {
                if let Some(cron) = &t.cron {
                    let sid = format!("fn-{}-{i}", f.id);
                    self.upsert_schedule(&sid, cron, t.tz.clone(), ScheduleTarget::Function { function_id: f.id.clone() }).await?;
                    if f.paused {
                        self.pause_schedule(&sid, true).await?;
                    }
                    wanted.insert(sid);
                }
            }
        }
        if let Some(prev) = previous {
            for f in prev.functions {
                for i in 0..f.triggers.len() {
                    let sid = format!("fn-{}-{i}", f.id);
                    if !wanted.contains(&sid) {
                        let _ = self.delete_schedule(&sid).await;
                    }
                }
            }
        }
        Ok(Some((app, from)))
    }

    async fn apply_function_queue(&self, f: &FunctionDef) -> Result<()> {
        let parallelism = f.concurrency.iter().find(|c| c.key.is_none()).map(|c| c.limit).unwrap_or(0);
        let rate = f.throttle.as_ref().filter(|t| t.key.is_none()).map(|t| crate::engine::RateSpec(Rate { limit: t.limit, period_ms: t.period_ms }));
        self.put_queue(
            &fn_queue(&f.id),
            QueueUpdate {
                parallelism: Some(parallelism),
                rate: Some(rate),
                paused: Some(f.paused),
                retries: Some(Some(f.retries.unwrap_or(3).min(self.config.max_retries))),
                internal: true,
                ..Default::default()
            },
        )
        .await?;
        Ok(())
    }

    pub async fn delete_app(&self, id: &str) -> Result<()> {
        let Some(app) = store::get_doc::<App>(&*self.store, KIND_APP, id).await? else {
            return Err(TaskError::NotFound(format!("app {id}")));
        };
        for f in &app.value.functions {
            for i in 0..f.triggers.len() {
                let _ = self.delete_schedule(&format!("fn-{}-{i}", f.id)).await;
            }
            // Runs in progress are canceled with their queue.
            self.cancel_runs(&f.id, None, "app removed").await?;
            let _ = self.delete_queue(&fn_queue(&f.id), true).await;
        }
        self.store.doc_delete(KIND_APP, id).await?;
        self.refresh().await?;
        Ok(())
    }

    pub async fn set_function_paused(&self, function_id: &str, paused: bool) -> Result<FunctionDef> {
        let app_id = self
            .cache
            .read()
            .unwrap()
            .registry
            .function(function_id)
            .map(|(a, _)| a.id.clone())
            .ok_or_else(|| TaskError::NotFound(format!("function {function_id}")))?;
        for _ in 0..10 {
            let v = store::get_doc::<App>(&*self.store, KIND_APP, &app_id).await?.ok_or_else(|| TaskError::NotFound(format!("app {app_id}")))?;
            let mut app = v.value;
            let Some(f) = app.functions.iter_mut().find(|f| f.id == function_id) else {
                return Err(TaskError::NotFound(format!("function {function_id}")));
            };
            f.paused = paused;
            let f = f.clone();
            app.by_hand.insert(f.id.clone(), paused);
            if store::put_doc(&*self.store, KIND_APP, &app_id, &app, Expect::Version(v.version)).await? {
                self.apply_function_queue(&f).await?;
                for (i, t) in f.triggers.iter().enumerate() {
                    if t.cron.is_some() {
                        let _ = self.pause_schedule(&format!("fn-{}-{i}", f.id), paused).await;
                    }
                }
                self.refresh().await?;
                return Ok(f);
            }
        }
        Err(TaskError::Conflict(format!("function {function_id} is changing; try again")))
    }

    /// The function a run goes on in: its own app's. Another app that has taken the name since gets
    /// nothing of the run.
    fn def_of(&self, run: &Run) -> Option<(App, FunctionDef)> {
        self.function_def(&run.function_id).filter(|(app, _)| app.id == run.app_id)
    }

    fn function_def(&self, id: &str) -> Option<(App, FunctionDef)> {
        self.cache.read().unwrap().registry.function(id).map(|(a, f)| (a.clone(), f.clone()))
    }

    // --- events ---

    pub async fn send_events(&self, events: Vec<EventIn>) -> Result<Vec<String>> {
        if events.len() > 1000 {
            return invalid("at most 1000 events per call");
        }
        let mut ids = Vec::with_capacity(events.len());
        for e in events {
            ids.push(self.send_event(e).await?);
        }
        Ok(ids)
    }

    async fn store_event(&self, e: EventIn) -> Result<(Event, bool)> {
        if e.name.is_empty() || e.name.len() > 256 {
            return invalid("event names are 1–256 characters");
        }
        let size = serde_json::to_vec(&e.data).map(|b| b.len()).unwrap_or(0);
        if size > self.config.max_body_bytes {
            return Err(TaskError::TooLarge(format!("event data is {size} bytes; the limit is {}", self.config.max_body_bytes)));
        }
        let now = now_ms();
        let id = new_id("evt");
        let key = e.id.as_ref().map(|d| Once::Event.key(d));
        let ev = Event {
            id: id.clone(),
            name: e.name,
            dedup_id: e.id,
            data: e.data,
            user: e.user,
            ts: e.ts.unwrap_or(now),
            runs: vec![],
            expires_at: Some(now + self.config.retention_ms),
            undispatched: true,
        };
        // The claim and the event land together: a claim never names an event that was lost.
        let mut writes = vec![Write::Event(ev.clone())];
        if let Some(k) = &key {
            writes.insert(0, Write::claim(k.clone(), json!(id), Some(now + DAY)));
        }
        if !self.store.write_all(&writes).await? {
            let k = key.ok_or_else(|| TaskError::Internal(anyhow::anyhow!("a new event id was taken")))?;
            let existing = self.store.kv_get(&k).await?.and_then(|v| v.value.as_str().map(String::from)).unwrap_or_default();
            if let Some(ev) = self.store.event_get(&existing).await? {
                return Ok((ev, false));
            }
            return Ok((Event { id: existing, runs: vec![], expires_at: None, undispatched: false, ..ev }, false));
        }
        self.count(|u| {
            u.events += 1;
            u.bytes_in += size as u64;
        });
        Ok((ev, true))
    }

    async fn send_event(&self, e: EventIn) -> Result<String> {
        let (mut ev, fresh) = self.store_event(e).await?;
        // A retry of an event whose dispatch never finished (its node died) runs it now; one
        // whose dispatch is under way here leaves it to that.
        if !fresh && !(ev.undispatched && !self.is_dispatching(&ev.id)) {
            return Ok(ev.id);
        }
        let _dispatching = Dispatching::start(self, &ev.id);
        let json = ev.json();
        self.resolve_waits(&ev, &json).await?;
        let matching = self.cache.read().unwrap().registry.matching(&ev.name);
        let mut runs = Vec::new();
        let mut turn = Turn::begins();
        for (fid, cond) in matching {
            turn.rest().await;
            if let Some(cond) = cond {
                match expr::parse(&cond).and_then(|c| c.test(&[("event", &json)])) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        warn!(function = fid, error = e, "bad trigger condition");
                        continue;
                    }
                }
            }
            // Functions that handle failures don't trigger on their own failures.
            if ev.name == EVENT_FAILED && json["data"]["function_id"] == json!(fid) {
                continue;
            }
            match self.trigger(&fid, &ev, &json).await {
                Ok(Some(run)) => runs.push(run),
                Ok(None) => {}
                Err(e) => warn!(function = fid, error = %e, "trigger failed"),
            }
        }
        let recorded = !runs.is_empty();
        ev.runs.extend(runs);
        ev.undispatched = false;
        if recorded {
            self.store.event_put(&ev).await?;
        } else {
            // Only the "dispatched" mark: losing it means a retry dispatches again.
            store::relaxed(self.store.event_put(&ev)).await?;
        }
        Ok(ev.id)
    }

    fn is_dispatching(&self, event_id: &str) -> bool {
        self.dispatching.lock().unwrap().contains(event_id)
    }

    pub async fn event(&self, id: &str) -> Result<Event> {
        self.store.event_get(id).await?.ok_or_else(|| TaskError::NotFound(format!("event {id}")))
    }

    /// Run a function directly (API, schedules, `step.invoke` from outside).
    pub async fn invoke_function(&self, function_id: &str, event: EventIn) -> Result<String> {
        let (app, def) = self.function_def(function_id).ok_or_else(|| TaskError::NotFound(format!("function {function_id}")))?;
        let asked = event.clone();
        let (mut ev, fresh) = self.store_event(event).await?;
        if !fresh {
            // What was kept under this id may be anybody's: it's this function's start asked for
            // again, or nothing of it is told or run.
            let used = || TaskError::Conflict(format!("the id {:?} was used before, for something else", asked.id.as_deref().unwrap_or_default()));
            if ev.name != asked.name {
                return Err(used());
            }
            if let Some(id) = ev.runs.first() {
                return match self.store.run_get(id).await? {
                    Some(run) if run.function_id == function_id => Ok(run.id),
                    _ => Err(used()),
                };
            }
            // No run yet, so it isn't known which function it was for: this one gets only its own data.
            if ev.data != asked.data || ev.user != asked.user {
                return Err(used());
            }
            if self.is_dispatching(&ev.id) {
                return Err(TaskError::Conflict(format!("event {} is starting its run; try again", ev.id)));
            }
        }
        let _dispatching = Dispatching::start(self, &ev.id);
        let json = ev.json();
        // The run and the event naming it land together.
        let run_id = new_id("run");
        ev.runs = vec![run_id.clone()];
        ev.undispatched = false;
        let opts = StartOpts { run_id: Some(run_id), extra: vec![Write::Event(ev)], ..Default::default() };
        let run = self.start_run(&app, &def, vec![json], opts).await?;
        Ok(run.id)
    }

    // --- triggering ---

    async fn trigger(&self, fid: &str, ev: &Event, json: &Value) -> Result<Option<String>> {
        let Some((app, def)) = self.function_def(fid) else { return Ok(None) };
        if def.paused {
            return Ok(None);
        }
        check_keys(&def, json).await?;
        if let Some(rl) = &def.rate_limit {
            let key = match &rl.key {
                Some(k) => eval_key(k, json)?,
                None => String::new(),
            };
            let wait = crate::flow::take(self, &format!("rl:{fid}:{key}"), Rate { limit: rl.limit, period_ms: rl.period_ms }).await?;
            if wait > 0 {
                return Ok(None);
            }
        }
        let mut claims = Vec::new();
        if let Some(src) = &def.idempotency {
            let key = format!("idem:{fid}:{}", eval_key(src, json)?);
            if self.store.kv_get(&key).await?.is_some() {
                return Ok(None);
            }
            claims.push(Write::claim(key, json!(ev.id), Some(now_ms() + DAY)));
        }
        if let Some(d) = &def.debounce {
            return self.debounce(&app, &def, d, json, claims).await;
        }
        if let Some(b) = &def.batch {
            return self.batch(&app, &def, b, ev, json, claims).await;
        }
        let run = self.start_run_with(&app, &def, vec![json.clone()], StartOpts { extra: claims, ..Default::default() }).await?;
        Ok(run.map(|r| r.id))
    }

    /// Whether any of `claims` (written as a group that failed) is held by someone else.
    async fn claimed(&self, claims: &[Write]) -> Result<bool> {
        for c in claims {
            if let Write::Kv { key, .. } = c
                && self.store.kv_get(key).await?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn debounce(&self, app: &App, def: &FunctionDef, d: &Debounce, json: &Value, claims: Vec<Write>) -> Result<Option<String>> {
        let key = format!(
            "debounce:{}:{}",
            def.id,
            match &d.key {
                Some(k) => eval_key(k, json)?,
                None => String::new(),
            }
        );
        let ttl = d.period_ms + d.timeout_ms.unwrap_or(d.period_ms * 10) + 60_000;
        for _ in 0..50 {
            let now = now_ms();
            match self.store.kv_get(&key).await? {
                Some(v) if v.value.get("pending").is_some() => {
                    if v.value["pending"].as_i64().unwrap_or(0) < now - 10_000 {
                        self.store.kv_delete(&key, Expect::Version(v.version)).await?;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Some(v) => {
                    let run_id = v.value["run_id"].as_str().unwrap_or_default().to_string();
                    let msg_id = v.value["msg_id"].as_str().unwrap_or_default().to_string();
                    let first_at = v.value["first_at"].as_i64().unwrap_or(now);
                    if self.redebounce(&run_id, &msg_id, json, now + d.period_ms, first_at + d.timeout_ms.unwrap_or(i64::MAX / 4)).await? {
                        // Losing these only lets a retry push the same run out again.
                        if !claims.is_empty() {
                            self.store.write_all(&claims).await?;
                        }
                        return Ok(Some(run_id));
                    }
                    self.store.kv_delete(&key, Expect::Version(v.version)).await?;
                }
                None => {
                    if !self.store.kv_put(&key, &json!({ "pending": now }), Expect::Absent, Some(now + ttl)).await? {
                        continue;
                    }
                    let v = self.store.kv_get(&key).await?.map(|v| v.version).unwrap_or(0);
                    let opts = StartOpts { delay_ms: d.period_ms, extra: claims.clone(), ..Default::default() };
                    let Some(run) = self.start_run_with(app, def, vec![json.clone()], opts).await? else {
                        self.store.kv_delete(&key, Expect::Version(v)).await?;
                        return Ok(None);
                    };
                    self.store
                        .kv_put(&key, &json!({ "run_id": run.id, "msg_id": run.invocation, "first_at": now }), Expect::Version(v), Some(now + ttl))
                        .await?;
                    return Ok(Some(run.id));
                }
            }
        }
        Err(TaskError::Conflict("debounce is contended; try again".into()))
    }

    /// Replace a debounced run's event and push its start out. False if it already started.
    async fn redebounce(&self, run_id: &str, msg_id: &str, json: &Value, due: Ms, latest: Ms) -> Result<bool> {
        for _ in 0..10 {
            let Some(mut m) = self.store.msg_get(msg_id).await? else { return Ok(false) };
            if m.state != MsgState::Pending || m.attempts > 0 {
                return Ok(false);
            }
            let Some(mut run) = self.store.run_get(run_id).await? else { return Ok(false) };
            if run.status != RunStatus::Queued {
                return Ok(false);
            }
            let rv = run.version;
            run.events = vec![json.clone()];
            if !self.store.run_put(&run, Expect::Version(rv)).await? {
                continue;
            }
            let mv = m.version;
            m.due_at = due.min(latest);
            if self.store.msg_update(&m, mv).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn batch(&self, app: &App, def: &FunctionDef, b: &Batch, ev: &Event, json: &Value, claims: Vec<Write>) -> Result<Option<String>> {
        let key = format!(
            "batch:{}:{}",
            def.id,
            match &b.key {
                Some(k) => eval_key(k, json)?,
                None => String::new(),
            }
        );
        if b.max_size == 1 {
            let opts = StartOpts { extra: claims, ..Default::default() };
            return Ok(self.start_run_with(app, def, vec![json.clone()], opts).await?.map(|r| r.id));
        }
        for _ in 0..50 {
            let now = now_ms();
            match self.store.kv_get(&key).await? {
                None => {
                    let batch_id = crate::ids::ulid();
                    let doc = json!({ "id": batch_id, "events": [ev.id], "first_at": now });
                    // The batch and its flush land together: a batch never waits for a flush
                    // that was lost.
                    let flush = self
                        .prepare(NewMessage::internal(Target::Flush { function_id: def.id.clone(), key: format!("{key}#{batch_id}") }, now + b.timeout_ms))
                        .await?;
                    let mut writes = vec![Write::claim(key.clone(), doc, Some(now + b.timeout_ms + DAY)), Write::Msg { message: flush.clone(), body: vec![] }];
                    writes.extend(claims.iter().cloned());
                    if self.store.write_all(&writes).await? {
                        self.nudge_lane(&flush.lane, flush.due_at);
                        return Ok(None);
                    }
                    if self.claimed(&claims).await? {
                        return Ok(None);
                    }
                }
                Some(v) => {
                    let mut doc = v.value.clone();
                    let mut ids: Vec<String> = serde_json::from_value(doc["events"].clone()).unwrap_or_default();
                    ids.push(ev.id.clone());
                    if ids.len() >= b.max_size as usize {
                        // The batch is taken and its run started in one write.
                        let events = self.load_events(&ids).await?;
                        let mut extra = vec![Write::KvDelete { key: key.clone(), expect: Expect::Version(v.version) }];
                        extra.extend(claims.iter().cloned());
                        if let Some(run) = self.start_run_with(app, def, events, StartOpts { extra, ..Default::default() }).await? {
                            return Ok(Some(run.id));
                        }
                    } else {
                        doc["events"] = json!(ids);
                        let mut writes = vec![Write::Kv { key: key.clone(), value: doc, expect: Expect::Version(v.version), expires_at: Some(now + b.timeout_ms + DAY) }];
                        writes.extend(claims.iter().cloned());
                        if self.store.write_all(&writes).await? {
                            return Ok(None);
                        }
                    }
                    if self.claimed(&claims).await? {
                        return Ok(None);
                    }
                }
            }
        }
        Err(TaskError::Conflict("batch is contended; try again".into()))
    }

    async fn load_events(&self, ids: &[String]) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(e) = self.store.event_get(id).await? {
                out.push(e.json());
            }
        }
        Ok(out)
    }

    // --- runs ---

    async fn start_run(&self, app: &App, def: &FunctionDef, events: Vec<Value>, opts: StartOpts) -> Result<Run> {
        let id = opts.run_id.clone();
        match self.start_run_with(app, def, events, opts).await? {
            Some(run) => Ok(run),
            None => Err(TaskError::Conflict(format!("run {} couldn't start", id.unwrap_or_default()))),
        }
    }

    /// Start a run: its invocation, the run, its cancel waits and timeout timers, and `extra`
    /// (claims, the event naming it, a batch taken) become durable in one write. The run that
    /// already has this id if there is one; `None` if one of `extra`'s conditions failed.
    async fn start_run_with(&self, app: &App, def: &FunctionDef, events: Vec<Value>, opts: StartOpts) -> Result<Option<Run>> {
        let now = now_ms();
        let first = events.first().cloned().unwrap_or(Value::Null);
        let mut run = Run {
            id: opts.run_id.unwrap_or_else(|| new_id("run")),
            function_id: def.id.clone(),
            app_id: app.id.clone(),
            status: RunStatus::Queued,
            events,
            output: None,
            error: None,
            created_at: now,
            started_at: None,
            ended_at: None,
            invocation: None,
            dirty: false,
            pending: vec![],
            step_attempts: BTreeMap::new(),
            parent: opts.parent,
            keys: BTreeMap::new(),
            invocations: 0,
            version: 0,
            expires_at: None,
            followups: false,
            stopped: None,
            retry_of: opts.retry_of,
            goes_on: opts.goes_on,
            invoked: opts.invoked,
            replaced_by: None,
        };
        let mut extra = opts.extra;

        // Before the singleton, which may end the run that's going on: nothing would take its place if one of
        // these keys can't be made.
        let mut flows = Vec::new();
        let mut turn = Turn::begins();
        for c in def.concurrency.iter().filter(|c| c.key.is_some()) {
            turn.rest().await;
            let k = eval_key(c.key.as_deref().unwrap(), &first)?;
            flows.push(Flow { key: format!("fn:{}:c:{}:{k}", def.id, c.key.as_deref().unwrap()), parallelism: Some(c.limit), rate: None });
        }
        if let Some(t) = def.throttle.as_ref().filter(|t| t.key.is_some()) {
            let k = eval_key(t.key.as_deref().unwrap(), &first)?;
            flows.push(Flow { key: format!("fn:{}:t:{k}", def.id), parallelism: None, rate: Some(Rate { limit: t.limit, period_ms: t.period_ms }) });
        }

        if let Some(s) = &def.singleton {
            let key = format!(
                "singleton:{}:{}",
                def.id,
                match &s.key {
                    Some(k) => eval_key(k, &first)?,
                    None => String::new(),
                }
            );
            for _ in 0..20 {
                match self.store.kv_get(&key).await? {
                    Some(v) => {
                        let holder = v.value.as_str().unwrap_or_default().to_string();
                        let alive = self.store.run_get(&holder).await?.is_some_and(|r| !r.status.is_final());
                        // What goes on never takes the place of one that's running: that one is newer.
                        if alive && (s.mode == SingletonMode::Skip || opts.goes_on) {
                            // Somebody asked for this one: they hear it, instead of a run that never was.
                            if run.retry_of.is_some() {
                                return Err(TaskError::Conflict(format!("{} runs one at a time, and {holder} is running", def.id)));
                            }
                            run.status = RunStatus::Canceled;
                            run.error = Some(json!({ "name": "Skipped", "message": "a run is already in progress" }));
                            run.ended_at = Some(now);
                            run.expires_at = Some(now + self.config.retention_ms);
                            let mut writes = vec![Write::NewRun(run.clone())];
                            writes.extend(extra.iter().cloned());
                            if !self.store.write_all(&writes).await? {
                                return self.store.run_get(&run.id).await.map_err(Into::into);
                            }
                            return Ok(Some(run));
                        }
                        if alive {
                            let _ = self.cancel_run(&holder, "replaced by a newer run").await;
                        }
                        if opts.goes_on {
                            extra.push(Write::Kv { key: key.clone(), value: json!(run.id), expect: Expect::Version(v.version), expires_at: None });
                            break;
                        }
                        if self.store.kv_put(&key, &json!(run.id), Expect::Version(v.version), None).await? {
                            break;
                        }
                    }
                    // Taken with the run, in one write: two who press at once can't hold it for a
                    // run that never starts.
                    None if opts.goes_on => {
                        extra.push(Write::claim(&key, json!(run.id), None));
                        break;
                    }
                    None => {
                        if self.store.kv_put(&key, &json!(run.id), Expect::Absent, None).await? {
                            break;
                        }
                    }
                }
            }
            run.keys.insert("singleton".into(), key);
        }

        let mut due = now + opts.delay_ms;
        if let Some(p) = &def.priority {
            let v = expr::parse(p).ok().and_then(|p| p.eval(&[("event", &first)]).ok()?.as_f64());
            due -= (v.unwrap_or(0.0) as i64).clamp(-600, 600) * 1000;
        }

        let inv = self.prepare(self.invocation(&run, def, due, flows.clone())).await?;
        run.invocation = Some(inv.id.clone());
        run.keys.insert("flows".into(), serde_json::to_string(&flows).unwrap_or_default());
        let mut writes = vec![Write::Msg { message: inv.clone(), body: vec![] }, Write::NewRun(run.clone())];
        let mut wake = vec![inv];

        for (i, c) in def.cancel_on.iter().enumerate() {
            let key = c.match_.as_ref().and_then(|m| match_key(m, &first));
            let w = Wait {
                id: format!("{}:cancel:{i}", run.id),
                event: c.event.clone(),
                key: key.clone(),
                kind: WaitKind::Cancel,
                run_id: run.id.clone(),
                step_id: None,
                if_: c.if_.clone(),
                origin: first.clone(),
                expires_at: now + c.timeout_ms.unwrap_or(366 * DAY),
            };
            if let Some(m) = &c.match_ {
                self.add_wait_path(&c.event, m).await?;
            }
            writes.push(Write::Wait(w));
        }
        if let Some(t) = &def.timeouts {
            for (ms, kind) in [(t.start_ms, TimerKind::StartTimeout), (t.finish_ms, TimerKind::FinishTimeout)] {
                if let Some(ms) = ms {
                    let (claim, m) = self.timer_writes(&run.id, "", kind, now + ms).await?;
                    writes.extend([claim, Write::Msg { message: m.clone(), body: vec![] }]);
                    wake.push(m);
                }
            }
        }
        writes.extend(extra);
        if !self.store.write_all(&writes).await? {
            return self.store.run_get(&run.id).await.map_err(Into::into);
        }
        run.version = 1;
        self.count(|u| u.runs += 1);
        for m in &wake {
            self.nudge_lane(&m.lane, m.due_at);
        }
        Ok(Some(run))
    }

    fn invocation(&self, run: &Run, def: &FunctionDef, due: Ms, flows: Vec<Flow>) -> NewMessage {
        NewMessage {
            queue: Some(fn_queue(&def.id)),
            retries: def.retries.unwrap_or(3).min(self.config.max_retries),
            backoff: def.backoff.clone().unwrap_or_else(|| self.config.backoff.clone()),
            timeout_ms: self.config.run_timeout_ms,
            flows,
            run_id: Some(run.id.clone()),
            ..NewMessage::internal(Target::Run { run_id: run.id.clone() }, due)
        }
    }

    async fn new_invocation(&self, run: &Run, def: &FunctionDef, due: Ms, flows: Vec<Flow>) -> Result<Message> {
        self.enqueue(self.invocation(run, def, due, flows), b"").await
    }

    /// A timer's claim and its message: written together, so a claimed timer always fires.
    async fn timer_writes(&self, run_id: &str, step_id: &str, kind: TimerKind, at: Ms) -> Result<(Write, Message)> {
        let key = format!("timer:{run_id}:{step_id}:{kind:?}");
        let m = self
            .prepare(NewMessage {
                run_id: Some(run_id.into()),
                ..NewMessage::internal(Target::Timer { run_id: run_id.into(), step_id: step_id.into(), kind }, at)
            })
            .await?;
        Ok((Write::claim(key, json!(at), Some(at + DAY)), m))
    }

    /// One timer per run, step and kind. Its key and its message are one write, so a worker
    /// that dies setting it leaves both or neither: never a key with no timer behind it, which
    /// would leave the run waiting forever (the delivery that redoes this sets it then).
    async fn timer(&self, run_id: &str, step_id: &str, kind: TimerKind, at: Ms) -> Result<()> {
        let (claim, m) = self.timer_writes(run_id, step_id, kind, at).await?;
        // Taken: this timer is set already (its message with it).
        if self.store.write_all(&[claim, Write::Msg { message: m.clone(), body: vec![] }]).await? {
            self.nudge_lane(&m.lane, m.due_at);
        }
        Ok(())
    }

    async fn add_wait_path(&self, event: &str, path: &str) -> Result<()> {
        let key = format!("waitpaths:{event}");
        let path = path.trim().trim_start_matches("event.").to_string();
        for _ in 0..20 {
            let (mut paths, expect) = match self.store.kv_get(&key).await? {
                Some(v) => (serde_json::from_value::<Vec<String>>(v.value).unwrap_or_default(), Expect::Version(v.version)),
                None => (vec![], Expect::Absent),
            };
            if paths.contains(&path) {
                return Ok(());
            }
            paths.push(path.clone());
            if self.store.kv_put(&key, &json!(paths), expect, None).await? {
                return Ok(());
            }
        }
        Err(TaskError::Conflict("wait paths are contended".into()))
    }

    async fn resolve_waits(&self, ev: &Event, json: &Value) -> Result<()> {
        let mut candidates = self.store.waits(&ev.name, None).await?;
        if let Some(v) = self.store.kv_get(&format!("waitpaths:{}", ev.name)).await? {
            for path in serde_json::from_value::<Vec<String>>(v.value).unwrap_or_default() {
                if let Some(key) = match_key(&path, json) {
                    candidates.extend(self.store.waits(&ev.name, Some(&key)).await?);
                }
            }
        }
        let mut turn = Turn::begins();
        for w in candidates {
            turn.rest().await;
            if let Some(cond) = &w.if_ {
                match expr::parse(cond).and_then(|c| c.test(&[("event", &w.origin), ("async", json)])) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        warn!(run = w.run_id, error = e, "bad condition of a wait");
                        continue;
                    }
                }
            }
            match w.kind {
                WaitKind::Step => {
                    if let Some(step) = &w.step_id {
                        self.resume(&w.run_id, step, Some(json.clone()), None).await?;
                    }
                }
                WaitKind::Cancel => {
                    let _ = self.cancel_run(&w.run_id, &format!("canceled by event {}", ev.name)).await;
                }
            }
            self.store.wait_delete(&w).await?;
        }
        Ok(())
    }

    /// Resolve a step the run is blocked on and invoke the run again.
    pub(crate) async fn resume(&self, run_id: &str, step_id: &str, data: Option<Value>, error: Option<Value>) -> Result<bool> {
        let Some(run) = self.store.run_get(run_id).await? else { return Ok(false) };
        let Some(op) = run.pending.iter().find(|p| p.step_id == step_id).cloned() else { return Ok(false) };
        // First resolver wins (event vs timeout).
        let claim = format!("resolved:{run_id}:{step_id}");
        let data = if error.is_some() { None } else { Some(data.unwrap_or(Value::Null)) };
        let step = Step { run_id: run_id.into(), id: step_id.into(), name: None, op: op.op.clone(), data, error, at: now_ms(), attempts: 1, kept: false };
        // The claim and the step land together: a resolved claim always has its step.
        let writes = [Write::claim(claim, json!(true), Some(now_ms() + self.config.retention_ms)), Write::Step(step)];
        if !self.store.write_all(&writes).await? {
            let memo = self.store.steps(run_id).await?;
            if !memo.iter().any(|s| s.id == step_id) {
                return Ok(false);
            }
        } else {
            self.count(|u| u.steps += 1);
        }
        if op.op == "wait_for_event"
            && let Some(event) = &op.target
        {
            let _ = self
                .store
                .wait_delete(&Wait {
                    id: format!("{run_id}:{step_id}"),
                    event: event.clone(),
                    key: op.key.clone(),
                    kind: WaitKind::Step,
                    run_id: run_id.into(),
                    step_id: None,
                    if_: None,
                    origin: Value::Null,
                    expires_at: 0,
                })
                .await;
        }
        self.mutate_run(run_id, |run| run.pending.retain(|p| p.step_id != step_id)).await?;
        Ok(true)
    }

    /// What an invoked run ended with, to the step that waits for it.
    async fn hand_over(&self, ended: &Run, parent: &str, step: &str) -> Result<bool> {
        match ended.status {
            RunStatus::Completed => self.resume(parent, step, Some(ended.output.clone().unwrap_or(Value::Null)), None).await,
            _ => self.resume(parent, step, None, Some(ended.error.clone().unwrap_or(json!({ "name": "InvokeFailed" })))).await,
        }
    }

    /// Apply a change to a run and make sure it's invoked if needed.
    async fn mutate_run(&self, run_id: &str, f: impl Fn(&mut Run)) -> Result<Option<Run>> {
        let mut pre: Option<Message> = None;
        for _ in 0..20 {
            let Some(mut run) = self.store.run_get(run_id).await? else { return Ok(None) };
            if run.status.is_final() {
                break;
            }
            let v = run.version;
            f(&mut run);
            if run.invocation.is_some() {
                run.dirty = true;
            } else {
                if pre.is_none() {
                    let def = self.def_of(&run).map(|(_, d)| d).unwrap_or_default();
                    let flows: Vec<Flow> = run.keys.get("flows").and_then(|f| serde_json::from_str(f).ok()).unwrap_or_default();
                    pre = Some(self.new_invocation(&run, &FunctionDef { id: run.function_id.clone(), ..def }, now_ms(), flows).await?);
                }
                run.invocation = pre.as_ref().map(|m| m.id.clone());
                run.dirty = false;
                run.status = RunStatus::Running;
            }
            if self.store.run_put(&run, Expect::Version(v)).await? {
                run.version = v + 1;
                if let Some(m) = pre
                    && run.invocation.as_deref() != Some(m.id.as_str())
                {
                    let _ = self.cancel(&m.id, "not needed").await;
                }
                return Ok(Some(run));
            }
        }
        if let Some(m) = pre {
            let _ = self.cancel(&m.id, "not needed").await;
        }
        Ok(None)
    }

    pub async fn run(&self, id: &str) -> Result<Run> {
        self.store.run_get(id).await?.ok_or_else(|| TaskError::NotFound(format!("run {id}")))
    }

    pub async fn runs(&self, q: &RunQuery) -> Result<store::Page<Run>> {
        Ok(self.store.run_list(q).await?)
    }

    pub async fn run_steps(&self, id: &str) -> Result<Vec<Step>> {
        Ok(self.store.steps(id).await?)
    }

    /// Wait for a run to finish (up to `timeout_ms`).
    pub async fn wait_run(&self, id: &str, timeout_ms: i64) -> Result<Run> {
        let deadline = now_ms() + timeout_ms.clamp(0, 300_000);
        let mut delay = 10;
        loop {
            let run = self.run(id).await?;
            if run.status.is_final() || now_ms() >= deadline {
                return Ok(run);
            }
            self.check_waiting()?;
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            delay = (delay * 2).min(250);
        }
    }

    pub async fn cancel_run(&self, id: &str, reason: &str) -> Result<Run> {
        let run = self.run(id).await?;
        if run.status.is_final() {
            let run = self.follow_up(run).await?;
            return Err(TaskError::Conflict(format!("run {id} is already {}", run.status.as_str())));
        }
        let error = json!({ "name": "RunCanceled", "message": reason });
        let run = self.end_run(id, RunStatus::Canceled, None, Some(error)).await?;
        Ok(run)
    }

    /// Cancel unfinished runs of a function, optionally only those whose event matches `if`.
    pub async fn cancel_runs(&self, function_id: &str, cond: Option<&str>, reason: &str) -> Result<usize> {
        let cond = cond.map(expr::parse).transpose().map_err(TaskError::Invalid)?;
        let mut q = RunQuery { function_id: Some(function_id.into()), limit: 500, ..Default::default() };
        let mut n = 0;
        let mut turn = Turn::begins();
        loop {
            let page = self.store.run_list(&q).await?;
            for r in page.items.iter().filter(|r| !r.status.is_final()) {
                turn.rest().await;
                if let Some(c) = &cond {
                    match c.test(&[("event", r.events.first().unwrap_or(&Value::Null))]) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(e) => {
                            warn!(run = r.id, error = e, "the condition can't be asked of this run");
                            continue;
                        }
                    }
                }
                if self.cancel_run(&r.id, reason).await.is_ok() {
                    n += 1;
                }
            }
            match page.cursor {
                Some(c) => q.cursor = Some(c),
                None => return Ok(n),
            }
        }
    }

    /// Start a new run with the same events, from the beginning.
    pub async fn rerun(&self, id: &str) -> Result<Run> {
        let old = self.run(id).await?;
        self.replace(old, new_id("run"), StartOpts::default(), vec![]).await
    }

    /// Go on from where a failed or canceled run stopped: a new run with the same events and
    /// what the old one finished, so nothing that was done is done twice. The step it failed at
    /// is tried again, and the runs it had invoked go on the same way. A run goes on once: the old
    /// one names the run that took its place.
    pub async fn retry_run(&self, id: &str) -> Result<Run> {
        let old = self.run(id).await?;
        let left = self.left_off(&old).await?;
        for child in left.1.values() {
            let Some(child) = self.latest(child).await? else { continue };
            match child.status {
                RunStatus::Completed => {}
                RunStatus::Failed | RunStatus::Canceled => self.has_answered(&child).await?,
                _ => return Err(TaskError::Conflict(format!("run {id} had started {} ({}), which is still running. Go on once that one has ended", child.id, child.function_id))),
            }
        }
        self.go_on(old, new_id("run"), None, left).await
    }

    async fn go_on(&self, old: Run, run_id: String, parent: Option<(String, String)>, (steps, invoked): (Vec<Step>, BTreeMap<String, String>)) -> Result<Run> {
        self.replace(old, run_id, StartOpts { goes_on: true, invoked, parent, ..Default::default() }, steps).await
    }

    /// Where a failed or canceled run left off: the steps that count as done, and the runs it had
    /// invoked at the others.
    async fn left_off(&self, old: &Run) -> Result<(Vec<Step>, BTreeMap<String, String>)> {
        match (old.status, &old.replaced_by) {
            (RunStatus::Failed | RunStatus::Canceled, None) => {}
            (RunStatus::Failed | RunStatus::Canceled, Some(by)) => return Err(TaskError::Conflict(format!("{by} took the place of run {} already", old.id))),
            (status, _) => return Err(TaskError::Conflict(format!("run {} is {}; only a failed or canceled one goes on", old.id, status.as_str()))),
        }
        self.has_answered(old).await?;
        // Worked out here and not read from `stopped`: runs that ended before it was kept have none,
        // and an app that was gone for the last call may have failed at a step before.
        let stopped = self.stopped(&old.id, old.error.as_ref().unwrap_or(&Value::Null)).await?;
        let steps = self.store.steps(&old.id).await?;
        let failed = match &stopped {
            Stopped::Step { id, .. } => steps.iter().find(|s| s.id == *id).map(|s| s.at),
            _ => None,
        };
        // An error the function went on from stays, with what it did about it. What failed
        // together with the step that ended the run is tried again with it.
        let (steps, again): (Vec<_>, Vec<_>) = steps.into_iter().partition(|s| s.error.is_none() || failed.is_none_or(|at| s.at < at));
        let mut invoked = old.invoked.clone();
        for s in again.into_iter().filter(|s| s.op == "invoke") {
            let child = child_of(&old.id, &s.id);
            if self.store.run_get(&child).await?.is_some() {
                invoked.insert(s.id, child);
            } else if let Some(earlier) = old.retry_of.as_ref().filter(|_| old.goes_on) {
                // It couldn't go on there, so what the run before had started is still the one.
                let child = child_of(earlier, &s.id);
                invoked.entry(s.id).or_insert(child);
            }
        }
        invoked.retain(|step, _| !steps.iter().any(|s| s.id == *step));
        Ok((steps, invoked))
    }

    /// Canceling doesn't stop a call that's under way: until the app has answered it, the step it's
    /// at isn't among those that are done, and would be done twice.
    async fn has_answered(&self, old: &Run) -> Result<()> {
        if old.status == RunStatus::Canceled
            && let Some(call) = old.keys.get(END_INVOCATION)
            && self.store.msg_get(call).await?.is_some_and(|m| m.state == MsgState::Active)
        {
            return Err(TaskError::Conflict(format!("run {} was canceled while its app was working on a step, and the app hasn't answered yet. Try again in a moment", old.id)));
        }
        Ok(())
    }

    /// The run itself, or the last of those that took its place, up to one that completed.
    async fn latest(&self, id: &str) -> Result<Option<Run>> {
        let mut run = self.store.run_get(id).await?;
        while let Some(by) = run.as_ref().filter(|r| r.status != RunStatus::Completed).and_then(|r| r.replaced_by.clone()) {
            match self.store.run_get(&by).await? {
                Some(next) => run = Some(next),
                None => break,
            }
        }
        Ok(run)
    }

    /// What a run that goes on from another does at a step where that one had invoked `function`:
    /// the invoked run goes on too, as `child_id`. `None`: it never had.
    async fn invoke_again(&self, run: &Run, step: &str, function: &str, child_id: &str) -> Result<Option<Again>> {
        let Some(earlier) = run.retry_of.as_ref().filter(|_| run.goes_on) else { return Ok(None) };
        let before = run.invoked.get(step).cloned().unwrap_or_else(|| child_of(earlier, step));
        let parent = Some((run.id.clone(), step.to_string()));
        let mut refused = None;
        for _ in 0..20 {
            let Some(mut child) = self.latest(&before).await?.filter(|c| c.function_id == function) else { return Ok(None) };
            match child.status {
                RunStatus::Completed => return Ok(Some(Again::Done(child.output.unwrap_or(Value::Null)))),
                RunStatus::Failed | RunStatus::Canceled => {
                    let read = Some((child.id.clone(), child.version));
                    let on = async {
                        let left = self.left_off(&child).await?;
                        self.go_on(child, child_id.into(), parent.clone(), left).await
                    };
                    match on.await {
                        Ok(on) => return Ok(Some(Again::Runs(on.id))),
                        // Somebody went on with it since it was read. When nothing changed, what's
                        // in the way stays there.
                        Err(TaskError::Conflict(_)) if refused != read => refused = read,
                        Err(e) => return Err(e),
                    }
                }
                // Somebody was faster and went on with it: this run waits for that one.
                _ => {
                    let version = child.version;
                    child.parent = parent.clone();
                    if self.store.run_put(&child, Expect::Version(version)).await? {
                        return Ok(Some(Again::Runs(child.id)));
                    }
                }
            }
        }
        Err(TaskError::Conflict(format!("the run {step} had started is changing; try again")))
    }

    /// Go on with every failed run of a function that nothing took the place of, the oldest
    /// first, at most `limit` of them. The new runs, and whether there are more to go. Those of
    /// another app, which had a function of this name before, aren't its.
    pub async fn retry_runs(&self, function_id: &str, limit: usize) -> Result<(Vec<String>, bool)> {
        let (app, _) = self.function_def(function_id).ok_or_else(|| TaskError::NotFound(format!("function {function_id}")))?;
        let mut q = RunQuery { function_id: Some(function_id.into()), status: Some(RunStatus::Failed), limit: 500, ..Default::default() };
        let mut ids = Vec::new();
        loop {
            let page = self.store.run_list(&q).await?;
            ids.extend(page.items.into_iter().filter(|r| r.replaced_by.is_none() && r.app_id == app.id).map(|r| r.id));
            match page.cursor {
                Some(c) => q.cursor = Some(c),
                None => break,
            }
        }
        // Each is written without waiting for its own commit, and all are durable before the answer.
        let mut on = Vec::new();
        store::relaxed(async {
            for id in ids.iter().rev().take(limit) {
                match self.retry_run(id).await {
                    Ok(r) => on.push(r.id),
                    // Somebody was faster, or it runs one at a time: the others still go on.
                    Err(TaskError::Conflict(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        })
        .await?;
        self.store.sync().await?;
        let more = ids.len() > on.len();
        Ok((on, more))
    }

    /// Start a run in `old`'s place with these steps done already. The two name each other in
    /// one write, so there is never a second one by accident.
    async fn replace(&self, mut old: Run, run_id: String, opts: StartOpts, steps: Vec<Step>) -> Result<Run> {
        let (app, def) = self
            .def_of(&old)
            .ok_or_else(|| TaskError::Conflict(format!("the app run {} began in ({}) doesn't have the function {} any more", old.id, old.app_id, old.function_id)))?;
        let bytes: usize = steps.iter().flat_map(|s| [&s.data, &s.error]).flatten().map(|v| json_body(v).len()).sum();
        let mut kept: Vec<Write> = steps.into_iter().map(|s| Write::Step(Step { run_id: run_id.clone(), kept: true, ..s })).collect();
        if kept.len() > GROUP_STEPS || bytes > GROUP_BYTES {
            // More than a group takes: written first, where nothing reads them until their run is there.
            for w in kept.drain(..) {
                if let Write::Step(s) = w {
                    store::relaxed(self.store.step_put(&s)).await?;
                }
            }
        }
        for _ in 0..5 {
            let mut opts = StartOpts { run_id: Some(run_id.clone()), retry_of: Some(old.id.clone()), extra: kept.clone(), ..opts.clone() };
            let before = old.replaced_by.clone();
            if old.status.is_final() {
                let version = old.version;
                opts.extra.push(Write::Run { run: Run { replaced_by: Some(run_id.clone()), ..old.clone() }, version });
            }
            if let Some(run) = self.start_run_with(&app, &def, old.events.clone(), opts).await? {
                return Ok(run);
            }
            // It changed since it was read: what follows its end was still going on, or somebody
            // else started one in its place.
            old = self.run(&old.id).await?;
            if let Some(by) = old.replaced_by.as_ref().filter(|by| Some(*by) != before.as_ref()) {
                return Err(TaskError::Conflict(format!("{by} took the place of run {} already", old.id)));
            }
        }
        Err(TaskError::Conflict(format!("run {} is changing; try again", old.id)))
    }

    /// How a function's last run ended: the newest that completed, or failed with nothing in its
    /// place. Canceled ones say nothing about the function. `None` too when none of its last
    /// thousand runs says it.
    pub async fn last_run(&self, function_id: &str) -> Result<Option<Run>> {
        let mut q = RunQuery { function_id: Some(function_id.into()), ..Default::default() };
        for limit in [5, 100, 900] {
            q.limit = limit;
            let page = self.store.run_list(&q).await?;
            let says = |r: &Run| r.status == RunStatus::Completed || (r.status == RunStatus::Failed && r.replaced_by.is_none());
            if let Some(r) = page.items.into_iter().find(says) {
                return Ok(Some(r));
            }
            let Some(c) = page.cursor else { break };
            q.cursor = Some(c);
        }
        Ok(None)
    }

    /// Where a run that ended with `error` stopped: at the step the error names (the SDK says it),
    /// else at the last thing it did when that failed, else in the function's own code.
    async fn stopped(&self, id: &str, error: &Value) -> Result<Stopped> {
        let mut steps = self.store.steps(id).await?;
        steps.sort_by_key(|s| s.at);
        let failed = match error["step"].as_str() {
            Some(step) => steps.iter().find(|s| s.id == step && s.error.is_some()),
            None => steps.last().filter(|s| s.error.is_some()),
        };
        Ok(match failed {
            Some(s) => Stopped::Step { id: s.id.clone(), name: s.name.clone(), tries: s.attempts },
            None => Stopped::Code { after: steps.iter().filter(|s| s.error.is_none()).count() },
        })
    }

    /// Put a run in a final state, clean up after it, and tell whoever is waiting.
    async fn end_run(&self, id: &str, status: RunStatus, output: Option<Value>, error: Option<Value>) -> Result<Run> {
        let stopped = match &error {
            Some(e) if status == RunStatus::Failed => Some(self.stopped(id, e).await?),
            _ => None,
        };
        self.end_run_at(id, status, output, error, stopped).await
    }

    async fn end_run_at(&self, id: &str, status: RunStatus, output: Option<Value>, error: Option<Value>, stopped: Option<Stopped>) -> Result<Run> {
        let mut ended: Option<Run> = None;
        for _ in 0..20 {
            let mut run = self.run(id).await?;
            if run.status.is_final() {
                // An end whose follow-ups didn't all happen (its node died) finishes now.
                return self.follow_up(run).await;
            }
            let v = run.version;
            let now = now_ms();
            run.status = status;
            run.output = output.clone();
            run.error = error.clone();
            run.stopped = stopped.clone();
            run.ended_at = Some(now);
            run.expires_at = Some(now + self.config.retention_ms);
            let pending = std::mem::take(&mut run.pending);
            // Who goes on from here goes on with these.
            run.invoked.extend(pending.iter().filter_map(|p| Some((p.step_id.clone(), p.child_run.clone()?))));
            let invocation = run.invocation.take();
            run.dirty = false;
            // What follows the end goes with it, so whoever sees the run next can finish it.
            run.followups = true;
            run.keys.insert(END_PENDING.into(), serde_json::to_string(&pending).unwrap_or_default());
            if let Some(inv) = invocation {
                run.keys.insert(END_INVOCATION.into(), inv);
            }
            if self.store.run_put(&run, Expect::Version(v)).await? {
                run.version = v + 1;
                ended = Some(run);
                break;
            }
        }
        let run = ended.ok_or_else(|| TaskError::Conflict(format!("run {id} is changing")))?;
        self.follow_up(run).await
    }

    /// What follows a run's end: a canceled run's invocation and children, its waits, its
    /// singleton, its parent's step and its lifecycle event. Each part is idempotent, and the
    /// run's `followups` mark is cleared only after all of them, so a crash anywhere in between
    /// means doing them again (from `end_run`, the run's next invocation, a cancel, a dead
    /// message), never skipping them.
    pub(crate) async fn follow_up(&self, run: Run) -> Result<Run> {
        if !run.followups {
            return Ok(run);
        }
        let id = run.id.as_str();
        let status = run.status;
        let pending: Vec<PendingOp> = run.keys.get(END_PENDING).and_then(|p| serde_json::from_str(p).ok()).unwrap_or_default();
        if status == RunStatus::Canceled {
            if let Some(inv) = run.keys.get(END_INVOCATION)
                && let Ok(Some(m)) = self.store.msg_get(inv).await
                && m.state == MsgState::Pending
            {
                let _ = self.cancel(inv, "run canceled").await;
            }
            for p in &pending {
                if let Some(child) = &p.child_run {
                    let _ = Box::pin(self.cancel_run(child, "parent canceled")).await;
                }
            }
        }
        for p in pending.iter().filter(|p| p.op == "wait_for_event") {
            if let Some(event) = &p.target {
                let _ = self.store.wait_delete(&wait_ref(&format!("{id}:{}", p.step_id), event, p.key.clone(), id)).await;
            }
        }
        let def = self.def_of(&run).map(|(_, d)| d);
        if let Some(def) = &def {
            for (i, c) in def.cancel_on.iter().enumerate() {
                let key = c.match_.as_ref().and_then(|m| match_key(m, run.events.first().unwrap_or(&Value::Null)));
                let _ = self.store.wait_delete(&wait_ref(&format!("{id}:cancel:{i}"), &c.event, key, id)).await;
            }
        }
        if let Some(key) = run.keys.get("singleton")
            && let Some(v) = self.store.kv_get(key).await?
            && v.value.as_str() == Some(id)
        {
            let _ = self.store.kv_delete(key, Expect::Version(v.version)).await;
        }
        if let Some((parent, step)) = &run.parent {
            Box::pin(self.hand_over(&run, parent, step)).await?;
        }
        let name = match status {
            RunStatus::Completed => EVENT_FINISHED,
            RunStatus::Failed => EVENT_FAILED,
            _ => EVENT_CANCELED,
        };
        let triggered_by_failure = run.events.first().and_then(|e| e["name"].as_str()) == Some(EVENT_FAILED);
        if !(status == RunStatus::Failed && triggered_by_failure) {
            let data = json!({
                "function_id": run.function_id,
                "app_id": run.app_id,
                "run_id": run.id,
                "output": run.output,
                "error": run.error,
                "event": run.events.first(),
            });
            // Its id makes a repeated follow-up send it once.
            let event = EventIn { name: name.into(), data, id: Some(format!("{id}:{name}")), ..Default::default() };
            if let Err(e) = Box::pin(self.send_events(vec![event])).await {
                // The mark stays: whoever sees the run next tries again.
                warn!(error = %e, "lifecycle event failed");
                return Ok(run);
            }
        }
        // All done: clear the mark. Losing this write only means doing the above again.
        for _ in 0..10 {
            let Some(mut cur) = self.store.run_get(id).await? else { break };
            if !cur.followups {
                return Ok(cur);
            }
            let v = cur.version;
            cur.followups = false;
            cur.keys.remove(END_PENDING);
            // A canceled run's call may still be under way ([`Tasks::has_answered`]).
            if cur.status != RunStatus::Canceled {
                cur.keys.remove(END_INVOCATION);
            }
            if store::relaxed(self.store.run_put(&cur, Expect::Version(v))).await? {
                cur.version = v + 1;
                return Ok(cur);
            }
        }
        Ok(run)
    }
}

/// Steps written in one group with their run (DynamoDB takes 100 writes and 4 MB in one, and the
/// run and its events are in it too).
const GROUP_STEPS: usize = 60;
const GROUP_BYTES: usize = 1 << 20;

/// A step's invoked run: the same whenever the step is reported, so it's never started twice.
fn child_of(run: &str, step: &str) -> String {
    format!("run_{}", &crate::sign::sha256_hex(format!("{run}:{step}").as_bytes())[..26])
}

/// An invoked run of the run this one goes on from.
enum Again {
    /// It goes on, or did already: this one waits for it.
    Runs(String),
    /// It finished meanwhile, with this.
    Done(Value),
}

/// `Run::keys` of an ended run whose follow-ups are due: its pending operations and its last
/// invocation, as they were when it ended.
const END_PENDING: &str = "end.pending";
const END_INVOCATION: &str = "end.invocation";

#[derive(Clone, Default)]
struct StartOpts {
    run_id: Option<String>,
    /// Somebody started it again from this run.
    retry_of: Option<String>,
    /// It goes on from where that one stopped, and with what that one had invoked.
    goes_on: bool,
    invoked: BTreeMap<String, String>,
    parent: Option<(String, String)>,
    delay_ms: i64,
    /// Written with the run, or the run doesn't start.
    extra: Vec<Write>,
}

/// An event this engine is dispatching, until dropped.
struct Dispatching<'a>(&'a Tasks, String);

impl<'a> Dispatching<'a> {
    fn start(t: &'a Tasks, event_id: &str) -> Self {
        t.dispatching.lock().unwrap().insert(event_id.to_string());
        Dispatching(t, event_id.to_string())
    }
}

impl Drop for Dispatching<'_> {
    fn drop(&mut self) {
        self.0.dispatching.lock().unwrap().remove(&self.1);
    }
}

fn wait_ref(id: &str, event: &str, key: Option<String>, run_id: &str) -> Wait {
    Wait {
        id: id.into(),
        event: event.into(),
        key,
        kind: WaitKind::Step,
        run_id: run_id.into(),
        step_id: None,
        if_: None,
        origin: Value::Null,
        expires_at: 0,
    }
}

/// Index key for a `match` path, from an event.
fn match_key(path: &str, event: &Value) -> Option<String> {
    let segs = expr::parse_match_path(path).ok()?;
    let v = expr::get_path(event, &segs).cloned().unwrap_or(Value::Null);
    let path = path.trim().trim_start_matches("event.");
    Some(format!("{path}={v}"))
}

// --- handlers called by the worker ---

#[derive(Deserialize)]
struct Reply {
    status: String,
    #[serde(default)]
    output: Value,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    retriable: Option<bool>,
    #[serde(default)]
    steps: Vec<Op>,
}

#[derive(Clone, Deserialize)]
struct Op {
    op: String,
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    data: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    retriable: Option<bool>,
    #[serde(default)]
    until: Option<Ms>,
    #[serde(default)]
    duration_ms: Option<i64>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default, rename = "match")]
    match_: Option<String>,
    #[serde(default, rename = "if")]
    if_: Option<String>,
    #[serde(default)]
    timeout_ms: Option<i64>,
    #[serde(default)]
    function: Option<String>,
    #[serde(default)]
    events: Option<Vec<EventIn>>,
}

fn fail(error: impl Into<String>, retryable: bool) -> Done {
    Done::Failed { outcome: Outcome { at: now_ms(), error: Some(error.into()), ..Default::default() }, after_ms: None, retryable }
}

/// Call the function for a run.
pub(crate) async fn invoke(t: &Arc<Tasks>, cell: &Arc<Mutex<Message>>) -> anyhow::Result<Done> {
    let c = cell.lock().await.clone();
    let Target::Run { run_id } = &c.target else { unreachable!() };

    // Take ownership of the run's single invocation slot.
    let mut run = loop {
        let Some(mut run) = t.store.run_get(run_id).await? else { return Ok(Done::Skip("run not found".into())) };
        if run.status.is_final() {
            // Its end may not have finished what follows it (a crash right after it).
            let run = t.follow_up(run).await?;
            return Ok(Done::Skip(format!("run {}", run.status.as_str())));
        }
        if let Some(other) = &run.invocation
            && other != &c.id
            && let Some(m) = t.store.msg_get(other).await?
            && !m.state.is_final()
        {
            // The successor is durable before apply_ops publishes its id in the run. A
            // worker that reaches it during that gap must keep it available for the handoff.
            return Ok(Done::Deferred(t.config.poll_ms));
        }
        let v = run.version;
        run.invocation = Some(c.id.clone());
        run.status = RunStatus::Running;
        run.started_at.get_or_insert(now_ms());
        run.invocations += 1;
        if t.store.run_put(&run, Expect::Version(v)).await? {
            run.version = v + 1;
            break run;
        }
    };

    let Some((app, def)) = t.def_of(&run) else {
        t.end_run(&run.id, RunStatus::Failed, None, Some(json!({ "name": "FunctionNotFound", "message": "the function is no longer registered" })))
            .await?;
        return Ok(Done::Skip("function not registered".into()));
    };
    let steps = t.store.steps(&run.id).await?;
    let memo: serde_json::Map<String, Value> = steps
        .iter()
        .map(|s| (s.id.clone(), match &s.error {
            Some(e) => json!({ "error": e }),
            None => json!({ "data": s.data }),
        }))
        .collect();
    let payload = json!({
        "function_id": def.id,
        "run_id": run.id,
        "attempt": c.attempts.saturating_sub(1),
        "event": run.events.first(),
        "events": run.events,
        "steps": memo,
        "ctx": { "run_id": run.id, "app_id": app.id, "invocation": run.invocations },
    });
    let body = json_body(&payload);
    if crate::dispatch::refused(t, &app.url) {
        return Ok(fail(crate::dispatch::PRIVATE, false));
    }
    let mut url = reqwest::Url::parse(&app.url)?;
    url.query_pairs_mut().append_pair("fnId", &def.id);
    let mut req = t
        .http
        .post(url)
        .timeout(std::time::Duration::from_millis(c.timeout_ms.max(1000) as u64))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("roll-run-id", &run.id)
        .header("roll-function-id", &def.id)
        .header("roll-message-id", &c.id)
        .header("roll-retried", c.attempts.saturating_sub(1).to_string());
    for (k, v) in t.sign_headers(&c.id, &body) {
        req = req.header(k, v);
    }
    if !crate::dispatch::calling(t, &c.id, c.timeout_ms.max(1000), body.len()) {
        return Ok(Done::Deferred(0));
    }
    let started = std::time::Instant::now();
    let resp = match req.body(body).send().await {
        Ok(r) => r,
        Err(e) => return Ok(fail(format!("calling {}: {}", app.url, crate::dispatch::why(&e)), true)),
    };
    let status = resp.status();
    let bytes = resp.bytes().await.unwrap_or_default();
    crate::dispatch::called(t, &c.id);
    let duration_ms = started.elapsed().as_millis() as i64;
    if !status.is_success() {
        let outcome = Outcome {
            at: now_ms(),
            status: Some(status.as_u16()),
            body: Some(crate::dispatch::text_or_base64(&bytes[..bytes.len().min(t.config.response_max_bytes)])),
            duration_ms,
            error: None,
        };
        return Ok(Done::Failed { outcome, after_ms: None, retryable: status.as_u16() != 489 });
    }
    let reply: Reply = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(e) => return Ok(fail(format!("the function's reply isn't valid: {e}"), true)),
    };
    let summary = Outcome {
        at: now_ms(),
        status: Some(status.as_u16()),
        body: Some(format!("{} ({} steps)", reply.status, reply.steps.len())),
        duration_ms,
        error: None,
    };
    match reply.status.as_str() {
        "done" => {
            t.end_run(&run.id, RunStatus::Completed, Some(reply.output), None).await?;
            Ok(Done::Ok(summary))
        }
        "error" => {
            let error = reply.error.unwrap_or(json!({ "name": "Error", "message": "the function failed" }));
            if reply.retriable.unwrap_or(true) && c.tries() <= c.retries {
                let msg = error["message"].as_str().unwrap_or("the function failed").to_string();
                Ok(Done::Failed { outcome: Outcome { error: Some(msg), ..summary }, after_ms: None, retryable: true })
            } else {
                t.end_run(&run.id, RunStatus::Failed, None, Some(error)).await?;
                Ok(Done::Ok(summary))
            }
        }
        "steps" => {
            if let Err(e) = apply_ops(t, &mut run, &def, &c, reply.steps).await {
                t.end_run(&run.id, RunStatus::Failed, None, Some(json!({ "name": "ProtocolError", "message": e.to_string() }))).await?;
            }
            Ok(Done::Ok(summary))
        }
        other => {
            t.end_run(&run.id, RunStatus::Failed, None, Some(json!({ "name": "ProtocolError", "message": format!("unknown status {other:?}") })))
                .await?;
            Ok(Done::Ok(summary))
        }
    }
}

async fn apply_ops(t: &Arc<Tasks>, run: &mut Run, def: &FunctionDef, c: &Message, ops: Vec<Op>) -> Result<()> {
    let now = now_ms();
    let memo: std::collections::HashSet<String> = t.store.steps(&run.id).await?.into_iter().map(|s| s.id).collect();
    let retries = def.retries.unwrap_or(3);
    let mut progressed = false;
    let mut retry_at: Option<Ms> = None;
    let mut new_pending: Vec<PendingOp> = Vec::new();
    let mut attempts: BTreeMap<String, u32> = BTreeMap::new();
    let first = run.events.first().cloned().unwrap_or(Value::Null);

    for op in ops {
        if op.id.is_empty() {
            return invalid("step without an id");
        }
        let pending = run.pending.iter().any(|p| p.step_id == op.id) || new_pending.iter().any(|p| p.step_id == op.id);
        if memo.contains(&op.id) && op.op != "run" {
            continue;
        }
        let step = |data: Option<Value>, error: Option<Value>, attempts: u32| Step {
            run_id: run.id.clone(),
            id: op.id.clone(),
            name: op.name.clone(),
            op: op.op.clone(),
            data,
            error,
            at: now_ms(),
            attempts,
            kept: false,
        };
        match op.op.as_str() {
            "run" | "step" => {
                if memo.contains(&op.id) {
                    continue;
                }
                let n = run.step_attempts.get(&op.id).copied().unwrap_or(0) + 1;
                match &op.error {
                    Some(err) if op.retriable.unwrap_or(true) && n <= retries => {
                        attempts.insert(op.id.clone(), n);
                        let at = now + c.backoff.delay_ms(n, crate::ids::random_f64());
                        retry_at = Some(retry_at.map_or(at, |r: Ms| r.min(at)));
                        let _ = err;
                    }
                    Some(err) => {
                        t.store.step_put(&step(None, Some(err.clone()), n)).await?;
                        progressed = true;
                    }
                    None => {
                        t.store.step_put(&step(Some(op.data.clone().unwrap_or(Value::Null)), None, n)).await?;
                        progressed = true;
                    }
                }
                t.count(|u| u.steps += 1);
            }
            "sleep" => {
                if pending {
                    continue;
                }
                let until = op.until.or(op.duration_ms.map(|d| now + d)).ok_or_else(|| TaskError::Invalid("sleep needs until or duration_ms".into()))?;
                if until <= now {
                    t.store.step_put(&step(Some(Value::Null), None, 1)).await?;
                    progressed = true;
                } else {
                    t.timer(&run.id, &op.id, TimerKind::Sleep, until).await?;
                    new_pending.push(PendingOp { step_id: op.id.clone(), op: op.op.clone(), until: Some(until), target: None, key: None, child_run: None });
                }
            }
            "wait_for_event" => {
                if pending {
                    continue;
                }
                let event = op.event.clone().ok_or_else(|| TaskError::Invalid("wait_for_event needs an event".into()))?;
                let timeout = op.timeout_ms.unwrap_or(7 * DAY).clamp(1, 366 * DAY);
                if let Some(cond) = &op.if_ {
                    expr::parse(cond).map_err(|e| TaskError::Invalid(format!("wait_for_event if: {e}")))?;
                }
                let key = match &op.match_ {
                    Some(m) => {
                        expr::parse_match_path(m).map_err(|e| TaskError::Invalid(format!("wait_for_event match: {e}")))?;
                        t.add_wait_path(&event, m).await?;
                        match_key(m, &first)
                    }
                    None => None,
                };
                let w = Wait {
                    id: format!("{}:{}", run.id, op.id),
                    event: event.clone(),
                    key: key.clone(),
                    kind: WaitKind::Step,
                    run_id: run.id.clone(),
                    step_id: Some(op.id.clone()),
                    if_: op.if_.clone(),
                    origin: first.clone(),
                    expires_at: now + timeout + 60_000,
                };
                t.store.wait_put(&w).await?;
                t.timer(&run.id, &op.id, TimerKind::WaitTimeout, now + timeout).await?;
                new_pending.push(PendingOp { step_id: op.id.clone(), op: op.op.clone(), until: Some(now + timeout), target: Some(event), key, child_run: None });
            }
            "invoke" => {
                if pending {
                    continue;
                }
                let fid = op.function.clone().ok_or_else(|| TaskError::Invalid("invoke needs a function".into()))?;
                let (app, child_def) = match t.function_def(&fid) {
                    Some(f) => f,
                    None => {
                        t.store.step_put(&step(None, Some(json!({ "name": "FunctionNotFound", "message": format!("no function {fid}") })), 1)).await?;
                        progressed = true;
                        continue;
                    }
                };
                let mut child_id = child_of(&run.id, &op.id);
                let event = json!({
                    "id": new_id("evt"),
                    "name": EVENT_INVOKED,
                    "data": op.data.clone().unwrap_or(Value::Null),
                    "ts": now,
                    "user": Value::Null,
                });
                let again = match t.store.run_get(&child_id).await? {
                    Some(_) => Some(Again::Runs(child_id.clone())),
                    None => match t.invoke_again(run, &op.id, &fid, &child_id).await {
                        // This step's error alone: what was finished beside it is kept.
                        Err(TaskError::Conflict(why)) => {
                            t.store.step_put(&step(None, Some(json!({ "name": "InvokeConflict", "message": why })), 1)).await?;
                            progressed = true;
                            continue;
                        }
                        again => again?,
                    },
                };
                match again {
                    Some(Again::Done(output)) => {
                        t.store.step_put(&step(Some(output), None, 1)).await?;
                        progressed = true;
                        continue;
                    }
                    Some(Again::Runs(id)) => child_id = id,
                    None => _ = t.start_run(
                        &app,
                        &child_def,
                        vec![event],
                        StartOpts { run_id: Some(child_id.clone()), parent: Some((run.id.clone(), op.id.clone())), ..Default::default() },
                    )
                    .await?,
                }
                if let Some(ms) = op.timeout_ms {
                    t.timer(&run.id, &op.id, TimerKind::InvokeTimeout, now + ms).await?;
                }
                new_pending.push(PendingOp {
                    step_id: op.id.clone(),
                    op: op.op.clone(),
                    until: op.timeout_ms.map(|ms| now + ms),
                    target: Some(fid),
                    key: None,
                    child_run: Some(child_id),
                });
            }
            "send_event" => {
                let mut events = op.events.clone().unwrap_or_default();
                for (i, e) in events.iter_mut().enumerate() {
                    e.id = Some(match e.id.take() {
                        // One that looks like roll's fails no run that's going: it's kept apart from
                        // roll's, unless something was sent by it before.
                        Some(id) if own_id(&id) && t.store.kv_get(&Once::Event.key(&id)).await?.is_none() => format!("{OWN_IDS}app:{id}"),
                        Some(id) => id,
                        None => format!("{OWN_IDS}{}:{}:{i}", run.id, op.id),
                    });
                }
                let ids = Box::pin(t.send_events(events)).await?;
                t.store.step_put(&step(Some(json!({ "ids": ids })), None, 1)).await?;
                progressed = true;
            }
            other => return invalid(format!("unknown step op {other:?}")),
        }
    }

    // Record what the run is waiting on and line up the next call.
    let my_id = c.id.clone();
    let mut pre: Option<Message> = None;
    for _ in 0..20 {
        let Some(mut fresh) = t.store.run_get(&run.id).await? else { break };
        if fresh.status.is_final() {
            break;
        }
        let v = fresh.version;
        for p in &new_pending {
            if !fresh.pending.iter().any(|x| x.step_id == p.step_id) {
                fresh.pending.push(p.clone());
            }
        }
        for (k, n) in &attempts {
            fresh.step_attempts.insert(k.clone(), *n);
        }
        if fresh.invocation.as_deref() == Some(my_id.as_str()) {
            // A step due for a retry sets the pace, even if siblings progressed: calling sooner
            // would retry it without its backoff.
            let next_at = retry_at.or_else(|| (progressed || fresh.dirty).then(now_ms));
            match next_at {
                Some(at) => {
                    if pre.is_none() {
                        let flows: Vec<Flow> = fresh.keys.get("flows").and_then(|f| serde_json::from_str(f).ok()).unwrap_or_default();
                        pre = Some(t.new_invocation(&fresh, def, at, flows).await?);
                    }
                    fresh.invocation = pre.as_ref().map(|m| m.id.clone());
                    fresh.status = RunStatus::Running;
                }
                None if fresh.pending.is_empty() => {
                    if let Some(m) = pre.take() {
                        let _ = t.cancel(&m.id, "not needed").await;
                    }
                    return invalid("the function reported no progress and nothing to wait for");
                }
                None => {
                    fresh.invocation = None;
                    fresh.status = RunStatus::Waiting;
                }
            }
            fresh.dirty = false;
        }
        if t.store.run_put(&fresh, Expect::Version(v)).await? {
            fresh.version = v + 1;
            if let Some(m) = &pre
                && fresh.invocation.as_deref() != Some(m.id.as_str())
            {
                let _ = t.cancel(&m.id, "not needed").await;
            }
            *run = fresh;
            // One that had ended before this run was waiting for it told nobody. All of them are
            // looked at: a call that comes again after a crash finds its own among the pending.
            for p in &run.pending {
                if let Some(child) = &p.child_run
                    && let Some(child) = t.store.run_get(child).await?.filter(|c| c.status.is_final())
                {
                    t.hand_over(&child, &run.id, &p.step_id).await?;
                }
            }
            return Ok(());
        }
    }
    if let Some(m) = pre {
        let _ = t.cancel(&m.id, "not needed").await;
    }
    Ok(())
}

/// A run timer came due.
pub(crate) async fn timer(t: &Arc<Tasks>, m: &Message) -> anyhow::Result<Done> {
    let Target::Timer { run_id, step_id, kind } = &m.target else { unreachable!() };
    let ok = Done::Ok(Outcome { at: now_ms(), ..Default::default() });
    let Some(run) = t.store.run_get(run_id).await? else { return Ok(Done::Skip("run not found".into())) };
    if run.status.is_final() {
        return Ok(Done::Skip("run finished".into()));
    }
    if matches!(kind, TimerKind::Sleep | TimerKind::WaitTimeout | TimerKind::InvokeTimeout)
        && run.invocation.is_some()
        && !run.pending.iter().any(|p| &p.step_id == step_id)
        && !t.store.steps(run_id).await?.iter().any(|s| &s.id == step_id)
    {
        // apply_ops persists the timer before publishing its pending operation. Keep
        // the timer available until that invocation publishes or finishes.
        return Ok(Done::Deferred(t.config.poll_ms));
    }
    match kind {
        TimerKind::Sleep | TimerKind::WaitTimeout => {
            t.resume(run_id, step_id, Some(Value::Null), None).await?;
        }
        TimerKind::InvokeTimeout => {
            let child = run.pending.iter().find(|p| &p.step_id == step_id).and_then(|p| p.child_run.clone());
            let resolved = t
                .resume(run_id, step_id, None, Some(json!({ "name": "InvokeTimeout", "message": "the invoked function didn't finish in time" })))
                .await?;
            if resolved && let Some(child) = child {
                let _ = t.cancel_run(&child, "invoke timed out").await;
            }
        }
        TimerKind::StartTimeout => {
            if run.status == RunStatus::Queued && run.started_at.is_none() {
                t.end_run(run_id, RunStatus::Canceled, None, Some(json!({ "name": "StartTimeout", "message": "the run didn't start in time" }))).await?;
            }
        }
        TimerKind::FinishTimeout => {
            t.end_run(run_id, RunStatus::Canceled, None, Some(json!({ "name": "FinishTimeout", "message": "the run didn't finish in time" }))).await?;
        }
    }
    Ok(ok)
}

/// A batch window closed.
pub(crate) async fn flush(t: &Arc<Tasks>, m: &Message) -> anyhow::Result<Done> {
    let Target::Flush { function_id, key } = &m.target else { unreachable!() };
    let (kv_key, batch_id) = key.rsplit_once('#').unwrap_or((key.as_str(), ""));
    let Some(v) = t.store.kv_get(kv_key).await? else { return Ok(Done::Skip("batch already ran".into())) };
    if v.value["id"].as_str() != Some(batch_id) {
        return Ok(Done::Skip("batch already ran".into()));
    }
    let ids: Vec<String> = serde_json::from_value(v.value["events"].clone()).unwrap_or_default();
    let Some((app, def)) = t.function_def(function_id) else { return Ok(Done::Skip("function not registered".into())) };
    let events = t.load_events(&ids).await?;
    let taken = Write::KvDelete { key: kv_key.to_string(), expect: Expect::Version(v.version) };
    let Some(run) = t.start_run_with(&app, &def, events, StartOpts { extra: vec![taken], ..Default::default() }).await? else {
        return Ok(Done::Skip("batch already ran".into()));
    };
    Ok(Done::Ok(Outcome { at: now_ms(), body: Some(run.id), ..Default::default() }))
}

/// A message ran out of retries.
pub(crate) async fn on_dead(t: &Arc<Tasks>, m: &Message) -> anyhow::Result<()> {
    if let Target::Run { run_id } = &m.target {
        let message = m
            .last
            .as_ref()
            .map(|o| match (&o.status, &o.error) {
                (_, Some(e)) => e.clone(),
                (Some(s), _) => format!("HTTP {s}"),
                _ => "failed".into(),
            })
            .unwrap_or_else(|| "failed".into());
        if let Some(run) = t.store.run_get(run_id).await?
            && run.status.is_final()
        {
            t.follow_up(run).await?;
        } else if let Some(run) = t.store.run_get(run_id).await?
            && run.invocation.as_deref() == Some(m.id.as_str())
        {
            let stopped = Stopped::App { status: m.last.as_ref().and_then(|o| o.status), tries: m.attempts };
            t.end_run_at(run_id, RunStatus::Failed, None, Some(json!({ "name": "Error", "message": message, "attempts": m.attempts })), Some(stopped))
                .await?;
        }
    }
    Ok(())
}

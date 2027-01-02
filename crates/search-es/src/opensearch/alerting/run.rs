//! Running a monitor (`MonitorRunnerService`): its inputs, its triggers' conditions, their
//! actions (through notification channels, throttled per alert) and the alerts' new states.
//!
//! - **Query-level**: each search input's response is a result; each trigger's painless
//!   condition sees `ctx.results`, and its alert is created (`ACTIVE`, or `ERROR` when an input
//!   or the condition failed, or the run was refused), updated, or `COMPLETED` (moved to the
//!   history) when the condition no longer holds. An `ACKNOWLEDGED` alert that triggers again is
//!   left as it is and runs no actions.
//! - **Bucket-level**: each trigger selects the buckets of `parent_bucket_path` for which its
//!   script, given the `buckets_path` values as `params`, holds (`BucketSelectorExtAggregator`);
//!   each selected bucket has its own alert (new, deduped, or completed when it's gone).
//! - **Document-level**: each query (a query string) runs over the documents written since the
//!   last run, per shard by `_seq_no`; a trigger's expression (`query[id=…]`, `query[name=…]`,
//!   `query[tag=…]` with `&&`, `||`, `!`) picks the documents, each raising an alert. The
//!   position per shard only moves over documents a search returned (searchable, so refreshed),
//!   at most [`DOC_WINDOW`] a run (the rest next run). It is kept with the shard instance it was
//!   read on: after a reload or takeover, a new instance resumes no later than the sequence number
//!   it opened with from durable state (documents read again there aren't alerted twice). Indices
//!   are told apart by UUID: one recreated under the same name starts over.
//!
//! Every run first checks it may run ([`super::owner`], [`internal::principal_refusal`]): a
//! refused one searches nothing. Alerts, with their actions' throttles, are saved (one `_bulk`)
//! before any action sends; a run's actions send [`SEND_AT_ONCE`] at a time, for at most
//! [`MAX_ACTIONABLE`] alerts per trigger, and a monitor keeps at most [`MAX_ACTIVE`] alerts.
//!
//! `_execute` runs a stored monitor (its alerts updated and its actions sent unless `dryrun`) or
//! a monitor in the body (nothing kept or sent).

use super::alerts::{self, New};
use super::{JOBS, Stored, alerting};
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xpack::{enc, internal};
use futures::StreamExt;
use search_painless::Context;

pub(crate) use super::super::random_uuid;

/// Alerts per trigger per run whose actions run (`plugins.alerting.max_actionable_alert_count`).
const MAX_ACTIONABLE: usize = 50;
/// Actions a run sends at once.
const SEND_AT_ONCE: usize = 4;
/// Active alerts one monitor keeps at most: past it a trigger makes no new ones (its result
/// says so).
pub(crate) const MAX_ACTIVE: usize = if cfg!(test) { 3 } else { 10_000 };
/// What one run's rendered subjects and messages may add up to (a few kB in tests): they're held
/// in its answer until it ends, so they're charged to the request breaker too. Past it, an
/// action answers an error and doesn't send.
const RENDER_BUDGET: u64 = if cfg!(test) { 8 * 1024 } else { 8 * 1024 * 1024 };

/// A run's rendered bytes so far and their charge on the request breaker (given back when the
/// run ends).
struct Rendered {
    used: u64,
    held: crate::breaker::Reservation,
}

/// The most of an action's error its result keeps.
const MAX_ERROR: usize = 512;

/// What a capped document-level run's error says (a put after one starts the position over).
pub(crate) const CAPPED: &str = "unacknowledged alerts already";

/// Documents a document-level monitor reads per shard per run.
const DOC_WINDOW: i64 = 1_000;

/// `Instant.toString()` of a millisecond time.
fn iso(ms: i64) -> String {
    crate::time::java_instant_string(ms)
}

fn str_of(e: &EsError) -> String {
    e.reason().to_string()
}

/// One run of a monitor.
pub(super) struct Run<'a> {
    cluster: &'a Cluster,
    /// `None` for a monitor given inline (nothing is kept).
    id: Option<String>,
    version: i64,
    monitor: Map,
    /// Who the run's searches are authorized as, resolved once when the run starts (refused:
    /// the monitor is refused, [`super::owner`], or its creator can't act).
    run_as: RunAs,
    rendered: parking_lot::Mutex<Rendered>,
    /// Alerts are kept and actions sent.
    live: bool,
    now: i64,
    period_start: i64,
    execution_id: String,
}

/// Who a run's searches are authorized as. A monitor a user made runs as that user, as they were
/// when the run started; nothing turns such a run into the cluster's own authority (a creator
/// who can't be resolved refuses the run before it starts).
enum RunAs {
    /// A superuser's monitor (recorded as such), or one a superuser runs inline.
    Cluster,
    User(Box<crate::xpack::security::Principal>),
    /// The run may not search at all (why).
    Refused(String),
}

impl RunAs {
    /// The run's authority for `owner` (the stored creator; `None`: a superuser), or why it
    /// may not run.
    fn resolve(cluster: &Cluster, owner: Option<&Value>) -> Result<RunAs, String> {
        let Some(u) = owner else { return Ok(RunAs::Cluster) };
        let p = internal::principal_now(cluster, u).ok_or_else(|| "the user this monitor runs as no longer exists or can no longer act".to_string())?;
        match internal::principal_refusal(cluster, Some(&p)) {
            Some(e) => Err(str_of(&e)),
            None => Ok(RunAs::User(Box::new(p))),
        }
    }
}

/// An action a trigger runs for one alert: its result now (throttled), or one to send.
enum Planned {
    Done(Value),
    Send(Map),
}

/// One alert's planned actions (by action id), with the key its results go under and what its
/// model adds to the trigger's (its alert): each send's model is built only while it sends, so a
/// run holds the trigger's model once, not once per alert.
type Delivery = (String, Vec<(String, Planned)>, Map);

/// What a run gives back: the `_execute` answer, and a document-level monitor's new position.
struct Outcome {
    answer: Value,
    context: Option<Value>,
    /// A run that ran but couldn't do its work (a capped document-level run), recorded on the
    /// monitor's job record as a scheduled run's failure.
    problem: Option<String>,
}

impl Run<'_> {
    fn monitor_arg(&self) -> Value {
        let g = |k: &str| self.monitor.get(k).cloned().unwrap_or(Value::Null);
        obj! { "_id" => self.id.clone().unwrap_or_default(), "_version" => self.version, "name" => g("name"), "enabled" => g("enabled"), "monitor_type" => g("monitor_type") }
    }

    /// The `ctx` of a trigger's condition and its actions' templates.
    fn ctx(&self, trigger: &Map, results: &[Value], error: Option<&str>, extra: Map) -> Value {
        let mut m = obj! {
            "monitor" => self.monitor_arg(),
            "trigger" => obj! { "id" => trigger.get("id").cloned().unwrap_or(Value::Null), "name" => trigger.get("name").cloned().unwrap_or(Value::Null), "severity" => trigger.get("severity").cloned().unwrap_or(Value::Null), "actions" => trigger.get("actions").cloned().unwrap_or(Value::Arr(vec![])) },
            "results" => Value::Arr(results.to_vec()),
            "periodStart" => iso(self.period_start),
            "periodEnd" => iso(self.now),
            "error" => error.map(Value::from).unwrap_or(Value::Null),
        };
        if let Value::Obj(mm) = &mut m {
            mm.extend(extra);
        }
        m
    }

    /// Makes a search as the run's authority (authorized, and filtered, as the creator).
    async fn as_owner(&self, call: internal::Call<'_>) -> EsResult<Value> {
        match &self.run_as {
            RunAs::Cluster => internal::as_principal(None, call).await,
            RunAs::User(p) => internal::as_principal(Some((**p).clone()), call).await,
            RunAs::Refused(why) => Err(EsError::security(403, why.clone())),
        }
    }

    /// Why this run may not search: the monitor is refused, or its creator can't act.
    fn refusal(&self) -> Option<String> {
        match &self.run_as {
            RunAs::Refused(why) => Some(why.clone()),
            _ => None,
        }
    }

    fn new_alert<'s>(&'s self, trigger: &'s Map, state: &'s str, error: Option<String>) -> New<'s> {
        static NULL: Value = Value::Null;
        New {
            monitor_id: self.id.as_deref().unwrap_or_default(),
            monitor_version: self.version,
            monitor_name: self.monitor.get("name").unwrap_or(&NULL),
            execution_id: &self.execution_id,
            user: super::empty_user(),
            trigger_id: trigger.get("id").and_then(Value::as_str).unwrap_or_default(),
            trigger_name: trigger.get("name").unwrap_or(&NULL),
            severity: trigger.get("severity").unwrap_or(&NULL),
            state,
            error,
            finding_ids: Vec::new(),
            related_doc_ids: Vec::new(),
            agg: None,
            now: self.now,
        }
    }

    /// Runs the monitor's search inputs: their responses, or the first error.
    pub(super) async fn searches(&self) -> (Vec<Value>, Option<String>) {
        let mut results = Vec::new();
        for input in self.monitor.get("inputs").and_then(Value::as_array).into_iter().flatten() {
            let Some(s) = input.get("search") else { continue };
            let indices: Vec<String> = s.get("indices").and_then(Value::as_array).into_iter().flatten().map(Value::to_es_string).collect();
            let target = indices.iter().map(|i| enc(i)).collect::<Vec<_>>().join(",");
            let body = s.get("query").cloned().unwrap_or_else(|| obj! {});
            let call = internal::call(self.cluster, "POST", &format!("/{target}/_search"), Some(&body));
            match self.as_owner(call).await {
                Ok(r) => results.push(super::super::hash_ordered(r)),
                Err(e) => return (results, Some(str_of(&e))),
            }
        }
        (results, None)
    }

    /// Renders an action's templates and sends it (unless the run keeps nothing).
    async fn send(&self, action: &Map, model: &Value) -> Value {
        let render = |key: &str| -> EsResult<Option<String>> {
            let Some(t) = action.get(key) else { return Ok(None) };
            let src = t.get("source").map(Value::to_es_string).unwrap_or_default();
            let tpl = self.cluster.scripts.engine.compile_template(&src, Context::Template, &[]).map_err(crate::scripting::script_error)?;
            tpl.render_json(&crate::scripting::to_serde(&obj! { "ctx" => model.clone() })).map(Some).map_err(crate::scripting::script_error)
        };
        let id = action.get("id").cloned().unwrap_or(Value::Null);
        let name = action.get("name").cloned().unwrap_or(Value::Null);
        let mut output = Map::new();
        let mut error = Value::Null;
        // The result's name counts too; once the budget is spent nothing more is rendered.
        let rendered = match self.charge(name.to_es_string().len() as u64) {
            Err(why) => Err(why),
            Ok(()) => match (render("subject_template"), render("message_template")) {
            (Ok(subject), Ok(message)) => {
                let bytes = (subject.as_ref().map_or(0, String::len) + message.as_ref().map_or(0, String::len)) as u64;
                self.charge(bytes).map(|()| (subject, message))
            }
            (Err(e), _) | (_, Err(e)) => Err(str_of(&e)),
            },
        };
        match rendered {
            Ok((subject, message)) => {
                if let Some(s) = &subject {
                    output.insert("subject".into(), s.clone().into());
                }
                let message = message.unwrap_or_default();
                output.insert("message".into(), message.clone().into());
                if self.live
                    && let Some(dest) = action.get("destination_id").and_then(Value::as_str)
                {
                    match super::super::notifications::send(self.cluster, dest, subject.as_deref().unwrap_or_default(), &message).await {
                        Ok(event) => {
                            output.insert("messageId".into(), event.into());
                        }
                        Err(f) => error = Value::from(str_of(&f.error())),
                    }
                }
            }
            Err(why) => error = Value::from(why),
        }
        // An error may quote a whole template: a result keeps its first bytes only.
        if let Value::Str(e) = &mut error
            && e.len() > MAX_ERROR
        {
            let mut end = MAX_ERROR;
            while !e.is_char_boundary(end) {
                end -= 1;
            }
            e.truncate(end);
            e.push('…');
        }
        obj! { "id" => id, "name" => name, "output" => Value::Obj(output), "throttled" => false, "executionTime" => self.now, "error" => error }
    }

    /// Charges `bytes` of rendered text to the run's budget and the request breaker.
    fn charge(&self, bytes: u64) -> Result<(), String> {
        let mut r = self.rendered.lock();
        if r.used.saturating_add(bytes) > RENDER_BUDGET {
            // Spent: nothing more of this run is rendered.
            r.used = RENDER_BUDGET;
            return Err(format!("this run rendered its budget of {RENDER_BUDGET} bytes of subjects and messages: the action isn't sent"));
        }
        r.held.add(bytes, "<alerting_actions>").map_err(|e| str_of(&e))?;
        r.used += bytes;
        Ok(())
    }

    /// Decides a trigger's actions for one alert (throttled or to send), recording them in the
    /// alert's `action_execution_results` before anything is sent (the alert is saved first).
    fn plan(&self, trigger: &Map, alert: &mut Map) -> Vec<(String, Planned)> {
        let mut out = Vec::new();
        let mut execs: Vec<Value> = alert.get("action_execution_results").and_then(Value::as_array).cloned().unwrap_or_default();
        for a in trigger.get("actions").and_then(Value::as_array).into_iter().flatten() {
            let Value::Obj(a) = a else { continue };
            let aid = a.get("id").map(Value::to_es_string).unwrap_or_default();
            let pos = execs.iter().position(|e| e.get("action_id").and_then(Value::as_str) == Some(aid.as_str()));
            let throttle_ms = a.get("throttle").map(|t| {
                let unit = t.get("unit").map(Value::to_es_string).unwrap_or_else(|| "MINUTES".into());
                super::unit_ms(&unit).unwrap_or(60_000).saturating_mul(t.get("value").and_then(Value::as_i64).unwrap_or(0))
            });
            let last = pos.and_then(|p| execs[p].get("last_execution_time")).and_then(Value::as_i64);
            let throttled = a.get("throttle_enabled").and_then(Value::as_bool) == Some(true) && matches!((last, throttle_ms), (Some(l), Some(t)) if l + t > self.now);
            if throttled {
                if let Some(Value::Obj(e)) = pos.map(|p| &mut execs[p]) {
                    let n = e.get("throttled_count").and_then(Value::as_i64).unwrap_or(0) + 1;
                    e.insert("throttled_count".into(), n.into());
                }
                let r = obj! { "id" => aid.clone(), "name" => a.get("name").cloned().unwrap_or(Value::Null), "output" => obj! {}, "throttled" => true, "executionTime" => Value::Null, "error" => Value::Null };
                out.push((aid, Planned::Done(r)));
                continue;
            }
            match pos {
                Some(p) => {
                    if let Value::Obj(e) = &mut execs[p] {
                        e.insert("last_execution_time".into(), self.now.into());
                    }
                }
                None => execs.push(obj! { "action_id" => aid.clone(), "last_execution_time" => self.now, "throttled_count" => 0 }),
            }
            out.push((aid, Planned::Send(a.clone())));
        }
        alert.insert("action_execution_results".into(), Value::Arr(execs));
        out
    }

    /// Sends planned actions, [`SEND_AT_ONCE`] at a time: every alert's results in order, by key.
    async fn deliver(&self, base: &Value, plans: Vec<Delivery>) -> Vec<(String, Map)> {
        // Each queued send owns its action and its alert's part (small); the trigger's model is
        // copied only while that send runs.
        let mut jobs: Vec<(String, String, Map, Map)> = Vec::new();
        for (key, plan, extra) in &plans {
            for (aid, p) in plan {
                if let Planned::Send(a) = p {
                    jobs.push((key.clone(), aid.clone(), a.clone(), extra.clone()));
                }
            }
        }
        let sent: Vec<((String, String), Value)> = futures::stream::iter(jobs)
            .map(|(key, aid, a, extra): (String, String, Map, Map)| async move {
                let mut model = base.clone();
                if let Value::Obj(m) = &mut model {
                    m.extend(extra);
                }
                ((key, aid), self.send(&a, &model).await)
            })
            .buffered(SEND_AT_ONCE)
            .collect()
            .await;
        let mut sent: std::collections::HashMap<(String, String), Value> = sent.into_iter().collect();
        plans
            .into_iter()
            .map(|(key, plan, _)| {
                let results: Map = plan
                    .into_iter()
                    .map(|(aid, p)| {
                        let r = match p {
                            Planned::Done(v) => v,
                            Planned::Send(_) => sent.remove(&(key.clone(), aid.clone())).unwrap_or(Value::Null),
                        };
                        (aid, r)
                    })
                    .collect();
                (key, results)
            })
            .collect()
    }

    async fn save(&self, alerts: Vec<(String, Map)>) -> EsResult<()> {
        if self.live { alerts::save_many(self.cluster, alerts).await } else { Ok(()) }
    }

    async fn complete(&self, done: Vec<&alerts::Stored>) -> EsResult<()> {
        if !self.live {
            return Ok(());
        }
        let moved = done
            .into_iter()
            .map(|a| {
                let mut alert = a.alert.clone();
                alert.insert("state".into(), "COMPLETED".into());
                alert.insert("end_time".into(), self.now.into());
                (a.id.clone(), alert)
            })
            .collect();
        alerts::to_history_many(self.cluster, moved, self.now).await
    }

    fn triggers(&self) -> Vec<(String, Map)> {
        self.monitor
            .get("triggers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_object()?.iter().next().and_then(|(k, v)| Some((k.clone(), v.as_object()?.clone()))))
            .collect()
    }

    /// A trigger's compiled painless condition.
    fn compiled(&self, trigger: &Map) -> Result<crate::scripting::Bound, String> {
        let script = trigger.get("condition").and_then(|c| c.get("script")).cloned().unwrap_or(Value::Null);
        let bound = crate::xpack::watcher::parse::compile(self.cluster, &script, Context::WatcherCondition).map_err(|e| str_of(&e))?;
        if bound.painless().is_none() {
            return Err("only painless trigger conditions run".into());
        }
        Ok(bound)
    }

    /// Runs a compiled condition with `ctx` (`None`: an empty one) and extra `params`.
    fn holds(&self, bound: &crate::scripting::Bound, ctx: Option<&search_painless::Value>, params: Option<&Map>) -> Result<bool, String> {
        let Some(sc) = bound.painless() else { return Err("only painless trigger conditions run".into()) };
        let mut inst = sc.instance();
        match params {
            Some(extra) => {
                let mut p = crate::scripting::from_serde(&bound.params).as_object().cloned().unwrap_or_default();
                p.extend(extra.clone());
                inst.set_params(&crate::scripting::to_serde(&Value::Obj(p)));
            }
            None => inst.set_params(&bound.params),
        }
        let empty = search_painless::Value::from_json_map(&serde_json::Value::Object(Default::default()));
        inst.set_var("ctx", ctx.cloned().unwrap_or(empty));
        match crate::computing::for_a_document(self.cluster, || inst.execute(&mut search_painless::NoHost).map_err(crate::scripting::script_error)) {
            Ok(search_painless::Value::Bool(b)) => Ok(b),
            Ok(other) => Err(format!("trigger condition returned [{}], not a boolean", other.to_java_string())),
            Err(e) => Err(str_of(&e)),
        }
    }

    async fn inputs(&self) -> (Vec<Value>, Option<String>) {
        match self.refusal() {
            Some(r) => (Vec::new(), Some(r)),
            None => self.searches().await,
        }
    }

    async fn current(&self) -> EsResult<Vec<alerts::Stored>> {
        match &self.id {
            Some(id) if self.live => alerts::active(self.cluster, id).await,
            _ => Ok(Vec::new()),
        }
    }

    // --- query level ------------------------------------------------------------------------

    async fn query_level(&self) -> EsResult<Outcome> {
        let (results, input_error) = self.inputs().await;
        let current = self.current().await?;
        let mut out = Map::new();
        for (_, t) in self.triggers() {
            let tid = t.get("id").map(Value::to_es_string).unwrap_or_default();
            let prior = current.iter().find(|a| a.trigger_id() == tid);
            let mut extra = Map::new();
            extra.insert("alert".into(), prior.map(alerts::Stored::template).unwrap_or(Value::Null));
            let model = self.ctx(&t, &results, input_error.as_deref(), extra);
            let (triggered, error) = match &input_error {
                Some(e) => (false, Some(e.clone())),
                None => match self.compiled(&t).and_then(|b| {
                    let ctx = search_painless::Value::from_json_map(&crate::scripting::to_serde(&model));
                    self.holds(&b, Some(&ctx), None)
                }) {
                    Ok(b) => (b, None),
                    Err(e) => (false, Some(e)),
                },
            };
            let mut action_results = Map::new();
            if triggered || error.is_some() {
                let acked = prior.is_some_and(|a| a.state() == "ACKNOWLEDGED");
                if !(acked && error.is_none()) {
                    let state = if error.is_some() { "ERROR" } else { "ACTIVE" };
                    let (id, mut alert) = match prior {
                        Some(a) => {
                            let mut alert = a.alert.clone();
                            alert.insert("state".into(), state.into());
                            alert.insert("last_notification_time".into(), self.now.into());
                            alert.insert("error_message".into(), error.clone().map(Value::from).unwrap_or(Value::Null));
                            (a.id.clone(), alert)
                        }
                        None => {
                            let alert = alerts::new_alert(self.new_alert(&t, state, error.clone()));
                            (alerts::new_id(&alert), alert)
                        }
                    };
                    let plan = if triggered { self.plan(&t, &mut alert) } else { Vec::new() };
                    self.save(vec![(id.clone(), alert)]).await?;
                    if let Some((_, r)) = self.deliver(&model, vec![(id, plan, Map::new())]).await.into_iter().next() {
                        action_results = r;
                    }
                }
            } else if let Some(a) = prior {
                self.complete(vec![a]).await?;
            }
            out.insert(
                tid,
                obj! { "name" => t.get("name").cloned().unwrap_or(Value::Null), "triggered" => triggered, "action_results" => Value::Obj(action_results), "ppl_query_results" => Value::Arr(vec![]), "error" => error.map(Value::from).unwrap_or(Value::Null) },
            );
        }
        Ok(Outcome { answer: self.answer(input_results(results, input_error), out), context: None, problem: None })
    }

    fn answer(&self, inputs: Value, triggers: Map) -> Value {
        obj! {
            "monitor_name" => self.monitor.get("name").cloned().unwrap_or(Value::Null),
            "period_start" => self.period_start, "period_end" => self.now, "error" => Value::Null,
            "input_results" => inputs, "trigger_results" => Value::Obj(triggers),
        }
    }

    // --- bucket level -----------------------------------------------------------------------

    async fn bucket_level(&self) -> EsResult<Outcome> {
        let (mut results, input_error) = self.inputs().await;
        let current = self.current().await?;
        let mut active = current.len();
        let mut out = Map::new();
        let mut selections: Vec<(String, Value, Vec<i64>)> = Vec::new();
        for (_, t) in self.triggers() {
            let tid = t.get("id").map(Value::to_es_string).unwrap_or_default();
            let cond = t.get("condition").cloned().unwrap_or(Value::Null);
            let parent = cond.get("parent_bucket_path").map(Value::to_es_string).unwrap_or_default();
            let paths = cond.get("buckets_path").and_then(Value::as_object).cloned().unwrap_or_default();
            let mut error = input_error.clone();
            let buckets: Vec<Value> = results.first().and_then(|r| bucket_list(r, &parent)).unwrap_or_default();
            let mut selected = Vec::new();
            if error.is_none() {
                // The selector sees the bucket's values as `params` only (no `ctx`).
                match self.compiled(&t) {
                    Ok(bound) => {
                        for (i, b) in buckets.iter().enumerate() {
                            let Some(vars) = bucket_vars(b, &paths) else { continue };
                            match self.holds(&bound, None, Some(&vars)) {
                                Ok(true) => selected.push(i),
                                Ok(false) => {}
                                Err(e) => {
                                    error = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => error = Some(e),
                }
            }
            selections.push((tid.clone(), Value::from(parent.clone()), selected.iter().map(|i| *i as i64).collect()));
            let mine: std::collections::HashMap<String, &alerts::Stored> = current.iter().filter(|a| a.trigger_id() == tid).filter_map(|a| Some((a.bucket_hash()?, a))).collect();
            let mut agg_buckets = Map::new();
            let mut seen = std::collections::HashSet::new();
            let mut saves: Vec<(String, Map)> = Vec::new();
            // (hash, alert index in `saves`, new)
            let mut actionable: Vec<(String, usize, bool)> = Vec::new();
            for i in &selected {
                let b = &buckets[*i];
                let keys = bucket_keys(b);
                let hash = keys.iter().map(Value::to_es_string).collect::<Vec<_>>().join("#");
                let content = obj! { "parent_bucket_path" => parent.clone(), "bucket_keys" => Value::Arr(keys.clone()), "bucket" => b.clone() };
                agg_buckets.insert(hash.clone(), obj! { "agg_alert_content" => content.clone() });
                seen.insert(hash.clone());
                match mine.get(&hash) {
                    // Acknowledged: left as it is, no actions.
                    Some(a) if a.state() == "ACKNOWLEDGED" => {}
                    Some(a) => {
                        let mut alert = a.alert.clone();
                        alert.insert("last_notification_time".into(), self.now.into());
                        alert.insert("agg_alert_content".into(), content);
                        actionable.push((hash, saves.len(), false));
                        saves.push((a.id.clone(), alert));
                    }
                    None if active >= MAX_ACTIVE => {
                        error = Some(format!("the monitor keeps {MAX_ACTIVE} alerts already: no new ones until some complete"));
                    }
                    None => {
                        let mut n = self.new_alert(&t, "ACTIVE", None);
                        n.agg = Some(content);
                        let alert = alerts::new_alert(n);
                        active += 1;
                        actionable.push((hash, saves.len(), true));
                        saves.push((alerts::new_id(&alert), alert));
                    }
                }
            }
            let gone: Vec<&alerts::Stored> = if error.is_none() { mine.iter().filter(|(h, _)| !seen.contains(*h)).map(|(_, a)| *a).collect() } else { Vec::new() };
            active = active.saturating_sub(gone.len());
            let base = self.ctx(&t, &results, None, Map::new());
            let mut plans = Vec::new();
            for (hash, idx, new) in actionable.into_iter().take(MAX_ACTIONABLE) {
                let plan = self.plan(&t, &mut saves[idx].1);
                if plan.is_empty() {
                    continue;
                }
                let one = alerts::Stored { id: saves[idx].0.clone(), version: 1, alert: saves[idx].1.clone() };
                let mut extra = Map::new();
                extra.insert("newAlerts".into(), Value::Arr(if new { vec![bucket_template(&one)] } else { vec![] }));
                extra.insert("dedupedAlerts".into(), Value::Arr(if new { vec![] } else { vec![bucket_template(&one)] }));
                extra.insert("completedAlerts".into(), Value::Arr(vec![]));
                plans.push((hash, plan, extra));
            }
            self.save(saves).await?;
            self.complete(gone).await?;
            let mut action_results = Map::new();
            for (hash, r) in self.deliver(&base, plans).await {
                action_results.insert(hash, Value::Obj(r));
            }
            out.insert(tid, obj! { "name" => t.get("name").cloned().unwrap_or(Value::Null), "agg_result_buckets" => Value::Obj(agg_buckets), "action_results" => Value::Obj(action_results), "error" => error.map(Value::from).unwrap_or(Value::Null) });
        }
        // Each trigger's selection shows in the search response, as its pipeline aggregation.
        if let Some(Value::Obj(r)) = results.first_mut()
            && let Some(Value::Obj(aggs)) = r.get_mut("aggregations")
        {
            for (tid, parent, idx) in selections {
                aggs.insert(tid, obj! { "parent_bucket_path" => parent, "bucket_indices" => Value::Arr(idx.into_iter().map(Value::from).collect()) });
            }
            if let Value::Obj(h) = super::super::hash_ordered(Value::Obj(std::mem::take(aggs))) {
                *aggs = h;
            }
        }
        Ok(Outcome { answer: self.answer(input_results(results, input_error), out), context: None, problem: None })
    }

    // --- document level ---------------------------------------------------------------------

    async fn doc_level(&self) -> EsResult<Outcome> {
        let input = self.monitor.get("inputs").and_then(Value::as_array).and_then(|a| a.first()).and_then(|i| i.get("doc_level_input")).cloned().unwrap_or(Value::Null);
        let queries: Vec<Map> = input.get("queries").and_then(Value::as_array).into_iter().flatten().filter_map(|q| q.as_object().cloned()).collect();
        let prev = self.id.as_ref().and_then(|id| self.cluster.state().metadata.xpack.get(JOBS, id).and_then(|j| j.get("run_context")).cloned());
        let mut error = self.refusal();
        let windows = if error.is_none() {
            match windows(self.cluster, &self.monitor, prev.as_ref(), true).await {
                Ok(w) => w,
                Err(e) => {
                    error = Some(str_of(&e));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        // query id -> matching docs ("<id>|<index>"), and each doc's matched queries in order.
        let mut by_query: indexmap::IndexMap<String, Vec<String>> = indexmap::IndexMap::new();
        let mut docs: indexmap::IndexMap<String, Vec<usize>> = indexmap::IndexMap::new();
        let mut reread: std::collections::HashSet<String> = std::collections::HashSet::new();
        'outer: for (qi, q) in queries.iter().enumerate() {
            if error.is_some() {
                break;
            }
            let qid = q.get("id").map(Value::to_es_string).unwrap_or_default();
            let text = q.get("query").map(Value::to_es_string).unwrap_or_default();
            for w in &windows {
                if w.upto <= w.from {
                    continue;
                }
                let body = obj! {
                    "size" => DOC_WINDOW, "_source" => false, "seq_no_primary_term" => true, "sort" => crate::arr![obj! { "_seq_no" => "asc" }],
                    "query" => obj! { "bool" => obj! { "filter" => crate::arr![
                        obj! { "range" => obj! { "_seq_no" => obj! { "gt" => w.from, "lte" => w.upto } } },
                        obj! { "query_string" => obj! { "query" => text.clone() } },
                    ] } },
                };
                let call = internal::call(self.cluster, "POST", &format!("/{}/_search?preference=_shards:{}", enc(&w.index), w.shard), Some(&body));
                match self.as_owner(call).await {
                    Ok(r) => {
                        for h in r.pointer(&["hits", "hits"]).and_then(Value::as_array).into_iter().flatten() {
                            let doc = format!("{}|{}", h.get("_id").map(Value::to_es_string).unwrap_or_default(), w.index);
                            if w.reread.is_some_and(|r| h.get("_seq_no").and_then(Value::as_i64).is_some_and(|s| s <= r)) {
                                reread.insert(doc.clone());
                            }
                            by_query.entry(qid.clone()).or_default().push(doc.clone());
                            docs.entry(doc).or_default().push(qi);
                        }
                    }
                    Err(e) => {
                        error = Some(str_of(&e));
                        break 'outer;
                    }
                }
            }
        }
        // Read again on a new shard instance: those already alerted on aren't again.
        if !reread.is_empty()
            && let Some(id) = &self.id
        {
            let seen = alerted(self.cluster, id, reread.iter().cloned().collect()).await?;
            docs.retain(|d, _| !seen.contains(d));
        }
        let results = vec![Value::Obj(by_query.into_iter().map(|(k, v)| (k, Value::Arr(v.into_iter().map(Value::from).collect()))).collect())];
        // Document-level alerts never complete: past the cap, a run makes none and keeps its
        // position, so nothing it read is skipped once there's room again.
        let active = match &self.id {
            Some(id) if self.live && error.is_none() => alerts::count(self.cluster, id).await?,
            _ => 0,
        };
        // Every trigger's documents first: the cap is decided once for the whole run, before any
        // trigger saves or sends (one trigger over it means none alerts, and the position stays).
        let mut picked: Vec<(Map, Vec<String>, Option<String>)> = Vec::new();
        for (_, t) in self.triggers() {
            let source = t.get("condition").and_then(|c| c.get("script")).and_then(|s| s.get("source")).map(Value::to_es_string).unwrap_or_default();
            let mut terror = error.clone();
            let mut triggered = Vec::new();
            if terror.is_none() {
                match Expr::parse(&source) {
                    Ok(expr) => {
                        for (doc, qs) in &docs {
                            let matched: Vec<&Map> = qs.iter().map(|i| &queries[*i]).collect();
                            if expr.eval(&matched) {
                                triggered.push(doc.clone());
                            }
                        }
                    }
                    Err(e) => terror = Some(e),
                }
            }
            picked.push((t, triggered, terror));
        }
        let new: usize = picked.iter().map(|(_, d, _)| d.len()).sum();
        let cap = (active + new > MAX_ACTIVE).then(|| format!("the monitor keeps {MAX_ACTIVE} {CAPPED}: no new ones until some are acknowledged or the monitor is put again (which skips this window)"));
        let mut out = Map::new();
        for (t, triggered, mut terror) in picked {
            let tid = t.get("id").map(Value::to_es_string).unwrap_or_default();
            let mut saves: Vec<(String, Map)> = Vec::new();
            match &cap {
                Some(c) => terror = terror.or_else(|| Some(c.clone())),
                None => {
                    for doc in &triggered {
                        let mut n = self.new_alert(&t, "ACTIVE", None);
                        n.finding_ids = vec![Value::from(random_uuid())];
                        n.related_doc_ids = vec![Value::from(doc.clone())];
                        saves.push((random_uuid(), alerts::new_alert(n)));
                    }
                }
            }
            let base = self.ctx(&t, &results, None, Map::new());
            let mut plans = Vec::new();
            for (alert_id, alert) in saves.iter_mut().take(MAX_ACTIONABLE) {
                let plan = self.plan(&t, alert);
                if plan.is_empty() {
                    continue;
                }
                let one = alerts::Stored { id: alert_id.clone(), version: 1, alert: alert.clone() };
                let mut extra = Map::new();
                extra.insert("alerts".into(), crate::arr![one.template()]);
                plans.push((alert_id.clone(), plan, extra));
            }
            self.save(saves).await?;
            let mut action_results = Map::new();
            for (alert_id, r) in self.deliver(&base, plans).await {
                action_results.insert(alert_id, Value::Obj(r));
            }
            out.insert(
                tid,
                obj! { "name" => t.get("name").cloned().unwrap_or(Value::Null), "triggeredDocs" => Value::Arr(triggered.into_iter().map(Value::from).collect()), "action_results" => Value::Obj(action_results), "error" => terror.map(Value::from).unwrap_or(Value::Null) },
            );
        }
        let capped = cap.is_some();
        // The position moves only after every alert of the window is saved.
        let context = (error.is_none() && !capped && self.live && self.id.is_some()).then(|| context_of(&windows, self.now));
        Ok(Outcome { answer: self.answer(input_results(results, error), out), context, problem: cap })
    }
}

/// What a document-level run reads of one shard: `(from, upto]` by `_seq_no`.
struct Window {
    uuid: String,
    index: String,
    shard: u32,
    shards: u32,
    from: i64,
    upto: i64,
    instance: String,
    /// On a new shard instance, the old position (documents up to it may be read again).
    reread: Option<i64>,
}

/// The windows of a document-level monitor's indices, from its last position `prev` (`None`: a
/// new monitor). `read`: whether to read new documents (a monitor being stored starts at what's
/// searchable now and reads nothing).
async fn windows(cluster: &Cluster, monitor: &Map, prev: Option<&Value>, read: bool) -> EsResult<Vec<Window>> {
    let st = cluster.state();
    let exprs: Vec<String> = monitor
        .get("inputs")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|i| i.pointer(&["doc_level_input", "indices"]))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(Value::to_es_string)
        .collect();
    let names = crate::meta::resolve::resolve(&st, &exprs, &crate::meta::resolve::IndicesOptions::LENIENT_EXPAND_OPEN, crate::time::now_millis()).unwrap_or_default();
    let last_run = prev.and_then(|p| p.get("at")).and_then(Value::as_i64);
    let mut out = Vec::new();
    for name in names {
        let Some(idx) = st.metadata.indices.get(&name).cloned() else { continue };
        let engine = cluster.engine.index(cluster, &st, &idx)?;
        let kept = prev.and_then(|p| p.pointer(&["indices", &idx.uuid]));
        let created = idx.settings.get("index.creation_date").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        for s in 0..idx.number_of_shards() {
            let sh = engine.shard(s);
            let mut instance = format!("{:016x}", sh.instance);
            let at = kept.and_then(|k| k.get("shards")).and_then(Value::as_array).and_then(|a| a.get(s as usize));
            let (from, reread) = match at {
                Some(p) => {
                    let seq = p.get("seq").and_then(Value::as_i64).unwrap_or(-1);
                    let stored = p.get("instance").and_then(Value::as_str);
                    if stored == Some(instance.as_str()) {
                        (seq, None)
                    } else if !read {
                        // Kept as it was (a put): the next run settles another instance's position.
                        instance = stored.unwrap_or_default().to_string();
                        (seq, None)
                    } else {
                        // Positions past what this instance opened with may name operations that
                        // never reached durable storage (and were given out again since).
                        let from = seq.min(sh.opened_seq);
                        (from, (from < seq).then_some(seq))
                    }
                }
                // An index created since the last run is read from its start; any other the
                // monitor didn't read yet, from what's searchable now.
                None if read && last_run.is_some_and(|t| created > t) => (-1, None),
                None => (i64::MAX, None),
            };
            out.push(Window { uuid: idx.uuid.clone(), index: name.clone(), shard: s, shards: idx.number_of_shards(), from, upto: from, instance, reread });
        }
    }
    drop(st);
    for w in &mut out {
        let start = w.from == i64::MAX;
        // What's searchable past the position, as the cluster sees it: the window is the next
        // DOC_WINDOW documents, or (starting fresh) just the newest one's sequence number.
        let body = if start {
            obj! { "size" => 1, "_source" => false, "seq_no_primary_term" => true, "sort" => crate::arr![obj! { "_seq_no" => "desc" }] }
        } else {
            obj! { "size" => DOC_WINDOW, "_source" => false, "seq_no_primary_term" => true, "sort" => crate::arr![obj! { "_seq_no" => "asc" }], "query" => obj! { "range" => obj! { "_seq_no" => obj! { "gt" => w.from } } } }
        };
        let r = internal::call_system(cluster, "POST", &format!("/{}/_search?preference=_shards:{}", enc(&w.index), w.shard), Some(&body)).await?;
        let last = r.pointer(&["hits", "hits"]).and_then(Value::as_array).and_then(|h| h.last()).and_then(|h| h.get("_seq_no")).and_then(Value::as_i64);
        if start {
            w.from = last.unwrap_or(-1);
            w.upto = w.from;
        } else if read {
            w.upto = last.unwrap_or(w.from);
        } else {
            w.upto = w.from;
        }
    }
    Ok(out)
}

/// A document-level monitor's position after reading `windows`.
fn context_of(windows: &[Window], now: i64) -> Value {
    let mut indices = Map::new();
    for w in windows {
        let e = indices.entry(w.uuid.clone()).or_insert_with(|| obj! { "name" => w.index.clone(), "shards" => Value::Arr(vec![Value::Null; w.shards as usize]) });
        if let Some(Value::Arr(a)) = e.as_object_mut().and_then(|m| m.get_mut("shards"))
            && let Some(slot) = a.get_mut(w.shard as usize)
        {
            *slot = obj! { "seq" => w.upto, "instance" => w.instance.clone() };
        }
    }
    obj! { "at" => now, "indices" => Value::Obj(indices) }
}

/// A document-level monitor's position when it's stored: `prev` kept on the indices it read (a
/// put), and what's searchable now on any other it names (all of them for a new monitor, or one
/// put again after a capped run).
pub(crate) async fn initial_context(cluster: &Cluster, monitor: &Map, prev: Option<&Value>, now: i64) -> Value {
    match windows(cluster, monitor, prev, false).await {
        Ok(w) => context_of(&w, now),
        Err(_) => obj! { "at" => now, "indices" => obj! {} },
    }
}

/// Which of `docs` already have an alert of monitor `id` (active or in the history).
async fn alerted(cluster: &Cluster, id: &str, docs: Vec<String>) -> EsResult<std::collections::HashSet<String>> {
    let body = obj! {
        "size" => docs.len(), "_source" => crate::arr!["related_doc_ids"],
        "query" => obj! { "bool" => obj! { "filter" => crate::arr![
            obj! { "term" => obj! { "monitor_id" => id } },
            obj! { "terms" => obj! { "related_doc_ids.keyword" => Value::Arr(docs.into_iter().map(Value::from).collect()) } },
        ] } },
    };
    let r = internal::call_system(cluster, "POST", &format!("/{}/_search?expand_wildcards=all&ignore_unavailable=true", super::ALL_ALERTS), Some(&body)).await?;
    Ok(r.pointer(&["hits", "hits"]).and_then(Value::as_array).into_iter().flatten().filter_map(|h| h.pointer(&["_source", "related_doc_ids"])?.as_array().cloned()).flatten().map(|v| v.to_es_string()).collect())
}

fn input_results(results: Vec<Value>, error: Option<String>) -> Value {
    obj! { "results" => Value::Arr(results), "ppl_query_results" => Value::Arr(vec![]), "ppl_num_results" => Value::Null, "error" => error.map(Value::from).unwrap_or(Value::Null) }
}

/// A bucket-level alert as a template argument (`bucket_keys` joined by commas).
fn bucket_template(a: &alerts::Stored) -> Value {
    let mut t = a.template();
    if let Value::Obj(m) = &mut t {
        m.shift_remove("agg_alert_content");
        let keys = m.get("bucket_keys").and_then(Value::as_array).map(|k| k.iter().map(Value::to_es_string).collect::<Vec<_>>().join(","));
        m.insert("bucket_keys".into(), keys.map(Value::from).unwrap_or(Value::Null));
    }
    t
}

/// The buckets of `path` (`a>b` for a sub-aggregation of a single-bucket one) in a response.
fn bucket_list(r: &Value, path: &str) -> Option<Vec<Value>> {
    let mut cur = r.get("aggregations")?;
    for (i, seg) in path.split('>').enumerate() {
        if i > 0 {
            cur = cur.get(seg).or_else(|| cur.get("aggregations").and_then(|a| a.get(seg)))?;
        } else {
            cur = cur.get(seg)?;
        }
    }
    match cur.get("buckets")? {
        Value::Arr(a) => Some(a.clone()),
        Value::Obj(m) => Some(m.iter().map(|(k, v)| {
            let mut b = v.as_object().cloned().unwrap_or_default();
            b.entry("key".to_string()).or_insert(Value::from(k.clone()));
            Value::Obj(b)
        }).collect()),
        _ => None,
    }
}

/// A bucket's keys: a composite's key values in order, else its `key_as_string` or `key`.
fn bucket_keys(b: &Value) -> Vec<Value> {
    match b.get("key") {
        Some(Value::Obj(m)) => m.values().map(|v| Value::from(v.to_es_string())).collect(),
        Some(k) => vec![Value::from(b.get("key_as_string").unwrap_or(k).to_es_string())],
        None => Vec::new(),
    }
}

/// The `buckets_path` values of one bucket (`None`: one is missing, skipped by `gap_policy`).
fn bucket_vars(b: &Value, paths: &Map) -> Option<Map> {
    let mut vars = Map::new();
    for (var, path) in paths {
        let path = path.to_es_string();
        let v = match path.as_str() {
            "_count" => b.get("doc_count").cloned(),
            "_key" => b.get("key").cloned(),
            p => {
                let (agg, metric) = p.split_once('.').map_or((p, "value"), |(a, m)| (a, m));
                match b.get(agg) {
                    Some(Value::Obj(m)) => m.get(metric).cloned().or_else(|| m.get("value").cloned()),
                    other => other.cloned(),
                }
            }
        };
        match v {
            Some(v) if !v.is_null() => {
                vars.insert(var.clone(), v);
            }
            _ => return None,
        }
    }
    Some(vars)
}

/// A document-level trigger's expression (`TriggerExpressionParser`).
enum Expr {
    Query(String, String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl Expr {
    fn parse(src: &str) -> Result<Expr, String> {
        let toks = tokens(src)?;
        let mut pos = 0;
        let e = Self::or(&toks, &mut pos)?;
        if pos != toks.len() {
            return Err(format!("Invalid trigger expression [{src}]"));
        }
        Ok(e)
    }

    fn or(t: &[String], p: &mut usize) -> Result<Expr, String> {
        let mut l = Self::and(t, p)?;
        while t.get(*p).is_some_and(|x| x == "||") {
            *p += 1;
            l = Expr::Or(Box::new(l), Box::new(Self::and(t, p)?));
        }
        Ok(l)
    }

    fn and(t: &[String], p: &mut usize) -> Result<Expr, String> {
        let mut l = Self::not(t, p)?;
        while t.get(*p).is_some_and(|x| x == "&&") {
            *p += 1;
            l = Expr::And(Box::new(l), Box::new(Self::not(t, p)?));
        }
        Ok(l)
    }

    fn not(t: &[String], p: &mut usize) -> Result<Expr, String> {
        match t.get(*p).map(String::as_str) {
            Some("!") => {
                *p += 1;
                Ok(Expr::Not(Box::new(Self::not(t, p)?)))
            }
            Some("(") => {
                *p += 1;
                let e = Self::or(t, p)?;
                if t.get(*p).map(String::as_str) != Some(")") {
                    return Err("Invalid trigger expression: unbalanced parentheses".into());
                }
                *p += 1;
                Ok(e)
            }
            Some(q) if q.starts_with("query[") && q.ends_with(']') => {
                *p += 1;
                let inner = &q["query[".len()..q.len() - 1];
                let (k, v) = inner.split_once('=').ok_or_else(|| format!("Invalid trigger expression term [{q}]"))?;
                Ok(Expr::Query(k.trim().to_string(), v.trim().trim_matches('"').to_string()))
            }
            other => Err(format!("Invalid trigger expression term [{}]", other.unwrap_or(""))),
        }
    }

    fn eval(&self, matched: &[&Map]) -> bool {
        match self {
            Expr::Query(k, v) => matched.iter().any(|q| match k.as_str() {
                "tag" => q.get("tags").and_then(Value::as_array).is_some_and(|t| t.iter().any(|x| x.to_es_string() == *v)),
                field => q.get(field).map(Value::to_es_string).as_deref() == Some(v.as_str()),
            }),
            Expr::Not(e) => !e.eval(matched),
            Expr::And(a, b) => a.eval(matched) && b.eval(matched),
            Expr::Or(a, b) => a.eval(matched) || b.eval(matched),
        }
    }
}

fn tokens(src: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let b: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            c if c.is_whitespace() => i += 1,
            '(' | ')' | '!' => {
                out.push(b[i].to_string());
                i += 1;
            }
            '&' | '|' if b.get(i + 1) == Some(&b[i]) => {
                out.push(format!("{0}{0}", b[i]));
                i += 2;
            }
            _ => {
                let start = i;
                if src[src.char_indices().nth(i).map_or(src.len(), |(o, _)| o)..].starts_with("query[") {
                    while i < b.len() && b[i] != ']' {
                        i += 1;
                    }
                    i += 1;
                } else {
                    while i < b.len() && !b[i].is_whitespace() && !matches!(b[i], '(' | ')') {
                        i += 1;
                    }
                }
                out.push(b[start..i.min(b.len())].iter().collect());
            }
        }
    }
    Ok(out)
}

/// A run of `monitor`, its creator `owner` (`None`: a superuser) resolved once, here: the whole
/// run is authorized as they are now, or refused (`denied`, or a creator who can't act).
#[allow(clippy::too_many_arguments)]
pub(super) fn new_run<'a>(cluster: &'a Cluster, id: Option<String>, version: i64, monitor: Map, owner: Option<&Value>, denied: Option<String>, live: bool, now: i64) -> Run<'a> {
    let schedule = monitor.get("schedule").cloned().unwrap_or(Value::Null);
    let execution_id = format!("{}_{}_{}", id.clone().unwrap_or_default(), chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.9f"), random_uuid());
    let run_as = match denied {
        Some(d) => RunAs::Refused(d),
        None => RunAs::resolve(cluster, owner).unwrap_or_else(RunAs::Refused),
    };
    let rendered = parking_lot::Mutex::new(Rendered { used: 0, held: crate::breaker::Reservation::new(cluster.breakers.request(cluster, &cluster.state())) });
    Run { cluster, id, version, period_start: now.saturating_sub(super::period_ms(&schedule, now)), monitor, run_as, rendered, live, now, execution_id }
}

/// One run of `monitor`.
#[allow(clippy::too_many_arguments)]
async fn run_monitor(cluster: &Cluster, id: Option<String>, version: i64, monitor: Map, owner: Option<Value>, denied: Option<String>, live: bool, now: i64) -> EsResult<Outcome> {
    let run = new_run(cluster, id, version, monitor, owner.as_ref(), denied, live, now);
    match run.monitor.get("monitor_type").and_then(Value::as_str).unwrap_or("query_level_monitor") {
        "bucket_level_monitor" => run.bucket_level().await,
        "doc_level_monitor" => run.doc_level().await,
        _ => run.query_level().await,
    }
}

/// Who a stored monitor runs as, or why it may not run.
fn owner_of(cluster: &Cluster, stored: &Stored) -> (Option<Value>, Option<String>) {
    match super::owner(&cluster.state(), stored) {
        Ok(o) => (o, None),
        Err(why) => (None, Some(why)),
    }
}

pub async fn execute(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let dryrun = ctx.bool_param("dryrun", false)?;
    let now = ctx.now_ms;
    let out = match ctx.path_param("monitor_id") {
        Some(id) => {
            let Some(stored) = super::read(ctx.cluster, id).await? else {
                return Err(alerting(404, "org.opensearch.OpenSearchStatusException", format!("Can't find monitor with id: {id}")));
            };
            let (owner, denied) = owner_of(ctx.cluster, &stored);
            // A live run is one of the cluster's runs: it never reads the same window, or writes
            // the same alerts, as a scheduled run of the monitor at the same time.
            let runs = &ctx.cluster.xpack.alerting_runs;
            if !dryrun && !runs.begin(id) {
                return Err(EsError::new(409, "status_exception", format!("Monitor [{id}] is running: try again when it's done")));
            }
            struct Slot<'a>(&'a super::Runs, &'a str, bool);
            impl Drop for Slot<'_> {
                fn drop(&mut self) {
                    if self.2 {
                        self.0.end(self.1);
                    }
                }
            }
            let _slot = Slot(runs, id, !dryrun);
            let out = bounded(run_monitor(ctx.cluster, Some(id.to_string()), stored.version, stored.monitor, owner, denied, !dryrun, now)).await?;
            if out.context.is_some() {
                super::finished(ctx.cluster, id, None, out.context.clone(), now).await;
            }
            out
        }
        None => {
            let body = ctx.body_map()?.unwrap_or_default();
            let user = internal::stored_user(crate::xpack::security::principal(ctx));
            let monitor = super::parse_monitor(&body, None, now)?;
            bounded(run_monitor(ctx.cluster, None, 1, monitor, user, None, false, now)).await?
        }
    };
    Reply::ok(out.answer)
}

/// An `_execute` run held to a scheduled run's ceiling ([`crate::xpack::watcher::RUN_MAX`]).
async fn bounded<T>(run: impl std::future::Future<Output = EsResult<T>>) -> EsResult<T> {
    let max = crate::xpack::watcher::RUN_MAX;
    let r = tokio::time::timeout(max, run).await;
    // A run stopped in a remote wait (a query's embedding) left the request's slots out.
    crate::thread_pool::settle().await;
    r.unwrap_or_else(|_| Err(EsError::new(504, "timeout_exception", format!("the monitor's run took longer than {} s", max.as_secs()))))
}

/// A scheduled run of monitor `id` (its next run already set): its alerts kept, and how it ended
/// recorded on its job record.
pub(crate) async fn scheduled(cluster: &Cluster, id: &str, now: i64) {
    let stored = match super::read(cluster, id).await {
        Ok(Some(s)) => s,
        Ok(None) => return super::finished(cluster, id, Some(format!("monitor [{id}] has no document")), None, now).await,
        Err(e) => return super::finished(cluster, id, Some(str_of(&e)), None, now).await,
    };
    let (owner, denied) = owner_of(cluster, &stored);
    let refused = denied.clone();
    match run_monitor(cluster, Some(id.to_string()), stored.version, stored.monitor, owner, denied, true, now).await {
        Ok(out) => super::finished(cluster, id, refused.or(out.problem), out.context, now).await,
        Err(e) => super::finished(cluster, id, Some(str_of(&e)), None, now).await,
    }
}

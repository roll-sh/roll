//! Workers that follow their work (docs/apps/README.md, "Workers that follow their work"): a
//! worker with `run.scale` runs one instance per `per_instance` messages its stream consumer
//! group is behind, or its queue holds (a roll queue, or a list in a roll Redis: Sidekiq's,
//! BullMQ's, Celery's), within `min_instances`–`max_instances`. Every ten seconds the service's
//! owner reads the lag or the depth (only for a stream, queue or Redis on the service's own
//! project: another tenant's is never read) and sets the worker's target; the reaper starts
//! instances at once and stops one only after fewer were wanted for `scale_down_after`. A Redis
//! queue that can't be read [`FAILED_READS`] times in a row leaves one instance running.
//!
//! With `metric` instead, the worker follows a gauge of its own: the newest point of each of its
//! series from the last minute (its Prometheus endpoint's, [`crate::prom`], or its SDK's OTLP
//! metrics), the largest of them or their sum. KEDA's Prometheus scaler, Cloud Run's custom
//! metrics. A counter or histogram isn't a level, so it's said and not followed.

use crate::Apps;
use crate::live::EnvLive;
use crate::model::RunType;
use std::sync::Arc;

/// Failed reads in a row (ten minutes of passes) before a worker stops following its last reading:
/// while nobody knows how much waits, a busy one isn't taken down to one instance.
pub const FAILED_READS: u32 = 60;

/// What `l` follows wasn't read (`why`): a read failed, or the service may not follow it (which a
/// node that's starting, or can't read the workspace, says of its own things too). For
/// [`FAILED_READS`] in a row it keeps what it last read; then, or at once when what it follows is
/// gone (a 404), it runs one instance until a read works again: never stuck at its last scale.
fn unread(l: &EnvLive, why: String, gone: bool) {
    l.forget_backlog();
    if l.read_failed() >= FAILED_READS || gone {
        l.set_wanted(1, None);
        l.note_scale(&format!("{why}; one instance runs until it reads again"));
    } else {
        l.note_scale(&why);
    }
}

/// Whether a read failed because what it reads is gone: rolld's API answered 404. (A node that's
/// behind says so too, but the first instance goes only after `scale_down_after` of it.)
fn gone(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("answered 404")
}

impl Apps {
    /// One pass over the scaling workers this node owns.
    pub async fn scale_workers(self: &Arc<Self>) {
        for l in self.lives().into_iter().filter(|l| self.owns(&l.service)) {
            let Some(tpl) = l.template() else { continue };
            let Some(sc) = tpl.run.scale.clone() else {
                // Not following anything (any more): no stale target for when it does again.
                l.set_wanted(0, None);
                continue;
            };
            let run = &tpl.run;
            if run.kind != RunType::Worker {
                continue;
            }
            if !sc.metric.is_empty() {
                match self.gauge(&l.service, &l.env, &sc.metric, sc.sum).await {
                    Ok(v) => {
                        l.note_scale("");
                        let level = v.max(0.0).ceil() as u64;
                        l.set_wanted(sc.instances(level, run.min_instances, run.max_instances), Some(level));
                    }
                    Err(why) => {
                        l.forget_backlog();
                        l.note_scale(&format!("scale: {why}"));
                    }
                }
                continue;
            }
            let sid = l.service.clone();
            let Ok(svc) = self.db(move |s| s.service(&sid)).await else { continue };
            if sc.follows_redis() {
                if let Err(why) = self.followable(&svc.project, roll_workspace::Kind::Redis, &sc.redis, "redis") {
                    unread(&l, format!("scaling on a Redis queue is off: {why}"), false);
                    continue;
                }
                let mut depth = Ok(0u64);
                for what in sc.redis_reads() {
                    let Ok(sum) = depth else { break };
                    depth = self.deps.resources.redis_length(&sc.redis, &what).await.map(|n| sum.saturating_add(n));
                }
                match depth {
                    Ok(depth) => {
                        l.note_scale("");
                        l.set_wanted(sc.instances(depth, run.min_instances, run.max_instances), Some(depth));
                    }
                    Err(e) => unread(&l, format!("scale: reading redis {}'s queue: {e:#}", sc.redis), gone(&e)),
                }
                continue;
            }
            if !sc.vhost.is_empty() {
                if let Err(why) = self.queue_followable(&svc.project, &sc.vhost) {
                    unread(&l, format!("scaling on a queue is off: {why}"), false);
                    continue;
                }
                match self.deps.resources.depth(&sc.vhost, &sc.queue).await {
                    Ok(depth) => {
                        l.note_scale("");
                        l.set_wanted(sc.instances(depth, run.min_instances, run.max_instances), Some(depth));
                    }
                    Err(e) => unread(&l, format!("scale: reading {}'s depth: {e:#}", sc.queue), gone(&e)),
                }
                continue;
            }
            // A canvas proves ownership only where the operator placed it (as roll secrets
            // refuses links on a person's project).
            if let Err(why) = self.stream_followable(&svc.project, &sc.stream) {
                unread(&l, format!("scaling on a backlog is off: {why}"), false);
                continue;
            }
            match self.deps.resources.backlog(&sc.stream, &sc.group).await {
                Ok(lag) => {
                    l.note_scale("");
                    l.set_wanted(sc.instances(lag, run.min_instances, run.max_instances), Some(lag));
                }
                Err(e) => unread(&l, format!("scale: reading {}'s lag: {e:#}", sc.group), gone(&e)),
            }
        }
    }
}

impl Apps {
    /// Whether a service of `project` may read `vhost`'s queues: it's on the project's canvas,
    /// and the project stands for it (`Workspace::trusts`: the operator's project, or one whose
    /// owner roll can tell it's theirs). Another tenant's queue is never read.
    pub(crate) fn queue_followable(&self, project: &str, vhost: &str) -> std::result::Result<(), String> {
        self.followable(project, roll_workspace::Kind::Queue, vhost, "queue")
    }

    /// Whether a service of `project` may read resource `r#ref` of `kind` (`noun` in what's
    /// said): on the project's canvas, and one the project stands for.
    pub(crate) fn followable(&self, project: &str, kind: roll_workspace::Kind, r#ref: &str, noun: &str) -> std::result::Result<(), String> {
        let ws = self.deps.workspace.as_ref().ok_or("no workspace on this node")?;
        let p = ws.get(roll_workspace::Scope::All, project).map_err(|e| format!("its project: {e}"))?;
        let refs = ws.kept_as(kind, r#ref);
        if !p.resources.iter().any(|r| r.kind == kind && refs.contains(&r.r#ref)) {
            return Err(format!("{noun} {ref} isn't on this service's project"));
        }
        if !ws.trusts(&p, kind, r#ref) {
            return Err(format!("{noun} {ref} is on this project's canvas, but roll can't tell it's the project's"));
        }
        Ok(())
    }

    /// A gauge of the environment's own, now: each series' newest point of the last minute, the
    /// largest or the sum. An error says why there's nothing to follow.
    pub(crate) async fn gauge(self: &Arc<Self>, service: &str, env: &str, name: &str, sum: bool) -> Result<f64, String> {
        let since = code_sql::now_ms() - 60_000;
        let needle = format!("\"name\":{}", serde_json::to_string(name).unwrap_or_default());
        let (lines, _) = self.logs.read(&crate::traces::metric_key(service, env), |l| l.text.contains(&needle), Some(since), None, 20_000).await;
        let mut newest: std::collections::HashMap<String, crate::otlp::Point> = std::collections::HashMap::new();
        for l in &lines {
            let Ok(p) = serde_json::from_str::<crate::otlp::Point>(&l.text) else { continue };
            if p.name != name {
                continue;
            }
            if p.kind != "gauge" {
                return Err(format!("{name} is a {}, not a gauge: scale on a level (a queue's depth, jobs in flight)", if p.counter { "counter" } else { p.kind.as_str() }));
            }
            let key = p.attrs.iter().map(|(k, v)| format!("{k}={v}|")).collect::<String>();
            if newest.get(&key).is_none_or(|q| p.time >= q.time) {
                newest.insert(key, p);
            }
        }
        if newest.is_empty() {
            return Err(format!("no {name} in the last minute (its metrics endpoint, or traces on for an SDK's)"));
        }
        let values = newest.values().map(|p| p.value).filter(|v| v.is_finite());
        Ok(if sum { values.sum() } else { values.fold(0.0, f64::max) })
    }
}

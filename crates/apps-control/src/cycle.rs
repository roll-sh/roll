//! Restarts on a schedule (Heroku's daily dyno cycling; docs/apps/README.md, "Restarts on a
//! schedule"): `run.restart_every_h` replaces each instance once it's that many hours old (plus
//! its [`crate::live::restart_jitter`]), one instance of an environment at a time, through the
//! restart route's own replacement ([`crate::live::EnvLive::restart_instance`]): a fresh one
//! answering first where it can, else stop then start. On the service's owner, from the
//! reaper's 10 s pass, reading only its own live state until an instance is due.

use crate::live::EnvLive;
use crate::model::DeployStatus;
use crate::Apps;
use serde_json::json;
use std::sync::Arc;

/// After a replacement that failed (the fresh instance didn't pass its health check), the
/// environment's next try.
const RETRY_MS: i64 = 15 * 60_000;

impl Apps {
    pub(crate) async fn restart_every_pass(self: &Arc<Self>, now: i64) {
        for l in self.lives().into_iter().filter(|l| self.owns(&l.service) && !self.capped(&l.service)) {
            let Some(name) = l.due_restart(now) else { continue };
            let key = crate::env_key(&l.service, &l.env);
            {
                let mut cycling = self.cycling.lock();
                if cycling.get(&key).is_some_and(|until| *until > now) {
                    continue;
                }
                cycling.insert(key.clone(), i64::MAX);
            }
            let this = self.clone();
            tokio::spawn(async move {
                let ok = this.restart_on_schedule(&l, &name, now).await;
                let mut cycling = this.cycling.lock();
                if ok {
                    cycling.remove(&key);
                } else {
                    cycling.insert(key, now + RETRY_MS);
                }
            });
        }
    }

    /// Replace `name` unless something holds the environment still: a deploy going live, a
    /// maintenance window, a deploy freeze or a pause (its own or its schedule's). False after a
    /// replacement that failed (tried again later); true otherwise, a hold included (looked at
    /// again on the next pass).
    async fn restart_on_schedule(self: &Arc<Self>, l: &Arc<EnvLive>, name: &str, now: i64) -> bool {
        let (sid, en) = (l.service.clone(), l.env.clone());
        let read = self.db(move |s| Ok((s.environment(&sid, &en)?, s.pending_deployments(&sid)?.into_iter().any(|d| d.environment == en && d.status == DeployStatus::Deploying)))).await;
        let Ok((row, deploying)) = read else { return true };
        let held = deploying || row.paused || row.maintenance.is_some() || row.freeze.as_ref().is_some_and(|f| f.on(now)) || row.pause_schedule.as_ref().is_some_and(|p| p.on(now));
        if held {
            return true;
        }
        let every = l.template().and_then(|t| t.run.restart_every_h);
        match l.restart_instance(name).await {
            Ok(()) => {
                self.audit("instance.restarted", &l.service, &l.env, Some("roll".into()), json!({ "instance": name, "scheduled": true, "every_h": every })).await;
                true
            }
            Err(e) => {
                l.log.stream(crate::logs::Stream::System).line(format!("restart on schedule: {e}; tried again in 15 minutes"));
                false
            }
        }
    }
}

//! A member's rights in a project shrank (docs/members.md, "Remove, and leave"): removed, left,
//! demoted, or their account deleted. What they made that hands values on, and that nothing checks
//! again at its next use, goes now. rolld calls [`Secrets::member_changed`] for each workspace
//! member event, after its write; it's safe to run twice.
//!
//! Everything else a person made checks them on every use instead (`maker_reaches`,
//! `registration_reaches`, `dead_exports`, `Within`, `person_caller`): their tokens, syncs,
//! identities, gateways, backup schedules, sinks, notify URLs, registered providers, and the
//! folders they shared.
//!
//! What can't be called back is said: the backups they took (each holds every value, and the
//! registrations' keys it carried), in one `backup.left` audit row with what to rotate, and in
//! health (`backup_left`) until those backups are older than the project's history.

use crate::access::{Action, Caller, Grants, Scope, is_person};
use crate::caller::Origin;
use crate::{Result, Secrets, audit};
use code_sql::{OptionalExtension, params};

/// How many makers one offboarding read binds.
const MAKERS_PER_READ: usize = 100;

/// `?1, ?2, …, ?n`: one list bound once and named in several places of a statement.
fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ")
}

impl Secrets {
    /// `user` lost rights in roll (docs/accounts.md, "Offboarding"): disabled, no longer an admin,
    /// or deleted. [`Secrets::member_changed`] for every project holding something they made that
    /// nothing checks again (an open share, a live lease, a shared folder, a key bound to hosts)
    /// or that can't be called back (a backup they took, a backup schedule they set up),
    /// themselves or through a token or identity of theirs, and for their memberships' projects:
    /// never a project only others made things in. An admin needs no membership to back a project
    /// up, so the backups are what names it. Their sessions' grant sees nothing once they're
    /// disabled, so those end. Safe to run twice; nothing comes back when they're enabled again.
    pub fn person_offboarded(&self, user: &str) -> Result<()> {
        if !is_person(user) {
            return Ok(());
        }
        // What they made: rows naming them, a token of theirs (roll-access lists every grant they
        // own, ended ones too) or an identity one of those made. Only theirs is read, never every
        // token's or identity's rows in the deployment.
        let mut makers = vec![user.to_string()];
        if let Some(grants) = &self.grants {
            let ids = grants.try_grants_of(user).map_err(|e| crate::Error::Internal(format!("listing an offboarded person's tokens: {e}")))?;
            makers.extend(ids.into_iter().map(|id| format!("token:{id}")));
        }
        let mut identities = vec![];
        for chunk in makers.chunks(MAKERS_PER_READ) {
            let ids: Vec<String> = self.db.read(|c| c.query(&format!("SELECT id FROM identities WHERE created_by IN ({})", numbered(chunk.len())), chunk.iter().map(String::as_str).collect::<Vec<_>>(), |r| r.get(0)))?;
            identities.extend(ids.into_iter().map(|id| format!("identity:{id}")));
        }
        makers.extend(identities);
        let mut projects = std::collections::BTreeSet::new();
        for chunk in makers.chunks(MAKERS_PER_READ) {
            let list = numbered(chunk.len());
            let found: Vec<String> = self.db.read(|c| {
                c.query(
                    &format!(
                        "SELECT project_id FROM shares WHERE ciphertext IS NOT NULL AND created_by IN ({list})
                         UNION SELECT project_id FROM leases WHERE revoked_at IS NULL AND (issued_by IN ({list}) OR consumer IN ({list}))
                         UNION SELECT e.project_id FROM exports x JOIN environments e ON e.id = x.env_id WHERE x.created_by IN ({list})
                         UNION SELECT project_id FROM key_hosts WHERE set_by IN ({list})
                         UNION SELECT project_id FROM audit WHERE action = 'project.backup' AND COALESCE(taken_by, actor) IN ({list})
                         UNION SELECT project_id FROM backup_schedules WHERE created_by IN ({list})"
                    ),
                    chunk.iter().map(String::as_str).collect::<Vec<_>>(),
                    |r| r.get(0),
                )
            })?;
            projects.extend(found);
        }
        let memberships = self.workspace.memberships_of(user).map_err(|e| crate::Error::Internal(format!("reading an offboarded person's memberships: {e}")))?;
        projects.extend(memberships.into_iter().map(|m| m.project));
        let mut failed = None;
        for project in projects {
            if let Err(e) = self.member_changed(&project, user) {
                tracing::warn!(%project, "ending an offboarded person's leases and shares: {e}");
                failed = Some(e);
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// `user` may no longer back `project` up: one `backup.left` audit row (once per backup they
    /// took) naming the backups they took in the project's history ([`crate::backup::taken_days`])
    /// and what each carried out, with what to rotate, and that a schedule they set up stops at
    /// its next run (`maker_reaches`).
    fn say_backups_left(&self, project: &str, user: &str) -> Result<()> {
        let since = self.db.now_ms()? - crate::backup::taken_days(self.history_days(project)?) * 86_400_000;
        let mut taken = vec![];
        for t in self.backups_taken(project, since, false)? {
            if self.made_by(&t.actor, user)? {
                taken.push(t);
            }
        }
        let schedule: Option<String> = self.db.read(|c| c.query_row("SELECT created_by FROM backup_schedules WHERE project_id = ?", [project], |r| r.get(0)).optional())?;
        let schedule = match schedule {
            Some(by) => self.made_by(&by, user)?,
            None => false,
        };
        let Some(newest) = taken.iter().map(|t| t.at).max() else {
            if !schedule {
                return Ok(());
            }
            return self.record_backups_left(project, user, 0, format!("{user} may no longer back the project up: the backup schedule they set up stops at its next run (an admin sets it up again)"));
        };
        let mut carried: Vec<String> = taken.iter().flat_map(|t| t.registrations.iter().cloned()).collect();
        carried.sort();
        carried.dedup();
        let n = taken.len();
        let mut summary = format!("{user} may no longer back the project up and took {n} backup{} since {} (each holds every value of the project)", if n == 1 { "" } else { "s" }, crate::health::chrono_day(since));
        if !carried.is_empty() {
            summary.push_str(&format!(": {}", carried.iter().map(|r| crate::backup::advice(r)).collect::<Vec<_>>().join("; ")));
        }
        if schedule {
            summary.push_str("; the backup schedule they set up stops at its next run");
        }
        self.record_backups_left(project, user, newest, summary)
    }

    /// One `backup.left` row about `user`, unless one since `newest` already says it.
    fn record_backups_left(&self, project: &str, user: &str, newest: i64, summary: String) -> Result<()> {
        let now = self.db.now_ms()?;
        let roll = Caller::consumer("roll:members");
        let keys = vec![user.to_string()];
        self.db.write(|c| {
            let said: i64 = c.query_row("SELECT COUNT(*) FROM audit WHERE project_id = ? AND action = 'backup.left' AND at >= ? AND keys = ?", params![project, newest, crate::json(&keys)], |r| r.get(0))?;
            if said == 0 {
                audit::record(c, self.keys()?, project, &roll, "backup.left", None, None, &keys, &summary.chars().take(1000).collect::<String>(), now)?;
            }
            Ok::<_, crate::Error>(())
        })
    }

    /// Whether `by` (a person, or a chain of tokens and identities, as roll secrets records who
    /// made or copied something) ends with `user`. A token already gone stands for whoever it
    /// was: its owner, as roll-access still knows it.
    pub fn made_by(&self, by: &str, user: &str) -> Result<bool> {
        if by == user {
            return Ok(true);
        }
        if let (Some(id), Some(grants)) = (by.strip_prefix("token:"), &self.grants)
            && grants.owner(id).flatten().as_deref() == Some(user)
        {
            return Ok(true);
        }
        Ok(matches!(self.maker(by)?, Origin::Person(p) if p == user))
    }

    /// The live dynamic leases of `of` in `project` whose holder may no longer reveal their key, as
    /// they are now (a developer narrowed to `development`, an admin made viewer, an environment
    /// protected or renamed under a rule that named it): revoked at once, each audited
    /// (`lease.revoke`), rather than left working until they expire. Outside any transaction; one
    /// that can't be revoked now goes back to the sweeper.
    pub(crate) fn revoke_unreaching_leases(&self, project: &str, of: Holders<'_>) -> Result<()> {
        let env = match of {
            Holders::Person(_) => None,
            Holders::Env { id, .. } => Some(id),
        };
        let leases: Vec<(String, Option<String>, String, String, String, String)> = self.db.read(|c| {
            c.query(
                "SELECT l.id, l.issued_by, l.consumer, e.slug, COALESCE(l.path, '/'), l.key FROM leases l JOIN environments e ON e.id = l.env_id
                 WHERE l.project_id = ? AND l.kind = 'dynamic' AND l.revoked_at IS NULL AND (CAST(? AS TEXT) IS NULL OR l.env_id = ?)",
                params![project, env, env],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
        })?;
        let roll = Caller::consumer(match of {
            Holders::Person(_) => "roll:members",
            Holders::Env { .. } => "roll:environments",
        });
        for (id, issued_by, consumer, env, path, key) in leases {
            let (reaches, who, why) = match of {
                Holders::Person(user) => {
                    if !(issued_by.as_deref().map(|b| self.made_by(b, user)).transpose()?.unwrap_or(false) || self.made_by(&consumer, user)?) {
                        continue;
                    }
                    (self.maker_reaches(user, &[(Action::Reveal, Scope::at(project, &env, &path))])?, user.to_string(), "")
                }
                Holders::Env { why, .. } => {
                    // Whoever it was issued to: a person or a roll-access token, as they are now.
                    // The operator, roll itself and a named consumer with no issuer aren't narrowed.
                    let holder = issued_by.unwrap_or(consumer);
                    if !(is_person(&holder) || holder.starts_with("token:")) {
                        continue;
                    }
                    let reaches = match self.maker_caller(&holder, "roll:environments") {
                        Ok(c) => c.allows(Action::Reveal, &Scope::at(project, &env, &path).key(&key)),
                        // Gone (a token revoked, a person who can't sign in): reaches nothing.
                        Err(crate::Error::Forbidden(_)) => false,
                        Err(e) => return Err(e),
                    };
                    (reaches, holder, why)
                }
            };
            if reaches {
                continue;
            }
            match self.revoke_one(&id) {
                Ok(true) => self.audit_now(project, &roll, "lease.revoke", Some(&env), Some(&path), &[], &format!("revoked {id}: {who} may no longer reveal {env}:{path}{why}")),
                Ok(false) => {}
                // The sweeper tries again.
                Err(e) => tracing::warn!(lease = %id, "revoking a narrowed lease: {e}"),
            }
        }
        Ok(())
    }

    /// [`Secrets::revoke_unreaching_leases`] after a change to environment `env_id` narrowed who
    /// reaches it (`why`: what changed, for the audit row), after its write: a failure is logged,
    /// never the change's (the sweeper ends each lease at its expiry regardless).
    pub(crate) fn env_narrowed(&self, project: &str, env_id: &str, why: &str) {
        if let Err(e) = self.revoke_unreaching_leases(project, Holders::Env { id: env_id, why }) {
            tracing::warn!(%project, "revoking leases an environment's change narrowed: {e}");
        }
    }

    /// `user`'s rights in `project` are what their session grant says now. Whatever they made,
    /// themselves or through a token of theirs (`token:tok_…` resolves to them through
    /// [`Secrets::maker`]):
    /// - no longer allowed to manage the project: the folders they shared with other projects stop
    ///   being shared (`exports`);
    /// - no longer a member: the one-time shares they made end, and the dynamic leases issued to
    ///   them are revoked;
    /// - still a member, narrowed: the dynamic leases issued to them where they may no longer
    ///   reveal are revoked.
    pub fn member_changed(&self, project: &str, user: &str) -> Result<()> {
        if !is_person(user) || self.project(project).is_err() {
            return Ok(());
        }
        let member = self.session_grants_now(user)?.sees(project);
        if member {
            self.revoke_unreaching_leases(project, Holders::Person(user))?;
        }
        let manages = self.maker_reaches(user, &[(Action::Admin, Scope::whole(project))])?;
        if manages && member {
            return Ok(());
        }
        crate::metrics::Counters::add(&self.counters.member_rechecks, 1);
        self.say_backups_left(project, user)?;
        // A key they bound stops counting for its hosts (`binder_reaches`): the project's consumers'
        // interception CAs are checked at their next ask, and one naming such a host ends.
        self.db.write(|c| c.execute(&format!("{}project_id = ?)", crate::intercept::RECHECK_HOLDERS), [project]))?;
        let theirs = |by: &str| self.made_by(by, user);
        let now = self.db.now_ms()?;
        let roll = Caller::consumer("roll:members");
        if !manages {
            // A gateway link they opened, or of a gateway they made, closes now if it no longer
            // may stay up (each link checks its opener and its gateway's maker again), not at its
            // next 30 s check. Outside any transaction.
            let gateways: Vec<String> = self.db.read(|c| c.query("SELECT id FROM gateways WHERE project_id = ?", [project], |r| r.get(0)))?;
            for g in &gateways {
                self.recheck_gateway(g);
            }
            let rows: Vec<(String, String, String, String)> = self.db.read(|c| {
                c.query("SELECT x.env_id, x.path, x.to_project, x.created_by FROM exports x JOIN environments e ON e.id = x.env_id WHERE e.project_id = ?", [project], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
            })?;
            let mut made = vec![];
            for (env, path, to, by) in rows {
                if theirs(&by)? {
                    made.push((env, path, to));
                }
            }
            if !made.is_empty() {
                self.db.write(|c| {
                    for (env, path, to) in &made {
                        c.execute("DELETE FROM exports WHERE env_id = ? AND path = ? AND to_project = ?", params![env, path, to])?;
                        crate::lasting::forget(c, "export", &crate::lasting::export_id(to, path), Some(env))?;
                    }
                    audit::record(c, self.keys()?, project, &roll, "exports.set", None, None, &[], &format!("{} folder share{} {user} made stopped: they may no longer manage the project", made.len(), if made.len() == 1 { "" } else { "s" }), now)?;
                    Ok::<_, crate::Error>(())
                })?;
            }
        }
        if !member {
            // What they asked to be told of stops at once (the worker would find it at the next event).
            self.disable_notifications_of(project, user, &format!("{user} is no longer a member of the project"))?;
            let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT id, created_by FROM shares WHERE project_id = ? AND ciphertext IS NOT NULL", [project], |r| Ok((r.get(0)?, r.get(1)?))))?;
            let mut ended = vec![];
            for (id, by) in rows {
                if theirs(&by)? {
                    ended.push(id);
                }
            }
            if !ended.is_empty() {
                self.db.write(|c| {
                    for id in &ended {
                        c.execute("UPDATE shares SET ciphertext = NULL, views_left = 0 WHERE id = ? AND project_id = ?", [id.as_str(), project])?;
                    }
                    audit::record(c, self.keys()?, project, &roll, "share.revoke", None, None, &[], &format!("{} share{} {user} made ended: they left the project", ended.len(), if ended.len() == 1 { "" } else { "s" }), now)?;
                    Ok::<_, crate::Error>(())
                })?;
            }
            let leases: Vec<(String, Option<String>, String)> = self.db.read(|c| c.query("SELECT id, issued_by, consumer FROM leases WHERE project_id = ? AND revoked_at IS NULL", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
            for (id, issued_by, consumer) in leases {
                if !(issued_by.as_deref().map(theirs).transpose()?.unwrap_or(false) || theirs(&consumer)?) {
                    continue;
                }
                // A failed revocation goes back to the sweeper, which tries again.
                if let Err(e) = self.revoke_one(&id) {
                    tracing::warn!(lease = %id, "revoking a removed member's lease: {e}");
                }
            }
        }
        Ok(())
    }
}

/// Whose leases [`Secrets::revoke_unreaching_leases`] looks at.
#[derive(Clone, Copy)]
pub(crate) enum Holders<'a> {
    /// Those issued to this person, or through a token of theirs, anywhere in the project: checked
    /// on their session now (a member removed, narrowed or demoted, an elevation's end).
    Person(&'a str),
    /// Every one in environment `id`, each checked as whoever it was issued to is now: a change
    /// to the environment narrowed who reaches it (`why`, for the audit row: `", it was protected"`).
    Env { id: &'a str, why: &'a str },
}

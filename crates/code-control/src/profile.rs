//! Owners' profiles (docs/code/http-api.md, "Profiles"): who follows whom, an owner's pinned
//! repos, and what a person did, a count a day.
//!
//! Contributions are counted per person, where the lander counts per repo: a row per (person, UTC
//! day, kind, repo), added to after the action's own write succeeded and outside it
//! ([`Code::contributed`], [`Code::credited`]), so landing stays O(change) and a count that
//! couldn't be written never fails what it counts. A person is a roll code owner of kind `user`;
//! a token bound to an agent (`agent:<name>`) or an automation's counts as that person's agent.
//! Counts say nothing of what was done where: a profile names a repo only to a caller who reads it.

use crate::api::{Body, Q};
use crate::db::now;
use crate::model::{Owner, OwnerKind, Repo};
use crate::{Caller, Code, Error, Result};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use code_sql::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- What a person did, a count a day: `day` is the unix day (UTC), `kind` one of landing,
-- agent_landing, change, review.
CREATE TABLE IF NOT EXISTS contributions (
    owner_id TEXT NOT NULL,
    day INTEGER NOT NULL,
    kind TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (owner_id, day, kind, repo_id)
);
-- Who follows whom, by owner id; `at` in unix milliseconds.
CREATE TABLE IF NOT EXISTS follows (
    follower TEXT NOT NULL,
    followee TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (follower, followee)
);
CREATE INDEX IF NOT EXISTS follows_followee ON follows (followee, at);
-- The repos an owner pins to its page, in order.
CREATE TABLE IF NOT EXISTS owner_pins (
    owner_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (owner_id, repo_id)
);
"#;

/// Most repos an owner pins.
pub const PINS_MAX: usize = 6;
/// Most owners a followers or following list answers.
const FOLLOWS_MAX: i64 = 100;
/// Most repos a profile says its person contributed to.
const CONTRIBUTED_MAX: usize = 50;
/// The repos a person did most in that `contributed` looks through for the ones its caller reads.
const CONTRIBUTED_SCAN: i64 = 200;
/// Most members an org's page names.
const PEOPLE_MAX: usize = 100;
/// The months of activity a profile lists.
const ACTIVITY_MONTHS: usize = 6;
/// The years a profile offers, newest first.
const YEARS_MAX: usize = 50;
/// The days of usage a profile shows.
const USAGE_DAYS: i64 = 30;
/// Usage reads an owner's runs among this many of its most recently changed mirrored records.
const USAGE_RECORDS: i64 = 5_000;
/// The models a profile's usage names.
const USAGE_MODELS: usize = 5;
const DAY_S: i64 = 86_400;

/// What a person did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contribution {
    /// Changesets landed on a branch.
    Landing,
    /// A change opened.
    Change,
    /// A review submitted.
    Review,
}

/// Whose profile something counts on: a person's roll code owner, and whether their agent did it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credit {
    pub owner_id: String,
    pub agent: bool,
}

impl Credit {
    /// As a merge queue entry keeps it until its change lands.
    pub(crate) fn stored(&self) -> String {
        if self.agent { format!("agent:{}", self.owner_id) } else { self.owner_id.clone() }
    }

    pub(crate) fn parse(s: &str) -> Option<Credit> {
        let (agent, owner_id) = match s.strip_prefix("agent:") {
            Some(id) => (true, id),
            None => (false, s),
        };
        (!owner_id.is_empty()).then(|| Credit { owner_id: owner_id.into(), agent })
    }
}

tokio::task_local! {
    /// The person rolld's gate signed in for this git request (a person's own roll token): the
    /// git backend sees only the token's name.
    pub(crate) static GIT_PERSON: Option<Credit>;
}

fn today() -> i64 {
    now().div_euclid(DAY_S)
}

fn date_of(day: i64) -> Option<chrono::NaiveDate> {
    chrono::DateTime::from_timestamp(day.checked_mul(DAY_S)?, 0).map(|d| d.date_naive())
}

fn day_of(year: i32, month: u32) -> Option<i64> {
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?;
    Some((chrono::NaiveDate::from_ymd_opt(year, month, 1)? - epoch).num_days())
}

/// The month `day` is in: its label (`2026-12`), its first day and the first day after it.
fn month_of(day: i64) -> Option<(String, i64, i64)> {
    use chrono::Datelike;
    let d = date_of(day)?;
    let (ny, nm) = if d.month() == 12 { (d.year() + 1, 1) } else { (d.year(), d.month() + 1) };
    Some((format!("{:04}-{:02}", d.year(), d.month()), day_of(d.year(), d.month())?, day_of(ny, nm)?))
}

fn year_of(day: i64) -> Option<i32> {
    use chrono::Datelike;
    date_of(day).map(|d| d.year())
}

impl Code {
    /// Whose profile what `caller` does counts on: a person (their own token or session), or a
    /// person's agent (a token bound to one, or an automation's). Nobody's for the admin, an app,
    /// an org's own token, or anyone anonymous.
    pub fn credit(&self, caller: &Caller) -> Option<Credit> {
        let Caller::Owner { id, token, .. } = caller else { return None };
        self.credit_of(id, token.starts_with("agent:") || token.starts_with("automation:"))
    }

    /// [`Code::credit`] for an owner known by id (an agent machine's grant).
    pub(crate) fn credit_of(&self, owner_id: &str, agent: bool) -> Option<Credit> {
        match self.db.owner_by_id(owner_id) {
            Ok(Some(o)) if o.kind == OwnerKind::User => Some(Credit { owner_id: o.id, agent }),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(owner = owner_id, error = %e, "a contribution's owner wasn't read");
                None
            }
        }
    }

    /// Count what `caller` just did in repo `repo_id` on their profile, `n` times: call it after
    /// the action's own write succeeded, never inside it. Does nothing for a caller who isn't a
    /// person or a person's agent.
    pub fn contributed(&self, caller: &Caller, repo_id: &str, kind: Contribution, n: u64) {
        if let Some(c) = self.credit(caller) {
            self.credited(&c, repo_id, kind, n);
        }
    }

    /// [`Code::contributed`] for a credit already worked out. An agent's landings count as the
    /// person's `agent_landing`; changes and reviews count only when the person made them.
    pub(crate) fn credited(&self, credit: &Credit, repo_id: &str, kind: Contribution, n: u64) {
        let kind = match (kind, credit.agent) {
            (Contribution::Landing, false) => "landing",
            (Contribution::Landing, true) => "agent_landing",
            (Contribution::Change, false) => "change",
            (Contribution::Review, false) => "review",
            (_, true) => return,
        };
        if n == 0 {
            return;
        }
        let written = self.db.sql().execute(
            "INSERT INTO contributions (owner_id, day, kind, repo_id, count) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (owner_id, day, kind, repo_id) DO UPDATE SET count = contributions.count + excluded.count",
            params![credit.owner_id, today(), kind, repo_id, i64::try_from(n).unwrap_or(i64::MAX)],
        );
        if let Err(e) = written {
            // What it counts is done and durable: a missing count never fails it.
            tracing::warn!(owner = %credit.owner_id, repo = repo_id, kind, error = %e, "a contribution wasn't counted");
        }
    }

    /// A landing counts for `credit`: its changesets, unless they were on the branch already.
    pub(crate) fn landed_by(&self, credit: Option<&Credit>, r: &crate::model::RepoRow, l: &code_store::Landed) {
        if let Some(c) = credit.filter(|_| !l.already) {
            self.credited(c, &r.id, Contribution::Landing, l.count.max(1) as u64);
        }
    }

    /// The person `caller` is, by their owner's id: 401 for nobody, 403 for a caller who isn't a
    /// person (the admin, an app, an agent's token, an org's).
    pub(crate) fn person(&self, caller: &Caller) -> Result<String> {
        match (caller, self.credit(caller)) {
            (Caller::Anonymous, _) => Err(Error::Unauthorized),
            (_, Some(Credit { owner_id, agent: false })) => Ok(owner_id),
            _ => Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::FOLLOWING.into())),
        }
    }

    /// `o` as `caller` sees it: `repos_count` counts the repos they read.
    pub(crate) fn owner_seen(&self, caller: &Caller, mut o: Owner) -> Result<Owner> {
        if *caller != Caller::Admin {
            o.repos_count = self.db.repos(Some(&o.id))?.iter().filter(|r| Self::can_read(caller, r)).count() as u64;
        }
        Ok(o)
    }

    fn count(&self, sql: &str, id: &str) -> Result<u64> {
        Ok(self.db.sql().query_row(sql, [id], |r| r.get::<_, i64>(0))? as u64)
    }

    /// The owners following `o` (`followers`), or the ones it follows: newest first.
    fn follow_list(&self, caller: &Caller, o: &Owner, followers: bool) -> Result<Vec<Owner>> {
        let sql = if followers {
            "SELECT follower FROM follows WHERE followee = ? ORDER BY at DESC, follower LIMIT ?"
        } else {
            "SELECT followee FROM follows WHERE follower = ? ORDER BY at DESC, followee LIMIT ?"
        };
        let ids: Vec<String> = self.db.sql().query(sql, params![o.id, FOLLOWS_MAX], |r| r.get(0))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(owner) = self.db.owner_by_id(&id)? {
                out.push(self.owner_seen(caller, owner)?);
            }
        }
        Ok(out)
    }

    /// The owner's pins `caller` reads, in order.
    async fn pins(&self, caller: &Caller, o: &Owner) -> Result<Vec<Repo>> {
        let ids: Vec<String> = self.db.sql().query("SELECT repo_id FROM owner_pins WHERE owner_id = ? ORDER BY position", [o.id.as_str()], |r| r.get(0))?;
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            rows.extend(self.db.repo_by_id(&id)?.filter(|r| Self::can_read(caller, r)));
        }
        self.repo_views(caller, &rows).await
    }

    /// The repos a person contributed to that aren't their own and that `caller` reads: most
    /// contributions first, then by name. What their pin editor offers beside their own repos.
    /// Looks through the [`CONTRIBUTED_SCAN`] repos they did most in.
    async fn contributed_to(&self, caller: &Caller, o: &Owner) -> Result<Vec<Repo>> {
        if o.kind != OwnerKind::User {
            return Ok(Vec::new());
        }
        let most: Vec<(String, i64)> = self.db.sql().query(
            "SELECT repo_id, SUM(count) FROM contributions WHERE owner_id = ? GROUP BY repo_id ORDER BY SUM(count) DESC, repo_id LIMIT ?",
            params![o.id, CONTRIBUTED_SCAN],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut rows = Vec::new();
        for (id, n) in most {
            if let Some(r) = self.db.repo_by_id(&id)?.filter(|r| r.owner_id != o.id && Self::can_read(caller, r)) {
                rows.push((n, r));
            }
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.full_name().cmp(&b.1.full_name())));
        let rows: Vec<crate::model::RepoRow> = rows.into_iter().take(CONTRIBUTED_MAX).map(|(_, r)| r).collect();
        self.repo_views(caller, &rows).await
    }

    /// `PUT /owners/{owner}/pins {repos}`: the owner's pins, replaced. A pin is one of the owner's
    /// own repos (shown only to who reads it), or, for a person, a public repo they contributed to.
    async fn set_pins(&self, caller: &Caller, owner: &str, body: &Value) -> Result<Vec<Repo>> {
        let o = self.owner_or_404(owner)?;
        self.check_manages_owner(caller, &o, "pin repositories for")?;
        let names = body.get("repos").and_then(Value::as_array).ok_or_else(|| Error::Invalid("repos is required: a list of owner/name".into()))?;
        if names.len() > PINS_MAX {
            return Err(Error::Invalid(format!("at most {PINS_MAX} pinned repositories")));
        }
        let mut ids: Vec<String> = Vec::with_capacity(names.len());
        for n in names {
            let full = n.as_str().map(str::trim).ok_or_else(|| Error::Invalid("repos is a list of owner/name".into()))?;
            // One answer for a repo that isn't there and one that isn't the caller's to know of.
            let unknown = || Error::Invalid(format!("unknown repository {full}"));
            let (ro, rn) = full.split_once('/').ok_or_else(unknown)?;
            let r = self.find_repo(ro, rn).map_err(|_| unknown())?;
            let contributed = || -> Result<bool> {
                Ok(o.kind == OwnerKind::User
                    && Self::is_public(&r)
                    && self.db.sql().query_row("SELECT 1 FROM contributions WHERE owner_id = ? AND repo_id = ? LIMIT 1", [o.id.as_str(), r.id.as_str()], |_| Ok(())).optional()?.is_some())
            };
            if !(r.owner_id == o.id || contributed()?) {
                return Err(unknown());
            }
            if !ids.contains(&r.id) {
                ids.push(r.id);
            }
        }
        self.db.write(|c| {
            c.execute("DELETE FROM owner_pins WHERE owner_id = ?", [o.id.as_str()])?;
            for (i, id) in ids.iter().enumerate() {
                c.execute("INSERT INTO owner_pins (owner_id, repo_id, position) VALUES (?, ?, ?)", params![o.id, id, i as i64])?;
            }
            Ok(())
        })?;
        self.pins(caller, &o).await
    }

    /// The orgs a person shows on their profile (their public memberships, the workspace's).
    fn public_orgs(&self, caller: &Caller, o: &Owner) -> Result<Vec<Value>> {
        let Some(reach) = self.org_reach.get().filter(|_| o.kind == OwnerKind::User) else { return Ok(Vec::new()) };
        let shown = reach.public_orgs(&o.id).map_err(|e| Error::Unavailable(format!("reading orgs: {e}")))?;
        let mut out = Vec::with_capacity(shown.len());
        for org in shown {
            let Some(owner) = self.db.owner_by_id(&org.code_owner)? else { continue };
            let owner = self.owner_seen(caller, owner)?;
            out.push(json!({ "name": owner.name, "display_name": owner.display_name, "bio": owner.bio, "repos_count": owner.repos_count, "members_count": org.members }));
        }
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(out)
    }

    /// An org's people, for its page: how many it has, and the members who show they're in it, as
    /// their roll code owners, the org's owners first, then by name. Someone in the org sees every
    /// member (they see each other already); nobody else is told of a membership its member didn't
    /// make public.
    fn people(&self, caller: &Caller, o: &Owner) -> Result<Value> {
        let Some(reach) = self.org_reach.get() else { return Ok(json!({ "count": 0, "items": [] })) };
        let member = self.viewer(caller).is_some() && caller.org(&o.id).is_some();
        let people = reach.people(&o.id, member, PEOPLE_MAX).map_err(|e| Error::Unavailable(format!("reading orgs: {e}")))?;
        let mut items = Vec::with_capacity(people.members.len().min(PEOPLE_MAX));
        for m in people.members.into_iter().take(PEOPLE_MAX) {
            if let Some(owner) = self.db.owner_by_id(&m.code_owner)? {
                items.push((!m.owner, self.owner_seen(caller, owner)?));
            }
        }
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
        Ok(json!({ "count": people.count, "items": items.into_iter().map(|(_, o)| o).collect::<Vec<_>>() }))
    }

    /// The orgs an org is affiliated with, for its page: `{parent, orgs}`, each as on a person's
    /// profile, with whether everyone sees it there.
    fn affiliated(&self, caller: &Caller, o: &Owner) -> Result<Value> {
        let Some(reach) = self.org_reach.get() else { return Ok(json!({ "parent": null, "orgs": [] })) };
        let found = reach.affiliations(&o.id, self.viewer(caller).as_deref()).map_err(|e| Error::Unavailable(format!("reading orgs: {e}")))?;
        let shown = |a: crate::AffiliatedOrg| -> Result<Option<Value>> {
            let Some(owner) = self.db.owner_by_id(&a.code_owner)? else { return Ok(None) };
            let owner = self.owner_seen(caller, owner)?;
            Ok(Some(json!({ "name": owner.name, "display_name": owner.display_name, "bio": owner.bio, "repos_count": owner.repos_count, "members_count": a.members, "public": a.public })))
        };
        let parent = found.parent.map(shown).transpose()?.flatten();
        let orgs = found.orgs.into_iter().filter_map(|a| shown(a).transpose()).collect::<Result<Vec<_>>>()?;
        Ok(json!({ "parent": parent, "orgs": orgs }))
    }

    /// `GET /owners/{owner}/profile?year=&day=`.
    async fn profile(&self, caller: &Caller, owner: &str, q: &ProfileQuery) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        let sql = self.db.sql();
        let today = today();
        let (start, len) = match q.year {
            None => (today - 364, 365),
            Some(y) => match (day_of(y, 1), y.checked_add(1).and_then(|n| day_of(n, 1))) {
                (Some(a), Some(b)) if (1970..=9999).contains(&y) => (a, (b - a) as usize),
                _ => return Err(Error::Invalid("year is a year, like 2026".into())),
            },
        };
        let viewer = self.viewer(caller);
        let viewer_follows = match &viewer {
            Some(v) => sql.query_row("SELECT 1 FROM follows WHERE follower = ? AND followee = ?", [v.as_str(), o.id.as_str()], |_| Ok(())).optional()?.is_some(),
            None => false,
        };

        // The calendar: a count a day and kind, private repos' included (counts name nothing).
        let mut calendar: BTreeMap<&str, Vec<u64>> = KINDS.iter().map(|k| (*k, vec![0; len])).collect();
        let days: Vec<(i64, String, i64)> = sql.query(
            "SELECT day, kind, SUM(count) FROM contributions WHERE owner_id = ? AND day >= ? AND day < ? GROUP BY day, kind",
            params![o.id, start, start + len as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        for (day, kind, n) in days {
            if let Some(slot) = calendar.get_mut(kind.as_str()).and_then(|v| v.get_mut((day - start) as usize)) {
                *slot += n.max(0) as u64;
            }
        }
        let mut totals: BTreeMap<String, i64> = sql.query("SELECT kind, SUM(count) FROM contributions WHERE owner_id = ? GROUP BY kind", [o.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
        let mut total = |k: &str| totals.remove(k).unwrap_or(0).max(0);

        // The years with anything in them, newest first: one indexed look a year.
        let span: (Option<i64>, Option<i64>) = sql.query_row("SELECT MIN(day), MAX(day) FROM contributions WHERE owner_id = ?", [o.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut years = Vec::new();
        if let (Some(first), Some(last)) = (span.0.and_then(year_of), span.1.and_then(year_of)) {
            for y in (first..=last).rev().take(YEARS_MAX) {
                let (Some(a), Some(b)) = (day_of(y, 1), day_of(y + 1, 1)) else { continue };
                if sql.query_row("SELECT 1 FROM contributions WHERE owner_id = ? AND day >= ? AND day < ? LIMIT 1", params![o.id, a, b], |_| Ok(())).optional()?.is_some() {
                    years.push(y);
                }
            }
        }

        // The newest months with anything in them, by repo: a repo's name only to who reads it.
        let mut names = Names { code: self, caller, seen: HashMap::new() };
        let mut activity = Vec::new();
        let mut before = i64::MAX;
        while activity.len() < ACTIVITY_MONTHS {
            let newest: Option<i64> = sql.query_row("SELECT MAX(day) FROM contributions WHERE owner_id = ? AND day < ?", params![o.id, before], |r| r.get(0))?;
            let Some((month, from, to)) = newest.and_then(month_of) else { break };
            let rows = by_repo(sql, &o.id, from, to)?;
            activity.push(json!({
                "month": month,
                "landings": names.counts(&rows, &["landing", "agent_landing"])?,
                "changes": names.counts(&rows, &["change"])?,
                "reviews": names.counts(&rows, &["review"])?,
            }));
            before = from;
        }
        let day = match q.day {
            None => Value::Null,
            Some(d) => {
                let rows = by_repo(sql, &o.id, d, d.saturating_add(1))?;
                json!({
                    "day": d,
                    "landings": names.counts(&rows, &["landing"])?,
                    "agent_landings": names.counts(&rows, &["agent_landing"])?,
                    "changes": names.counts(&rows, &["change"])?,
                    "reviews": names.counts(&rows, &["review"])?,
                })
            }
        };

        let usage = if o.show_usage || Self::manages(caller, &o.id) { self.usage(&o)? } else { Value::Null };
        let mut out = json!({
            "followers": self.count("SELECT COUNT(*) FROM follows WHERE followee = ?", &o.id)?,
            "following": self.count("SELECT COUNT(*) FROM follows WHERE follower = ?", &o.id)?,
            "viewer_follows": viewer_follows,
            "stars": self.stars_seen(caller, &o)?,
            "orgs": self.public_orgs(caller, &o)?,
            "pins": self.pins(caller, &o).await?,
            "contributed": self.contributed_to(caller, &o).await?,
            "contributions": {
                "start": start,
                "landings": calendar["landing"],
                "agent_landings": calendar["agent_landing"],
                "changes": calendar["change"],
                "reviews": calendar["review"],
            },
            "years": years,
            "totals": { "landings": total("landing"), "agent_landings": total("agent_landing"), "changes": total("change"), "reviews": total("review") },
            "activity": activity,
            "usage": usage,
        });
        if !day.is_null() {
            out["day"] = day;
        }
        if o.kind == OwnerKind::Org {
            out["people"] = self.people(caller, &o)?;
            out["affiliated"] = self.affiliated(caller, &o)?;
        }
        Ok(out)
    }

    /// What the owner's agents used, a day, over the last [`USAGE_DAYS`]: the runs its machines
    /// mirrored (by the day they completed) and roll's reviewer on its repos (tokens only).
    /// Bounded: runs among the owner's [`USAGE_RECORDS`] most recently changed mirrored records,
    /// the reviewer's usage by time.
    fn usage(&self, o: &Owner) -> Result<Value> {
        #[derive(Deserialize)]
        struct Run {
            model: Option<String>,
            completed_at: Option<i64>,
            #[serde(default)]
            usage: agent_proto::Usage,
        }
        let sql = self.db.sql();
        let today = today();
        let first = today - (USAGE_DAYS - 1);
        let mut days = vec![[0u64; 4]; USAGE_DAYS as usize];
        let mut models: HashMap<String, u64> = HashMap::new();
        let mut add = |day: i64, model: Option<String>, run: u64, input: u64, output: u64, cached: u64| {
            let Some(d) = usize::try_from(day - first).ok().and_then(|i| days.get_mut(i)) else { return };
            for (slot, n) in d.iter_mut().zip([run, input, output, cached]) {
                *slot += n;
            }
            if let Some(m) = model.filter(|m| !m.is_empty()) {
                *models.entry(m).or_default() += input + output;
            }
        };
        // The oldest of the newest records: runs older than it aren't looked at.
        let floor: i64 = sql
            .query_row("SELECT cursor FROM agent_entities WHERE owner_id = ? ORDER BY cursor DESC LIMIT 1 OFFSET ?", params![o.id, USAGE_RECORDS - 1], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        let runs: Vec<String> = sql.query("SELECT json FROM agent_entities WHERE owner_id = ? AND cursor >= ? AND kind = 'run'", params![o.id, floor], |r| r.get(0))?;
        for run in runs.iter().filter_map(|j| serde_json::from_str::<Run>(j).ok()) {
            if let Some(at) = run.completed_at {
                add(at.div_euclid(DAY_S * 1000), run.model, 1, run.usage.input_tokens, run.usage.output_tokens, run.usage.cached_tokens);
            }
        }
        let since = first * DAY_S;
        let months: Vec<String> = [since, now()].iter().map(|t| crate::ai::month_of(*t)).collect();
        let reviews: Vec<(i64, String, i64, i64, i64)> = sql.query(
            "SELECT created_at / 86400, model, SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens) FROM ai_usage \
             WHERE owner_id = ? AND month IN (?, ?) AND created_at >= ? GROUP BY created_at / 86400, model",
            params![o.id, months[0], months[1], since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        for (day, model, input, output, cached) in reviews {
            add(day, Some(model), 0, input.max(0) as u64, output.max(0) as u64, cached.max(0) as u64);
        }
        let mut models: Vec<(String, u64)> = models.into_iter().filter(|(_, n)| *n > 0).collect();
        models.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        models.truncate(USAGE_MODELS);
        Ok(json!({
            "public": o.show_usage,
            "days": days.iter().map(|[runs, input, output, cached]| json!({ "runs": runs, "input_tokens": input, "output_tokens": output, "cached_tokens": cached })).collect::<Vec<_>>(),
            "models": models.into_iter().map(|(model, tokens)| json!({ "model": model, "tokens": tokens })).collect::<Vec<_>>(),
        }))
    }
}

/// The kinds a contribution is stored as.
const KINDS: [&str; 4] = ["landing", "agent_landing", "change", "review"];

/// `(kind, repo, count)` of an owner's contributions on the days `from..to`.
fn by_repo(sql: &code_sql::Db, owner_id: &str, from: i64, to: i64) -> Result<Vec<(String, String, i64)>> {
    Ok(sql.query(
        "SELECT kind, repo_id, SUM(count) FROM contributions WHERE owner_id = ? AND day >= ? AND day < ? GROUP BY kind, repo_id",
        params![owner_id, from, to],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

/// Repos' full names for one caller: only the ones they read.
struct Names<'a> {
    code: &'a Code,
    caller: &'a Caller,
    seen: HashMap<String, Option<String>>,
}

impl Names<'_> {
    fn name(&mut self, repo_id: &str) -> Result<Option<String>> {
        if let Some(n) = self.seen.get(repo_id) {
            return Ok(n.clone());
        }
        let name = self.code.db.repo_by_id(repo_id)?.filter(|r| Code::can_read(self.caller, r)).map(|r| r.full_name());
        self.seen.insert(repo_id.to_string(), name.clone());
        Ok(name)
    }

    /// `RepoCount[]` of the rows of these kinds: most first, and every repo the caller can't read
    /// (or that's gone) summed into one `{repo: null}` at the end, so its name never shows.
    fn counts(&mut self, rows: &[(String, String, i64)], kinds: &[&str]) -> Result<Vec<Value>> {
        let mut named: BTreeMap<String, u64> = BTreeMap::new();
        let mut hidden = 0u64;
        for (_, repo, n) in rows.iter().filter(|(k, _, _)| kinds.contains(&k.as_str())) {
            let n = (*n).max(0) as u64;
            match self.name(repo)? {
                Some(name) => *named.entry(name).or_default() += n,
                None => hidden += n,
            }
        }
        let mut list: Vec<(String, u64)> = named.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut out: Vec<Value> = list.into_iter().map(|(repo, count)| json!({ "repo": repo, "count": count })).collect();
        if hidden > 0 {
            out.push(json!({ "repo": null, "count": hidden }));
        }
        Ok(out)
    }
}

// ── routes ──

#[derive(Deserialize)]
pub(crate) struct ProfileQuery {
    year: Option<i32>,
    day: Option<i64>,
}

pub(crate) async fn profile(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<ProfileQuery>) -> Result<Json<Value>> {
    Ok(Json(code.profile(&caller, &owner, &q).await?))
}

pub(crate) async fn follow(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<StatusCode> {
    let me = code.person(&caller)?;
    let o = code.owner_or_404(&owner)?;
    if o.id == me {
        return Err(Error::Invalid("you can't follow yourself".into()));
    }
    code.db.sql().execute(
        "INSERT INTO follows (follower, followee, at) VALUES (?, ?, ?) ON CONFLICT (follower, followee) DO NOTHING",
        params![me, o.id, crate::db::now_ms()],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn unfollow(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<StatusCode> {
    let me = code.person(&caller)?;
    let o = code.owner_or_404(&owner)?;
    code.db.sql().execute("DELETE FROM follows WHERE follower = ? AND followee = ?", [me.as_str(), o.id.as_str()])?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn followers(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    Ok(Json(json!({ "items": code.follow_list(&caller, &o, true)? })))
}

pub(crate) async fn following(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    Ok(Json(json!({ "items": code.follow_list(&caller, &o, false)? })))
}

pub(crate) async fn set_pins(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    Ok(Json(json!({ "pins": code.set_pins(&caller, &owner, &b).await? })))
}

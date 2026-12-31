//! A copy that follows its source (`roll apps data copy --follow`, `follow: true` on
//! `POST …/data/copy`; Neon's logical-replication import, Heroku's follower then promote, AWS
//! DMS): the copy as `crate::data_copy` makes it, then the source's changes streamed into the
//! target until a cutover, so moving a large database takes minutes of downtime, not the hour
//! its dump takes.
//!
//! - **Lined up.** The copy makes a publication for all tables on the source (or takes the one
//!   it's given), then a logical replication slot with its snapshot exported, and dumps at that
//!   snapshot; after the restore the target subscribes on that slot copying no rows
//!   (`copy_data = false`). Every change is in exactly one of the two.
//! - **The subscription is roll's**: made as the target's superuser through pg-control
//!   ([`Resources::copy_subscribe`](crate::integrations::Resources::copy_subscribe)), so the app's
//!   role can neither read its connection (the source's password, `pg_subscription.subconninfo`)
//!   nor change it, and it applies as each table's owner. The source is dialed at the address
//!   the copy checked, as the copy's containers dial it.
//! - **Recorded first** (`copy_follows`, the source's URL sealed): whatever stops, what was made
//!   on either side is dropped by a cancel, a cutover, the copy's own failure, or the minute's
//!   pass (an abandoned follow after [`Config::copy_follow_max`](crate::Config), a day after
//!   its warning event). A slot left on the source keeps its WAL until its disk fills, so a
//!   service or an environment with a follow that isn't ended isn't deleted (409): only its
//!   environment reaches the source. A drop that keeps failing is a `data.copy_slot_left` event
//!   with the SQL to run on the source by hand.
//! - **The source's side runs in containers** on the environment's network, as the copy's do
//!   (`ROLL_COPY_STEP=drain`, `drop`): rolld never dials a tenant's database itself.
//! - **A cutover**: nothing of the environment's writes to the source (a web service's public
//!   names answer roll's maintenance page, its instances are scaled to zero, as a worker's or a
//!   cron's are, and its schedules are paused: in-process jobs, callers on its private network
//!   and scheduled runs stop too), the target caught up with the source, its sequences set from
//!   the source's, the source's position read again (it mustn't have moved), the subscription,
//!   slot and publication dropped, the environment redeployed with the linked database's
//!   `DATABASE_URL` (its own variable of that name, the old database's, removed) and served
//!   again. Each step's outcome is the answer.

use crate::data_copy::{Conn, DEFAULT_IMAGE, EXIT_DROP, EXIT_LAG, MARK};
use crate::integrations::{FollowSource, Subscription};
use crate::logs::Stream;
use crate::model::{DeployStatus, LinkKind, RunStatus, RunType};
use crate::store::{CopyFollow, FollowState};
use crate::{Apps, Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The source's steps' container: small, they only run `psql`.
const STEP_SIZE: (f64, u32) = (0.25, 256);
/// How long a cutover waits for the target to catch up, unless it says.
const CATCH_UP: u64 = 60;
/// How long a cutover's redeploy has to go live.
const REDEPLOY: Duration = Duration::from_secs(15 * 60);
/// How long after a failed end the minute's pass tries again.
const RETRY_MS: i64 = 10 * 60_000;
/// How many tries in a row to drop the source's slot fail before `data.copy_slot_left` says
/// what to drop by hand (about 20 minutes: the first, then two of the minute's pass).
const SLOT_TRIES: i64 = 3;
/// The message an environment shows while its database moves.
const MAINTENANCE: &str = "Moving the database: back in a moment.";

/// What a follow starts with ([`crate::data_copy`] makes it before its job).
pub(crate) struct FollowPlan {
    /// The slot's and the subscription's name (`roll_copy_…`).
    pub name: String,
    pub publication: String,
    /// The copy makes the publication (none was given).
    pub make: bool,
    /// [`Kept`] as JSON, sealed in the record.
    pub kept: String,
    /// The source as the target's server dials it.
    pub dial: FollowSource,
}

impl FollowPlan {
    /// The script's variables for it (none of it: a copy that doesn't follow).
    pub(crate) fn vars(plan: Option<&FollowPlan>) -> Vec<(String, String)> {
        let (on, slot, publication, make) = match plan {
            Some(p) => ("1", p.name.as_str(), p.publication.as_str(), if p.make { "1" } else { "0" }),
            None => ("0", "", "", "0"),
        };
        [("ROLL_COPY_FOLLOW", on), ("ROLL_COPY_SLOT", slot), ("ROLL_COPY_PUBLICATION", publication), ("ROLL_COPY_MAKE_PUBLICATION", make)].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
}

/// The source as a follow keeps it (sealed): its URL as given, the address it was checked at
/// (empty when it isn't pinned), and whether containers reach it through the runtime (one of
/// roll's own databases, or private addresses allowed), as the copy reached it.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Kept {
    pub url: String,
    pub hostaddr: String,
    pub reach: bool,
}

/// A name a slot, a publication and a subscription all take unquoted (pg-control's
/// `subscriptions::plain_name`).
pub(crate) fn plain_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty() && b.len() <= 63 && !b[0].is_ascii_digit() && !name.starts_with("pg_") && b.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// What a follow's look said about the source.
#[derive(Debug, PartialEq)]
pub(crate) struct Look {
    pub wal_level: String,
    pub version: u32,
    /// Whether the publication it was given is there (None: it was given none).
    pub publication: Option<bool>,
    /// Tables `UPDATE` and `DELETE` would fail on under a publication for all tables, and up to
    /// three of their names.
    pub no_identity: u64,
    pub names: Vec<String>,
}

/// The look's follow line, read (only the run's own word counts). A name that isn't plain
/// enough to show is left out of `names`.
pub(crate) fn read_look(lines: &[String], nonce: &str) -> std::result::Result<Look, String> {
    let line = lines.iter().find_map(|l| l.strip_prefix(MARK)?.trim().strip_prefix("follow ")?.strip_prefix(nonce).map(str::trim)).ok_or("the source's settings couldn't be read")?;
    let w: Vec<&str> = line.split_whitespace().collect();
    let [wal, version, publication, count, names] = w.as_slice() else { return Err("the source's settings couldn't be read".into()) };
    let unhex = |h: &str| hex::decode(h).ok().and_then(|b| String::from_utf8(b).ok());
    Ok(Look {
        wal_level: wal.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect(),
        version: version.parse().map_err(|_| "the source's version couldn't be read")?,
        publication: match *publication {
            "-" => None,
            p => Some(p == "yes"),
        },
        no_identity: count.parse().map_err(|_| "the source's tables couldn't be read")?,
        names: names.split(',').filter(|n| *n != "-").filter_map(unhex).filter(|n| n.len() <= 127 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')).collect(),
    })
}

/// Where a source is, by its host, for what to say when it can't be followed.
#[derive(Debug, PartialEq)]
enum Platform {
    Heroku,
    Rds,
    Neon,
    Supabase,
    CloudSql,
    Elsewhere,
}

fn platform(host: &str) -> Platform {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.ends_with(".compute-1.amazonaws.com") || h.ends_with(".compute.amazonaws.com") {
        Platform::Heroku
    } else if h.ends_with(".rds.amazonaws.com") {
        Platform::Rds
    } else if h.ends_with(".neon.tech") {
        Platform::Neon
    } else if h.ends_with(".supabase.co") || h.ends_with(".supabase.com") {
        Platform::Supabase
    } else if h.ends_with(".cloudsql.goog") || h.ends_with(".sql.goog") {
        Platform::CloudSql
    } else {
        Platform::Elsewhere
    }
}

/// Why a source can't be followed, from its look; None: it can.
pub(crate) fn refusal(look: &Look, host: &str, plan: &FollowPlan) -> Option<String> {
    if look.version < 100_000 {
        return Some("the source is a Postgres older than 10, which has no logical replication: copy once instead (without --follow)".into());
    }
    if look.wal_level != "logical" {
        let how = match platform(host) {
            Platform::Heroku => "Heroku Postgres doesn't replicate to a server outside Heroku, so it can't be followed: copy once instead (without --follow), with the old app in maintenance",
            Platform::Rds => "on RDS, set rds.logical_replication = 1 in the instance's parameter group (Aurora: the cluster's), then reboot it",
            Platform::Neon => "on Neon, turn on logical replication in the project's settings (it restarts the project's computes)",
            Platform::Supabase => "Supabase's projects have it on: use the database's direct connection (db.<project>.supabase.co, port 5432), not the pooler",
            Platform::CloudSql => "on Cloud SQL, set the cloudsql.logical_decoding flag on, which restarts the instance",
            Platform::Elsewhere => "set wal_level = logical on the source's server (ALTER SYSTEM SET wal_level = logical, or its platform's setting) and restart it",
        };
        return Some(format!("the source's wal_level is {}, and following it needs logical: {how}", if look.wal_level.is_empty() { "unknown" } else { &look.wal_level }));
    }
    if !plan.make && look.publication != Some(true) {
        return Some(format!("the source has no publication {}: make it there (CREATE PUBLICATION {} FOR ALL TABLES), or leave publication out for the copy to make one", plan.publication, plan.publication));
    }
    if plan.make && look.no_identity > 0 {
        let named = if look.names.is_empty() { String::new() } else { format!(" ({}{})", look.names.join(", "), if look.no_identity as usize > look.names.len() { ", …" } else { "" }) };
        return Some(format!(
            "the source has {} {} with no primary key or replica identity{named}: under a publication for all tables, an UPDATE or DELETE on one fails on the source. Give each a primary key, or ALTER TABLE … REPLICA IDENTITY FULL, and copy again",
            look.no_identity,
            if look.no_identity == 1 { "table" } else { "tables" }
        ));
    }
    None
}

/// What a script's failure in a follow's own steps means (`at=`); None: one the copy says.
pub(crate) fn failed_at(at: &str, plan: &FollowPlan) -> Option<String> {
    Some(match at {
        "publication" => format!(
            "the source's role may not make a publication for all tables (that's a superuser's; rds_superuser's on RDS). Make it there as one (CREATE PUBLICATION roll_copy FOR ALL TABLES), then copy again with --publication roll_copy (publication). Nothing was copied ({} wasn't made)",
            plan.publication
        ),
        "slot" => "the source's role couldn't make a replication slot (psql's line above says why): it needs the REPLICATION attribute (ALTER ROLE … WITH REPLICATION; GRANT rds_replication on RDS), and the server a free slot (max_replication_slots). Nothing was copied".to_string(),
        _ => return None,
    })
}

/// What the minute's pass does with a follow that has followed since `since` (ms), `max` at
/// most.
#[derive(Debug, PartialEq)]
pub(crate) enum Due {
    Keep,
    /// Its warning event, once: it ends a day (a seventh of `max`, when shorter) from now.
    Warn,
    /// Abandoned: ended.
    End,
}

pub(crate) fn due(since: i64, now: i64, max: Duration, warned: bool) -> Due {
    let max = max.as_millis() as i64;
    let before = (max / 7).min(86_400_000);
    if now >= since + max {
        Due::End
    } else if !warned && now >= since + max - before {
        Due::Warn
    } else {
        Due::Keep
    }
}

/// How ending a follow went, each side.
pub(crate) struct Ended {
    pub subscription: std::result::Result<(), String>,
    pub source: std::result::Result<(), String>,
}

impl Ended {
    fn ok(&self) -> bool {
        self.subscription.is_ok() && self.source.is_ok()
    }
}

/// What a cutover, or a rollback with its data (`crate::data_rollback`, kept in its record),
/// stopped of the environment's, to put back (or start again once it's done).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stopped {
    /// It turned maintenance on (a web service's public names answer roll's page).
    pub(crate) maintenance: bool,
    /// It paused the environment (its instances scaled to zero).
    pub(crate) paused: bool,
    /// It paused the environment's schedules (a cron's, `run.schedules`).
    pub(crate) schedules: bool,
}

impl Stopped {
    /// As the follow's record keeps it ([`CopyFollow::stopped`]).
    fn bits(self) -> u8 {
        u8::from(self.maintenance) | (u8::from(self.paused) << 1) | (u8::from(self.schedules) << 2)
    }

    fn of(bits: u8) -> Stopped {
        Stopped { maintenance: bits & 1 != 0, paused: bits & 2 != 0, schedules: bits & 4 != 0 }
    }

    fn named(self) -> Vec<&'static str> {
        [(self.maintenance, "maintenance"), (self.paused, "paused"), (self.schedules, "schedules")].into_iter().filter(|(on, _)| *on).map(|(_, n)| n).collect()
    }
}

/// A `pg_lsn` (`16/B374D848`) as a number.
fn lsn(v: &str) -> Option<u64> {
    let (hi, lo) = v.trim().split_once('/')?;
    Some((u64::from_str_radix(hi, 16).ok()? << 32) | u64::from_str_radix(lo, 16).ok()?)
}

impl Apps {
    /// A followed copy of this environment's, or 404.
    async fn follow_of(self: &Arc<Self>, service: &str, env: &str, id: &str) -> Result<CopyFollow> {
        let i = id.to_string();
        match self.db(move |s| s.copy_follow(&i)).await? {
            Some(f) if f.service == service && f.env == env => Ok(f),
            _ => Err(Error::NotFound(format!("no copy {id} follows a source in {env}"))),
        }
    }

    /// Whether a copy follows its source in this environment now (one at a time).
    pub(crate) async fn follows_in(self: &Arc<Self>, service: &str, env: &str) -> Result<Option<String>> {
        let rows = self.db(|s| s.copy_follows()).await?;
        Ok(rows.into_iter().find(|f| f.service == service && f.env == env).map(|f| f.id))
    }

    /// `GET …/data/copy/{id}`: where a followed copy is, and how far behind its source the
    /// target is, as the target's subscription reads it now.
    pub async fn data_copy(self: &Arc<Self>, service: &str, env: &str, id: &str) -> Result<Value> {
        let f = self.follow_of(service, env, id).await?;
        let lag = match f.state {
            FollowState::Following | FollowState::CuttingOver => self.deps.resources.copy_subscription(LinkKind::Postgres, &f.target_ref, &f.name).await.ok().flatten(),
            _ => None,
        };
        Ok(self.follow_json(&f, lag))
    }

    fn follow_json(&self, f: &CopyFollow, lag: Option<Subscription>) -> Value {
        json!({
            "id": f.id,
            "database": f.target_ref,
            "state": f.state,
            "subscription": f.name,
            "publication": f.publication,
            "made_publication": f.made_publication,
            "started_at": f.started,
            "following_since": f.following_since,
            "ends_at": f.following_since.map(|s| s + self.cfg.copy_follow_max.as_millis() as i64),
            "lag": lag,
            "said": f.said,
        })
    }

    /// The source's side of a follow: a step of the script (`drain`, `drop`) in a container on
    /// the environment's network, with the source as the copy reached it. Its result lines (the
    /// run's own word), or why it failed with the tool's last line (passwords taken out).
    async fn source_step(self: &Arc<Self>, f: &CopyFollow, step: &str, more: Vec<(String, String)>, timeout: Duration) -> std::result::Result<Vec<String>, String> {
        let (sid, en) = (f.service.clone(), f.env.clone());
        let live = self.load_live(&sid, &en).await.map_err(|e| format!("{en} can't run the source's step: {e}"))?;
        if live.template().is_none() {
            return Err(format!("nothing is deployed in {en} to reach the source from"));
        }
        let i = f.id.clone();
        let kept: Kept = self.db(move |s| s.copy_follow_source(&i)).await.ok().and_then(|k| serde_json::from_str(&k).ok()).ok_or("the source's URL couldn't be read")?;
        let src = self.container_conn(&kept).map_err(|e| e.to_string())?;
        let nonce = crate::model::random(16);
        let mut vars = src.vars("SRC");
        vars.extend(FollowPlan::vars(Some(&FollowPlan { name: f.name.clone(), publication: f.publication.clone(), make: f.made_publication, kept: String::new(), dial: src.follow_source() })));
        vars.push(("ROLL_COPY_STEP".into(), step.to_string()));
        vars.push(("ROLL_COPY_NONCE".into(), nonce.clone()));
        vars.extend(more);
        let key = format!("copy-step:{}:{}", f.id, crate::model::random(6));
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let dep = live.template().map(|t| t.deployment.clone()).unwrap_or_default();
        self.logs.redact(&key, &dep, [src.password.clone(), enc(&src.password), kept.url.clone()].into_iter().filter(|s| s.len() >= 4).collect());
        let log = self.logs.sink(key.clone(), Stream::Stdout);
        let ran = live.run_tool(DEFAULT_IMAGE, &crate::data_copy::script(), vars, STEP_SIZE, timeout, log, tokio_util::sync::CancellationToken::new()).await;
        self.logs.flush().await;
        let lines: Vec<String> = self.logs.tail(&key, 10_100, None).await.into_iter().map(|l| l.text).collect();
        self.logs.retire(&key);
        let last = || lines.iter().rev().find(|l| !l.starts_with(MARK)).map(|l| format!(": {}", l.chars().take(300).collect::<String>())).unwrap_or_default();
        let at = lines.iter().rev().find_map(|l| l.strip_prefix(MARK)?.trim().strip_prefix("failed at=").map(str::to_string));
        match ran {
            // `roll-copy: <word> <nonce> …`, as `<word> …`: only the run's own lines.
            Ok(e) if e.code == Some(0) => Ok(lines
                .iter()
                .filter_map(|l| {
                    let (word, rest) = l.strip_prefix(MARK)?.trim().split_once(' ')?;
                    let rest = rest.strip_prefix(nonce.as_str())?;
                    Some(format!("{word}{rest}"))
                })
                .collect()),
            Ok(e) if e.timed_out => Err(format!("the source's step ran out of time{}", last())),
            Ok(e) => Err(match (e.code, at.as_deref()) {
                (Some(EXIT_LAG), Some("lag")) => "the target didn't catch up with the source in time: something still writes to the source (another app, a worker, a cron), or the subscription can't keep up".to_string(),
                (Some(EXIT_LAG), _) => format!("the source has no slot {}: the follow can't catch up (cancel it and copy again)", f.name),
                (Some(EXIT_DROP), _) | (Some(66), _) => format!("the source couldn't be reached or changed{}", last()),
                (c, _) => format!("the source's step failed ({}){}", c.map_or("no exit code".into(), |c| format!("exit {c}")), last()),
            }),
            Err(e) => Err(format!("the source's step didn't start: {e:#}")),
        }
    }

    /// How the follow's subscription dials the source (not the container's view: the address the
    /// copy checked, or the URL's own host where it reached one of roll's own or a private one).
    fn dial_source(&self, kept: &Kept) -> Result<FollowSource> {
        let url = url::Url::parse(&kept.url).map_err(|_| Error::Internal("the source's URL doesn't parse".into()))?;
        let mut c = Conn::parse(&url, "the source")?;
        c.hostaddr = kept.hostaddr.clone();
        Ok(FollowSource { allow_private: self.cfg.allow_private, ..c.follow_source() })
    }

    /// The source as a container reaches it, from what the follow kept.
    fn container_conn(&self, kept: &Kept) -> Result<Conn> {
        let url = url::Url::parse(&kept.url).map_err(|_| Error::Internal("the source's URL doesn't parse".into()))?;
        if kept.reach {
            let reached = url::Url::parse(&self.deps.runtime.reach(url.as_str())).map_err(|_| Error::Internal("the source's address couldn't be rewritten for the container".into()))?;
            return Conn::parse(&reached, "the source");
        }
        let mut c = Conn::parse(&url, "the source")?;
        c.hostaddr = kept.hostaddr.clone();
        Ok(c)
    }

    /// Both sides of a follow dropped: the target's subscription first (which ends its sender on
    /// the source), then the source's slot and the publication the copy made. A side that's
    /// done stays done; once both are, the record is forgotten. One that fails is recorded with
    /// what to do by hand, and tried again by the minute's pass. Works with the target gone.
    pub(crate) async fn end_follow(self: &Arc<Self>, id: &str) -> Ended {
        let i = id.to_string();
        let Ok(Some(f)) = self.db(move |s| s.copy_follow(&i)).await else { return Ended { subscription: Ok(()), source: Ok(()) } };
        let subscription = match f.subscribed {
            false => Ok(()),
            true => match self.deps.resources.copy_unsubscribe(LinkKind::Postgres, &f.target_ref, &f.name).await {
                Ok(()) => {
                    let i = f.id.clone();
                    let _ = self.db(move |s| s.mark_copy_follow(&i, None, Some(false))).await;
                    Ok(())
                }
                Err(e) => Err(format!("postgres {}'s subscription {} couldn't be dropped: {e:#}", f.target_ref, f.name)),
            },
        };
        let source = match f.slot {
            false => Ok(()),
            true => match self.source_step(&f, "drop", vec![], Duration::from_secs(120)).await {
                Ok(_) => {
                    let i = f.id.clone();
                    let _ = self.db(move |s| s.mark_copy_follow(&i, Some(false), None)).await;
                    Ok(())
                }
                Err(why) => Err(why),
            },
        };
        let ended = Ended { subscription, source };
        let i = f.id.clone();
        // What to run on the source by hand while its slot can't be dropped from here.
        let by_hand = format!("SELECT pg_drop_replication_slot('{}');{}", f.name, if f.made_publication { format!(" DROP PUBLICATION {};", f.publication) } else { String::new() });
        if let Err(why) = &ended.source {
            let tries = {
                let mut at = self.follow_retry_at.lock();
                let t = at.entry(format!("slot-tries:{}", f.id)).or_insert(0);
                *t += 1;
                *t
            };
            if tries == SLOT_TRIES {
                let (c, s_, e, r, sql, why) = (f.id.clone(), f.service.clone(), f.env.clone(), f.target_ref.clone(), by_hand.clone(), why.chars().take(300).collect::<String>());
                let _ = self.db(move |st| st.add_event("data.copy_slot_left", &s_, &e, None, &json!({ "copy": c, "database": r, "tries": tries, "error": why, "sql": sql }))).await;
            }
        }
        if ended.ok() {
            // A cutover's record stays until its redeploy is done ([`Self::finish_cutover`]).
            if f.cutover.is_none() {
                let _ = self.db(move |s| s.forget_copy_follow(&i)).await;
            }
            self.follow_retry_at.lock().retain(|k, _| !k.ends_with(&f.id));
        } else {
            let mut said = Vec::new();
            if let Err(why) = &ended.subscription {
                said.push(format!("{why} (roll tries again every 10 minutes)"));
            }
            if let Err(why) = &ended.source {
                said.push(format!("the source's slot couldn't be dropped from here ({why}): until it is, the source keeps its WAL. roll tries again every 10 minutes; to do it yourself, run on the source: {by_hand}"));
            }
            let said = said.join(" ");
            let _ = self.db(move |s| s.copy_follow_said(&i, Some(&said))).await;
            self.follow_retry_at.lock().insert(format!("retry:{}", f.id), self.store.now().unwrap_or(0) + RETRY_MS);
        }
        ended
    }

    /// `DELETE …/data/copy/{id}`: a followed copy canceled. A copy still copying is canceled as
    /// its job is, and its end drops what it made; otherwise the subscription and the source's
    /// slot (and the publication the copy made) are dropped now, each side's outcome answered.
    /// `forget`: a follow that's ending with only the source's slot left (the source gone for
    /// good) is forgotten without reaching the source, so its environment can be deleted; the
    /// answer names what to drop there if it ever comes back.
    pub async fn cancel_data_copy(self: &Arc<Self>, service: &str, env: &str, id: &str, forget: bool) -> Result<Value> {
        let f = self.follow_of(service, env, id).await?;
        if forget {
            return self.forget_follow(&f).await;
        }
        match f.state {
            FollowState::CuttingOver => return Err(Error::Conflict(format!("copy {id} is being cut over"))),
            FollowState::Copying if self.copies.lock().contains(id) => {
                if let Some(c) = self.cancels.lock().get(id) {
                    c.cancel();
                }
                // A copy that started following just before the cancel took (its subscription
                // made, past its last look at the cancel) is ended here instead.
                let i = id.to_string();
                if !matches!(self.db(move |s| s.copy_follow(&i)).await?, Some(now) if now.state == FollowState::Following) {
                    return Ok(json!({ "id": id, "ended": false, "said": "the copy is canceled: what it made on the source and the target is dropped as it ends" }));
                }
            }
            _ => {}
        }
        let i = id.to_string();
        if !self.db(move |s| s.move_copy_follow(&i, &[FollowState::Copying, FollowState::Following, FollowState::Ending], FollowState::Ending)).await? {
            return Err(Error::Conflict(format!("copy {id} is being cut over")));
        }
        if !self.follows_busy.lock().insert(id.to_string()) {
            return Err(Error::Conflict(format!("copy {id} is ending already")));
        }
        let ended = self.end_follow(id).await;
        self.follows_busy.lock().remove(id);
        self.logs.sink(format!("env:{service}/{env}"), Stream::System).line(format!("data copy {id}: canceled, it no longer follows its source"));
        Ok(json!({
            "id": id,
            "ended": ended.ok(),
            "subscription": ended.subscription.as_ref().map_or_else(|e| e.clone(), |_| "dropped".to_string()),
            "source": ended.source.as_ref().map_or_else(|e| e.clone(), |_| if f.made_publication { "slot and publication dropped".to_string() } else { "slot dropped".to_string() }),
        }))
    }

    /// `POST …/data/copy/{id}/cutover`: the environment moved onto the database it followed
    /// into (see the module). Each step's outcome, in order; it stops at the first that fails,
    /// and before the follow is ended a failure puts the environment back as it was.
    pub async fn cut_over(self: &Arc<Self>, service: &str, env: &str, id: &str, body: Value, actor: Option<String>) -> Result<Value> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["timeout_s"])?;
        let wait = match o.get("timeout_s") {
            None | Some(Value::Null) => CATCH_UP,
            Some(v) => v.as_u64().filter(|t| (1..=600).contains(t)).ok_or_else(|| Error::BadRequest("timeout_s is 1–600 seconds".into()))?,
        };
        let f = self.follow_of(service, env, id).await?;
        if f.state != FollowState::Following {
            return Err(Error::Conflict(format!("copy {id} is {}: only a copy that follows its source is cut over", f.state.as_str().replace('_', " "))));
        }
        // Once the follow has ended there's no way back to the source: a redeploy that stops then
        // would leave the app off.
        if let Some(u) = self.stops_on(service, env, None, None).await? {
            let how = if u.starts { ". If the app doesn't need that link any more, unlink it and cut over again" } else { "" };
            return Err(Error::Conflict(format!("{}, so the redeploy on postgres {} would stop. Nothing was stopped{how}", u.why, f.target_ref)));
        }
        // Named, so each of its steps is a compare-and-swap on it: one that loses the follow
        // (another process took it over) changes nothing that's now another's.
        let cutover = crate::model::new_id("cut");
        let (i, c) = (id.to_string(), cutover.clone());
        if !self.db(move |s| s.copy_follow_cutover(&i, &c)).await? || !self.follows_busy.lock().insert(id.to_string()) {
            return Err(Error::Conflict(format!("copy {id} is being cut over or canceled")));
        }
        let steps = self.cut_over_steps(&f, &cutover, wait, actor).await;
        self.follows_busy.lock().remove(id);
        let ok = steps.iter().all(|s| s["ok"] == true);
        let log = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        log.line(format!("data copy {id}: cut over to postgres {}{}", f.target_ref, if ok { "" } else { " stopped (its answer says at which step)" }));
        Ok(json!({ "id": id, "ok": ok, "steps": steps }))
    }

    async fn cut_over_steps(self: &Arc<Self>, f: &CopyFollow, cutover: &str, wait: u64, actor: Option<String>) -> Vec<Value> {
        let (service, env) = (f.service.as_str(), f.env.as_str());
        let mut steps: Vec<Value> = Vec::new();
        let said = |steps: &mut Vec<Value>, step: &str, ok: bool, said: String| steps.push(json!({ "step": step, "ok": ok, "said": said }));
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = match self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await {
            Ok(r) => r,
            Err(e) => {
                said(&mut steps, "maintenance", false, format!("{e}"));
                self.put_back(f, cutover, Stopped::default()).await;
                return steps;
            }
        };
        // 1. Nothing of the environment's writes to the source from here: its public names answer
        //    roll's page (a web service), its instances are scaled to zero (in-process jobs,
        //    callers on its private network, a worker's loop) and its schedules don't fire.
        let web = svc.run.kind == RunType::Web;
        let (sid, e) = (service.to_string(), env.to_string());
        let scheduled = self.db(move |s| s.scheduled(&sid, &e)).await;
        let mut stopped = Stopped::default();
        let mut did = Vec::new();
        // What it's about to stop goes in the follow's record first: a process that stops
        // midway leaves what puts it back ([`Self::follow_pass`]).
        let keep = async |next: Stopped| -> std::result::Result<(), String> {
            let (i, c, b) = (f.id.clone(), cutover.to_string(), next.bits());
            match self.db(move |s| s.copy_follow_stopped(&i, &c, b)).await {
                Ok(true) => Ok(()),
                Ok(false) => Err("the copy left this cutover (another process took it over)".into()),
                Err(e) => Err(format!("what it stops couldn't be recorded: {e}")),
            }
        };
        let failed: Option<String> = 'stop: {
            let scheduled = match scheduled {
                Ok(on) => on,
                Err(e) => break 'stop Some(format!("whether its schedules run couldn't be read: {e}")),
            };
            if web && row.maintenance.is_none() {
                if let Err(why) = keep(Stopped { maintenance: true, ..stopped }).await {
                    break 'stop Some(why);
                }
                let (sid, e) = (service.to_string(), env.to_string());
                if let Err(e) = self.db(move |s| s.set_maintenance(&sid, &e, Some(MAINTENANCE))).await {
                    break 'stop Some(format!("maintenance couldn't be turned on: {e}"));
                }
                self.live(service, env).forget_gate();
                self.changed(service);
                stopped.maintenance = true;
                did.push("maintenance on: its public names answer roll's 503 page".to_string());
            } else if web {
                did.push("maintenance on already: it's left on until you lift it".to_string());
            }
            if scheduled {
                if let Err(why) = keep(Stopped { schedules: true, ..stopped }).await {
                    break 'stop Some(why);
                }
                let (sid, e) = (service.to_string(), env.to_string());
                if let Err(e) = self.db(move |s| s.set_scheduled(&sid, &e, false)).await {
                    break 'stop Some(format!("its schedules couldn't be paused: {e}"));
                }
                stopped.schedules = true;
                did.push("its schedules paused".to_string());
            }
            if row.paused {
                did.push("paused already: it's left paused until you resume it".to_string());
            } else {
                if let Err(why) = keep(Stopped { paused: true, ..stopped }).await {
                    break 'stop Some(why);
                }
                if let Err(e) = self.set_env_paused(service, env, true).await {
                    break 'stop Some(format!("it couldn't be paused: {e}"));
                }
                stopped.paused = true;
                did.push("its instances scaled to zero (paused)".to_string());
            }
            None
        };
        if let Some(why) = failed {
            said(&mut steps, "maintenance", false, why);
            self.put_back(f, cutover, stopped).await;
            return steps;
        }
        said(&mut steps, "maintenance", true, did.join("; "));
        // Put back as it was, while the follow is still on (and still this cutover's).
        let put_back = async |steps: &mut Vec<Value>| {
            if self.put_back(f, cutover, stopped).await && stopped != Stopped::default() {
                said(steps, "put_back", true, "put back as it was: the environment serves from the source again, which it still follows".into());
            }
        };
        // 2. The target has everything the source had when it stopped.
        let began = std::time::Instant::now();
        let lines = match self.source_step(f, "drain", vec![("ROLL_COPY_WAIT".into(), wait.to_string())], Duration::from_secs(wait + 120)).await {
            Ok(lines) => lines,
            Err(why) => {
                said(&mut steps, "caught_up", false, why);
                put_back(&mut steps).await;
                return steps;
            }
        };
        let at = lines.iter().find_map(|l| l.strip_prefix("caught ")?.split_whitespace().next().map(str::to_string)).unwrap_or_default();
        said(&mut steps, "caught_up", true, format!("the target has the source's changes up to {at} ({:.1} s)", began.elapsed().as_secs_f64()));
        // 3. The source's sequences, where the rows left them.
        let seqs = sequences(&lines);
        if !lines.iter().any(|l| l == "drained") || seqs.len() > 10_000 {
            said(&mut steps, "sequences", false, "the source's sequences couldn't be read (more than 10,000, or the step stopped)".into());
            put_back(&mut steps).await;
            return steps;
        }
        match self.deps.resources.copy_sequences(LinkKind::Postgres, &f.target_ref, &seqs).await {
            Ok(done) => {
                let n = done.set;
                let missing = (seqs.len() as u64).saturating_sub(n + done.skipped);
                let mut notes = Vec::new();
                if missing > 0 {
                    notes.push(format!("{missing} not in the target"));
                }
                if done.skipped > 0 {
                    // The target's own names, shown only as far as they're plain.
                    let named: Vec<String> = done.skipped_names.iter().map(|n| n.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.')).take(127).collect()).collect();
                    notes.push(format!("{} a superuser's, left as {}: {}{}", done.skipped, if done.skipped == 1 { "it is" } else { "they are" }, named.join(", "), if done.skipped as usize > named.len() { ", …" } else { "" }));
                }
                said(&mut steps, "sequences", true, format!("{n} of the source's sequences set to its values{}", if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) }));
            }
            Err(e) => {
                said(&mut steps, "sequences", false, format!("postgres {}'s sequences couldn't be set: {e:#}", f.target_ref));
                put_back(&mut steps).await;
                return steps;
            }
        }
        // 4. Nothing reached the source since it caught up (a writer this cutover didn't stop
        //    would lose what it writes from here): no transaction started there since, or, when
        //    one was running as the drain began, its position is where the drain left it. The
        //    server's own WAL (a checkpoint, the background writer's standby snapshot) takes no
        //    transaction id, so it doesn't count.
        let (now, xid_now) = match self.source_step(f, "lsn", vec![], Duration::from_secs(60)).await {
            Ok(lines) => {
                let mut w = lines.iter().find_map(|l| l.strip_prefix("lsn ")).unwrap_or_default().split_whitespace();
                (w.next().unwrap_or_default().to_string(), w.next().unwrap_or_default().to_string())
            }
            Err(why) => {
                said(&mut steps, "source_quiet", false, why);
                put_back(&mut steps).await;
                return steps;
            }
        };
        let xid_at = lines.iter().find_map(|l| l.strip_prefix("xid ")).unwrap_or_default().trim();
        let no_new_transaction = !xid_at.is_empty() && xid_at != "busy" && xid_at.parse::<u64>().is_ok() && xid_at == xid_now;
        match (lsn(&at), lsn(&now)) {
            (Some(a), Some(n)) if n <= a => said(&mut steps, "source_quiet", true, format!("the source is still at {now}")),
            (Some(_), Some(_)) if no_new_transaction => said(&mut steps, "source_quiet", true, format!("no transaction started on the source since it caught up (its WAL moved from {at} to {now} with the server's own records)")),
            (Some(_), Some(_)) => {
                said(&mut steps, "source_quiet", false, format!("the source moved from {at} to {now} after it caught up: something still writes to it (another app, a worker, a cron, a job of the old platform's). Stop it and cut over again"));
                put_back(&mut steps).await;
                return steps;
            }
            _ => {
                said(&mut steps, "source_quiet", false, "the source's position couldn't be read".into());
                put_back(&mut steps).await;
                return steps;
            }
        }
        // 5. The follow ends: from here the target is the database. Only while it's still this
        //    cutover's: one that lost it (another process took the follow over) ends nothing.
        let (i, c) = (f.id.clone(), cutover.to_string());
        match self.db(move |s| s.copy_follow_cut_over(&i, &c)).await {
            Ok(true) => {}
            Ok(false) => {
                // Not put back from here either: what this cutover stopped is in the record,
                // the process that took the follow over puts it back, and another cutover may
                // hold the environment now.
                said(&mut steps, "ended", false, "the copy left this cutover meanwhile (another process took it over): nothing was dropped, and what it stopped is put back by that process".into());
                return steps;
            }
            Err(e) => {
                said(&mut steps, "ended", false, format!("the follow couldn't be marked as ending ({e}): nothing was dropped"));
                put_back(&mut steps).await;
                return steps;
            }
        }
        let ended = self.end_follow(&f.id).await;
        match (&ended.subscription, &ended.source) {
            (Ok(()), Ok(())) => said(&mut steps, "ended", true, format!("the subscription dropped; the source's slot{} dropped", if f.made_publication { " and publication" } else { "" })),
            (Ok(()), Err(why)) => said(&mut steps, "ended", true, format!("the subscription dropped; the source's slot wasn't ({why}): roll tries again every 10 minutes")),
            (Err(why), _) => {
                // Still subscribed, the target would take what the source gets next.
                said(&mut steps, "ended", false, format!("{why}: roll tries again every 10 minutes; the environment stays stopped (maintenance, paused, its schedules off, as this step's first line says) until it's gone, then roll redeploys it on postgres {} itself", f.target_ref));
                return steps;
            }
        }
        let left = row.maintenance.is_some() || row.paused;
        steps.extend(self.finish_cutover(f, &svc, stopped, left, actor).await);
        steps
    }

    /// A cutover's last steps, once its follow ended: the environment redeployed on the target,
    /// then what the cutover stopped started again. The record's cutover is done after, however
    /// it went (`left`: maintenance or the pause was on before the cutover, and stays).
    async fn finish_cutover(self: &Arc<Self>, f: &CopyFollow, svc: &crate::store::ServiceRow, stopped: Stopped, left: bool, actor: Option<String>) -> Vec<Value> {
        let steps = self.redeploy_and_serve(f, svc, stopped, left, actor).await;
        let i = f.id.clone();
        if let Err(e) = self.db(move |s| s.copy_follow_redeployed(&i)).await {
            tracing::warn!(copy = %f.id, error = %e, "a cutover's record after its redeploy");
        }
        steps
    }

    async fn redeploy_and_serve(self: &Arc<Self>, f: &CopyFollow, svc: &crate::store::ServiceRow, stopped: Stopped, left: bool, actor: Option<String>) -> Vec<Value> {
        let (service, env) = (f.service.as_str(), f.env.as_str());
        let mut steps: Vec<Value> = Vec::new();
        let said = |steps: &mut Vec<Value>, step: &str, ok: bool, said: String| steps.push(json!({ "step": step, "ok": ok, "said": said }));
        // 6. Redeployed on the linked database's URL: the environment's own variable of that
        //    name (the old database's) goes, so the link's is the one it gets.
        let (redeployed, removed) = self.redeploy_on_target(f, svc, stopped.paused, actor).await;
        match redeployed {
            Ok(d) => said(&mut steps, "redeployed", true, format!("{d} is live with postgres {}'s DATABASE_URL{}", f.target_ref, removed.map_or(String::new(), |n| format!(" (the environment's own {n}, the old database's, removed)")))),
            Err(why) => {
                said(
                    &mut steps,
                    "redeployed",
                    false,
                    format!(
                        "{why}{}; maintenance stays on: lift it once it's live (roll apps env --serve){}",
                        removed.map_or(String::new(), |n| format!(" (the environment's own {n} was removed)")),
                        if stopped.schedules { ", and turn its schedules back on (scheduled: true)" } else { "" }
                    ),
                );
                return steps;
            }
        }
        // 7. Served again: what the cutover stopped starts (it resumed with the redeploy).
        let mut again = Vec::new();
        if stopped.schedules {
            let (sid, e) = (service.to_string(), env.to_string());
            match self.db(move |s| s.set_scheduled(&sid, &e, true)).await {
                Ok(()) => again.push("its schedules on".to_string()),
                Err(e) => {
                    said(&mut steps, "serving", false, format!("its schedules couldn't be turned back on: {e}"));
                    return steps;
                }
            }
        }
        if stopped.maintenance {
            let (sid, e) = (service.to_string(), env.to_string());
            match self.db(move |s| s.set_maintenance(&sid, &e, None)).await {
                Ok(()) => {
                    self.live(service, env).forget_gate();
                    self.changed(service);
                    again.push("maintenance lifted".to_string());
                }
                Err(e) => {
                    said(&mut steps, "serving", false, format!("maintenance couldn't be lifted: {e}"));
                    return steps;
                }
            }
        }
        if stopped.paused {
            again.push("resumed".to_string());
        }
        let left = if left { " (left in maintenance or paused, as it was before the cutover)" } else { "" };
        said(&mut steps, "serving", true, format!("{}{left}", if again.is_empty() { "nothing to start again".to_string() } else { again.join("; ") }));
        steps
    }

    /// What a cutover stopped, started again: its schedules, maintenance lifted, resumed.
    pub(crate) async fn start_again(self: &Arc<Self>, service: &str, env: &str, stopped: Stopped) {
        if stopped.schedules {
            let (sid, e) = (service.to_string(), env.to_string());
            let _ = self.db(move |s| s.set_scheduled(&sid, &e, true)).await;
        }
        if stopped.maintenance {
            let (sid, e) = (service.to_string(), env.to_string());
            if self.db(move |s| s.set_maintenance(&sid, &e, None)).await.is_ok() {
                self.live(service, env).forget_gate();
                self.changed(service);
            }
        }
        if stopped.paused {
            let _ = self.set_env_paused(service, env, false).await;
        }
    }

    /// A cutover stopped before it ended the follow: what it stopped started again and the copy
    /// following again, while `cutover` still holds the follow (one that lost it puts back
    /// nothing: that's the new holder's). Whether it did.
    async fn put_back(self: &Arc<Self>, f: &CopyFollow, cutover: &str, stopped: Stopped) -> bool {
        let (i, c) = (f.id.clone(), cutover.to_string());
        if !matches!(self.db(move |s| s.copy_follow_holds(&i, &c)).await, Ok(true)) {
            return false;
        }
        self.start_again(&f.service, &f.env, stopped).await;
        let (i, c) = (f.id.clone(), cutover.to_string());
        matches!(self.db(move |s| s.copy_follow_back(&i, &c)).await, Ok(true))
    }

    /// A cutover whose process stopped after it ended the follow: the environment redeployed on
    /// the target and served again, as the cutover would have, said in its log and timeline.
    async fn finish_after_crash(self: &Arc<Self>, f: &CopyFollow) {
        let sid = f.service.clone();
        let Ok(svc) = self.db(move |s| s.service(&sid)).await else { return };
        let stopped = Stopped::of(f.stopped);
        let left = !stopped.paused || (svc.run.kind == RunType::Web && !stopped.maintenance);
        let steps = self.finish_cutover(f, &svc, stopped, left, None).await;
        let ok = steps.iter().all(|s| s["ok"] == true);
        let last = steps.last().and_then(|s| s["said"].as_str()).unwrap_or_default().to_string();
        self.logs.sink(format!("env:{}/{}", f.service, f.env), Stream::System).line(format!("data copy {}: its cutover stopped with the process that ran it after the follow ended; {}: {last}", f.id, if ok { "roll redeployed it on the target" } else { "roll's redeploy on the target didn't finish" }));
        let (i, s, e, r) = (f.id.clone(), f.service.clone(), f.env.clone(), f.target_ref.clone());
        let data = json!({ "copy": i, "database": r, "outcome": if ok { "redeployed" } else { "failed" }, "said": last });
        let _ = self.db(move |st| st.add_event("data.copy_cutover_recovered", &s, &e, None, &data)).await;
    }

    /// The environment redeployed with the linked database's URL, followed until it's live:
    /// its id, and the variable of its own removed (if any). It's paused, and nothing it had
    /// starts again: that has the old database's URL, which nothing copies from any more.
    /// `resume`: it was paused for the cutover, and resumes with what has the new URL already;
    /// it stays paused when that can't be made.
    async fn redeploy_on_target(self: &Arc<Self>, f: &CopyFollow, svc: &crate::store::ServiceRow, resume: bool, actor: Option<String>) -> (std::result::Result<String, String>, Option<String>) {
        let (service, env) = (f.service.as_str(), f.env.as_str());
        let sid = service.to_string();
        let prefix = self.db(move |s| s.links_minted(&sid)).await.ok().and_then(|ls| ls.into_iter().find(|l| l.0 == LinkKind::Postgres && l.1 == f.target_ref).map(|l| l.2)).unwrap_or_default();
        let name = format!("{prefix}DATABASE_URL");
        let (sid, e) = (service.to_string(), env.to_string());
        let own = self.db(move |s| s.variables(&sid, &e)).await.ok().and_then(|v| v.get(&name).cloned());
        let mut removed = None;
        if let Some(v) = own {
            // Unless it's this database already (a pooled URL of it, say).
            let here = match url::Url::parse(v.trim()) {
                Ok(u) => self.deps.resources.roll_database(&u).await.as_deref() == Some(f.target_ref.as_str()),
                Err(_) => false,
            };
            if !here {
                if let Err(e) = self.change_variables(service, env, json!({ "unset": [name] }), None, false).await {
                    return (Err(format!("the environment's own {name} couldn't be removed: {e}")), None);
                }
                removed = Some(name.clone());
            }
        }
        let (tpl, stays) = self.template_on_target(svc, env).await;
        self.live(service, env).start_over(tpl.map(Arc::new)).await;
        if let Some(why) = stays {
            return (Err(format!("{why}, so it stays paused: once that can be read (or is unlinked), resume it and deploy again")), removed);
        }
        if resume && let Err(e) = self.set_env_paused(service, env, false).await {
            return (Err(format!("it couldn't be resumed to redeploy: {e}")), removed);
        }
        let message = format!("data copy {}: cut over to postgres {}", f.id, f.target_ref);
        let d = match self.redeploy(service, env, json!({ "message": message }), actor, None).await {
            Ok(d) => d,
            Err(e) => return (Err(format!("the redeploy didn't start: {e}")), removed),
        };
        let began = std::time::Instant::now();
        loop {
            match self.deployment(service, env, &d.id).await.map(|d| d.status) {
                Ok(DeployStatus::Active) => return (Ok(d.id), removed),
                Ok(DeployStatus::Ready) => return (Err(format!("{} waits for an approval", d.id)), removed),
                Ok(DeployStatus::Failed | DeployStatus::Canceled | DeployStatus::Superseded | DeployStatus::Removed | DeployStatus::Inactive) => return (Err(format!("{} didn't go live", d.id)), removed),
                Ok(_) if began.elapsed() < REDEPLOY => tokio::time::sleep(Duration::from_millis(250)).await,
                Ok(_) => return (Err(format!("{} isn't live after {} minutes", d.id, REDEPLOY.as_secs() / 60)), removed),
                Err(e) => return (Err(format!("{}: {e}", d.id)), removed),
            }
        }
    }

    /// What's live in `env`, with its variables as they are now, and why it can't start with all
    /// of them (then as a server that restarts loads it, for whoever resumes it). None: nothing
    /// is live, or it couldn't be loaded.
    async fn template_on_target(self: &Arc<Self>, svc: &crate::store::ServiceRow, env: &str) -> (Option<crate::live::Template>, Option<String>) {
        let (sid, e) = (svc.id.clone(), env.to_string());
        let read = self
            .db(move |s| {
                let row = s.environment(&sid, &e)?;
                let dep = row.active.as_deref().map(|d| s.deployment(d)).transpose()?;
                Ok((row, dep))
            })
            .await;
        let (row, dep) = match read {
            Ok((row, Some(dep))) => (row, dep),
            Ok((_, None)) => return (None, None),
            Err(e) => return (None, Some(format!("what's live there couldn't be read ({e})"))),
        };
        match self.template(svc, &row, &dep).await {
            Ok(t) => (Some(t), None),
            Err(e) => {
                let why = self.stops_on(&svc.id, env, None, None).await.ok().flatten().map_or_else(|| e.to_string(), |u| u.why);
                (self.template_kept(svc, &row, &dep, Some(self.cfg.live.load_within)).await.ok(), Some(why))
            }
        }
    }

    /// A delete of the service, or of one of its environments (`env`), refused while a copy
    /// follows a source into it or hasn't yet dropped what it made there: only the environment
    /// reaches the source, and a slot left there keeps the source's WAL until its disk fills.
    pub(crate) async fn refuse_followed(self: &Arc<Self>, service: &str, env: Option<&str>) -> Result<()> {
        let rows = self.db(|s| s.copy_follows()).await?;
        let Some(f) = rows.into_iter().find(|f| f.service == service && env.is_none_or(|e| f.env == e)) else { return Ok(()) };
        Err(Error::Conflict(match f.state {
            FollowState::Ending => format!(
                "copy {} in {} hasn't dropped the source's slot yet (roll tries every 10 minutes): once the source is reachable, cancel it again (roll apps data copy --cancel {}); if the source is gone for good, forget it (--cancel {} --forget), then delete",
                f.id, f.env, f.id, f.id
            ),
            _ => format!("copy {} follows its source into postgres {} in {}: cut it over or cancel it first (roll apps data copy --cutover {}, --cancel {})", f.id, f.target_ref, f.env, f.id, f.id),
        }))
    }

    /// A follow that's ending with only the source's slot left, forgotten (`?forget=true`): its
    /// source can't be reached to drop it (gone for good), and the record would keep its service
    /// and environment from being deleted. Anything else is 409: what roll can still drop, it
    /// drops (cancel), and a subscription left on the target is roll's own to retry.
    async fn forget_follow(self: &Arc<Self>, f: &CopyFollow) -> Result<Value> {
        if f.state != FollowState::Ending || f.subscribed {
            return Err(Error::Conflict(format!("copy {} isn't left with only the source's slot to drop: cancel it (without forget) first", f.id)));
        }
        if !self.follows_busy.lock().insert(f.id.clone()) {
            return Err(Error::Conflict(format!("copy {} is ending already", f.id)));
        }
        let i = f.id.clone();
        let forgotten = self.db(move |s| s.forget_copy_follow(&i)).await;
        self.follows_busy.lock().remove(&f.id);
        forgotten?;
        self.follow_retry_at.lock().retain(|k, _| !k.ends_with(&f.id));
        let by_hand = if f.slot {
            format!(" If the source comes back, drop what the copy left there: SELECT pg_drop_replication_slot('{}');{}", f.name, if f.made_publication { format!(" DROP PUBLICATION {};", f.publication) } else { String::new() })
        } else {
            String::new()
        };
        self.logs.sink(format!("env:{}/{}", f.service, f.env), Stream::System).line(format!("data copy {}: forgotten without reaching its source", f.id));
        Ok(json!({ "id": f.id, "ended": false, "forgotten": true, "said": format!("roll no longer tries to drop the source's slot.{by_hand}") }))
    }

    /// The minute's pass over follows of the services this node has (or of one that's gone): a
    /// copy whose process stopped is ended, a cutover whose process stopped follows again, an
    /// end that failed is tried again (every 10 minutes), an abandoned follow is warned of and
    /// then ended, and a subscription whose worker stopped is said in the environment's log.
    pub(crate) async fn follow_pass(self: &Arc<Self>, now: i64) {
        let Ok(rows) = self.db(|s| s.copy_follows()).await else { return };
        for f in rows {
            if self.follows_busy.lock().contains(&f.id) || self.copies.lock().contains(&f.id) {
                continue;
            }
            let sid = f.service.clone();
            let gone = matches!(self.db(move |s| s.service(&sid)).await, Err(Error::NotFound(_)));
            if !gone && !self.owns(&f.service) {
                continue;
            }
            let log = self.logs.sink(format!("env:{}/{}", f.service, f.env), Stream::System);
            let end = async |why: &str| {
                if self.follow_retry_at.lock().get(&format!("retry:{}", f.id)).is_some_and(|t| now < *t) {
                    return;
                }
                let i = f.id.clone();
                let _ = self.db(move |s| s.move_copy_follow(&i, &[FollowState::Copying, FollowState::Following, FollowState::Ending], FollowState::Ending)).await;
                if !why.is_empty() {
                    log.line(format!("data copy {}: {why}", f.id));
                }
                if self.follows_busy.lock().insert(f.id.clone()) {
                    self.end_follow(&f.id).await;
                    self.follows_busy.lock().remove(&f.id);
                }
            };
            match f.state {
                FollowState::Copying => end("its copy stopped with the process that ran it: what it made on the source and the target is dropped").await,
                // A cutover that ended the follow and stopped before its redeploy: what's left to
                // drop first, then the redeploy (on a task of its own: it follows a deploy).
                FollowState::Ending if f.cutover.is_some() => {
                    end("").await;
                    let i = f.id.clone();
                    let Ok(Some(now)) = self.db(move |s| s.copy_follow(&i)).await else { continue };
                    if now.subscribed || now.cutover.is_none() || !self.follows_busy.lock().insert(now.id.clone()) {
                        continue;
                    }
                    let this = self.clone();
                    tokio::spawn(async move {
                        this.finish_after_crash(&now).await;
                        this.follows_busy.lock().remove(&now.id);
                    });
                }
                FollowState::Ending => end("").await,
                // A cutover whose process stopped before it ended the follow: what it stopped (its
                // record says) is put back, and the copy follows its source again.
                FollowState::CuttingOver => {
                    let stopped = Stopped::of(f.stopped);
                    if self.put_back(&f, f.cutover.as_deref().unwrap_or(""), stopped).await {
                        let named = stopped.named();
                        log.line(format!("data copy {}: its cutover stopped with the process that ran it; it follows its source again{}", f.id, if named.is_empty() { String::new() } else { format!(", and what that cutover stopped is back as it was ({})", named.join(", ")) }));
                        let (i, s, e, r) = (f.id.clone(), f.service.clone(), f.env.clone(), f.target_ref.clone());
                        let data = json!({ "copy": i, "database": r, "outcome": "put_back", "put_back": named });
                        let _ = self.db(move |st| st.add_event("data.copy_cutover_recovered", &s, &e, None, &data)).await;
                    }
                }
                FollowState::Following => match due(f.following_since.unwrap_or(f.started), now, self.cfg.copy_follow_max, f.warned) {
                    Due::End => end(&format!("abandoned: it followed its source for {} days without a cutover, so it's ended (its subscription and the source's slot dropped)", self.cfg.copy_follow_max.as_secs() / 86_400)).await,
                    Due::Warn => {
                        let ends_at = f.following_since.unwrap_or(f.started) + self.cfg.copy_follow_max.as_millis() as i64;
                        let (i, s, e, r) = (f.id.clone(), f.service.clone(), f.env.clone(), f.target_ref.clone());
                        let _ = self.db(move |st| {
                            st.add_event("data.copy_expiring", &s, &e, None, &json!({ "copy": i, "database": r, "ends_at": ends_at }))?;
                            st.copy_follow_warned(&i)
                        }).await;
                        log.line(format!("data copy {}: it has followed its source for a long time; it's ended (as abandoned) at {ends_at} unless you cut over (roll apps data copy --cutover {}) or cancel it", f.id, f.id));
                    }
                    Due::Keep if !gone => self.note_lag(&f, now, &log).await,
                    Due::Keep => {}
                },
            }
        }
    }

    /// A line in the environment's log when the subscription's worker stops or starts again, and
    /// once an hour how far behind it is.
    async fn note_lag(self: &Arc<Self>, f: &CopyFollow, now: i64, log: &crate::logs::LogSink) {
        let Ok(lag) = self.deps.resources.copy_subscription(LinkKind::Postgres, &f.target_ref, &f.name).await else { return };
        let running = lag.as_ref().is_some_and(|l| l.worker && l.enabled);
        // Its relay out may have been made anew at another address: dialed again.
        if lag.is_some() && !running {
            let i = f.id.clone();
            let kept: Option<Kept> = self.db(move |s| s.copy_follow_source(&i)).await.ok().and_then(|k| serde_json::from_str(&k).ok());
            let redialed = match kept.map(|k| self.dial_source(&k)) {
                Some(Ok(dial)) => self.deps.resources.copy_redial(LinkKind::Postgres, &f.target_ref, &f.name, &dial).await,
                Some(Err(e)) => Err(anyhow::anyhow!("{e}")),
                None => Err(anyhow::anyhow!("the source's URL couldn't be read")),
            };
            match redialed {
                Ok(true) => log.line(format!("data copy {}: postgres {}'s relay out to the source moved; its subscription dials the new address", f.id, f.target_ref)),
                Ok(false) => {}
                Err(e) => tracing::warn!(copy = %f.id, error = %format!("{e:#}"), "dialing a followed copy's source again"),
            }
        }
        let (down, hourly) = (format!("down:{}", f.id), format!("lag:{}", f.id));
        let was_down = self.follow_retry_at.lock().contains_key(&down);
        if !running && !was_down {
            self.follow_retry_at.lock().insert(down, now);
            log.line(format!("data copy {}: postgres {}'s subscription isn't receiving the source's changes{} (roll apps data copy --status {})", f.id, f.target_ref, lag.as_ref().filter(|l| l.apply_errors > 0).map_or(String::new(), |l| format!(": {} apply errors", l.apply_errors)), f.id));
        } else if running && was_down {
            self.follow_retry_at.lock().remove(&down);
            log.line(format!("data copy {}: postgres {}'s subscription receives the source's changes again", f.id, f.target_ref));
        }
        let last = self.follow_retry_at.lock().get(&hourly).copied().unwrap_or(0);
        if running && now - last >= 3_600_000 {
            self.follow_retry_at.lock().insert(hourly, now);
            log.line(format!("data copy {}: follows its source, {} bytes behind", f.id, lag.and_then(|l| l.behind_bytes).unwrap_or(0)));
        }
    }

    /// After a follow's copy: its own login ended (what it made is the owner role's, whose tables
    /// the subscription then applies as), then the subscription made. Its line for the job's
    /// log, or why it failed. A cancel (`stop`) from before it's following wins: nothing is
    /// subscribed after it, and a subscription made meanwhile is the copy's end's to drop.
    pub(crate) async fn follow_subscribe(self: &Arc<Self>, id: &str, target_ref: &str, plan: &FollowPlan, stop: &tokio_util::sync::CancellationToken) -> std::result::Result<String, String> {
        if stop.is_cancelled() {
            return Err("canceled".into());
        }
        let i = id.to_string();
        self.db(move |s| s.mark_copy_follow(&i, None, Some(true))).await.map_err(|e| e.to_string())?;
        self.deps.resources.copy_subscribe(LinkKind::Postgres, target_ref, &plan.name, &plan.publication, &plan.dial).await.map_err(|e| format!("postgres {target_ref} couldn't subscribe to the source: {e:#}"))?;
        if stop.is_cancelled() {
            return Err("canceled".into());
        }
        let i = id.to_string();
        self.db(move |s| s.copy_follow_following(&i)).await.map_err(|e| e.to_string())?;
        // A cancel that took meanwhile: the cancel either sees it following and ends it, or this
        // does (the copy's end, from following too).
        if stop.is_cancelled() {
            return Err("canceled".into());
        }
        Ok(format!(
            "following: postgres {target_ref} takes the source's changes as they happen (subscription {}, publication {}). See how far behind it is with roll apps data copy --status {id}; cut over with --cutover {id}, or stop with --cancel {id}",
            plan.name, plan.publication
        ))
    }

    /// A follow's record, made before its job's containers start. `slot`: from here the source
    /// may have its slot (the copy's step makes it).
    pub(crate) async fn follow_record(self: &Arc<Self>, id: &str, service: &str, env: &str, target_ref: &str, plan: &FollowPlan) -> Result<()> {
        let f = CopyFollow {
            id: id.to_string(),
            service: service.to_string(),
            env: env.to_string(),
            target_ref: target_ref.to_string(),
            name: plan.name.clone(),
            publication: plan.publication.clone(),
            made_publication: plan.make,
            state: FollowState::Copying,
            slot: false,
            subscribed: false,
            started: 0,
            following_since: None,
            warned: false,
            said: None,
            cutover: None,
            stopped: 0,
        };
        let kept = plan.kept.clone();
        self.db(move |s| s.add_copy_follow(&f, &kept)).await
    }

    /// The job's copy step is about to make the source's slot: recorded first, so every end
    /// drops it (the step doesn't run when this fails).
    pub(crate) async fn follow_slot_soon(self: &Arc<Self>, id: &str) -> Result<()> {
        let i = id.to_string();
        self.db(move |s| s.mark_copy_follow(&i, Some(true), None)).await
    }

    /// What a run status means for a follow whose copy ended that way: anything but following
    /// drops what it made.
    pub(crate) fn follow_job_ended(self: &Arc<Self>, id: &str, status: RunStatus, following: bool) {
        if status == RunStatus::Succeeded && following {
            return;
        }
        let (this, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            let i = id.clone();
            let _ = this.db(move |s| s.move_copy_follow(&i, &[FollowState::Copying, FollowState::Following], FollowState::Ending)).await;
            if this.follows_busy.lock().insert(id.clone()) {
                this.end_follow(&id).await;
                this.follows_busy.lock().remove(&id);
            }
        });
    }
}

/// The source's sequences from a drain's lines (`seq <nonce> <schema hex> <name hex> <value>`).
fn sequences(lines: &[String]) -> Vec<(String, String, i64)> {
    let unhex = |h: &str| hex::decode(h).ok().and_then(|b| String::from_utf8(b).ok());
    lines
        .iter()
        .filter_map(|l| {
            let mut w = l.strip_prefix("seq ")?.split_whitespace();
            Some((unhex(w.next()?)?, unhex(w.next()?)?, w.next()?.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(make: bool) -> FollowPlan {
        FollowPlan { name: "roll_copy_x".into(), publication: if make { "roll_copy_x".into() } else { "mine".into() }, make, kept: String::new(), dial: FollowSource { host: String::new(), hostaddr: String::new(), port: 5432, user: String::new(), password: String::new(), database: String::new(), sslmode: String::new(), channel_binding: String::new(), options: String::new(), allow_private: false } }
    }

    /// Each platform's source with the wrong wal_level is told what that platform needs, and a
    /// table an UPDATE would break on is named.
    #[test]
    fn a_source_that_cant_be_followed_is_told_what_its_platform_needs() {
        let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
        let lines = |rest: &str| vec![format!("roll-copy: follow n0nce {rest}"), "roll-copy: follow guess logical 180000 - 0 -".to_string()];
        let look = read_look(&lines("replica 170004 - 0 -"), "n0nce").unwrap();
        assert_eq!((look.wal_level.as_str(), look.version, look.publication), ("replica", 170004, None));
        for (host, says) in [
            ("ec2-1-2-3-4.compute-1.amazonaws.com", "copy once instead"),
            ("db.abc.us-east-1.rds.amazonaws.com", "rds.logical_replication = 1"),
            ("ep-x.eu-central-1.aws.neon.tech", "logical replication in the project's settings"),
            ("db.abcd.supabase.co", "direct connection"),
            ("db.example.com", "ALTER SYSTEM SET wal_level = logical"),
        ] {
            let why = refusal(&look, host, &plan(true)).unwrap();
            assert!(why.contains("wal_level is replica") && why.contains(says), "{host}: {why}");
        }
        let look = read_look(&lines(&format!("logical 180001 no 4 {},{}", hex("public.events"), hex("x\"; drop"))), "n0nce").unwrap();
        let why = refusal(&look, "db.example.com", &plan(true)).unwrap();
        assert!(why.contains("4 tables with no primary key") && why.contains("(public.events, …)") && !why.contains("drop"), "{why}");
        // A publication of the user's own is taken as it is, and must be there.
        assert!(refusal(&look, "db.example.com", &plan(false)).unwrap().contains("no publication mine"));
        let look = read_look(&lines("logical 180001 yes 0 -"), "n0nce").unwrap();
        assert_eq!(refusal(&look, "db.example.com", &plan(false)), None);
        assert!(read_look(&["roll-copy: follow other logical 1 - 0 -".to_string()], "n0nce").is_err(), "only the run's own word counts");
    }

    /// An abandoned follow is warned of a day before it's ended (a seventh of a shorter limit).
    #[test]
    fn an_abandoned_follow_is_warned_of_then_ended() {
        let week = Duration::from_secs(7 * 86_400);
        let day = 86_400_000;
        assert_eq!(due(0, 5 * day, week, false), Due::Keep);
        assert_eq!(due(0, 6 * day, week, false), Due::Warn);
        assert_eq!(due(0, 6 * day, week, true), Due::Keep);
        assert_eq!(due(0, 7 * day, week, true), Due::End);
        assert_eq!(due(0, 7 * day, week, false), Due::End, "late is ended, warned or not");
        assert_eq!(due(0, 600, Duration::from_millis(700), false), Due::Warn);
    }
}

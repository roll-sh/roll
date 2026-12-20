//! What holds or refuses a turn once its credential is decided (docs/code/bots.md §6.6, 8 to 18):
//! two live sessions per plan account (`plan_busy`), unattended work pausing at 80% of a plan's
//! window until it resets (`plan_paced`, §5.8), money reserved before a turn on a key or the
//! owner's model gateway is dispatched (`budget`, §7.4), and the turns-per-session-per-day cap
//! (`cap`, §7.5). Each reads now; the reservation is made in the same write that checks the
//! budget.

use super::turn::TurnRow;
use super::{BotRow, parse_json};
use crate::agents::store::MachineRow;
use crate::db::now;
use crate::{Code, Result, new_id};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};

/// Live sessions one plan account runs at once (§6.6, 8).
pub(crate) const PLAN_LIVE: usize = 2;
/// Unattended work stops at this share of any plan window (§5.8).
pub(crate) const PACE_PERCENT: f64 = 80.0;
/// Turns one session takes a day before it waits for a person (§7.5).
pub(crate) const TURNS_A_DAY: i64 = 50;
/// A turn on a key reserves at least this (§7.4).
pub(crate) const MIN_ESTIMATE_USD: f64 = 0.5;
/// A bot on a key with no monthly budget set has this one (§3.2).
pub(crate) const KEY_MONTHLY_USD: f64 = 50.0;
/// A turn's longest run when its bot sets none (§7.4).
pub(crate) const TURN_MINUTES: i64 = 60;

/// Words with their first letter a capital: `claude` → `Claude`.
fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// A provider's name as people read it: `claude` → `Claude`.
fn provider_name(id: &str) -> String {
    capitalized(id)
}

/// A plan's name, said once wherever it's said: "@ana's Claude plan", or "the Claude plan" when
/// it's no one's in particular. The provider is its id, capitalized: a home's display name for the
/// CLI ("Claude Code", "Fake fake") names the program, not the plan.
pub(crate) fn plan_name(credential: &Value) -> String {
    let whose = credential["plan_of"].as_str().map_or_else(|| "the".to_string(), |p| format!("@{p}'s"));
    format!("{whose} {} plan", provider_name(credential["provider"].as_str().unwrap_or_default()))
}

fn is_plan(credential: &Value) -> bool {
    matches!(credential["mode"].as_str(), Some("owner_plan" | "asker_plan"))
}

/// The start of today and of this month (UTC), in Unix seconds; and the month as `2026-12`.
pub(crate) fn today_and_month() -> (i64, i64, String, String) {
    use chrono::{Datelike, Utc};
    let d = Utc::now().date_naive();
    let day = d.and_hms_opt(0, 0, 0).map_or(0, |t| t.and_utc().timestamp());
    let month = chrono::NaiveDate::from_ymd_opt(d.year(), d.month(), 1).and_then(|m| m.and_hms_opt(0, 0, 0)).map_or(0, |t| t.and_utc().timestamp());
    (day, month, format!("{:04}-{:02}", d.year(), d.month()), d.format("%B").to_string())
}

/// §7.5: an unattended turn past the session's turns today is refused; a person's ask isn't.
pub(crate) fn cap(code: &Code, bot: &BotRow, t: &TurnRow) -> Result<Option<String>> {
    if t.paid_as_attended() {
        return Ok(None);
    }
    let (day, ..) = today_and_month();
    let n: i64 = code.db.sql().query_row("SELECT COUNT(*) FROM bot_turns WHERE session_id = ? AND created_at >= ? AND id != ?", params![t.session, day, t.id], |r| r.get(0))?;
    Ok((n >= TURNS_A_DAY).then(|| format!("@{} has taken {TURNS_A_DAY} turns on this today. It picks up tomorrow, or when a person asks it.", bot.handle)))
}

/// §6.6, 8: a plan account already running [`PLAN_LIVE`] sessions holds the next.
pub(crate) fn plan_busy(code: &Code, t: &TurnRow, credential: &Value) -> Result<Option<String>> {
    if !is_plan(credential) {
        return Ok(None);
    }
    type Live = (String, Option<String>, Option<String>, Option<String>, Option<String>);
    let rows: Vec<Live> = code.db.sql().query(
        "SELECT t.session_id, t.credential, s.machine_id, t.thread_id, t.run_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
         WHERE t.state IN ('dispatching', 'running', 'waiting', 'stopping') AND t.session_id != ? AND t.credential IS NOT NULL",
        [t.session.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let mut live = std::collections::BTreeSet::new();
    // The agents those turns started run on the same plan (docs/code/bots.md, "Agents a bot
    // starts"): each one counts as a session.
    let mut agents = 0;
    for (session, c, machine, thread, run) in rows {
        let c = parse_json(c.as_deref().unwrap_or("{}"), Value::Null);
        if is_plan(&c)
            && c["plan_of"] == credential["plan_of"]
            && c["provider"] == credential["provider"]
            && live.insert(session)
            && let (Some(m), Some(th), Some(r)) = (machine, thread, run)
        {
            agents += super::turn::agents_running(code, &m, &th, &r);
        }
    }
    let plan = capitalized(&plan_name(credential));
    Ok(match (live.len() + agents >= PLAN_LIVE, agents) {
        (false, _) => None,
        (true, 0) => Some(format!("{plan} already has {PLAN_LIVE} bot sessions running.")),
        (true, _) => Some(format!("{plan} already runs {} bot sessions and agents, and {PLAN_LIVE} at once is the most.", live.len() + agents)),
    })
}

/// §5.8: an unattended turn on a plan whose window on the home is at [`PACE_PERCENT`] or more
/// waits until it resets: `(resets_at in seconds, the words)`. A window whose reset has passed
/// says nothing any more.
pub(crate) fn paced(bot: &BotRow, t: &TurnRow, credential: &Value, m: &MachineRow) -> Option<(i64, String)> {
    if t.paid_as_attended() || !is_plan(credential) {
        return None;
    }
    let p = m.info.as_ref()?.providers.iter().find(|p| p.id.0 == bot.provider)?;
    let now_ms = code_sql::now_ms().max(0) as u64;
    let w = p
        .usage_limits
        .as_ref()?
        .windows
        .iter()
        .filter(|w| w.used_percent >= PACE_PERCENT && w.resets_at.is_some_and(|r| r > now_ms))
        .max_by_key(|w| w.resets_at)?;
    let resets = (w.resets_at? / 1000) as i64;
    // When is `resume_at`'s, for each reader's own clock: no time in the words.
    Some((
        resets,
        format!(
            "until the window resets: {} is at {:.0}% of its {} window, and work no one is waiting for stops at {PACE_PERCENT:.0}%.",
            plan_name(credential),
            w.used_percent,
            w.label.to_lowercase()
        ),
    ))
}

/// How long a continuation waits when nothing said when the limit resets.
const LIMIT_UNKNOWN_S: i64 = 3600;

/// A turn that stopped on its plan's limit, and the turn that carries on after it.
pub(crate) struct Limited {
    /// `plan_limit`, or `pool_limited` on the org's pool.
    pub reason: &'static str,
    /// The ended turn's last words.
    pub ended: String,
    /// The continuation's, while it waits (after "Waiting ").
    pub waiting: String,
    /// When it may run (Unix seconds).
    pub resume_at: i64,
}

/// §5.8, 2: a run on a plan (or the org's pool) that failed on the plan's limit, as the CLI
/// reported it (`Run.limit`). The continuation waits until the limit resets: when the CLI said,
/// else when the home last said the provider's full windows reset, else an hour on. `None` for
/// any other failure, or a run on a key.
pub(crate) fn limited(bot: &BotRow, credential: &Value, run: &agent_proto::Run, m: Option<&MachineRow>) -> Option<Limited> {
    let limit = run.limit.filter(|_| run.status == agent_proto::RunStatus::Failed)?;
    let pool = credential["mode"] == "pool";
    if !pool && !is_plan(credential) {
        return None;
    }
    let p = m.and_then(|m| m.info.as_ref()).and_then(|i| i.providers.iter().find(|p| p.id.0 == bot.provider));
    let now_ms = code_sql::now_ms().max(0) as u64;
    let resets = limit.resets_at.or_else(|| p.and_then(|p| p.usage_limits.as_ref()).and_then(|l| l.reset_at())).filter(|r| *r > now_ms).map(|r| (r / 1000) as i64);
    let what = match pool {
        true => "every account in the org's pool is limited".to_string(),
        false => format!("I hit {}'s limit", plan_name(credential)),
    };
    // When is `resume_at`'s, for each reader's own clock: no time in the words.
    let (ended, waiting) = match resets {
        Some(_) => (format!("Stopped: {what}. I'll carry on when it resets."), format!("until the limit resets: {what}. I'll carry on then.")),
        None => (format!("Stopped: {what}, and it didn't say when it resets. I'll try again in an hour."), format!("for an hour: {what}, and it didn't say when it resets.")),
    };
    Some(Limited { reason: if pool { "pool_limited" } else { "plan_limit" }, ended, waiting, resume_at: resets.unwrap_or_else(|| now() + LIMIT_UNKNOWN_S) })
}

/// Whether a turn costs money per turn, which its budgets count: on a key, or on the owner's model
/// gateway (whose accounts and keys are the owner's to pay for).
fn costs_money(credential: &Value) -> bool {
    matches!(credential["mode"].as_str(), Some("endpoint" | "gateway"))
}

/// A turn's real cost, its usage's `usd` (keys and the gateway only).
pub(crate) fn usd_of(usage: &str) -> f64 {
    parse_json(usage, json!({}))["usd"].as_f64().unwrap_or(0.0)
}

/// §7.4: before a turn on a key or the owner's model gateway is dispatched, its estimate (the
/// bot's last 10 turns' median, at least [`MIN_ESTIMATE_USD`]) is reserved in the same write that
/// checks the session's, the bot's month's and the owner's month's budgets. On the gateway the
/// bot's month is the more of roll's count and the gateway's own (`gateway_month`: every key the
/// bot made, its agents' requests too). `Some(words)` holds the turn (`budget`). A turn already
/// holding a reservation keeps it.
pub(crate) fn reserve(code: &Code, bot: &BotRow, t: &TurnRow, credential: &Value, gateway_month: Option<f64>) -> Result<Option<String>> {
    if !costs_money(credential) {
        return Ok(None);
    }
    let budget = parse_json(&bot.budget, json!({}));
    let monthly = budget["monthly_usd"].as_f64().unwrap_or(KEY_MONTHLY_USD);
    let session_cap = budget["session_usd"].as_f64();
    let minutes = turn_minutes(bot);
    let (_, month_start, month, month_name) = today_and_month();
    let owner_name = code.owner_name_of(&bot.owner_id);
    let fixer = code.fixer(&bot.owner_id, true);
    let held = code.db.sql().write(|c| -> code_sql::Result<Option<String>> {
        let now_ms = code_sql::now_ms();
        if c.query_row("SELECT COUNT(*) FROM bot_reservations WHERE turn_id = ?", [t.id.as_str()], |r| r.get::<_, i64>(0))? > 0 {
            return Ok(None);
        }
        let last: Vec<String> = c.query(
            "SELECT t.usage FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE s.bot_id = ? AND t.ended_at IS NOT NULL ORDER BY t.ended_at DESC LIMIT 10",
            [bot.id.as_str()],
            |r| r.get(0),
        )?;
        let mut costs: Vec<f64> = last.iter().map(|u| usd_of(u)).filter(|u| *u > 0.0).collect();
        costs.sort_by(f64::total_cmp);
        let estimate = costs.get(costs.len() / 2).copied().unwrap_or(0.0).max(MIN_ESTIMATE_USD);
        // What's spent this month, and what's reserved and not lapsed, by the bot, its session
        // and its owner's bots.
        let spent = |c: &Conn<'_>, filter: &str, arg: &str| -> code_sql::Result<f64> {
            let usages: Vec<String> = c.query(
                &format!("SELECT t.usage FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id WHERE {filter} = ? AND t.created_at >= ?"),
                params![arg, month_start],
                |r| r.get(0),
            )?;
            let reserved: Vec<f64> = c.query(
                &format!(
                    "SELECT v.usd FROM bot_reservations v JOIN bot_turns t ON t.id = v.turn_id JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id \
                     WHERE {filter} = ? AND v.expires_at > ?"
                ),
                params![arg, now_ms],
                |r| r.get(0),
            )?;
            Ok(usages.iter().map(|u| usd_of(u)).sum::<f64>() + reserved.iter().sum::<f64>())
        };
        // The turn's goal first (§7.4): what its approved plan set aside.
        let goal = super::goals::goal_of_session(c, &t.session)?;
        // What a hold says: what's true (the next turn's estimate doesn't fit what's left), never
        // that money was spent when it wasn't.
        let wont_fit = |next: &str, (cap, budget): (f64, String), used: f64, then: String| -> String {
            // `+ 0.0`: never a negative zero.
            let left = (cap - used).max(0.0) + 0.0;
            format!("{next} (about ${estimate:.2}) doesn't fit in what's left of {budget}: ${left:.2}. {then}")
        };
        let me = format!("@{}'s next turn", bot.handle);
        let raise = format!("{fixer} can raise it in @{} → Budget.", bot.handle);
        if let Some(g) = &goal
            && let Some(cap) = super::goals::goal_budget(c, g)?
            && let used = super::goals::goal_spent(c, g)?
            && used + estimate > cap
        {
            let n: i64 = c.query_row("SELECT number FROM work_items WHERE id = ?", [g.as_str()], |r| r.get(0))?;
            let then = "Approving a plan with a bigger budget lets its work go on.".to_string();
            return Ok(Some(wont_fit(&format!("Goal #{n}'s next turn"), (cap, format!("its ${cap:.2}")), used, then)));
        }
        if let Some(cap) = session_cap
            && let used = spent(c, "s.id", &t.session)?
            && used + estimate > cap
        {
            return Ok(Some(wont_fit(&me, (cap, format!("this session's ${cap:.2}")), used, raise)));
        }
        let used = spent(c, "b.id", &bot.id)?.max(gateway_month.unwrap_or(0.0));
        if used + estimate > monthly {
            return Ok(Some(wont_fit(&me, (monthly, format!("its ${monthly:.2} for {month_name}")), used, raise)));
        }
        // The pool's key, when every account was limited: its own monthly cap (§6.3).
        if credential["decided_by"] == "pool.when_limited"
            && let Some(cap) = super::pool::fallback_cap(c, &bot.owner_id)?
        {
            let usages: Vec<(String, Option<String>)> = c.query(
                "SELECT t.usage, t.credential FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id WHERE b.owner_id = ? AND t.created_at >= ?",
                params![bot.owner_id, month_start],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let spent: f64 = usages.iter().filter(|(_, cr)| parse_json(cr.as_deref().unwrap_or("{}"), Value::Null)["decided_by"] == "pool.when_limited").map(|(u, _)| usd_of(u)).sum();
            if spent + estimate > cap {
                let then = "An admin can raise it in Settings → Bots → Pool.".to_string();
                return Ok(Some(wont_fit("The next turn on the pool's fallback key", (cap, format!("its ${cap:.2} for {month_name}")), spent, then)));
            }
        }
        let owner_cap: Option<f64> =
            c.query_row("SELECT monthly_cap_usd FROM owner_billing WHERE owner_id = ?", [bot.owner_id.as_str()], |r| r.get(0)).optional()?.flatten();
        if let Some(cap) = owner_cap
            && let used = spent(c, "b.owner_id", &bot.owner_id)? + super::goals::goals_reserved(c, &bot.owner_id, goal.as_deref())?
            && used + estimate > cap
        {
            let then = format!("{fixer} can raise it in Settings → Billing.");
            return Ok(Some(wont_fit(&format!("@{}'s next turn", bot.handle), (cap, format!("{owner_name}'s ${cap:.2} for {month_name}")), used, then)));
        }
        c.execute(
            "INSERT INTO bot_reservations (id, owner_id, bot_id, turn_id, goal_id, month, usd, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (turn_id) DO NOTHING",
            params![new_id("brs"), bot.owner_id, bot.id, t.id, goal, month, estimate, now_ms + (minutes + 10) * 60_000, now()],
        )?;
        c.execute("UPDATE bot_turns SET reserved_usd = ? WHERE id = ?", params![estimate, t.id])?;
        Ok(None)
    })?;
    Ok(held)
}

/// While a turn runs its reservation is kept alive (it lapses if roll stops following it): renewed
/// when it has less than ten minutes left.
pub(crate) fn renew(code: &Code, turn: &str, minutes: i64) -> Result<()> {
    let now_ms = code_sql::now_ms();
    code.db.sql().execute(
        "UPDATE bot_reservations SET expires_at = ? WHERE turn_id = ? AND expires_at < ?",
        params![now_ms + (minutes + 10) * 60_000, turn, now_ms + 10 * 60_000],
    )?;
    Ok(())
}

/// A turn's usage as `bot_turns.usage` keeps it (§10.6 `TurnUsage`): tokens and minutes from the
/// run, and dollars only on a key or the gateway (a plan's turns cost no money per turn). Written
/// when it changed.
pub(crate) fn record_usage(code: &Code, t: &TurnRow, run: &agent_proto::Run, credential: &Value) -> Result<()> {
    let started = t.started_at.unwrap_or(t.created_at);
    let usd = if costs_money(credential) { run.usage.cost_usd } else { None };
    let u = &run.usage;
    let usage = json!({
        "tokens": u.input_tokens + u.output_tokens,
        "minutes": ((now() - started).max(0) + 59) / 60,
        "usd": usd,
        "input": u.input_tokens, "output": u.output_tokens, "cache_read": u.cached_tokens,
    })
    .to_string();
    code.db.sql().execute("UPDATE bot_turns SET usage = ? WHERE id = ? AND usage != ?", params![usage, t.id, usage])?;
    Ok(())
}

impl Code {
    /// Wake the held turns waiting for `reason` (a plan's session ending wakes `plan_busy`).
    pub(crate) fn wake_reason(&self, reason: &str) -> Result<()> {
        let owners = self.db.sql().write(|c| -> code_sql::Result<std::collections::BTreeSet<String>> {
            let rows: Vec<(String, String)> = c.query(
                "SELECT t.automation_run, b.owner_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id \
                 WHERE t.state = 'held' AND t.reason = ? AND t.automation_run IS NOT NULL",
                [reason],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut woke = std::collections::BTreeSet::new();
            for (run, owner) in rows {
                if crate::agents::automations::registry::wake_run(c, &run)? {
                    woke.insert(owner);
                }
            }
            Ok(woke)
        })?;
        for o in owners {
            self.wake_automations(&o);
        }
        Ok(())
    }
}

/// Inside a write: a turn's reservation goes (it ended: its real cost is its `usage`).
pub(crate) fn release(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM bot_reservations WHERE turn_id = ?", [turn])?;
    Ok(())
}

/// A turn's longest run, in minutes (`budget.turn_minutes`).
pub(crate) fn turn_minutes(bot: &BotRow) -> i64 {
    parse_json(&bot.budget, json!({}))["turn_minutes"].as_i64().filter(|m| *m > 0).unwrap_or(TURN_MINUTES)
}

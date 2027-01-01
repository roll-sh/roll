//! Which credential a turn runs on (docs/code/bots.md §3.4): the owner's, the bot's and the
//! member's settings, read fresh on every turn, and [`decide`], the one place that reads them.
//! Every outcome names the setting that chose it (`decided_by`), so the turn, its chip and the
//! audit log can say why. Nothing here is cached.

use super::BotRow;
use super::turn::TurnRow;
use crate::db::now;
use crate::model::{OwnerKind, RepoRow};
use crate::{Code, Result};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};

/// How long a person has to answer whether a teammate's turn runs on their plan (§5.6).
pub(crate) const ASK_DEADLINE_S: i64 = 4 * 3600;

/// An owner's bot settings (§3.1), or the defaults when it has no row.
#[derive(Clone, Debug)]
pub(crate) struct OwnerSettings {
    pub default_credential: String,
    pub default_endpoint: Option<String>,
    pub unattended: String,
    pub unattended_endpoint: Option<String>,
    pub asker_fallback: Option<String>,
    pub personal_bots: bool,
    pub second_person: bool,
    pub estop: bool,
    pub estop_by: Option<String>,
    pub estop_at: Option<i64>,
    pub digest_hour: i64,
    pub tz: String,
    pub updated_by: Option<String>,
    pub updated_at: Option<i64>,
    /// How many agents one of the owner's bots' turns may run at once (docs/code/bots.md, "Agents
    /// a bot starts"): 0 to [`AGENTS_MAX`], [`AGENTS_DEFAULT`] when unset.
    pub agents_per_turn: i64,
    /// Orgs: whether the org's bots may make things in a member's own space, for that member
    /// (§4.5). Off by default: the org pays for its own work.
    pub personal_work: bool,
}

/// The most agents a turn may run at once (the daemon holds to it too).
pub(crate) const AGENTS_MAX: i64 = 4;
/// What a turn may run at once when its owner hasn't said.
pub(crate) const AGENTS_DEFAULT: i64 = 2;

impl Default for OwnerSettings {
    fn default() -> Self {
        OwnerSettings {
            default_credential: "auto".into(),
            default_endpoint: None,
            unattended: "auto".into(),
            unattended_endpoint: None,
            asker_fallback: None,
            personal_bots: true,
            second_person: false,
            estop: false,
            estop_by: None,
            estop_at: None,
            digest_hour: 9,
            tz: "UTC".into(),
            updated_by: None,
            updated_at: None,
            agents_per_turn: AGENTS_DEFAULT,
            personal_work: false,
        }
    }
}

pub(crate) const SETTINGS_COLS: &str = "default_credential, default_endpoint, unattended, unattended_endpoint, asker_fallback, personal_bots, second_person, estop, estop_by, \
     estop_at, digest_hour, tz, updated_by, updated_at, agents_per_turn, personal_work";

/// `owner_bot_settings` for `owner_id`, read now.
pub(crate) fn owner_settings(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<OwnerSettings> {
    let row = db
        .query_row(&format!("SELECT {SETTINGS_COLS} FROM owner_bot_settings WHERE owner_id = ?"), [owner_id], |r| {
            Ok(OwnerSettings {
                default_credential: r.get(0)?,
                default_endpoint: r.get(1)?,
                unattended: r.get(2)?,
                unattended_endpoint: r.get(3)?,
                asker_fallback: r.get(4)?,
                personal_bots: r.get::<_, i64>(5)? != 0,
                second_person: r.get::<_, i64>(6)? != 0,
                estop: r.get::<_, i64>(7)? != 0,
                estop_by: r.get(8)?,
                estop_at: r.get(9)?,
                digest_hour: r.get(10)?,
                tz: r.get(11)?,
                updated_by: r.get(12)?,
                updated_at: r.get(13)?,
                agents_per_turn: r.get(14)?,
                personal_work: r.get::<_, i64>(15)? != 0,
            })
        })
        .optional()?;
    Ok(row.unwrap_or_default())
}

/// Whether an org has a pool (§6.3).
pub(crate) fn has_pool(db: &code_sql::Db, owner_id: &str) -> bool {
    super::pool::has_pool(db, owner_id)
}

/// Whether an owner has a model gateway running now (docs/code/gateway.md; §6.1, `gateway`).
pub(crate) fn has_gateway(code: &Code, owner_id: &str) -> bool {
    super::gateway::running(code, owner_id).is_some()
}

/// What `auto` means for an owner now (§3.1): the pool for an org that has one; else the
/// owner's model gateway when it runs one; else each asker's own plan for an org, the person's
/// own plan for a person. The pool comes first because an org that made one chose it for its
/// bots; the gateway before plans because the owner chose to put its machines' model access
/// there, and its accounts are the owner's to share, where a person's plan is theirs alone.
pub(crate) fn effective_default(code: &Code, owner_id: &str) -> &'static str {
    let org = code.db.owner_by_id(owner_id).ok().flatten().is_some_and(|o| o.kind == OwnerKind::Org);
    if org && has_pool(code.db.sql(), owner_id) {
        return "pool";
    }
    if has_gateway(code, owner_id) {
        return "gateway";
    }
    if org { "asker_plan" } else { "owner_plan" }
}

/// A member's plan for bots in an owner (§3.3): their home and the providers they offer.
pub(crate) struct MemberHome {
    pub home: Value,
    pub providers: Vec<String>,
}

pub(crate) fn member_home(db: &code_sql::Db, owner_id: &str, member: &str) -> code_sql::Result<Option<MemberHome>> {
    db.query_row("SELECT home, providers FROM bot_member_homes WHERE owner_id = ? AND member = ?", params![owner_id, member], |r| {
        Ok(MemberHome { home: super::parse_json(&r.get::<_, String>(0)?, json!({})), providers: super::json_list(&r.get::<_, String>(1)?) })
    })
    .optional()
}

/// An endpoint profile's name, by id, among an owner's (§6.5); `None` when it isn't one.
pub(crate) fn endpoint_name(code: &Code, owner_id: &str, id: &str) -> Option<String> {
    crate::agents::endpoints::list(code.db.sql(), owner_id).ok()?.into_iter().find(|p| p.spec.id == id).map(|p| p.spec.name)
}

/// What [`decide`] found.
pub(crate) enum Decision {
    /// Run with this credential; `home` is a member's (`{"kind":"machine","id":…}`, and whose it
    /// is) when the turn runs on their plan rather than on the bot's home.
    Run { credential: Value, home: Option<(Value, String)> },
    /// Wait, saying why; the turn is tried again.
    Hold { credential: Option<Value>, reason: &'static str, text: String },
    /// Don't run. `offer` is an endpoint the asker may pick instead (`asker_fallback`, §6.4).
    Refuse { credential: Option<Value>, reason: &'static str, text: String, offer: Option<String> },
    /// A personal bot's teammate asked (§5.6): its person is asked first.
    Ask { credential: Value, person: String, asker: String, asker_has_plan: bool },
}

fn refuse(credential: Option<Value>, reason: &'static str, text: String) -> Decision {
    Decision::Refuse { credential, reason, text, offer: None }
}

/// Whether `who` is a person who asked (not a bot, not the operator, not nobody).
fn person(who: Option<&str>) -> Option<&str> {
    who.filter(|a| !a.starts_with("bot_") && *a != super::OPERATOR)
}

/// The owner whose members' plans a turn may run on: the bot's own for an org bot, the repo's
/// owner for a personal bot working in it (its own, in a chat with no repo).
pub(crate) fn plans_owner<'a>(bot: &'a BotRow, repo: Option<&'a RepoRow>) -> &'a str {
    match repo {
        Some(r) if bot.personal() => &r.owner_id,
        _ => &bot.owner_id,
    }
}

/// The turn's credential (§3.4), reading every setting now. `t.choice` is a person's answer to a
/// `credential` request (step 2). `repo` is the turn's; a chat may have none, and then only the
/// bot's owner's settings count.
pub(crate) fn decide(code: &Code, bot: &BotRow, t: &TurnRow, repo: Option<&RepoRow>) -> Result<Decision> {
    let db = code.db.sql();
    let owner = owner_settings(db, &bot.owner_id)?;
    let owner_name = code.owner_name_of(&bot.owner_id);
    let fixer = code.fixer(&bot.owner_id, true);
    // 1. Stops.
    if owner.estop {
        return Ok(refuse(None, "estop", format!("Bots are stopped for {owner_name}. {fixer} can turn them back on in Settings → Bots.")));
    }
    let repo_owner_id = repo.map_or(bot.owner_id.as_str(), |r| r.owner_id.as_str());
    let repo_settings = if repo_owner_id == bot.owner_id { owner.clone() } else { owner_settings(db, repo_owner_id)? };
    let repo_owner = code.db.owner_by_id(repo_owner_id)?;
    let repo_owner_name = repo_owner.as_ref().map_or_else(|| repo_owner_id.to_string(), |o| o.name.clone());
    if repo_settings.estop {
        return Ok(refuse(None, "estop", format!("Bots are stopped for {repo_owner_name}. {} can turn them back on in Settings → Bots.", code.fixer(repo_owner_id, true))));
    }
    if bot.estop {
        return Ok(refuse(None, "estop", format!("@{} is stopped (its emergency stop is on). {fixer} can turn it off on its page.", bot.handle)));
    }
    match bot.state.as_str() {
        "stopped" => return Ok(refuse(None, "bot_stopped", format!("@{} is stopped.", bot.handle))),
        "paused" => return Ok(Decision::Hold { credential: None, reason: "paused", text: format!("@{} is paused. It picks this up when it's resumed.", bot.handle) }),
        _ => {}
    }
    // A member's own bot in an org's repo, when the org doesn't take them (§3.1, `personal_bots`).
    if bot.personal() && repo_owner_id != bot.owner_id && repo_owner.as_ref().is_some_and(|o| o.kind == OwnerKind::Org) && !repo_settings.personal_bots {
        return Ok(refuse(None, "personal_bots_off", format!("{repo_owner_name} doesn't let members' own bots work in its repos. Mention a @{repo_owner_name} bot instead.")));
    }
    let person_of_bot = bot.owner_user.as_deref();
    let asker = person(t.asked_by.as_deref());
    // 2. A person's answer.
    if let Some(choice) = t.choice.as_deref().map(|c| super::parse_json(c, Value::Null)).filter(|c| c.is_object()) {
        let by = format!("request:{}", choice["request"].as_str().unwrap_or_default());
        return Ok(match choice["mode"].as_str() {
            Some("decline") => {
                let who = person_of_bot.map_or_else(|| owner_name.clone(), |p| code.owner_name_of(p));
                refuse(None, "declined", format!("@{who} didn't run this. Mention a @{repo_owner_name} bot instead."))
            }
            Some("asker_plan") => {
                let who = choice["plan_of"].as_str().or(asker).unwrap_or_default().to_string();
                mode(code, bot, t, repo, "asker_plan", &by, None, Some(&who))?
            }
            Some("endpoint") => mode(code, bot, t, repo, "endpoint", &by, choice["endpoint_id"].as_str().map(str::to_string), None)?,
            _ => mode(code, bot, t, repo, "owner_plan", &by, None, None)?,
        });
    }
    // 3. Unattended: no one is waiting (§6.4). Never on an asker's plan. A parked turn's follow-up
    // is paid as the turn it follows was (§5.14).
    if !t.paid_as_attended() {
        let by = "owner.unattended";
        let unattended_pool = owner.unattended == "pool" || (owner.unattended == "auto" && has_pool(db, &bot.owner_id));
        if unattended_pool {
            return mode(code, bot, t, repo, "pool", by, None, None);
        }
        // The owner's model gateway: its accounts are the owner's, never an asker's (§6.1). `auto`
        // takes it for an org's bot only with a monthly budget of the bot's own: the org's paid
        // accounts never run unattended unbounded unless an admin chose the gateway for it.
        let gateway = has_gateway(code, &bot.owner_id);
        if owner.unattended == "gateway" || (owner.unattended == "auto" && gateway && unattended_bounded(code, bot)) {
            return mode(code, bot, t, repo, "gateway", by, None, None);
        }
        let endpoint = match owner.unattended.as_str() {
            "endpoint" => owner.unattended_endpoint.clone(),
            _ => owner.default_endpoint.clone(),
        };
        if let Some(e) = endpoint {
            return mode(code, bot, t, repo, "endpoint", by, Some(e), None);
        }
        // `auto` with no pool and no key: the bot's own plan or endpoint when that's what it runs
        // on anyway (never an asker's).
        if owner.unattended == "auto" {
            let (m, why, e) = attended_choice(code, bot, &owner);
            if matches!(m, "owner_plan" | "endpoint") {
                return mode(code, bot, t, repo, m, why, e, None);
            }
        }
        let credential = json!({ "mode": null, "decided_by": by, "label": "nothing set for unattended work", "provider": bot.provider, "endpoint_id": null, "plan_of": null, "pool_account": null });
        let text = match gateway && owner.unattended == "auto" {
            true => format!(
                "@{} has no monthly budget for work no one is waiting for on the model gateway. {} can set one in @{} → Budget, or choose the gateway for unattended work in Settings → Bots.",
                bot.handle,
                code.fixer(&bot.owner_id, true),
                bot.handle
            ),
            false => format!("No credential for work no one is waiting for. {} can set one in Settings → Bots.", code.fixer(&bot.owner_id, true)),
        };
        return Ok(Decision::Hold { credential: Some(credential), reason: "no_unattended", text });
    }
    // 4. A personal bot asked by someone else: `teammates` decides.
    if let (Some(p), Some(a)) = (person_of_bot, asker)
        && a != p
    {
        let by = "bot.teammates";
        return match bot.teammates.as_str() {
            "owner_plan" => mode(code, bot, t, repo, "owner_plan", by, None, None),
            "asker_plan" => mode(code, bot, t, repo, "asker_plan", by, None, Some(a)),
            _ => {
                let credential = credential_json(code, bot, "owner_plan", by, None, Some(p));
                let asked: Option<String> = db.query_row("SELECT state FROM bot_requests WHERE key = ?", [format!("credential:{}", t.id)], |r| r.get(0)).optional()?;
                let who = code.owner_name_of(p);
                Ok(match asked.as_deref() {
                    None => Decision::Ask { credential, person: p.to_string(), asker: a.to_string(), asker_has_plan: member_home(db, plans_owner(bot, repo), a)?.is_some() },
                    Some("open") => Decision::Hold { credential: Some(credential), reason: "asking", text: format!("asking @{who} whether to run this on their plan.") },
                    // Declined, expired or withdrawn without a choice.
                    _ => refuse(Some(credential), "declined", format!("@{who} didn't run this. Mention a @{repo_owner_name} bot instead.")),
                })
            }
        };
    }
    // 5. and 6. The bot's override, else the owner's default.
    let (m, by, e) = attended_choice(code, bot, &owner);
    mode(code, bot, t, repo, m, by, e, asker)
}

/// Whether `auto` runs a bot's unattended work on its owner's gateway (§3.4, step 3): a person's
/// own bot on their own gateway, or a bot with a monthly budget set (the turn's reservation holds
/// to it, and the bot's key's daily tokens follow it).
fn unattended_bounded(code: &Code, bot: &BotRow) -> bool {
    let person = code.db.owner_by_id(&bot.owner_id).ok().flatten().is_some_and(|o| o.kind != OwnerKind::Org);
    person || super::parse_json(&bot.budget, json!({}))["monthly_usd"].as_f64().is_some_and(|u| u > 0.0)
}

/// Steps 5 and 6: the bot's own `credential`, else the owner's `default_credential` (`auto`
/// read as [`effective_default`]), with the endpoint each names.
fn attended_choice(code: &Code, bot: &BotRow, owner: &OwnerSettings) -> (&'static str, &'static str, Option<String>) {
    let named = |m: &str| -> &'static str {
        match m {
            "owner_plan" => "owner_plan",
            "pool" => "pool",
            "asker_plan" => "asker_plan",
            "endpoint" => "endpoint",
            "gateway" => "gateway",
            _ => effective_default(code, &bot.owner_id),
        }
    };
    if bot.credential != "inherit" {
        return (named(&bot.credential), "bot.credential", bot.endpoint_id.clone());
    }
    (named(&owner.default_credential), "owner.default_credential", owner.default_endpoint.clone())
}

/// The stored credential (§3.4's JSON).
fn credential_json(code: &Code, bot: &BotRow, mode: &str, by: &str, endpoint: Option<&str>, plan_of: Option<&str>) -> Value {
    let plan_name = plan_of.map(|p| code.owner_name_of(p));
    let label = match mode {
        "owner_plan" | "asker_plan" => format!("@{}'s plan", plan_name.as_deref().unwrap_or("?")),
        "endpoint" => match endpoint {
            Some(e) => format!("the key '{}'", endpoint_name(code, &bot.owner_id, e).unwrap_or_else(|| e.to_string())),
            None => "a key".into(),
        },
        "gateway" => match super::gateway::running(code, &bot.owner_id) {
            Some(g) if g.shared => format!("@{}'s model access", code.owner_name_of(&g.owner_id)),
            _ => "the model gateway".into(),
        },
        _ => "the org's pool".into(),
    };
    json!({ "mode": mode, "decided_by": by, "label": label, "provider": bot.provider, "endpoint_id": endpoint, "plan_of": plan_name, "pool_account": null })
}

/// A pool turn falling back to the pool's key when every account is limited (§6.3).
pub(crate) fn pool_fallback(code: &Code, bot: &BotRow, endpoint: &str) -> Value {
    credential_json(code, bot, "endpoint", "pool.when_limited", Some(endpoint), None)
}

/// The decided mode's own checks (§6.6, 5 to 7).
#[allow(clippy::too_many_arguments)]
fn mode(code: &Code, bot: &BotRow, t: &TurnRow, repo: Option<&RepoRow>, mode: &str, by: &str, endpoint: Option<String>, asker: Option<&str>) -> Result<Decision> {
    let db = code.db.sql();
    let plans = plans_owner(bot, repo);
    let plans_name = code.owner_name_of(plans);
    Ok(match mode {
        "owner_plan" => {
            let whose = bot.owner_user.clone().unwrap_or_else(|| bot.owner_id.clone());
            Decision::Run { credential: credential_json(code, bot, "owner_plan", by, None, Some(&whose)), home: None }
        }
        // The bot's owner's model gateway (§6.1): whether it can take the turn now (its host, an
        // account for the provider, the bot's key there) is `bot.prepare`'s, once the home is known
        // (`gateway::dispatch`).
        "gateway" => {
            let credential = credential_json(code, bot, "gateway", by, None, None);
            if !has_gateway(code, &bot.owner_id) {
                let text = format!("{} has no model gateway running. {} can start it, or choose another way to pay in Settings → Bots.", code.owner_name_of(&bot.owner_id), code.fixer(&bot.owner_id, true));
                return Ok(Decision::Hold { credential: Some(credential), reason: "no_gateway", text });
            }
            Decision::Run { credential, home: None }
        }
        "endpoint" => match endpoint {
            Some(e) => Decision::Run { credential: credential_json(code, bot, "endpoint", by, Some(&e), None), home: None },
            None => refuse(
                Some(credential_json(code, bot, "endpoint", by, None, None)),
                "no_endpoint",
                format!("@{} is set to run on a key, and none is chosen: {} can pick one in its settings.", bot.handle, code.fixer(&bot.owner_id, false)),
            ),
        },
        "asker_plan" => {
            let Some(a) = asker.filter(|_| t.paid_as_attended()) else {
                if !t.paid_as_attended() {
                    return Ok(Decision::Hold {
                        credential: None,
                        reason: "no_unattended",
                        text: format!("No credential for work no one is waiting for. {} can set one in Settings → Bots.", code.fixer(&bot.owner_id, true)),
                    });
                }
                // Asked by roll's operator (an open daemon) or a bot: no person's plan to run on.
                let text = format!("@{} runs on the plan of whoever asks, and no person asked: {} can pick a key or {plans_name}'s own plan in Settings → Bots.", bot.handle, code.fixer(&bot.owner_id, false));
                return Ok(refuse(Some(credential_json(code, bot, "asker_plan", by, None, None)), "asker_no_plan", text));
            };
            let credential = credential_json(code, bot, "asker_plan", by, None, Some(a));
            match member_home(db, plans, a)? {
                Some(h) if h.providers.iter().any(|p| p == &bot.provider) => Decision::Run { credential, home: Some((h.home, a.to_string())) },
                _ => {
                    let fallback = owner_settings(db, plans)?.asker_fallback;
                    let mut text = format!(
                        "@{} has no plan set up for @{} to run on in {plans_name}: they can set one up in Settings → Bots → You (about 2 minutes)",
                        code.owner_name_of(a),
                        bot.handle
                    );
                    match &fallback {
                        Some(f) => text.push_str(&format!(", or run this one on the org's key '{}'.", endpoint_name(code, plans, f).unwrap_or_else(|| f.clone()))),
                        None => text.push('.'),
                    }
                    Decision::Refuse { credential: Some(credential), reason: "asker_no_plan", text, offer: fallback }
                }
            }
        }
        // The org's pool (§6.3): only the org's members' bots run on it. Whether it can take the
        // turn now (its host, its accounts, its live turns) is `bot.prepare`'s, once the home is
        // known (`pool::dispatch`).
        _ => {
            let credential = credential_json(code, bot, "pool", by, None, None);
            if !has_pool(db, plans) {
                return Ok(Decision::Hold { credential: Some(credential), reason: "no_pool", text: format!("{plans_name} has no pool. An admin can set one up or choose another way to pay in Settings → Bots.") });
            }
            if let Some(p) = bot.owner_user.as_deref()
                && !super::pool::still_member(code, plans, p)?
            {
                return Ok(refuse(Some(credential), "no_pool", format!("{plans_name}'s pool is for its members' bots.")));
            }
            Decision::Run { credential, home: None }
        }
    })
}

/// The `credential` request a personal bot's person answers when a teammate asks it (§5.6):
/// "Run on mine", "Run on Bo's plan" (only when Bo has set one up) and "Decline".
pub(crate) fn ask_payload(code: &Code, bot: &BotRow, t: &TurnRow, asker: &str, asker_has_plan: bool) -> Value {
    let asker_name = code.owner_name_of(asker);
    let what = t.message.lines().next().unwrap_or_default().chars().take(140).collect::<String>();
    let mut options = vec![json!({ "id": "mine", "label": "Run on mine", "primary": true })];
    if asker_has_plan {
        options.push(json!({ "id": "asker", "label": format!("Run on {asker_name}'s plan"), "primary": false }));
    }
    options.push(json!({ "id": "decline", "label": "Decline", "primary": false }));
    json!({
        "title": format!("{asker_name} asked @{} to help. Run it on your plan?", bot.handle),
        "body": what,
        "options": options,
        "data": { "for": "teammate", "asker": asker },
    })
}

/// The offer a refused `asker_no_plan` turn makes its asker (§6.4): run on the org's key.
pub(crate) fn offer_payload(code: &Code, owner_id: &str, endpoint: &str) -> Value {
    let name = endpoint_name(code, owner_id, endpoint).unwrap_or_else(|| endpoint.to_string());
    json!({
        "title": "Run this on the org's key?",
        "body": "You haven't set up a plan for bots here. You can set it up (about 2 minutes), or run this one on the org's key.",
        "options": [{ "id": "fallback", "label": format!("Run on the org's key '{name}'"), "primary": true }],
        "data": { "for": "offer", "endpoint": endpoint },
    })
}

/// When a request opened now expires.
pub(crate) fn ask_deadline() -> i64 {
    now() + ASK_DEADLINE_S
}

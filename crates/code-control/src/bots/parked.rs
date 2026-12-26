//! Parked steps (docs/code/bots.md §5.14, "Parked steps", and §5.12, "Parked asks"). A step of a
//! bot's turn that needs its person's yes (a call on roll's platform that asks, a crossing between
//! their own space and an org's, a change to bots) doesn't stop the turn: its card stays open in
//! the chat and in their Needs you, the bot goes on with every step that doesn't depend on it, and
//! the turn ends parked with one report. Their yes wakes the bot: a follow-up queued with its
//! `bot_inbox` row (durable, never the broadcast channel) in the write that answers the card (a
//! change to bots: the write that makes it), or in the one that follows a decision made elsewhere.
//!
//! The follow-up is no one's live ask: it runs unattended for every rule a waiting person decides
//! (changing bots, taking a goal), paid as the turn it follows was (`pays_attended`), for the same
//! asker, in the same exchange root, holding what that turn held for good (`untrusted`).

use super::BotRow;
use super::comments::Kept;
use super::sessions::{ChatAsk, queue_chat_turn};
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The turn reason of a turn that ended waiting on its cards.
pub const PARKED: &str = "parked";
/// A card's purpose (`payload.data.for`): an ask from the turn's platform grant (a crossing too).
pub const PLATFORM: &str = "platform";
/// A card's purpose: a change to bots that waits for the person (§4.4).
pub const MANAGE: &str = "manage";
/// A placement card (`bots::place`, §4.5): where something a bot makes goes, made as the person on
/// their yes.
pub const PLACE: &str = "place";

/// What a card asks, in words: its title without the "@rev asks to: " or "@rev wants to " it
/// leads with.
pub(crate) fn card_what(title: &str) -> String {
    for lead in [" asks to: ", " wants to "] {
        if let Some((who, what)) = title.split_once(lead)
            && who.starts_with('@')
            && !who.contains(' ')
        {
            return what.to_string();
        }
    }
    title.to_string()
}

/// The open cards a turn parks on, oldest first: their ids and what each asks.
fn open_cards(c: &Conn<'_>, turn: &str) -> code_sql::Result<Vec<(String, String)>> {
    let rows: Vec<(String, String)> = c.query("SELECT id, payload FROM bot_requests WHERE turn_id = ? AND kind = 'approval' AND state = 'open' ORDER BY created_at, id", [turn], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, p)| {
            let p: Value = serde_json::from_str(&p).unwrap_or_default();
            [PLATFORM, MANAGE, PLACE].contains(&p["data"]["for"].as_str().unwrap_or_default()).then(|| (id, card_what(p["title"].as_str().unwrap_or("its ask"))))
        })
        .collect())
}

/// Inside a write: `f` applied to a card's payload.
fn set_data(c: &Conn<'_>, card: &str, f: impl Fn(&mut Value)) -> code_sql::Result<()> {
    let payload: String = c.query_row("SELECT payload FROM bot_requests WHERE id = ?", [card], |r| r.get(0))?;
    let mut p: Value = serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
    f(&mut p["data"]);
    c.execute("UPDATE bot_requests SET payload = ? WHERE id = ?", params![p.to_string(), card])?;
    Ok(())
}

/// What a turn's platform asks are at its end, read before the write that ends it: every approval
/// roll-access holds for the turn's grants has its card (one roll-access told roll code of after
/// the turn ended, or never, gets it now), and each card's approval's state (`pending`,
/// `approved`, `used`, `denied`, `expired`).
pub(crate) fn asks_at_end(code: &Code, turn: &str) -> HashMap<String, String> {
    let mut states = HashMap::new();
    let Some(p) = code.platform.get() else { return states };
    let grants: Vec<String> = code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE turn_id = ?", [turn], |r| r.get(0)).unwrap_or_default();
    for g in &grants {
        for a in p.pending(g) {
            code.platform_asked(&a);
        }
    }
    let cards: Vec<String> = code.db.sql().query("SELECT payload FROM bot_requests WHERE turn_id = ? AND kind = 'approval'", [turn], |r| r.get(0)).unwrap_or_default();
    for payload in cards {
        let v: Value = serde_json::from_str(&payload).unwrap_or_default();
        if v["data"]["for"] == PLATFORM
            && let Some(id) = v["data"]["approval"].as_str()
            && let Some(a) = p.approval(id)
        {
            states.insert(id.to_string(), a["state"].as_str().unwrap_or_default().to_string());
        }
    }
    states
}

/// [`parks_on`]: the words of the turn's end when it parks, and the follow-up it queued.
pub(crate) type Parked = (Option<String>, Vec<Kept>);

/// Inside the write that ends a turn (`done` or `failed`): with cards still open, it parks on them
/// all, "Waiting on @ana: …" (each card marked `parked`); and every card answered while it ran
/// that it didn't act on (a yes roll-access still calls `approved`, a change roll made) gets its
/// follow-up now, whatever else is still open. An attended turn parks only in a chat, where a yes
/// carries the chat on; on a change or an issue its person's next mention does.
pub(crate) fn parks_on(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, turn: &str, states: &HashMap<String, String>) -> code_sql::Result<Parked> {
    let Some(t) = super::turn::turn_on(c, turn)? else { return Ok((None, vec![])) };
    let chat: bool = c.query_row("SELECT subject_kind = 'chat' FROM bot_sessions WHERE id = ?", [t.session.as_str()], |r| r.get(0))?;
    if t.attended && !chat {
        return Ok((None, vec![]));
    }
    let cards = open_cards(c, turn)?;
    for (card, _) in &cards {
        set_data(c, card, |d| d["parked"] = json!(true))?;
    }
    let kept = follow_up(c, code, promised, bot, &t, Some(states))?;
    let words = (!cards.is_empty()).then(|| {
        let what: Vec<String> = cards.iter().map(|(_, w)| super::turn::first_line(w, 150)).collect();
        format!("Waiting on @{}: {}", code.owner_name_of(&t.principal), what.join("; "))
    });
    Ok((words, kept))
}

/// Inside a write: a no to `turn`'s ask (`p` its card's payload) runs nothing, and its routine's
/// note says so.
fn declined(c: &Conn<'_>, code: &Code, turn: &str, p: &Value, by: &str) -> code_sql::Result<()> {
    let routine: Option<String> = c.query_row("SELECT routine FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    if let Some(r) = &routine {
        // The note is everyone's who sees the routine; what was asked only its maker's and
        // admins' (like `waiting`): `declined` holds it, tied to this note.
        let what = card_what(p["title"].as_str().unwrap_or("its ask"));
        let note = format!("@{} declined what it was waiting for.", code.owner_name_of(by));
        let declined = json!({ "note": note, "what": what }).to_string();
        c.execute("UPDATE bot_schedules SET note = ?, declined = ? WHERE id = ?", params![note, declined, r])?;
    }
    Ok(())
}

/// One card's line in a follow-up's words (roll's, not the person's). A platform ask is the bot's
/// to send again: a flow guard's approval is bound to the call's arguments, so it makes the very
/// same call (`tool`). A change to bots roll made as the person on their yes, or says it didn't.
pub(crate) fn resume_line(who: &str, what: &str, data: &Value) -> String {
    let call = data["tool"].as_str().map_or("that call".to_string(), |t| format!("the {t} call"));
    let said = format!("@{who} approved what you were waiting for: {what}");
    match (data["for"].as_str(), data["approval"].as_str()) {
        (Some(MANAGE), _) => match data["change"]["error"].as_str() {
            Some(e) => format!("{said}, but it didn't happen: {e}"),
            None => format!("{said}, and roll made that change as them"),
        },
        (_, Some(a)) => format!("{said} (approval {a}). Make {call} again now with exactly the same arguments as before and approval {a}"),
        _ => format!("{said}. Make {call} again now with exactly the same arguments as before"),
    }
}

/// Inside a write: once `turn` has ended (and wasn't stopped), its follow-up for every card
/// answered since it last carried on. Called whenever one of its cards resolves.
pub(crate) fn carry_on(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, turn: &str) -> code_sql::Result<Vec<Kept>> {
    let Some(t) = super::turn::turn_on(c, turn)? else { return Ok(vec![]) };
    let ended: bool = c.query_row("SELECT ended_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    if !ended || t.state == "stopped" {
        return Ok(vec![]);
    }
    follow_up(c, code, promised, bot, &t, None)
}

/// Inside a write: one follow-up of `t` for every answered card of it that no follow-up took yet
/// (`data.resumed`): a platform ask roll-access says is `approved` (read again here; `states`, read
/// before the write, is the fallback), a change to bots roll made or couldn't. A no runs nothing
/// (a routine's note says so), and a withdrawn or expired card is never answered. Queued once in
/// its chat with its `bot_inbox` row, carrying what `t` read.
fn follow_up(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, t: &super::turn::TurnRow, states: Option<&HashMap<String, String>>) -> code_sql::Result<Vec<Kept>> {
    let rows: Vec<(String, String, Option<String>, Option<String>)> = c.query(
        "SELECT id, payload, answered_by, answer FROM bot_requests WHERE turn_id = ? AND kind = 'approval' AND state = 'answered' ORDER BY created_at, id",
        [t.id.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mut lines = Vec::new();
    let mut took = Vec::new();
    for (id, payload, by, answer) in rows {
        let p: Value = serde_json::from_str(&payload).unwrap_or_default();
        if !p["data"]["resumed"].is_null() {
            continue;
        }
        let by = by.unwrap_or_else(|| t.principal.clone());
        let what = card_what(p["title"].as_str().unwrap_or("its ask"));
        match p["data"]["for"].as_str() {
            Some(PLATFORM) => {
                let approval = p["data"]["approval"].as_str().unwrap_or_default();
                // A plain read, safe in a write that may run again.
                let fresh = code.platform.get().and_then(|x| x.approval(approval)).and_then(|a| a["state"].as_str().map(str::to_string));
                match fresh.or_else(|| states.and_then(|s| s.get(approval).cloned())).as_deref() {
                    Some("approved") => {}
                    Some("denied") => {
                        declined(c, code, &t.id, &p, &by)?;
                        continue;
                    }
                    _ => continue,
                }
            }
            // A card roll opened itself (a paused routine's): no turn asked, so none carries on.
            Some(MANAGE) if p["data"]["change"].is_object() && p["data"]["by_roll"] != true => {}
            // Where it goes: once roll made it as them (or couldn't), never on a no.
            Some(PLACE) => {
                let answer: Value = answer.as_deref().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_default();
                let who = code.owner_name_of(&by);
                let made = &answer["place"]["made"];
                let thing = made["repo"].as_str().map(|r| format!("the repo {r}")).or_else(|| made["bot"].as_str().map(|b| format!("the bot @{b}")));
                match (thing, answer["place"]["error"].as_str()) {
                    (Some(thing), _) => lines.push(format!("@{who} said yes to {what}, and roll made {thing} as them")),
                    (None, Some(e)) => lines.push(format!("@{who} said yes to {what}, but it couldn't be made: {e}")),
                    _ => continue,
                }
                took.push(id);
                continue;
            }
            _ => continue,
        }
        lines.push(resume_line(&code.owner_name_of(&by), &what, &p["data"]));
        took.push(id);
    }
    let Some(first) = took.first() else { return Ok(vec![]) };
    let Some((kind, person)) = c.query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ? AND open = 1", [t.session.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else {
        return Ok(vec![]);
    };
    if kind != "chat" {
        return Ok(vec![]);
    }
    let key = format!("resume:{first}");
    if c.query_row("SELECT 1 FROM bot_turns WHERE key = ?", [key.as_str()], |_| Ok(())).optional()?.is_some() {
        return Ok(vec![]);
    }
    let (routine, thread, pays, untrusted): (Option<String>, Option<String>, bool, Option<i64>) = c.query_row(
        "SELECT routine, chat_thread, attended = 1 OR pays_attended = 1, untrusted FROM bot_turns WHERE id = ?",
        [t.id.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let then = if lines.len() == 1 { "it" } else { "them" };
    let message = format!("{}.\n\nThen finish what depended on {then} and report.", lines.join(".\n"));
    let ask = ChatAsk {
        bot,
        person: &person,
        // The same asker: their limits, their plan, their gateway budget.
        asked_by: t.asked_by.as_deref(),
        principal: &t.principal,
        // No one waits on it: nothing a waiting person decides (changing bots, taking a goal).
        attended: false,
        direct: false,
        origin: super::turn::CARRY_ON_ORIGIN,
        message: &message,
        model: t.model.clone(),
        key: &key,
        routine: routine.as_deref(),
        carries: Some(&t.id),
    };
    let (next, event) = queue_chat_turn(c, promised, &t.session, false, &ask)?;
    // Paid as the turn it follows was; in the same exchange root (one ask's limits); reporting
    // only where that turn itself did; and holding for good what it held (its grant then gets
    // the untrusted rules and none of the person's own connections, whatever marks expired).
    let root = super::exchanges::chain_of(c, &t.id)?.0;
    c.execute(
        "UPDATE bot_turns SET pays_attended = ?, root_turn = ?, chat_thread = ?, untrusted = CASE WHEN ? = 1 THEN 1 ELSE untrusted END WHERE id = ?",
        params![pays as i64, root, thread, untrusted.unwrap_or(0), next],
    )?;
    for id in &took {
        set_data(c, id, |d| d["resumed"] = json!(next))?;
    }
    Ok(event.into_iter().collect())
}

/// Inside the write that answers a card, or follows a decision made elsewhere: its turn carries
/// on if it has ended ([`carry_on`]). A turn still running is the running agent's to retry: its
/// end looks again ([`parks_on`]).
pub(crate) fn answered(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, card: &super::requests::RequestRow) -> code_sql::Result<Vec<Kept>> {
    match card.turn.as_deref() {
        Some(turn) => carry_on(c, code, promised, bot, turn),
        None => Ok(vec![]),
    }
}

// ── a change to bots, and its follow-up, in one write ──

/// What also goes in a change's own write ([`ride_along`]).
type Also = Arc<dyn Fn(&Conn<'_>) -> code_sql::Result<()> + Send + Sync>;

tokio::task_local! {
    static ALSO: Also;
}

/// Inside the write of a change to bots that a person's yes to a bot's card makes (deleting a bot,
/// its access, leading, a routine's): the card's outcome and its turn's follow-up, in that same
/// write ([`manage_approved`]). Nothing anywhere else.
pub(crate) fn ride_along(c: &Conn<'_>) -> code_sql::Result<()> {
    ALSO.try_with(|f| f(c)).unwrap_or(Ok(()))
}

/// A person's yes to a bot's change to bots (§4.4): the change, through its route, as them, with
/// the card marked made and its turn's follow-up queued in the change's own write. When it can't
/// be made (its bot or routine is gone, their rights changed), the card says why and the
/// follow-up says it didn't happen, and the person gets the error.
pub(crate) async fn manage_approved(code: &Arc<Code>, caller: &Caller, bot: &BotRow, card: &super::requests::RequestRow) -> Result<()> {
    type Out = Mutex<Option<(Vec<Kept>, Promises)>>;
    let out: Arc<Out> = Arc::new(Mutex::new(None));
    let also: Also = {
        let (code, bot, out, id, turn) = (code.clone(), bot.clone(), out.clone(), card.id.clone(), card.turn.clone());
        Arc::new(move |c: &Conn<'_>| {
            let mut p = Promises::default();
            set_data(c, &id, |d| d["change"] = json!({ "made": true }))?;
            let kept = match &turn {
                Some(t) => carry_on(c, &code, &mut p, &bot, t)?,
                None => vec![],
            };
            // The write may run again: the last run's is what committed.
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some((kept, p));
            Ok(())
        })
    };
    let made = ALSO.scope(also, super::manage::approved(code, caller, &card.payload["data"])).await;
    let rode = out.lock().unwrap_or_else(|e| e.into_inner()).take();
    let err = match (made, rode) {
        (Ok(()), Some((kept, mut p))) => {
            super::comments::emit_comments(code, &mut p, kept);
            return Ok(());
        }
        (Err(e), _) => e,
        (Ok(()), None) => Error::Coded(409, "gone", "What this would change is gone: nothing changed.".into()),
    };
    let why = err.to_string();
    code.in_write(|c, p| {
        set_data(c, &card.id, |d| d["change"] = json!({ "error": why }))?;
        match &card.turn {
            Some(t) => carry_on(c, code, p, bot, t),
            None => Ok(vec![]),
        }
    })?;
    super::schedules::refused(code, &card.payload["data"])?;
    Err(err)
}

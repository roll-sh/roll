//! Parked steps (docs/code/bots.md §5.14, "Parked steps", and §5.12, "Parked asks"). A step of a
//! bot's turn that needs its person's yes (a call on roll's platform that asks, a crossing between
//! their own space and an org's, a change to bots) doesn't stop the turn: its card stays open in
//! the chat and in their Needs you, the bot goes on with every step that doesn't depend on it, and
//! the turn ends parked with one report. Their yes wakes the bot: a carry-on queued with its
//! `bot_inbox` row (durable, never the broadcast channel) in the write that answers the card, or in
//! the one that follows a decision made elsewhere.

use super::BotRow;
use super::comments::Kept;
use super::sessions::{ChatAsk, queue_chat_turn};
use crate::Code;
use crate::webhooks::Promises;
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};

/// The turn reason of a turn that ended waiting on its cards.
pub const PARKED: &str = "parked";
/// A card's purpose (`payload.data.for`): an ask from the turn's platform grant (a crossing too).
pub const PLATFORM: &str = "platform";
/// A card's purpose: a change to bots that waits for the person (§4.4).
pub const MANAGE: &str = "manage";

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
            [PLATFORM, MANAGE].contains(&p["data"]["for"].as_str().unwrap_or_default()).then(|| (id, card_what(p["title"].as_str().unwrap_or("its ask"))))
        })
        .collect())
}

/// What a turn's platform asks are at its end, read before the write that ends it: every approval
/// roll-access holds for the turn's grants has its card (one roll-access told roll code of after
/// the turn ended, or never, gets it now), and each card's approval's state (`pending`,
/// `approved`, `used`, `denied`, `expired`).
pub(crate) fn asks_at_end(code: &Code, turn: &str) -> std::collections::HashMap<String, String> {
    let mut states = std::collections::HashMap::new();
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

/// [`parks_on`]: the words of the turn's end when it parks, and the carry-ons it queued.
pub(crate) type Parked = (Option<String>, Vec<Kept>);

/// Inside the write that ends a turn (`done` or `failed`): with cards still open, it parks on them
/// all, "Waiting on @ana: …" (each card marked `parked`); else each platform ask a person said yes
/// to while it ran that it never used (roll-access says `approved`) carries it on now. An attended
/// turn parks only in a chat, where a yes carries the chat on; on a change or an issue its
/// person's next mention does.
pub(crate) fn parks_on(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, turn: &str, states: &std::collections::HashMap<String, String>) -> code_sql::Result<Parked> {
    let Some(t) = super::turn::turn_on(c, turn)? else { return Ok((None, vec![])) };
    let chat: bool = c.query_row("SELECT subject_kind = 'chat' FROM bot_sessions WHERE id = ?", [t.session.as_str()], |r| r.get(0))?;
    if t.attended && !chat {
        return Ok((None, vec![]));
    }
    let cards = open_cards(c, turn)?;
    if !cards.is_empty() {
        for (card, _) in &cards {
            let payload: String = c.query_row("SELECT payload FROM bot_requests WHERE id = ?", [card.as_str()], |r| r.get(0))?;
            let mut p: Value = serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
            p["data"]["parked"] = json!(true);
            c.execute("UPDATE bot_requests SET payload = ? WHERE id = ?", params![p.to_string(), card])?;
        }
        // A chat bound to a Slack or Discord thread hears of it there.
        c.execute(
            "UPDATE bot_turns SET chat_thread = (SELECT id FROM chat_bot_threads WHERE session_id = ? ORDER BY created_at DESC LIMIT 1) WHERE id = ? AND chat_thread IS NULL",
            params![t.session, turn],
        )?;
        let what: Vec<String> = cards.iter().map(|(_, w)| super::turn::first_line(w, 150)).collect();
        return Ok((Some(format!("Waiting on @{}: {}", code.owner_name_of(&t.principal), what.join("; "))), vec![]));
    }
    let mut kept = Vec::new();
    let answered: Vec<(String, String, Option<String>)> =
        c.query("SELECT id, payload, answered_by FROM bot_requests WHERE turn_id = ? AND kind = 'approval' AND state = 'answered'", [turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for (id, payload, by) in answered {
        let p: Value = serde_json::from_str(&payload).unwrap_or_default();
        let approval = p["data"]["approval"].as_str().unwrap_or_default();
        let by = by.as_deref().unwrap_or(&t.principal);
        // Read again here: a yes can land between the read before this write and the write itself
        // (a plain read, safe in a write that may run again); what was read before is the fallback.
        let fresh = code.platform.get().and_then(|p| p.approval(approval)).and_then(|a| a["state"].as_str().map(str::to_string));
        let state = fresh.or_else(|| states.get(approval).cloned());
        match state.as_deref().filter(|_| p["data"]["for"] == PLATFORM) {
            Some("approved") => kept.extend(resume(c, code, promised, bot, &t, &id, &p, by)?),
            Some("denied") => declined(c, code, &t.id, &p, by)?,
            _ => {}
        }
    }
    Ok((None, kept))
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

/// The words a carry-on after a parked card's yes starts with: roll's, not the person's. A
/// platform ask is the bot's to send again: a flow guard's approval is bound to the call's
/// arguments, so it makes the very same call (`tool`). A change to bots roll made as the person on
/// their yes.
pub(crate) fn resume_text(who: &str, what: &str, data: &Value) -> String {
    let call = data["tool"].as_str().map_or("that call".to_string(), |t| format!("the {t} call"));
    match (data["for"].as_str(), data["approval"].as_str()) {
        (Some(MANAGE), _) => format!("@{who} approved what you were waiting for: {what}, and roll made that change as them. Finish what depended on it, then report."),
        (_, Some(a)) => format!(
            "@{who} approved what you were waiting for: {what} (approval {a}). Make {call} again now with exactly the same arguments as before and approval {a}, then finish what depended on it and report."
        ),
        _ => format!("@{who} approved what you were waiting for: {what}. Make {call} again now with exactly the same arguments as before, then finish what depended on it and report."),
    }
}

/// Inside a write: the carry-on of `t`, which ended before its card (`card`, `p` its payload) was
/// approved, queued once (`resume:<card>`) in its chat with its `bot_inbox` row (durable, never
/// the broadcast channel), on `t`'s rights, attendance, routine and thread, carrying what it read.
#[allow(clippy::too_many_arguments)]
fn resume(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, t: &super::turn::TurnRow, card: &str, p: &Value, by: &str) -> code_sql::Result<Vec<Kept>> {
    let key = format!("resume:{card}");
    if c.query_row("SELECT 1 FROM bot_turns WHERE key = ?", [key.as_str()], |_| Ok(())).optional()?.is_some() {
        return Ok(vec![]);
    }
    let Some((kind, person)) = c.query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ? AND open = 1", [t.session.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else {
        return Ok(vec![]);
    };
    if kind != "chat" {
        return Ok(vec![]);
    }
    let routine: Option<String> = c.query_row("SELECT routine FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
    let what = card_what(p["title"].as_str().unwrap_or("its ask"));
    let message = resume_text(&code.owner_name_of(by), &what, &p["data"]);
    let ask = ChatAsk {
        bot,
        person: &person,
        asked_by: None,
        principal: &t.principal,
        // A routine's stays unattended; a chat's goes on as its person's own ask did.
        attended: t.attended,
        direct: false,
        origin: super::turn::CARRY_ON_ORIGIN,
        message: &message,
        model: t.model.clone(),
        key: &key,
        routine: routine.as_deref(),
        carries: Some(&t.id),
    };
    let (next, event) = queue_chat_turn(c, promised, &t.session, false, &ask)?;
    c.execute("UPDATE bot_turns SET chat_thread = (SELECT chat_thread FROM bot_turns WHERE id = ?) WHERE id = ?", params![t.id, next])?;
    Ok(event.into_iter().collect())
}

/// Inside the write that answers a card (a platform ask's, or the one after roll made a change to
/// bots on its yes), or follows a decision made elsewhere: a turn that ended on it (parked, or
/// before a yes it never used) carries on once it's `approved` (a policy that needs two people's
/// yes isn't, after the first); a no runs nothing and the routine's note says so. A turn still
/// running is the running agent's to retry: its end looks again ([`parks_on`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn answered(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, card: &super::requests::RequestRow, state: &str, by: &str) -> code_sql::Result<Vec<Kept>> {
    let Some(t) = card.turn.as_deref().map(|t| super::turn::turn_on(c, t)).transpose()?.flatten() else { return Ok(vec![]) };
    let ended: bool = c.query_row("SELECT ended_at IS NOT NULL FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
    if !ended {
        return Ok(vec![]);
    }
    match state {
        "approved" => resume(c, code, promised, bot, &t, &card.id, &card.payload, by),
        "denied" => {
            declined(c, code, &t.id, &card.payload, by)?;
            Ok(vec![])
        }
        _ => Ok(vec![]),
    }
}

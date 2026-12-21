//! A person's own bot outside their own space (docs/code/bots.md §4.7): in an org it works as
//! its person's assistant, never as a bot of the org. Its handle, face, chats, turns, receipts and
//! threads stay its person's; what it makes there says a bot made it, as "@ana's bot", with
//! nothing to open; and the org's admins see in the org's audit log that it acted (who, what,
//! when), never what it was told.
//!
//! One rule decides where it's masked ([`masked_in`]): a personal bot shown in a space that isn't
//! its person's own, unless its person made it public. Everything that shows a bot in an owner's
//! space asks it.

use super::BotRow;
use crate::Code;
use code_sql::{Conn, OptionalExtension};
use serde_json::{Value, json};

/// Whether `bot` is shown as its person's assistant in `owner_id`'s space: a personal bot outside
/// its person's own space, unless its person made it public (then it's shown as itself, and
/// teammates may ask it: §5.6).
pub(crate) fn masked_in(bot: &BotRow, owner_id: &str) -> bool {
    bot.personal() && bot.owner_id != owner_id && bot.visibility != "public"
}

/// What names a bot's own branches in `owner_id`'s repos (`bot/<this>/…`): its handle, or where it's
/// masked, its id, so a branch says nothing of it that its other records don't.
pub(crate) fn branch_who(bot: &BotRow, owner_id: &str) -> String {
    if masked_in(bot, owner_id) { bot.id.clone() } else { bot.handle.clone() }
}

/// "@ana's bot": a masked bot as anyone reads it.
pub(crate) fn label(code: &Code, bot: &BotRow) -> String {
    format!("@{}'s bot", code.owner_name_of(&bot.owner_id))
}

/// A bot as an author in `owner_id`'s space (`{kind: "bot", bot, handle, owner}`), or masked
/// (`{kind: "bot", bot: "", handle: "", owner: "", via}`: its person's name, nothing to open). With
/// no space known (a mail, an inbox row of another owner's), a personal bot is masked.
pub(crate) fn author(code: &Code, bot: &BotRow, owner_id: Option<&str>) -> Value {
    if masked_in(bot, owner_id.unwrap_or("")) {
        return json!({ "kind": "bot", "bot": "", "handle": "", "owner": "", "via": code.owner_name_of(&bot.owner_id) });
    }
    json!({ "kind": "bot", "bot": bot.id, "handle": bot.handle, "owner": code.owner_name_of(&bot.owner_id) })
}

/// `Change.bot`: the bot that opened a change in repo `repo_id`, as [`author`] shows it there.
pub(crate) fn change_bot(db: &code_sql::Db, bot_id: &str, repo_id: &str) -> code_sql::Result<crate::model::ChangeBot> {
    let Some(b) = super::bot_by_id(db, bot_id)? else { return Ok(crate::model::ChangeBot::default()) };
    let space: Option<String> = db.query_row("SELECT owner_id FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional()?;
    let name: String = db.query_row("SELECT name FROM owners WHERE id = ?", [b.owner_id.as_str()], |r| r.get(0)).optional()?.unwrap_or_default();
    // A repo gone since: as anywhere that isn't its person's own.
    Ok(if masked_in(&b, space.as_deref().unwrap_or("")) {
        crate::model::ChangeBot { handle: None, owner: None, via: Some(name) }
    } else {
        crate::model::ChangeBot { handle: Some(b.handle), owner: Some(name), via: None }
    })
}

/// Inside a write: when `bot` is a personal bot acting in another owner's space (`owner_id`, an
/// org it works in for its person), a row in that owner's audit log: the person (`actor`), what
/// (`action`, `personal_bot.<what>`) and its `detail` (ids and names only, never words).
pub(crate) fn audit_in(c: &Conn<'_>, bot: &BotRow, owner_id: &str, actor: &str, what: &str, detail: &Value) -> code_sql::Result<()> {
    if !masked_in(bot, owner_id) {
        return Ok(());
    }
    super::audit(c, owner_id, Some(&bot.id), actor, &format!("personal_bot.{what}"), detail)
}

/// [`audit_in`] in a write of its own, for a bot (`bot_id`) acting in repo `repo_id`; a failure is
/// logged (the act itself already happened).
pub(crate) fn audit_repo(code: &Code, bot_id: &str, repo_id: &str, actor: Option<&str>, what: &str, detail: Value) {
    let Ok(Some(bot)) = super::bot_by_id(code.db.sql(), bot_id) else { return };
    if !bot.personal() {
        return;
    }
    let owner: Option<String> = code.db.sql().query_row("SELECT owner_id FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional().ok().flatten();
    let Some(owner) = owner.filter(|o| masked_in(&bot, o)) else { return };
    let actor = actor.unwrap_or(&bot.owner_id).to_string();
    let done = code.db.sql().write(|c| audit_in(c, &bot, &owner, &actor, what, &detail));
    if let Err(e) = done {
        tracing::warn!(bot = %bot.id, error = %e, "bots: a personal bot's audit row in an org");
    }
}

//! Other products' cards (docs/code/chatops.md, "Other products' cards"): a product of roll's
//! (roll apps' waiting deploys) posts a card with buttons through one of roll code's installs,
//! and a press comes back to it as the person who pressed.
//!
//! - **The card** is the product's words and buttons ([`ProductCard`]); a button's value is the
//!   product's own, carried as `p:<product>:<value>`.
//! - **A press** arrives like every action (verified, recorded once, handled by a worker). It
//!   counts only from the install's members ([`Install::allows`]), and only once the member's chat
//!   identity is linked to a roll account, by that person: an unlinked member is answered, alone,
//!   with a link that works once ([`LINK_TTL_MS`]) and that they confirm signed in to roll. Nobody
//!   links someone else's identity, so nobody presses as someone else.
//! - **A link is a standing credential**: whoever uses that chat user acts as the account from
//!   then on. So making one takes what making a token does, a session that proved who it is
//!   lately ([`ChatAccounts`]: sudo mode), the account is mailed, it's in the audit log with the
//!   install and the chat user, and an account has one chat user an install until it unlinks it.
//! - **The product** gets the press ([`ProductPress`]: its value, the person's `usr_…`, the install
//!   it came from) through the hook the host set ([`Code::on_product_press`]) and does the rest as
//!   that person. roll code knows nothing of what a button does.

use super::{Handled, Install, Platform, install_by_id};
use crate::{Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use code_chat::card::{Choice, ChoiceStyle, RequestCard, RequestKind};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = r#"
-- A chat user of an install linked to a roll account, by that person.
CREATE TABLE IF NOT EXISTS chat_people (
    id TEXT PRIMARY KEY,
    install_id TEXT NOT NULL,
    -- The platform's user id (Slack U…, a Discord snowflake).
    user_id TEXT NOT NULL,
    -- The roll account (usr_…).
    account TEXT NOT NULL,
    linked_at INTEGER NOT NULL,
    UNIQUE (install_id, user_id)
);
CREATE INDEX IF NOT EXISTS chat_people_account ON chat_people (account);
-- One chat user an install for an account, until it's unlinked.
CREATE UNIQUE INDEX IF NOT EXISTS chat_people_one ON chat_people (install_id, account);
-- A link offered to a chat user: works once, for a few minutes. Only its hash is kept.
CREATE TABLE IF NOT EXISTS chat_link_codes (
    code_hash TEXT PRIMARY KEY,
    install_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    user_name TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
"#;

/// A link offered to a chat user works this long.
pub const LINK_TTL_MS: i64 = 15 * 60_000;
/// The longest value a product's button carries (with `p:<product>:` it stays under every
/// platform's 100 bytes).
pub const MAX_VALUE: usize = 80;

/// One button of a product's card.
#[derive(Clone, Debug)]
pub struct ProductButton {
    pub label: String,
    /// The product's own: letters, digits, `_`, `.` and `-`, at most [`MAX_VALUE`].
    pub value: String,
    /// Styled as dangerous (a rollback).
    pub danger: bool,
    /// The one to press (styled as primary).
    pub primary: bool,
}

/// A product's card: what happened, and what a person can do about it.
#[derive(Clone, Debug)]
pub struct ProductCard {
    /// The product's name in a button's value (`apps`).
    pub product: String,
    pub title: String,
    pub detail: String,
    pub buttons: Vec<ProductButton>,
    /// Decided: who (as the platform names them), and what ("put live"). No buttons then.
    pub decided: Option<(String, String)>,
}

/// A press on a product's card, for the product.
#[derive(Clone, Debug)]
pub struct ProductPress {
    pub product: String,
    /// The pressed button's value, as the product made it.
    pub value: String,
    /// The roll account (`usr_…`) the person who pressed linked their chat identity to.
    pub person: String,
    /// The install the press came from: a card answers only from the one it was posted through.
    pub install: String,
    /// `slack` or `discord`.
    pub platform: &'static str,
    /// The chat user who pressed: the platform's id (Slack `U…`, a Discord snowflake), for the
    /// product's audit trail.
    pub user: String,
    /// The person as the platform shows them in a message (`<@U…>`).
    pub mention: String,
}

/// Why a press did nothing, for the worker: tried again later, or said to the person.
#[derive(Clone, Debug)]
pub struct PressFailure {
    pub transient: bool,
    pub message: String,
}

/// Handles a product's presses; `Ok(Some(text))` is said to the person who pressed, alone.
pub type ProductPresser = Arc<dyn Fn(ProductPress) -> Pin<Box<dyn Future<Output = std::result::Result<Option<String>, PressFailure>> + Send>> + Send + Sync>;

/// roll's accounts, for linking (rolld: roll-accounts' sessions and roll-access's audit log).
/// Unset, nothing links: a link is never made without them.
#[derive(Clone)]
pub struct ChatAccounts {
    /// Whether a session proved who it is lately ([`roll_auth::Sessions::fresh`]), and mail to an
    /// account ([`roll_auth::Sessions::tell`]).
    pub sessions: Arc<dyn roll_auth::Sessions>,
    /// Where a link made or removed is recorded: the audit log, and the person's own security log.
    pub record: Arc<dyn Fn(ChatLinkEvent) + Send + Sync>,
}

/// A chat identity linked to an account, or unlinked from it: for the audit log.
#[derive(Clone, Debug)]
pub struct ChatLinkEvent {
    /// `chat.link` or `chat.unlink`.
    pub action: &'static str,
    /// The roll account (`usr_…`): who did it, and whose link it is.
    pub account: String,
    /// The link (`chl_…`).
    pub link: String,
    pub install: String,
    /// `slack` or `discord`.
    pub platform: &'static str,
    /// The workspace's or server's name.
    pub team: String,
    /// The chat user: the platform's id.
    pub chat_user: String,
    pub ip: Option<std::net::IpAddr>,
    /// Who removed it when it wasn't the person: the admin who cut them off.
    pub by: Option<String>,
}

/// A chat install, for a product binding something to it.
#[derive(Clone, Debug)]
pub struct ChatInstall {
    /// The roll code owner (id) that connected it.
    pub owner: String,
    /// `slack` or `discord`.
    pub platform: &'static str,
    /// The workspace's or server's name.
    pub team: String,
}

fn value_ok(v: &str) -> bool {
    !v.is_empty() && v.len() <= MAX_VALUE && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn name_ok(p: &str) -> bool {
    !p.is_empty() && p.len() <= 12 && p.bytes().all(|b| b.is_ascii_lowercase())
}

/// What a button's value names: the product and its own value.
pub(crate) fn parse(v: &str) -> Option<(&str, &str)> {
    let (product, value) = v.strip_prefix("p:")?.split_once(':')?;
    (name_ok(product) && value_ok(value)).then_some((product, value))
}

fn card(c: &ProductCard) -> RequestCard {
    let kind = match &c.decided {
        Some((by, answer)) => RequestKind::Answered { by: by.clone(), answer: answer.clone() },
        None => RequestKind::Approval {
            choices: c
                .buttons
                .iter()
                .filter(|b| name_ok(&c.product) && value_ok(&b.value))
                .map(|b| Choice {
                    label: b.label.clone(),
                    value: format!("p:{}:{}", c.product, b.value),
                    style: if b.danger {
                        ChoiceStyle::Danger
                    } else if b.primary {
                        ChoiceStyle::Primary
                    } else {
                        ChoiceStyle::Default
                    },
                })
                .collect(),
        },
    };
    RequestCard { title: c.title.clone(), detail: Some(c.detail.clone()).filter(|d| !d.trim().is_empty()), kind }
}

impl Code {
    /// roll's accounts, for linking chat identities (rolld). Set once.
    pub fn set_chat_accounts(&self, accounts: ChatAccounts) {
        let _ = self.chat_accounts.set(accounts);
    }

    /// Where presses on `product`'s cards go (rolld: the product). Set once per product.
    pub fn on_product_press(&self, product: &str, f: ProductPresser) {
        self.product_pressers.write().entry(product.to_string()).or_insert(f);
    }

    /// A chat install: whose it is, where, and its name. `None`: no such install.
    pub fn chat_install(&self, install: &str) -> std::result::Result<Option<ChatInstall>, String> {
        Ok(install_by_id(self, install).map_err(|e| e.to_string())?.map(|i| ChatInstall { owner: i.owner_id, platform: i.platform.as_str(), team: i.team_name }))
    }

    /// Post a product's card to a channel of an install; the message's id.
    pub async fn post_product_card(&self, install: &str, channel: &str, c: &ProductCard) -> std::result::Result<String, PressFailure> {
        self.send_product_card(install, channel, None, c).await
    }

    /// Edit a posted card (decided, or its words changed).
    pub async fn update_product_card(&self, install: &str, channel: &str, message: &str, c: &ProductCard) -> std::result::Result<(), PressFailure> {
        self.send_product_card(install, channel, Some(message), c).await.map(|_| ())
    }

    async fn send_product_card(&self, install: &str, channel: &str, edit: Option<&str>, c: &ProductCard) -> std::result::Result<String, PressFailure> {
        let fail = |message: String| PressFailure { transient: false, message };
        let i = install_by_id(self, install).map_err(|e| PressFailure { transient: true, message: e.to_string() })?.ok_or_else(|| fail(format!("no chat install {install}")))?;
        let rc = card(c);
        match i.platform {
            Platform::Slack => {
                let Some((_, client)) = self.slack() else { return Err(fail("Slack isn't configured on this node".into())) };
                let token = i.token(self).ok_or_else(|| fail("the install's token can't be opened (ROLL_SECRET_KEY)".into()))?;
                let m = code_chat::slack::Message { channel: channel.into(), text: rc.text(), blocks: Some(code_chat::slack::blocks::request(&rc)), thread_ts: None };
                let sent = match edit {
                    Some(ts) => client.update_message(&token, channel, ts, &m).await,
                    None => client.post_message(&token, &m).await,
                };
                sent.map(|p| p.ts).map_err(|e| PressFailure { transient: e.transient(), message: e.to_string() })
            }
            Platform::Discord => {
                let Some((_, client)) = self.discord() else { return Err(fail("Discord isn't configured on this node".into())) };
                // One bot serves every install: only a channel of this install's own server.
                super::access::in_guild(client, &i.team_id, channel).await.map_err(fail)?;
                let payload = code_chat::discord::request(&rc);
                let sent = match edit {
                    Some(id) => client.edit_message(channel, id, &payload).await,
                    None => client.create_message(channel, &payload).await,
                };
                sent.map(|p| p.id).map_err(|e| PressFailure { transient: e.transient(), message: e.to_string() })
            }
        }
    }

    /// Every chat identity `account` linked, unlinked, when an admin (`by`) cuts them off
    /// (docs/permissions.md, "Cutting a person off"; rolld's `chat_links` hook): a chat user still
    /// signed in on a stolen laptop presses nothing as them any more. How many; a second call
    /// unlinks none.
    pub fn end_chat_links(&self, account: &str, by: &str) -> Result<usize> {
        let rows: Vec<(String, String, String)> = self.db.sql().query("SELECT id, install_id, user_id FROM chat_people WHERE account = ?", [account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut n = 0;
        for (id, install, user) in rows {
            if self.db.sql().execute("DELETE FROM chat_people WHERE id = ? AND account = ?", params![id, account])? == 0 {
                continue;
            }
            n += 1;
            if let (Some(accounts), Some(i)) = (self.chat_accounts.get(), install_by_id(self, &install)?) {
                (accounts.record)(ChatLinkEvent { action: "chat.unlink", account: account.to_string(), link: id, install, platform: i.platform.as_str(), team: i.team_name, chat_user: user, ip: None, by: Some(by.to_string()) });
            }
        }
        Ok(n)
    }

    /// The roll account a chat user of an install linked themselves to.
    pub fn chat_person(&self, install: &str, user: &str) -> Result<Option<String>> {
        Ok(self.db.sql().query_row("SELECT account FROM chat_people WHERE install_id = ? AND user_id = ?", params![install, user], |r| r.get(0)).optional()?)
    }

    /// A link for a chat user to tie their identity here to their roll account: works once.
    fn link_url(&self, install: &Install, user: &str, user_name: &str) -> Result<String> {
        let code = super::random_hex(24);
        let (hash, now) = (crate::hash_token(&code), code_sql::now_ms());
        self.db.write(|c| {
            // One live link a chat user; old ones stop working.
            c.execute("DELETE FROM chat_link_codes WHERE expires_at < ? OR (install_id = ? AND user_id = ?)", params![now, install.id, user])?;
            c.execute(
                "INSERT INTO chat_link_codes (code_hash, install_id, user_id, user_name, expires_at) VALUES (?, ?, ?, ?, ?)",
                params![hash, install.id, user, user_name, now + LINK_TTL_MS],
            )?;
            Ok(())
        })?;
        Ok(format!("{}/dashboard/chat-link?code={code}", self.config.web_url.trim_end_matches('/')))
    }
}

/// What an unlinked member is told, alone.
fn link_text(url: &str) -> String {
    format!("roll doesn't know which roll account is yours yet. Link it once, signed in to roll (the link works for 15 minutes), then try again: {url}")
}

/// Who pressed, when they may: the install's member, with a linked account. Else what to tell
/// them instead.
pub(super) fn presser(code: &Code, install: &Install, user: &str, user_name: &str) -> std::result::Result<String, String> {
    if !install.allows(user) {
        return Err("Only people the roll owner allows can do this from here.".into());
    }
    match code.chat_person(&install.id, user) {
        Ok(Some(account)) => Ok(account),
        Ok(None) => Err(code.link_url(install, user, user_name).map(|u| link_text(&u)).unwrap_or_else(|e| format!("roll couldn't make a link for your account: {e}"))),
        Err(e) => Err(format!("roll couldn't look up your account: {e}")),
    }
}

async fn hand_over(code: &Arc<Code>, install: &Install, product: &str, value: &str, person: String, user: &str) -> std::result::Result<Option<String>, PressFailure> {
    let Some(f) = code.product_pressers.read().get(product).cloned() else {
        return Err(PressFailure { transient: true, message: format!("{product} isn't wired on this node") });
    };
    f(ProductPress { product: product.to_string(), value: value.to_string(), person, install: install.id.clone(), platform: install.platform.as_str(), user: user.to_string(), mention: format!("<@{user}>") }).await
}

/// A press on a product's card in Slack.
pub(super) async fn pressed(code: &Arc<Code>, client: &code_chat::slack::Client, token: &str, install: &Install, hit: (&str, &str), user: (&str, &str), channel: &str) -> Handled {
    let ((product, value), (user, user_name)) = (hit, user);
    let say = |text: String| async move {
        let _ = client.post_ephemeral(token, channel, user, &text).await;
    };
    let person = match presser(code, install, user, user_name) {
        Ok(p) => p,
        Err(tell) => {
            say(tell).await;
            return Handled::Done;
        }
    };
    match hand_over(code, install, product, value, person, user).await {
        Ok(None) => Handled::Done,
        Ok(Some(text)) => {
            say(text).await;
            Handled::Done
        }
        Err(f) if f.transient => Handled::Retry(f.message),
        Err(f) => {
            say(f.message.clone()).await;
            Handled::Fail(f.message)
        }
    }
}

/// What Discord is answered at once for a press on a product's card: someone who may not, or who
/// has no linked account yet, is told so (only they see it); else it's recorded for the worker.
pub(super) fn discord_immediate(code: &Code, install: &Install, user: &str, user_name: &str) -> Option<String> {
    presser(code, install, user, user_name).err()
}

/// A press on a product's card in Discord (acknowledged already, so the product edits the card
/// and what it says to the person goes after it: a follow-up through the interaction's token,
/// which only they see).
pub(super) async fn pressed_in_discord(code: &Arc<Code>, install: &Install, hit: (&str, &str), user: &str, token: &str) -> Handled {
    let Ok(Some(person)) = code.chat_person(&install.id, user) else { return Handled::Done };
    if !install.allows(user) {
        return Handled::Done;
    }
    let say = |text: String| async move {
        let Some((config, client)) = code.discord() else { return };
        if let Err(e) = client.follow_up(&config.application_id, token, &text).await {
            tracing::warn!(product = hit.0, error = %e, "chat: a Discord press's answer wasn't sent");
        }
    };
    match hand_over(code, install, hit.0, hit.1, person, user).await {
        Ok(None) => Handled::Done,
        // A refusal changed nothing: whoever pressed is told why.
        Ok(Some(text)) => {
            say(text).await;
            Handled::Done
        }
        Err(f) if f.transient => Handled::Retry(f.message),
        Err(f) => {
            say(f.message.clone()).await;
            Handled::Fail(f.message)
        }
    }
}

// ── linking a chat identity to an account ──

type S = State<Arc<Code>>;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/chat/links", get(links).post(link))
        .route("/v1/code/chat/links/{id}", delete(unlink))
        .route("/v1/code/chat/link-codes/{code}", get(link_code))
}

/// The person a request is: signed in with a session of their own, never a token (a leaked one
/// would tie an attacker's chat user to the account for good). A session's own grant
/// (`GrantKind::Session`: the person's memberships) is the person; any other grant is a token.
fn signed_in(ext: &axum::http::Extensions) -> Result<&roll_auth::SignedIn> {
    let token = roll_auth::Grant::on(ext).is_some_and(|g| g.kind != roll_auth::GrantKind::Session);
    match ext.get::<roll_auth::SignedIn>() {
        Some(u) if !token && !u.session.is_empty() => Ok(u),
        _ => Err(Error::Forbidden("linking a chat identity is a person's own: sign in to roll (a token can't)".into())),
    }
}

fn link_view(id: &str, i: &Install, user: &str, linked_at: i64) -> Value {
    json!({ "id": id, "platform": i.platform.as_str(), "team": i.team_name, "user": user, "linked_at": linked_at })
}

/// What a live code would link: `(install, chat user id, their name there)`.
fn code_target(code: &Code, link_code: &str) -> Result<(Install, String, String)> {
    let gone = || Error::NotFound("this link was used already or is more than 15 minutes old: press the button in chat again for a new one".into());
    let row: Option<(String, String, String)> = code
        .db
        .sql()
        .query_row(
            "SELECT install_id, user_id, user_name FROM chat_link_codes WHERE code_hash = ? AND expires_at > ?",
            params![crate::hash_token(link_code), code_sql::now_ms()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (install, user, name) = row.ok_or_else(gone)?;
    let install = install_by_id(code, &install)?.ok_or_else(gone)?;
    Ok((install, user, name))
}

/// `GET /v1/code/chat/link-codes/{code}`: what the link would tie to the person's account, for
/// them to confirm (a link someone else sent them would tie that someone's chat user to it).
async fn link_code(State(code): S, Path(link_code): Path<String>, ext: axum::http::Extensions) -> Result<Json<Value>> {
    let me = signed_in(&ext)?;
    let (i, user, name) = code_target(&code, &link_code)?;
    // What confirming would be refused for, said before they try: another chat user of theirs here.
    let other = linked_here(&code, &i.id, &me.user)?.filter(|u| *u != user);
    Ok(Json(json!({ "platform": i.platform.as_str(), "team": i.team_name, "user": user, "user_name": name, "linked": other })))
}

/// The chat user of `install` that `account` linked, if any.
fn linked_here(code: &Code, install: &str, account: &str) -> Result<Option<String>> {
    Ok(code.db.sql().query_row("SELECT user_id FROM chat_people WHERE install_id = ? AND account = ?", params![install, account], |r| r.get(0)).optional()?)
}

/// What a link's write found.
enum Linked {
    /// Made: whose the chat user was before, when it was someone else's.
    Yes(Option<String>),
    /// The code was used already.
    Used,
    /// The account has another chat user of this install.
    Other(String),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkBody {
    code: String,
}

/// `POST /v1/code/chat/links {code}`: the code's chat user is the signed-in person from now on
/// (whoever it was linked to before isn't). The code works once. A link is a standing credential
/// (that chat user acts as the account until it's unlinked), so it takes a session that proved
/// who it is lately, as making a token does: 403 `reauth_required` otherwise. One chat user an
/// install for an account: 409 until the other is unlinked. The account is mailed.
async fn link(State(code): S, ext: axum::http::Extensions, crate::api::Body(b): crate::api::Body) -> Result<Response> {
    let me = signed_in(&ext)?.clone();
    let b: LinkBody = serde_json::from_value(b).map_err(|e| Error::Invalid(e.to_string()))?;
    let Some(accounts) = code.chat_accounts.get().cloned() else {
        return Err(Error::Forbidden("linking a chat identity needs roll's accounts, which this deployment doesn't have".into()));
    };
    // Sudo mode (docs/accounts.md): a stolen cookie, or someone at an unlocked browser, can't
    // make a chat user act as the account for good.
    if !accounts.sessions.fresh(&me.user, &me.session).await.map_err(|e| Error::Unavailable(format!("sessions are unavailable: {e}")))? {
        let error = "confirm it's you first (on your account page, or GET /v1/accounts/me/reauth): linking a chat identity needs a sign-in in the last two hours";
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": error, "code": "reauth_required" }))).into_response());
    }
    let (i, user, name) = code_target(&code, &b.code)?;
    let (hash, id, now) = (crate::hash_token(&b.code), new_id("chl"), code_sql::now_ms());
    let linked = code.db.write(|c| {
        // One chat user an install for an account: looked at before the code is taken, so
        // unlinking the other and confirming again works with the same link.
        let other: Option<String> = c.query_row("SELECT user_id FROM chat_people WHERE install_id = ? AND account = ?", params![i.id, me.user], |r| r.get(0)).optional()?;
        if let Some(other) = other.filter(|o| *o != user) {
            return Ok(Linked::Other(other));
        }
        // Taken in the same write: two requests with one code link once.
        if c.execute("DELETE FROM chat_link_codes WHERE code_hash = ? AND expires_at > ?", params![hash, now])? == 0 {
            return Ok(Linked::Used);
        }
        let before: Option<String> = c.query_row("SELECT account FROM chat_people WHERE install_id = ? AND user_id = ?", params![i.id, user], |r| r.get(0)).optional()?;
        c.execute(
            "INSERT INTO chat_people (id, install_id, user_id, account, linked_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (install_id, user_id) DO UPDATE SET id = excluded.id, account = excluded.account, linked_at = excluded.linked_at",
            params![id, i.id, user, me.user, now],
        )?;
        Ok(Linked::Yes(before.filter(|a| *a != me.user)))
    })?;
    let before = match linked {
        Linked::Yes(before) => before,
        Linked::Used => return Err(Error::NotFound("this link was used already: press the button in chat again for a new one".into())),
        Linked::Other(other) => {
            return Err(Error::Conflict(format!("your account already has a chat user in {} ({other}): unlink it first, then confirm this one", i.team_name)));
        }
    };
    // After the write: the audit entry, and mail to the account (and to whoever's it was).
    let ip = ext.get::<roll_auth::ClientIp>().map(|c| c.0);
    (accounts.record)(ChatLinkEvent { action: "chat.link", account: me.user.clone(), link: id.clone(), install: i.id.clone(), platform: i.platform.as_str(), team: i.team_name.clone(), chat_user: user.clone(), ip, by: None });
    let (place, who) = (format!("{} {} \"{}\"", platform_name(&i), if i.platform == Platform::Slack { "workspace" } else { "server" }, mail_name(&i.team_name)), format!("{} ({user})", mail_name(&name)));
    let page = format!("{}/dashboard/chat-link", code.config.web_url.trim_end_matches('/'));
    let text = format!(
        "The chat user {who} in the {place} was linked to your roll account. Buttons that chat user presses on roll's cards there (approving a deploy, rolling one back) now act as you, with what you may do signed in.\n\nIf that wasn't you, unlink it and look at your account's sessions: {page}\n"
    );
    tokio::spawn({
        let (accounts, me, place) = (accounts.clone(), me.user.clone(), place.clone());
        async move {
            if let Err(e) = accounts.sessions.tell(&me, "A chat identity was linked to your roll account", &text).await {
                tracing::warn!(error = %e, "chat: the account wasn't told of its new link");
            }
            if let Some(before) = before {
                let text = format!("The chat user {who} in the {place} was linked to another roll account, so it's no longer linked to yours: buttons it presses don't act as you any more.\n");
                let _ = accounts.sessions.tell(&before, "A chat identity was unlinked from your roll account", &text).await;
            }
        }
    });
    Ok((StatusCode::CREATED, Json(link_view(&id, &i, &user, now))).into_response())
}

/// The platform as it's written.
fn platform_name(i: &Install) -> &'static str {
    match i.platform {
        Platform::Slack => "Slack",
        Platform::Discord => "Discord",
    }
}

/// A name a platform gave, fit for a mail's text: no control characters, at most 80.
fn mail_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// `GET /v1/code/chat/links`: the chat identities the signed-in person linked.
async fn links(State(code): S, ext: axum::http::Extensions) -> Result<Json<Value>> {
    let me = signed_in(&ext)?;
    let rows: Vec<(String, String, String, i64)> =
        code.db.sql().query("SELECT id, install_id, user_id, linked_at FROM chat_people WHERE account = ? ORDER BY linked_at", [me.user.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    let mut out = Vec::new();
    for (id, install, user, at) in rows {
        if let Some(i) = install_by_id(&code, &install)? {
            out.push(link_view(&id, &i, &user, at));
        }
    }
    Ok(Json(json!(out)))
}

/// `DELETE /v1/code/chat/links/{id}`: one of the person's own links; presses from that chat user
/// do nothing again.
async fn unlink(State(code): S, Path(id): Path<String>, ext: axum::http::Extensions) -> Result<StatusCode> {
    let me = signed_in(&ext)?;
    let row: Option<(String, String)> = code.db.sql().query_row("SELECT install_id, user_id FROM chat_people WHERE id = ? AND account = ?", params![id, me.user], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((install, user)) = row else { return Err(Error::NotFound(format!("chat link {id}"))) };
    if code.db.sql().execute("DELETE FROM chat_people WHERE id = ? AND account = ?", params![id, me.user])? == 0 {
        return Err(Error::NotFound(format!("chat link {id}")));
    }
    if let (Some(accounts), Some(i)) = (code.chat_accounts.get(), install_by_id(&code, &install)?) {
        let ip = ext.get::<roll_auth::ClientIp>().map(|c| c.0);
        (accounts.record)(ChatLinkEvent { action: "chat.unlink", account: me.user.clone(), link: id, install, platform: i.platform.as_str(), team: i.team_name, chat_user: user, ip, by: None });
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    #[test]
    fn values_name_a_product_and_fit_every_platform() {
        let c = super::card(&super::ProductCard {
            product: "apps".into(),
            title: "web in production".into(),
            detail: String::new(),
            buttons: vec![super::ProductButton { label: "Approve".into(), value: "crd_0123456789abcdef.approve".into(), danger: false, primary: true }, super::ProductButton { label: "Bad".into(), value: "a:b".into(), danger: false, primary: false }],
            decided: None,
        });
        let code_chat::card::RequestKind::Approval { choices } = c.kind else { panic!("buttons") };
        assert_eq!(choices.len(), 1, "a value that wouldn't come back whole isn't offered");
        assert!(choices[0].value.len() <= 100);
        assert_eq!(super::parse(&choices[0].value), Some(("apps", "crd_0123456789abcdef.approve")));
        assert_eq!(super::parse("x:apr_a:y"), None, "an access approval's isn't a product's");
        assert_eq!(super::parse("p:apps:"), None);
    }
}

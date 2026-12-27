//! roll's access approvals in chat (docs/permissions.md, "Approvals in chat"): a request a scoped
//! token may only `ask` for is posted to the Slack or Discord channel the operator chose, as a card with
//! Approve and Deny, and edited when it's decided. A press arrives like every Slack action
//! (verified, recorded once, handled by a worker), and goes to roll's access service through the
//! hook rolld sets ([`Code::on_access_decision`]), which decides it only from the install approvals
//! go to and only for the approvers roll's operator named (not the install's member list, which
//! the roll code owner manages).

use super::{Install, install_by_id};
use crate::Code;
use code_chat::card::{Choice, ChoiceStyle, RequestCard, RequestKind};
use code_chat::slack::Client;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// A press on an approval card, for roll's access service to decide.
#[derive(Clone, Debug)]
pub struct AccessDecision {
    pub approval: String,
    pub approve: bool,
    /// Who pressed it: `slack:<user id>`.
    pub by: String,
    /// The install the card was pressed in.
    pub install: String,
}

/// Decides an approval; `Err` is what the person who pressed is told.
pub type AccessDecider = Arc<dyn Fn(AccessDecision) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// An approval as a chat card.
#[derive(Clone, Debug)]
pub struct AccessCard {
    /// `apr_…`
    pub approval: String,
    /// "ci wants to delete postgres prj_x".
    pub title: String,
    /// What would run: the route, the tool, the arguments (redacted).
    pub detail: String,
    /// Delete or deploy: Approve is styled as dangerous.
    pub destructive: bool,
    /// It can't show all of what would run: no Approve on it, only Deny and the link in `detail`.
    pub partial: bool,
    /// Decided: who, and what ("approved", "denied", "expired").
    pub decided: Option<(String, String)>,
}

/// A button's value: `x:<approval>:<y|n>` (≤ 100 bytes, every platform's limit).
fn value(approval: &str, approve: bool) -> String {
    format!("x:{approval}:{}", if approve { "y" } else { "n" })
}

/// What a button's value names: the approval and whether it approves.
pub(crate) fn parse(v: &str) -> Option<(&str, bool)> {
    let (approval, pick) = v.strip_prefix("x:")?.rsplit_once(':')?;
    let approve = match pick {
        "y" => true,
        "n" => false,
        _ => return None,
    };
    approval.starts_with("apr_").then_some((approval, approve))
}

fn card(c: &AccessCard) -> RequestCard {
    let deny = Choice { label: "Deny".into(), value: value(&c.approval, false), style: ChoiceStyle::Default };
    let mut card = RequestCard { title: c.title.clone(), detail: Some(c.detail.clone()), kind: RequestKind::Approval { choices: vec![deny] } };
    if let Some((by, answer)) = &c.decided {
        card.kind = RequestKind::Answered { by: by.clone(), answer: answer.clone() };
    } else if !c.partial
        && card.is_whole()
        && let RequestKind::Approval { choices } = &mut card.kind
    {
        choices.insert(0, Choice { label: "Approve".into(), value: value(&c.approval, true), style: if c.destructive { ChoiceStyle::Danger } else { ChoiceStyle::Primary } });
    }
    card
}

fn message(channel: &str, c: &AccessCard) -> code_chat::slack::Message {
    let rc = card(c);
    code_chat::slack::Message { channel: channel.into(), text: rc.text(), blocks: Some(code_chat::slack::blocks::request(&rc)), thread_ts: None }
}

impl Code {
    /// Where presses on approval cards go (rolld: roll's access service). Set once.
    pub fn on_access_decision(&self, f: AccessDecider) {
        let _ = self.access_decider.set(f);
    }

    fn install(&self, install: &str) -> Result<Install, String> {
        install_by_id(self, install).map_err(|e| e.to_string())?.ok_or_else(|| format!("no chat install {install}"))
    }

    fn slack_token(&self, i: &Install) -> Result<(&Client, String), String> {
        let Some((_, client)) = self.slack() else { return Err("Slack isn't configured on this node".into()) };
        let token = i.token(self).ok_or("the install's token can't be opened (ROLL_SECRET_KEY)")?;
        Ok((client, token))
    }

    fn discord_client(&self) -> Result<&code_chat::discord::Client, String> {
        self.discord().map(|(_, c)| c).ok_or_else(|| "Discord isn't configured on this node".into())
    }

    /// roll's Discord bot, for a channel of `install`'s own server only: one bot serves every
    /// install, so a channel id from a tenant would otherwise reach any server the bot is in.
    async fn discord_for(&self, install: &Install, channel: &str) -> Result<&code_chat::discord::Client, String> {
        let client = self.discord_client()?;
        in_guild(client, &install.team_id, channel).await?;
        Ok(client)
    }

    /// Post an approval card to a Slack channel or Discord channel; its message id.
    pub async fn post_access_card(&self, install: &str, channel: &str, c: &AccessCard) -> Result<String, String> {
        let i = self.install(install)?;
        match i.platform {
            super::Platform::Slack => {
                let (client, token) = self.slack_token(&i)?;
                client.post_message(&token, &message(channel, c)).await.map(|p| p.ts).map_err(|e| e.to_string())
            }
            super::Platform::Discord => {
                let payload = code_chat::discord::request(&card(c));
                self.discord_for(&i, channel).await?.create_message(channel, &payload).await.map(|p| p.id).map_err(|e| e.to_string())
            }
        }
    }

    /// The roll code owner (id) and platform of chat install `install`: whose it is to post
    /// through on someone's behalf (roll secrets' notifications go only through a person's own).
    pub fn chat_install_owner(&self, install: &str) -> Result<Option<(String, &'static str)>, String> {
        Ok(install_by_id(self, install).map_err(|e| e.to_string())?.map(|i| (i.owner_id, i.platform.as_str())))
    }

    /// Post a plain message to a channel: where approvals go (the daily list of tokens about to
    /// expire), or a person's notification (roll secrets' events).
    pub async fn post_access_notice(&self, install: &str, channel: &str, text: &str) -> Result<(), String> {
        let i = self.install(install)?;
        match i.platform {
            super::Platform::Slack => {
                let (client, token) = self.slack_token(&i)?;
                // Plain text, never markup: `<!channel>` or `<url|label>` in a name stay text.
                let m = code_chat::slack::Message { channel: channel.into(), text: code_chat::slack::escape(text), blocks: None, thread_ts: None };
                client.post_message(&token, &m).await.map(|_| ()).map_err(|e| e.to_string())
            }
            super::Platform::Discord => {
                let payload = serde_json::json!({ "content": text, "allowed_mentions": { "parse": [] } });
                self.discord_for(&i, channel).await?.create_message(channel, &payload).await.map(|_| ()).map_err(|e| e.to_string())
            }
        }
    }

    /// Edit a posted approval card (decided, used or expired).
    pub async fn update_access_card(&self, install: &str, channel: &str, ts: &str, c: &AccessCard) -> Result<(), String> {
        let i = self.install(install)?;
        match i.platform {
            super::Platform::Slack => {
                let (client, token) = self.slack_token(&i)?;
                client.update_message(&token, channel, ts, &message(channel, c)).await.map(|_| ()).map_err(|e| e.to_string())
            }
            super::Platform::Discord => {
                let payload = code_chat::discord::request(&card(c));
                self.discord_for(&i, channel).await?.edit_message(channel, ts, &payload).await.map(|_| ()).map_err(|e| e.to_string())
            }
        }
    }
}

/// Refuses `channel` unless it's a channel of `guild` (a DM has none, so it's refused too).
pub(super) async fn in_guild(client: &code_chat::discord::Client, guild: &str, channel: &str) -> Result<(), String> {
    match client.channel_guild(channel).await.map_err(|e| e.to_string())? {
        Some(g) if !guild.is_empty() && g == guild => Ok(()),
        _ => Err(format!("Discord channel {channel} isn't in this install's server")),
    }
}

/// A press on an approval card in Discord (the interaction is acknowledged already; the card is
/// edited once the decision is recorded). A refusal is told to whoever pressed, as a follow-up
/// only they see (an approval that takes a fresh second factor: the dashboard's link).
pub(super) async fn pressed_in_discord(code: &Arc<Code>, install: &Install, approval: &str, approve: bool, user: &str, token: &str) -> super::Handled {
    let Some(decide) = code.access_decider.get() else { return super::Handled::Retry("approvals aren't wired on this node".into()) };
    let d = AccessDecision { approval: approval.to_string(), approve, by: format!("discord:{user}"), install: install.id.clone() };
    if let Err(e) = decide(d).await {
        tracing::info!(approval, error = %e, "a Discord press decided nothing");
        if let Some((config, client)) = code.discord()
            && let Err(e) = client.follow_up(&config.application_id, token, &e).await
        {
            tracing::warn!(approval, error = %e, "chat: a Discord press's answer wasn't sent");
        }
    }
    super::Handled::Done
}

/// A press on an approval card: which approval, which button, who, where.
pub(super) struct Press<'a> {
    pub approval: &'a str,
    pub approve: bool,
    pub user: &'a str,
    pub channel: &'a str,
}

/// A press on an approval card in Slack.
pub(super) async fn pressed(code: &Arc<Code>, client: &Client, token: &str, install: &Install, p: Press<'_>) -> super::Handled {
    let Press { approval, approve, user, channel } = p;
    let say = |text: String| async move {
        let _ = client.post_ephemeral(token, channel, user, &text).await;
    };
    let Some(decide) = code.access_decider.get() else { return super::Handled::Retry("approvals aren't wired on this node".into()) };
    let d = AccessDecision { approval: approval.to_string(), approve, by: format!("slack:{user}"), install: install.id.clone() };
    if let Err(e) = decide(d).await {
        say(e).await;
    }
    // The card itself is edited by roll's access service once the decision is recorded.
    super::Handled::Done
}

#[cfg(test)]
mod tests {
    #[test]
    fn values_round_trip_and_fit() {
        let v = super::value("apr_abcdefghijklmnop", true);
        assert!(v.len() <= 100);
        assert_eq!(super::parse(&v), Some(("apr_abcdefghijklmnop", true)));
        assert_eq!(super::parse("x:apr_a:n"), Some(("apr_a", false)));
        assert_eq!(super::parse("r:card:d0"), None);
        assert_eq!(super::parse("x:notanapproval:y"), None);
    }
}

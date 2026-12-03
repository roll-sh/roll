//! Mail: SES v2 in the cloud, a directory of JSON files for local development and tests.
//! Nothing here logs a mail's body (it carries codes and invite links).

use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MailConfig {
    /// No mail: email sign-in is off, and invites return their link only.
    Off,
    /// Every mail as `<dir>/<ms>-<id>.json` (`ROLL_ACCOUNTS_OUTBOX`).
    Outbox(PathBuf),
    /// SES v2 from this address (`ROLL_ACCOUNTS_MAIL_FROM`), with the SDK's default credentials.
    Ses { from: String },
}

/// A mail to send. `Debug` shows only the recipient.
#[derive(Clone, Serialize)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub text: String,
    /// The same mail as HTML ([`page`]), for the ones with a button to press; mail programs that
    /// show no HTML show `text`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

/// What a mail with one thing to do says.
pub(crate) struct Page<'a> {
    /// The dashboard (`https://roll.sh`): the logo is its `/brand/horizon-dark.png`.
    pub web: &'a str,
    pub heading: &'a str,
    pub lead: &'a str,
    /// The button: its words and where it goes.
    pub button: (&'a str, &'a str),
    /// A code to type instead, and the line that says where.
    pub code: Option<(&'a str, &'a str)>,
    pub foot: &'a str,
}

/// A mail as HTML: roll's logo (the Horizon mark and the name, as the dashboard's header has
/// them), a heading, one button, a code if there is one. Tables and inline styles only, which is
/// what mail programs keep. The mark is a PNG the dashboard serves, exported from the brand's own
/// geometry (`pnpm --filter @roll/brand export`); a mail program that holds images back still
/// shows the name. Every value is escaped.
pub(crate) fn page(p: &Page<'_>) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let font = "font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif";
    let code = p.code.map_or(String::new(), |(code, line)| {
        format!(
            "<tr><td style=\"font-size:14px;line-height:1.6;color:#525252;padding-bottom:8px\">{}</td></tr>\
             <tr><td style=\"font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:28px;font-weight:600;letter-spacing:0.3em;color:#0a0a0a;padding-bottom:28px\">{}</td></tr>",
            esc(line),
            esc(code)
        )
    });
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"color-scheme\" content=\"light\"></head>\
         <body style=\"margin:0;padding:0;background:#ffffff\">\
         <table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" style=\"background:#ffffff\"><tr><td align=\"center\" style=\"padding:44px 20px\">\
         <table role=\"presentation\" width=\"440\" cellpadding=\"0\" cellspacing=\"0\" style=\"width:100%;max-width:440px;{font};color:#0a0a0a;text-align:left\">\
         <tr><td style=\"padding-bottom:30px\"><table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\"><tr>\
         <td style=\"vertical-align:middle;padding-right:8px\"><img src=\"{web}/brand/horizon-dark.png\" width=\"30\" height=\"30\" alt=\"\" style=\"display:block;border:0\"></td>\
         <td style=\"vertical-align:middle;{font};font-size:20px;font-weight:600;letter-spacing:-0.045em;color:#0a0a0a\">roll</td>\
         </tr></table></td></tr>\
         <tr><td style=\"font-size:22px;font-weight:600;letter-spacing:-0.04em;line-height:1.25;padding-bottom:10px\">{heading}</td></tr>\
         <tr><td style=\"font-size:14px;line-height:1.6;color:#525252;padding-bottom:24px\">{lead}</td></tr>\
         <tr><td style=\"padding-bottom:28px\"><a href=\"{url}\" style=\"display:inline-block;background:#0a0a0a;color:#ffffff;text-decoration:none;font-size:14px;font-weight:500;line-height:1;padding:13px 22px;border-radius:8px\">{label}</a></td></tr>\
         {code}\
         <tr><td style=\"border-top:1px solid #eaeaea;padding-top:16px;font-size:12px;line-height:1.6;color:#8f8f8f\">{foot}</td></tr>\
         </table></td></tr></table></body></html>",
        web = esc(p.web),
        heading = esc(p.heading),
        lead = esc(p.lead),
        url = esc(p.button.1),
        label = esc(p.button.0),
        foot = esc(p.foot),
    )
}

impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail").field("to", &self.to).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub enum Mailer {
    Off,
    Outbox(PathBuf),
    Ses { client: aws_sdk_sesv2::Client, from: String },
}

impl Mailer {
    pub async fn new(config: &MailConfig) -> anyhow::Result<Mailer> {
        Ok(match config {
            MailConfig::Off => Mailer::Off,
            MailConfig::Outbox(dir) => {
                std::fs::create_dir_all(dir)?;
                tracing::warn!(dir = %dir.display(), "accounts: mail goes to a local outbox (ROLL_ACCOUNTS_OUTBOX), not to anyone");
                Mailer::Outbox(dir.clone())
            }
            MailConfig::Ses { from } => {
                let aws = aws_config::defaults(aws_config::BehaviorVersion::latest()).load().await;
                Mailer::Ses { client: aws_sdk_sesv2::Client::new(&aws), from: from.clone() }
            }
        })
    }

    pub fn on(&self) -> bool {
        !matches!(self, Mailer::Off)
    }

    pub async fn send(&self, mail: &Mail) -> anyhow::Result<()> {
        self.send_with(mail, &[]).await
    }

    /// `mail` with headers of its own besides the ones every mail has (`List-Unsubscribe`): an
    /// outbox file has them as `headers`.
    pub async fn send_with(&self, mail: &Mail, headers: &[(&str, &str)]) -> anyhow::Result<()> {
        // A header is one line: a name of letters, digits and `-`, a value with no line break.
        for (name, value) in headers {
            anyhow::ensure!(!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "a mail header's name is letters, digits and -");
            anyhow::ensure!(!value.chars().any(char::is_control), "a mail header's value is one line");
        }
        match self {
            Mailer::Off => Ok(()),
            Mailer::Outbox(dir) => {
                #[derive(Serialize)]
                struct Out<'a> {
                    #[serde(flatten)]
                    mail: &'a Mail,
                    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
                    headers: std::collections::BTreeMap<&'a str, &'a str>,
                }
                let name = format!("{}-{}.json", code_sql::now_ms(), crate::new_id("mail"));
                let tmp = dir.join(format!(".{name}"));
                tokio::fs::write(&tmp, serde_json::to_vec(&Out { mail, headers: headers.iter().copied().collect() })?).await?;
                tokio::fs::rename(&tmp, dir.join(name)).await?;
                Ok(())
            }
            Mailer::Ses { client, from } => {
                use aws_sdk_sesv2::types::{Body, Content, Destination, EmailContent, Message, MessageHeader};
                let content = |s: &str| Content::builder().data(s).charset("UTF-8").build();
                let mut body = Body::builder().text(content(&mail.text)?);
                if let Some(html) = &mail.html {
                    body = body.html(content(html)?);
                }
                let mut message = Message::builder().subject(content(&mail.subject)?).body(body.build());
                for (name, value) in headers {
                    message = message.headers(MessageHeader::builder().name(*name).value(*value).build()?);
                }
                let message = message.build();
                client
                    .send_email()
                    .from_email_address(from)
                    .destination(Destination::builder().to_addresses(&mail.to).build())
                    .content(EmailContent::builder().simple(message).build())
                    .send()
                    .await
                    .map_err(|e| anyhow::anyhow!("SES: {}", aws_sdk_sesv2::error::DisplayErrorContext(&e)))?;
                Ok(())
            }
        }
    }
}

impl crate::Accounts {
    /// Send `mail` off the request: the answer doesn't wait for (or reveal) it. The log says
    /// `what` went out, never the address or the body.
    pub(crate) fn send_later(self: &std::sync::Arc<Self>, mail: Mail, what: &'static str) {
        let accounts = self.clone();
        tokio::spawn(async move {
            match accounts.mailer.send(&mail).await {
                Ok(()) => tracing::info!(what, "accounts: mail sent"),
                Err(e) => tracing::warn!(what, error = %e, "accounts: mail failed"),
            }
        });
    }

    pub(crate) fn mail_on(&self) -> bool {
        self.mailer.on()
    }

    /// Whether mail goes out at all (another product offering email: roll apps' notifications).
    pub fn mail_available(&self) -> bool {
        self.mailer.on()
    }

    /// Mail to `user`'s own address, awaited so the caller can retry (roll apps' notifications to
    /// a project's owner). Never to an address a caller names: another product can only reach a
    /// person through their account, so no tenant can make roll mail a stranger.
    pub async fn mail_user(&self, user: &str, subject: &str, text: &str) -> anyhow::Result<()> {
        self.mail_user_with(user, subject, text, &[]).await
    }

    /// [`Accounts::mail_user`] with headers of the product's own (roll apps' `List-Unsubscribe`
    /// and `List-Unsubscribe-Post`, RFC 8058).
    pub async fn mail_user_with(&self, user: &str, subject: &str, text: &str, headers: &[(&str, &str)]) -> anyhow::Result<()> {
        anyhow::ensure!(self.mailer.on(), "email isn't set up");
        let u = self.user(user).map_err(|e| anyhow::anyhow!("{e}"))?;
        anyhow::ensure!(!u.disabled, "the account is disabled");
        anyhow::ensure!(!u.email.is_empty(), "the account has no email address");
        // One line, as a header must be (a service's or a domain's name is in it).
        let subject: String = subject.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
        self.mailer.send_with(&Mail { html: None, to: u.email, subject, text: text.to_string() }, headers).await
    }
}

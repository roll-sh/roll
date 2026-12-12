//! `roll accounts …`: roll's own accounts (docs/accounts.md). The operator's token (or an admin's
//! login) invites people; each signs in with the address they were invited at.

use crate::Api;
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Accounts {
    /// Invite someone by email (the first person, on a new roll). They sign in at the dashboard
    /// with that address: by a link and a code roll mails them, or GitHub or Google.
    ///   roll accounts invite ada@example.com
    ///   roll accounts invite me@example.com --admin --handle meszmate   (become the person who
    ///   holds the owner the operator's token made)
    Invite {
        email: String,
        /// Make them an admin: they act as the operator when signed in.
        #[arg(long)]
        admin: bool,
        /// Their handle. When it names a person's roll code owner that no account holds (one the
        /// operator's token made), their account holds that owner and all it has, instead of a new one.
        #[arg(long)]
        handle: Option<String>,
        /// Print the invite's link too. It holds a one-time token: hand it to them privately (the
        /// way, when rolld has no mail set up).
        #[arg(long)]
        link: bool,
    },
}

pub async fn run(api: &Api, as_json: bool, cmd: Accounts) -> anyhow::Result<()> {
    match cmd {
        Accounts::Invite { email, admin, handle, link } => {
            let mut invite = api.post("/v1/accounts/invites", json!({ "email": email, "admin": admin, "handle": handle })).await?;
            // Whether roll mailed it (mail is on): a public read.
            let mailed = api.get("/v1/accounts").await.ok().and_then(|i| i["providers"]["email"].as_bool());
            // The token is the link's: never printed unless asked for, and then only in the link.
            let url = invite.as_object_mut().and_then(|o| {
                o.remove("token");
                o.remove("url")
            });
            let url = url.as_ref().and_then(Value::as_str).unwrap_or_default();
            let signin = url.split_once("/signin").map_or(String::new(), |(web, _)| format!("{web}/signin"));
            if as_json {
                if link {
                    invite["url"] = url.into();
                }
                invite["mailed"] = mailed.into();
                println!("{invite}");
                return Ok(());
            }
            let who = invite["email"].as_str().unwrap_or(&email);
            println!("Invited {who}{}.", if admin { " as an admin" } else { "" });
            if let Some(h) = invite["handle"].as_str() {
                if invite["claims"].as_bool() == Some(true) {
                    println!("Their account will claim the roll code owner {h}: everything it holds (repos, machines, projects, tokens) becomes theirs when they sign in.");
                } else {
                    println!("Their handle will be {h} (a new roll code owner).");
                }
            }
            match mailed {
                Some(true) => println!("They have a mail with a link. Or they sign in at {signin} with that address."),
                _ if link => println!("rolld sends no mail: hand them the link below privately. Or they sign in at {signin} with GitHub or Google at that address."),
                _ => println!("rolld sends no mail: `--link` prints the invite's link to hand them. Or they sign in at {signin} with GitHub or Google at that address."),
            }
            if link {
                println!("{url}");
            }
            Ok(())
        }
    }
}

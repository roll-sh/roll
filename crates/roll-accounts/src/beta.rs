//! The beta (docs/accounts.md, "The beta"): while `beta` is on in the domain policy
//! (`domains.rs`), anyone can ask to join roll by signing in, and an admin lets them in.
//!
//! - Someone new proves their address as any sign-in does (a mail's link or code, GitHub,
//!   Google). With no account, no invite and no open domain, they go on the list instead of in:
//!   the answer is `beta_requested`, and they're mailed once that they're on it.
//! - An admin lets them in or declines on People. Let in, they're mailed, and their next sign-in
//!   makes their account, however late it is. Declined, nothing is mailed and they still read
//!   that they're on the list.
//! - Admins hear of new names at most once a day, never once per person.
//! - A row goes with the account it becomes, when an admin removes it, or a year after it was made.

use crate::{Accounts, DAY, Error, Mail, Result, mail};
use code_sql::{Conn, OptionalExtension, params};
use serde::Serialize;

/// How long someone stays on the list without an account.
const KEPT_MS: i64 = 365 * DAY;

/// Someone who asked to join the beta.
#[derive(Clone, Debug, Serialize)]
pub struct BetaRequest {
    pub id: String,
    pub email: String,
    /// What GitHub or Google calls them; none when they came by email.
    pub name: Option<String>,
    /// Their GitHub login, when they came by GitHub.
    pub login: Option<String>,
    /// How they proved the address: `email`, `github` or `google`.
    pub via: String,
    pub asked_at: i64,
    /// `waiting`, `approved` (they haven't signed in since) or `declined`.
    pub state: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<i64>,
}

const COLUMNS: &str = "id, email, name, login, via, asked_at, state, decided_by, decided_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<BetaRequest> {
    Ok(BetaRequest {
        id: r.get(0)?,
        email: r.get(1)?,
        name: r.get(2)?,
        login: r.get(3)?,
        via: r.get(4)?,
        asked_at: r.get(5)?,
        state: r.get(6)?,
        decided_by: r.get(7)?,
        decided_at: r.get(8)?,
    })
}

/// The answer to someone on the list: what a waiting and a declined person both read.
fn on_the_list() -> Error {
    Error::Forbidden("roll is in beta and you're on the list: we'll email you when you can come in".into(), "beta_requested")
}

/// `email` has an account now: it leaves the list, in the write that made the account.
pub(crate) fn joined(c: &Conn<'_>, email: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM beta_requests WHERE email = ?", [email]).map(|_| ())
}

impl Accounts {
    /// Whether an admin let `email` in and it has no account yet.
    pub(crate) fn beta_approved(&self, email: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT 1 FROM beta_requests WHERE email = ? AND state = 'approved'", [email], |_| Ok(())).optional())?.is_some())
    }

    /// `email` proved itself and nothing else lets it in: its new account when an admin let it in,
    /// or a place on the list (`Err` `beta_requested`). `identity`: the provider's, linked to the
    /// account. The caller read that the beta is on.
    pub(crate) fn beta_join(&self, email: &str, name: Option<&str>, identity: Option<(&str, &str, &str)>) -> Result<String> {
        let login = identity.filter(|(p, ..)| *p == "github").map(|(_, _, l)| l);
        if self.beta_approved(email)? {
            return self.provision_user(email, name, identity, "beta", login);
        }
        let via = identity.map_or("email", |(p, ..)| p);
        let name: Option<String> = name.map(|n| n.chars().filter(|c| !c.is_control()).take(100).collect::<String>().trim().to_string()).filter(|n| !n.is_empty());
        let id = crate::new_id("bta");
        let now = self.db.now_ms()?;
        let new = self.db.write(|c| {
            c.execute(
                "INSERT INTO beta_requests (id, email, name, login, via, asked_at, state) VALUES (?, ?, ?, ?, ?, ?, 'waiting') ON CONFLICT (email) DO NOTHING",
                params![id, email, name, login, via, now],
            )
        })? > 0;
        if new {
            tracing::info!(request = %id, via, "accounts: someone asked to join the beta");
            self.mail_on_the_list(email);
            if let Err(e) = self.mail_beta_waiting() {
                tracing::warn!(error = %e, "accounts: telling admins about the beta list failed");
            }
        }
        Err(on_the_list())
    }

    /// The list: waiting first (oldest first, their turn), then those let in who haven't signed in,
    /// then the declined. At most 500 of them.
    pub fn beta_requests(&self) -> Result<Vec<BetaRequest>> {
        Ok(self.db.read(|c| {
            c.query(
                &format!("SELECT {COLUMNS} FROM beta_requests WHERE email NOT IN (SELECT email FROM users) ORDER BY CASE state WHEN 'waiting' THEN 0 WHEN 'approved' THEN 1 ELSE 2 END, asked_at, id LIMIT 500"),
                (),
                row,
            )
        })?)
    }

    fn beta_request(&self, id: &str) -> Result<BetaRequest> {
        self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM beta_requests WHERE id = ?"), [id], row).optional())?.ok_or_else(|| Error::NotFound(format!("no beta request {id}")))
    }

    /// Admin `by` lets request `id` in (mailed, once) or declines it (not mailed). A declined one
    /// can still be let in; one let in can still be declined until its person signs in.
    pub fn decide_beta(&self, id: &str, approve: bool, by: &str) -> Result<BetaRequest> {
        let state = if approve { "approved" } else { "declined" };
        let now = self.db.now_ms()?;
        let changed = self.db.write(|c| c.execute("UPDATE beta_requests SET state = ?, decided_by = ?, decided_at = ? WHERE id = ? AND state <> ?", params![state, by, now, id, state]))? > 0;
        let req = self.beta_request(id)?;
        if changed && approve {
            self.mail_let_in(&req.email);
        }
        Ok(req)
    }

    /// Names a year old go: rolld calls this now and then (the privacy policy says a year). Blocking.
    pub fn prune_beta(&self) {
        let pruned = self.db.now_ms().and_then(|now| {
            let old = now - KEPT_MS;
            match self.db.read(|c| c.query_row("SELECT 1 FROM beta_requests WHERE asked_at <= ? LIMIT 1", [old], |_| Ok(())).optional())? {
                Some(()) => self.db.write(|c| c.execute("DELETE FROM beta_requests WHERE asked_at <= ?", [old])),
                None => Ok(0),
            }
        });
        if let Err(e) = pruned {
            tracing::warn!(error = %e, "accounts: clearing year-old beta requests failed");
        }
    }

    /// Forget request `id`: its person can ask again as if they never had.
    pub fn forget_beta(&self, id: &str) -> Result<()> {
        match self.db.write(|c| c.execute("DELETE FROM beta_requests WHERE id = ?", [id]))? {
            0 => Err(Error::NotFound(format!("no beta request {id}"))),
            _ => Ok(()),
        }
    }

    fn mail_on_the_list(&self, to: &str) {
        let lead = "roll is in beta, and we let people in a few at a time. We'll email you when it's your turn.";
        let foot = format!("You get this mail once, because {to} asked to join roll. If that wasn't you, ignore it: nothing was made for you.");
        let html = mail::page(&mail::Page { web: &self.config.web_url, heading: "You're on the list", lead, button: None, code: None, foot: &foot });
        self.send_later(Mail { to: to.into(), subject: "You're on the list for roll".into(), text: format!("You're on the list.\n\n{lead}\n\n{foot}\n"), html: Some(html) }, "beta: on the list");
    }

    fn mail_let_in(&self, to: &str) {
        let url = format!("{}/signin", self.config.web_url);
        let lead = "Your place in the beta is ready. Sign in and your account is made. Setting it up with an AI agent? Ask it again.";
        let foot = format!("Sign in with {to}: by a link we mail you, or with Google or GitHub if they know that address. Your place is kept for you.");
        let html = mail::page(&mail::Page { web: &self.config.web_url, heading: "You're in", lead, button: Some(("Sign in to roll", &url)), code: None, foot: &foot });
        self.send_later(Mail { to: to.into(), subject: "You're in: welcome to roll".into(), text: format!("You're in.\n\n{lead}\n\n{url}\n\n{foot}\n"), html: Some(html) }, "beta: let in");
    }

    /// Tell the admins people are waiting: with the first new name in a day, and not again that day.
    fn mail_beta_waiting(&self) -> Result<()> {
        if !self.mail_on() || !self.attempt("beta-digest", 1, DAY)? {
            return Ok(());
        }
        let (waiting, admins) = self.db.read(|c| {
            Ok::<_, code_sql::Error>((
                c.query_row("SELECT COUNT(*) FROM beta_requests WHERE state = 'waiting'", (), |r| r.get::<_, i64>(0))?,
                c.query("SELECT email FROM users WHERE admin = 1 AND disabled = 0 AND deleted_at IS NULL ORDER BY created_at LIMIT 50", (), |r| r.get::<_, String>(0))?,
            ))
        })?;
        let heading = if waiting == 1 { "1 person is waiting to join roll".to_string() } else { format!("{waiting} people are waiting to join roll") };
        let url = format!("{}/dashboard/people", self.config.web_url);
        let lead = "Let them in or decline on the People page.";
        let foot = "Every roll admin gets this, at most once a day while people ask to join.";
        for to in admins {
            let html = mail::page(&mail::Page { web: &self.config.web_url, heading: &heading, lead, button: Some(("See who's waiting", &url)), code: None, foot });
            self.send_later(Mail { to, subject: heading.clone(), text: format!("{heading}.\n\n{lead}\n\n{url}\n\n{foot}\n"), html: Some(html) }, "beta: people waiting");
        }
        Ok(())
    }
}

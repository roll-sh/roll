//! One-time sharing (docs/secrets.md, "Sharing a value once"): a value handed to someone outside
//! roll through a link that opens a few times (once by default) before it expires.
//!
//! The server never sees the value. The client encrypts it with a random key (AES-256-GCM,
//! `roll-share-v1` as associated data) and keeps the key in the link's `#fragment`, which
//! browsers never send. The server keeps the ciphertext, counts the opens, and drops the ciphertext
//! at the last one or at expiry. Opening is a `POST`, so a link unfurler (a chat's preview) can't
//! use it up.

use crate::access::{Action, Caller, Scope, Takes};
use crate::{Error, Result, Secrets, audit, names};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS shares (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    note TEXT NOT NULL,
    ciphertext BLOB,
    views_left INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    opened_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS shares_project ON shares (project_id, created_at);
CREATE INDEX IF NOT EXISTS shares_expiry ON shares (expires_at);
";

/// The largest ciphertext (a 64 KiB value, its nonce and tag, in base64url).
pub(crate) const CIPHERTEXT_MAX: usize = 90 * 1024;
/// Shares a project may have open at once.
const OPEN_MAX: i64 = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewShare {
    /// base64url(nonce ‖ AES-256-GCM ciphertext), made by the client.
    pub ciphertext: String,
    /// Shown to whoever opens it ("the staging database password"); never the value.
    #[serde(default)]
    pub note: String,
    /// 1–10 opens (default 1).
    pub views: Option<i64>,
    /// 5 minutes to 7 days (default 24 hours).
    pub ttl_minutes: Option<i64>,
    /// The key the value came from, when it's a stored one (the dashboard's and the CLI's "share
    /// once" of a key say so): an incident's cut-off of that key or folder expires the share.
    /// The server can't check the ciphertext holds it; it checks the caller may reveal there.
    #[serde(default)]
    pub from: Option<ShareFrom>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ShareFrom {
    pub environment: String,
    #[serde(default = "root")]
    pub path: String,
    pub key: String,
}

fn root() -> String {
    "/".into()
}

#[derive(Debug, Serialize)]
pub struct Share {
    pub id: String,
    pub note: String,
    pub views_left: i64,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub opened_at: Option<i64>,
    /// Whether it can still be opened.
    pub open: bool,
    /// The key it was made from, when its maker said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<ShareFrom>,
    /// `<dashboard>/share/<id>` when the server knows the dashboard's address (`ROLL_WEB_URL`);
    /// the client appends `#<key>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// What a share's page shows before it's opened (public).
#[derive(Debug, Serialize)]
pub struct Peek {
    pub note: String,
    pub views_left: i64,
    pub expires_at: i64,
}

impl Secrets {
    pub fn create_share(&self, project: &str, n: NewShare, caller: &Caller) -> Result<Share> {
        // How a value leaves roll: as roll-access classifies it, `reveal`, where it came from (the
        // gate decides it there too), or in the project as a whole for one from elsewhere.
        let from = match n.from {
            Some(f) => {
                let path = names::path(&f.path)?;
                // A malformed key would never meet a key cut-off (`cutoff.rs`) that ends the share.
                names::key(&f.key)?;
                // The grant's over the folder, a guardrail's on the one key it shares.
                let at = Scope::at(project, &f.environment, &path);
                caller.kept(Action::Reveal, &at.key(&f.key))?;
                caller.need(Action::Reveal, &at.takes(Takes::Nothing))?;
                Some(ShareFrom { environment: f.environment, path, key: f.key })
            }
            None => {
                caller.need(Action::Reveal, &Scope::project(project).takes(Takes::Named))?;
                None
            }
        };
        let raw = URL_SAFE_NO_PAD.decode(n.ciphertext.trim()).map_err(|_| Error::BadRequest("ciphertext is base64url".into()))?;
        if raw.len() < 12 + 16 || n.ciphertext.len() > CIPHERTEXT_MAX {
            return Err(Error::BadRequest(format!("ciphertext is a nonce, a value of at most {} KiB and a tag", names::VALUE_MAX / 1024)));
        }
        names::comment(&n.note)?;
        let views = n.views.unwrap_or(1);
        let ttl = n.ttl_minutes.unwrap_or(24 * 60);
        if !(1..=10).contains(&views) || !(5..=7 * 24 * 60).contains(&ttl) {
            return Err(Error::BadRequest("views is 1–10 and ttl_minutes 5–10080".into()));
        }
        self.project(project)?;
        let now = self.db.now_ms()?;
        // Made under an approval that ends (an elevation): it closes by then.
        let expires_at = (now + ttl * 60_000).min(caller.approved_until().unwrap_or(i64::MAX));
        let id = names::new_id("shr", 24);
        self.db.write(|c| {
            let env_id = match &from {
                Some(f) => Some(crate::envs::by_slug(c, project, &f.environment)?.id),
                None => None,
            };
            let open: i64 = c.query_row("SELECT COUNT(*) FROM shares WHERE project_id = ? AND ciphertext IS NOT NULL AND expires_at > ?", params![project, now], |r| r.get(0))?;
            if open >= OPEN_MAX {
                return Err(Error::Conflict("conflict", format!("{OPEN_MAX} shares are open: revoke some first")));
            }
            c.execute(
                "INSERT INTO shares (id, project_id, note, ciphertext, views_left, created_by, created_at, expires_at, opened_at, env_id, path, key) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
                params![id, project, n.note, raw, views, caller.did(), now, expires_at, env_id, from.as_ref().map(|f| f.path.clone()), from.as_ref().map(|f| f.key.clone())],
            )?;
            audit::record(c, self.keys()?, project, caller, "share.create", None, None, &[], &format!("shared a value ({views} open{}, {ttl} min): {}", if views == 1 { "" } else { "s" }, n.note), now)?;
            let link = self.web_url.as_ref().map(|w| format!("{}/share/{id}", w.trim_end_matches('/')));
            Ok(Share { id: id.clone(), note: n.note.clone(), views_left: views, created_by: caller.did().to_string(), created_at: now, expires_at, opened_at: None, open: true, link, from: from.clone() })
        })
    }

    pub fn shares(&self, project: &str, caller: &Caller) -> Result<Vec<Share>> {
        caller.need(Action::Read, &Scope::whole(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.read(|c| {
            Ok(c.query(
                "SELECT s.id, s.note, s.views_left, s.created_by, s.created_at, s.expires_at, s.opened_at, s.ciphertext IS NOT NULL, e.slug, s.path, s.key FROM shares s LEFT JOIN environments e ON e.id = s.env_id WHERE s.project_id = ? ORDER BY s.created_at DESC LIMIT 200",
                [project],
                |r| {
                    let expires_at: i64 = r.get(5)?;
                    let from = match (r.get::<_, Option<String>>(8)?, r.get::<_, Option<String>>(9)?, r.get::<_, Option<String>>(10)?) {
                        (Some(environment), Some(path), Some(key)) => Some(ShareFrom { environment, path, key }),
                        _ => None,
                    };
                    Ok(Share {
                        id: r.get(0)?,
                        note: r.get(1)?,
                        views_left: r.get(2)?,
                        created_by: r.get(3)?,
                        created_at: r.get(4)?,
                        expires_at,
                        opened_at: r.get(6)?,
                        open: r.get::<_, i64>(7)? != 0 && expires_at > now,
                        link: None,
                        from,
                    })
                },
            )?)
        })
    }

    /// Revoke a share: its ciphertext goes now.
    pub fn revoke_share(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        // Its creator's (the person, however they made it: `Secrets::yours`), or an admin's:
        // another reader of the project can't take a link away. Who made it never changes, so
        // it's decided before the write, which only touches the database.
        let by: Option<String> = self.db.read(|c| c.query_row("SELECT created_by FROM shares WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional())?;
        let by = by.ok_or_else(|| Error::NotFound(format!("no share {id}")))?;
        if !caller.allows(Action::Admin, &Scope::project(project)) && !self.yours(&by, caller)? {
            return Err(Error::Forbidden("only whoever made a share (from any of their sessions and tokens), or an admin, revokes it".into()));
        }
        self.db.write(|c| {
            c.execute("UPDATE shares SET ciphertext = NULL, views_left = 0 WHERE id = ? AND project_id = ?", [id, project])?;
            audit::record(c, self.keys()?, project, caller, "share.revoke", None, None, &[], &format!("revoked share {}", &id[..12.min(id.len())]), now)
        })
    }

    /// What a share's page shows before opening it (public; uses up nothing).
    pub fn peek_share(&self, id: &str) -> Result<Peek> {
        let now = self.db.now_ms()?;
        let row = self.db.read(|c| {
            c.query_row("SELECT note, views_left, expires_at FROM shares WHERE id = ? AND ciphertext IS NOT NULL AND expires_at > ?", params![id, now], |r| {
                Ok(Peek { note: r.get(0)?, views_left: r.get(1)?, expires_at: r.get(2)? })
            })
            .optional()
        })?;
        row.ok_or_else(gone)
    }

    /// Open a share (public): its ciphertext, one open used up; the last one drops it.
    /// A share acts at its maker's rights now (`registration_reaches`, as when it was made: reveal
    /// where it came from, or in the project for one from elsewhere): one whose maker may no longer
    /// reveal there ends instead of opening.
    pub fn open_share(&self, id: &str, ip: Option<String>) -> Result<String> {
        let now = self.db.now_ms()?;
        let made: Option<(String, String, Option<String>, Option<String>)> = self.db.read(|c| {
            c.query_row(
                "SELECT s.project_id, s.created_by, e.slug, s.path FROM shares s LEFT JOIN environments e ON e.id = s.env_id WHERE s.id = ? AND s.ciphertext IS NOT NULL AND s.expires_at > ?",
                params![id, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
        })?;
        let (project, by, env, path) = made.ok_or_else(gone)?;
        let needs = match (&env, &path) {
            (Some(env), Some(path)) => vec![(Action::Reveal, Scope::at(&project, env, path))],
            _ => vec![(Action::Reveal, Scope::project(&project))],
        };
        if !self.registration_reaches(&by, &needs)? {
            self.db.write(|c| {
                if c.execute("UPDATE shares SET ciphertext = NULL, views_left = 0 WHERE id = ? AND ciphertext IS NOT NULL", [id])? > 0 {
                    let roll = Caller::consumer("roll:members");
                    audit::record(c, self.keys()?, &project, &roll, "share.revoke", None, None, &[], &format!("share {} ended unopened: {by} may no longer reveal it", &id[..12.min(id.len())]), now)?;
                }
                Ok::<_, Error>(())
            })?;
            return Err(gone());
        }
        self.db.write(|c| {
            let row: Option<(String, Vec<u8>, i64)> = c
                .query_row("SELECT project_id, ciphertext, views_left FROM shares WHERE id = ? AND ciphertext IS NOT NULL AND expires_at > ?", params![id, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            let (project, ct, left) = row.ok_or_else(gone)?;
            if left <= 1 {
                c.execute("UPDATE shares SET ciphertext = NULL, views_left = 0, opened_at = ? WHERE id = ?", params![now, id])?;
            } else {
                c.execute("UPDATE shares SET views_left = views_left - 1, opened_at = ? WHERE id = ?", params![now, id])?;
            }
            let mut opener = Caller::acting("share-link".into(), std::sync::Arc::new(crate::access::Everything));
            opener.ip = ip.clone();
            audit::record(c, self.keys()?, &project, &opener, "share.open", None, None, &[], &format!("share {} opened ({} left)", &id[..12.min(id.len())], (left - 1).max(0)), now)?;
            Ok(URL_SAFE_NO_PAD.encode(ct))
        })
    }

    /// Drop the ciphertexts of expired shares (the sweeper).
    pub(crate) fn expire_shares(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| c.execute("UPDATE shares SET ciphertext = NULL WHERE ciphertext IS NOT NULL AND expires_at <= ?", [now]))?)
    }
}

fn gone() -> Error {
    Error::NotFound("this link was already opened, expired or was revoked".into())
}

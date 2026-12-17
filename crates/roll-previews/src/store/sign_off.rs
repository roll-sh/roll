//! A sign-off from the people a project names (docs/previews.md, "A sign-off from the people you
//! name"): who a change's preview asked at a head, who signed off there, and the people the
//! change added to its project's. Who may be asked, and who may sign, is the engine's to decide
//! (`engine/sign_off.rs`); here each read-then-write is one write.

use super::*;
use crate::settings::{MAX_SIGN_OFF_PEOPLE, SignOffRule};
use crate::{SignOff, SignOffPerson, SignOffState};

/// How a named handle read when a head was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// One of the project's members whose own role opens its previews (their account).
    Asked(String),
    /// The change's own author: never asked.
    Author,
    /// No member whose role opens the project's previews has the handle.
    Gone,
}

impl Named {
    fn state(&self) -> &'static str {
        match self {
            Named::Asked(_) => "asked",
            Named::Author => "author",
            Named::Gone => "gone",
        }
    }
}

/// A `sign_offs` row: (handle, head, account, state, signed_at).
type Kept = (String, String, Option<String>, String, Option<i64>);

impl Store {
    /// The people preview `id`'s change added to its project's, in the order they were.
    pub fn sign_off_named(&self, id: &str) -> Result<Vec<String>> {
        Ok(self.db.read(|c| c.query("SELECT handle FROM sign_off_named WHERE preview_id = ? ORDER BY at, handle", [id], |r| r.get(0)))?)
    }

    /// `by` adds `handles` to the people preview `id`'s change asks, on top of `project`'s own
    /// (counted in the same write: [`MAX_SIGN_OFF_PEOPLE`] of the change's at most). Those that
    /// weren't named yet.
    pub fn name_sign_off(&self, id: &str, handles: &[String], project: &[String], by: &str) -> Result<Vec<String>> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let had: Vec<String> = c.query("SELECT handle FROM sign_off_named WHERE preview_id = ?", [id], |r| r.get(0))?;
            let new: Vec<String> = handles.iter().filter(|h| !had.contains(h) && !project.contains(h)).cloned().collect();
            if had.len() + new.len() > MAX_SIGN_OFF_PEOPLE {
                return Err(Error::BadRequest(format!("a change adds at most {MAX_SIGN_OFF_PEOPLE} people to its project's")));
            }
            for (i, h) in new.iter().enumerate() {
                c.execute("INSERT INTO sign_off_named (preview_id, handle, by, at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING", params![id, h, by, now + i as i64])?;
            }
            Ok(new)
        })
    }

    /// The change's own additions taken back (never the project's). How many there were.
    pub fn clear_sign_off_named(&self, id: &str) -> Result<usize> {
        Ok(self.db.write(|c| c.execute("DELETE FROM sign_off_named WHERE preview_id = ?", [id]))?)
    }

    /// Whether everyone in `named` already has a row at `head`: nothing to ask again.
    pub fn sign_off_asked(&self, id: &str, head: &str, named: &[String]) -> Result<bool> {
        let at: Vec<String> = self.db.read(|c| c.query("SELECT handle FROM sign_offs WHERE preview_id = ? AND head = ?", [id, head], |r| r.get(0)))?;
        Ok(at.len() == named.len() && named.iter().all(|h| at.contains(h)))
    }

    /// Preview `id` asks `people` to sign off at `head`: rows of an earlier head, and of anyone no
    /// longer named, go (with what they signed); someone who reads as they did at this head keeps
    /// their row and their sign-off. Each person newly asked at this head is mailed once, queued
    /// in the same write (`tell`: the subject and text; [`crate::notes::Why::SignOff`], their own
    /// `preview_mail` read when it goes). Nothing is written unless the preview is still at
    /// `head`. The accounts newly asked.
    pub fn ask_sign_offs(&self, id: &str, head: &str, people: &[(String, Named)], tell: Option<(&str, &str)>) -> Result<Vec<String>> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let at: Option<String> = c.query_row("SELECT head FROM previews WHERE id = ?", [id], |r| r.get(0)).optional()?;
            if at.as_deref() != Some(head) {
                return Ok::<_, Error>(Vec::new());
            }
            let kept: Vec<Kept> = c.query("SELECT handle, head, account, state, signed_at FROM sign_offs WHERE preview_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            for (handle, ..) in kept.iter().filter(|(handle, h, ..)| h != head || !people.iter().any(|(p, _)| p == handle)) {
                c.execute("DELETE FROM sign_offs WHERE preview_id = ? AND handle = ?", params![id, handle])?;
            }
            let mut asked = Vec::new();
            for (handle, named) in people {
                let account = match named {
                    Named::Asked(account) => Some(account.as_str()),
                    _ => None,
                };
                if kept.iter().any(|(h, at, a, state, _)| h == handle && at == head && a.as_deref() == account && state == named.state()) {
                    continue;
                }
                c.execute(
                    "INSERT INTO sign_offs (preview_id, handle, head, account, state, signed_at) VALUES (?, ?, ?, ?, ?, NULL) \
                     ON CONFLICT (preview_id, handle) DO UPDATE SET head = excluded.head, account = excluded.account, state = excluded.state, signed_at = NULL",
                    params![id, handle, head, account, named.state()],
                )?;
                let Some(account) = account else { continue };
                asked.push(account.to_string());
                if let Some((subject, text)) = tell {
                    c.execute(
                        "INSERT INTO note_tells (id, preview_id, review_id, to_handle, subject, text, next_at, why) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                        params![format!("tel_{}", &new_token()[..12]), id, format!("sign-off:{id}:{head}"), account, subject, text, now, crate::notes::Why::SignOff.as_str()],
                    )?;
                }
            }
            Ok(asked)
        })
    }

    /// Account `account` signs off on preview `id` at its head, read and written in one write: a
    /// push landing in between can't be signed off. Refused unless the preview is up at that head
    /// (`Conflict`), `seen` (the head they looked at) is it (`Conflict`), and they were asked
    /// there (`Forbidden`). The head, and whether this was their sign-off (not one said again).
    pub fn sign_off(&self, id: &str, account: &str, seen: Option<&str>) -> Result<(String, bool)> {
        let now = self.now_ms()?;
        self.db.write(|c| {
            let (head, state): (String, String) = c.query_row("SELECT head, state FROM previews WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| Error::NotFound(format!("no preview {id}")))?;
            if seen.is_some_and(|s| s != head) {
                return Err(Error::Conflict(format!("a newer push came in (at {}): look at its preview first", head.chars().take(12).collect::<String>())));
            }
            if !matches!(State::parse(&state)?, State::Ready | State::Sleeping) {
                return Err(Error::Conflict("the preview isn't up at its head yet: there's nothing to sign off".into()));
            }
            let asked: Option<Option<i64>> = c.query_row("SELECT signed_at FROM sign_offs WHERE preview_id = ? AND account = ? AND head = ? AND state = 'asked'", params![id, account, head], |r| r.get(0)).optional()?;
            match asked {
                None => Err(Error::Forbidden("a sign-off is given by the people named for it, and you aren't asked for this one".into())),
                Some(Some(_)) => Ok((head, false)),
                Some(None) => {
                    c.execute("UPDATE sign_offs SET signed_at = ? WHERE preview_id = ? AND account = ? AND head = ? AND state = 'asked'", params![now, id, account, head])?;
                    Ok((head, true))
                }
            }
        })
    }

    /// The previews that asked account `account` to sign off and still wait for it, each with the
    /// head it asked at (a row of an earlier head waits on nobody).
    pub fn sign_offs_asked_of(&self, account: &str) -> Result<Vec<(String, String)>> {
        Ok(self.db.read(|c| c.query("SELECT preview_id, head FROM sign_offs WHERE account = ? AND state = 'asked' AND signed_at IS NULL", [account], |r| Ok((r.get(0)?, r.get(1)?))))?)
    }

    /// The sign-off of change preview `r` under `rule`, with `project` the people its project
    /// names: everyone named (the project's, then the change's), who signed off at its head, and
    /// whether everyone asked has. `None`: no rule, or not a change's preview.
    pub(super) fn sign_off_view(&self, r: &Row, rule: SignOffRule, project: &[String]) -> Result<Option<SignOff>> {
        if rule == SignOffRule::Off || r.change_id.is_none() {
            return Ok(None);
        }
        let mut named = project.to_vec();
        for h in self.sign_off_named(&r.id)? {
            if !named.contains(&h) {
                named.push(h);
            }
        }
        let rows: Vec<(String, String, Option<i64>)> = self.db.read(|c| c.query("SELECT handle, state, signed_at FROM sign_offs WHERE preview_id = ? AND head = ?", [r.id.as_str(), r.head.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))))?;
        let row = |h: &str| rows.iter().find(|(handle, ..)| handle == h);
        let people: Vec<SignOffPerson> = named
            .iter()
            .map(|h| SignOffPerson {
                name: h.clone(),
                at: row(h).filter(|(_, state, _)| state == "asked").and_then(|(_, _, at)| *at),
                not_asked: row(h).and_then(|(_, state, _)| match state.as_str() {
                    "author" => Some("author"),
                    "gone" => Some("gone"),
                    _ => None,
                }),
            })
            .collect();
        let asked: Vec<&SignOffPerson> = people.iter().filter(|p| p.not_asked.is_none()).collect();
        let state = if named.iter().any(|h| row(h).is_none()) {
            SignOffState::Pending
        } else if asked.is_empty() {
            SignOffState::Nobody
        } else if asked.iter().all(|p| p.at.is_some()) {
            SignOffState::Signed
        } else {
            SignOffState::Waiting
        };
        Ok(Some(SignOff { state, required: rule == SignOffRule::Required, head: r.head.clone(), people }))
    }
}

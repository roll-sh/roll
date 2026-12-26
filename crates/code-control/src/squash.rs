//! Squash and land (GitHub's "Squash and merge"): a change whose `land_method` is `squash` lands
//! as one changeset on its base (`Store::squash`: its head's tree, the paths its commits touched),
//! its title and number the message, its last commit's author the author. Made once a head
//! (`change_squash`), so the queue lands the one it tested; the lander rebases it like any other.

use crate::model::{Change, RepoRow};
use crate::{Code, Error, Result};
use code_sql::params;
use code_store::{ChangesetId, RebaseStop, Signature};

pub(crate) const SCHEMA: &str = r#"
-- A squashing change's one changeset, made for its head, base and message (`head` holds the three's
-- key, `Code::land_tip`'s: a changed title or description makes it again).
CREATE TABLE IF NOT EXISTS change_squash (
    change_id TEXT PRIMARY KEY,
    head TEXT NOT NULL,
    squashed TEXT NOT NULL
);
"#;

/// The ways a change lands, as `land_method` and a land request's `method` name them.
pub const METHODS: [&str; 2] = ["rebase", "squash"];

/// A squash's message: the change's title and number, then its description (GitHub's default).
fn message(c: &Change) -> String {
    let body = c.body.trim();
    if body.is_empty() { format!("{} (#{})\n", c.title.trim(), c.number) } else { format!("{} (#{})\n\n{body}\n", c.title.trim(), c.number) }
}

impl Code {
    /// How `c` lands from now on: `squash`, or `rebase` (its commits as they are), one of the ways
    /// `r` allows (400 `method_not_allowed` otherwise).
    pub(crate) fn set_land_method(&self, r: &RepoRow, c: &Change, method: &str) -> Result<()> {
        if !METHODS.contains(&method) {
            return Err(Error::Invalid("method is rebase or squash".into()));
        }
        if !r.land_methods.iter().any(|m| m == method) {
            return Err(Error::Coded(400, "method_not_allowed", format!("{} lands pull requests by {} only", r.full_name(), r.land_methods.join(" or "))));
        }
        self.db.sql().execute("UPDATE changes SET land_method = ? WHERE id = ?", params![method, c.id])?;
        Ok(())
    }

    /// How `c` lands: its own choice while `r` allows it, else `r`'s default.
    pub(crate) fn land_method_of(r: &RepoRow, c: &Change) -> String {
        match &c.land_method {
            Some(m) if r.land_methods.contains(m) => m.clone(),
            _ => r.default_land_method.clone(),
        }
    }

    /// What landing `c` lands: its head, or (squashing) its one changeset for that head, base and
    /// message, made the first time with `committer`. 409 `squash_too_long` past what a squash
    /// reads, `nothing_to_squash` when its commits change nothing over its base.
    pub(crate) async fn land_tip(&self, r: &RepoRow, c: &Change, committer: &Signature) -> Result<ChangesetId> {
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        if Self::land_method_of(r, c) != "squash" {
            return Ok(head);
        }
        // What it's made from: a new head, base, title or description makes it again.
        let key = {
            use roll_crypto::sha2::{Digest, Sha256};
            format!("{}:{}", c.head, hex::encode(&Sha256::digest(format!("{}\n{}", c.base, message(c)).as_bytes())[..12]))
        };
        let kept: Option<String> =
            self.db.sql().query("SELECT squashed FROM change_squash WHERE change_id = ? AND head = ?", params![c.id, key], |x| x.get(0))?.into_iter().next();
        if let Some(kept) = kept {
            return Ok(self.store.resolve_or_404(&r.id, &kept)?);
        }
        let base = self.store.resolve_or_404(&r.id, &c.base)?;
        let author = self.store.changeset(&r.id, &head).map_err(Error::Internal)?.map(|cs| cs.author).ok_or_else(|| Error::NotFound(format!("changeset {}", c.head)))?;
        let squashed: ChangesetId = match self.store.squash(&r.id, &head, &base, author, committer, message(c)).await.map_err(Error::Internal)? {
            // Its commits undo each other: nothing would land but main as it was.
            Ok(id) if id == base => {
                return Err(Error::Coded(409, "nothing_to_squash", format!("change {}'s commits change nothing over its base", c.number)));
            }
            Ok(id) => id,
            Err(RebaseStop::TooLong) => {
                return Err(Error::Coded(
                    409,
                    "squash_too_long",
                    format!("change {} has more than {} commits over its base, or changes too many files, to squash: land it as it is", c.number, code_store::REBASE_MAX),
                ));
            }
            Err(other) => return Err(Error::Internal(anyhow::anyhow!("squashing change {}: {other:?}", c.number))),
        };
        let id = crate::cs_id(&squashed);
        self.db.sql().write(|x| {
            Ok::<_, Error>(x.execute(
                "INSERT INTO change_squash (change_id, head, squashed) VALUES (?, ?, ?) ON CONFLICT (change_id) DO UPDATE SET head = excluded.head, squashed = excluded.squashed",
                params![c.id, key, id],
            )?)
        })?;
        Ok(squashed)
    }
}

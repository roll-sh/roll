//! The publication fence lives beside refs. A lease change and a second attempt
//! under the same lease both invalidate a builder's ticket.
use crate::{ChangesetId, Store};
use code_sql::{OptionalExtension, params};

pub(crate) type Wake = Box<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub id: ChangesetId,
    pub version: i64,
    pub updated: i64,
}

pub struct Ticket {
    repo: String,
    name: String,
    lease: i64,
    attempt: i64,
    cursor: i64,
    pub head: Head,
    pub previous: Option<String>,
    /// Latest outstanding landing if it still names the actual ref tip.
    pub landing: Option<crate::Landed>,
}

impl Store {
    /// Called after commit, even if a broadcast receiver would have lagged.
    pub fn on_checkout_change(&self, wake: impl Fn(&str) + Send + Sync + 'static) {
        let _ = self.checkout_wake.set(Box::new(wake));
    }

    pub fn checkout_head(&self, repo: &str, name: &str) -> anyhow::Result<Option<Head>> {
        anyhow::ensure!(name.starts_with("refs/heads/"), "expected a branch");
        let row = self
            .db
            .query_row(
                "SELECT cs, version, updated_at FROM refs WHERE repo = ? AND name = ?",
                params![repo, name],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        row.map(|(cs, version, updated)| {
            Ok(Head {
                id: ChangesetId(cs.try_into().map_err(|_| anyhow::anyhow!("invalid head"))?),
                version,
                updated,
            })
        })
        .transpose()
    }

    pub fn checkout_root(&self, repo: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT published FROM checkout_roots WHERE repo = ?", [repo], |r| r.get(0))
            .optional()?
            .flatten())
    }

    pub fn begin_checkout(&self, repo: &str, name: &str, lease: i64) -> anyhow::Result<Option<Ticket>> {
        let Some(head) = self.checkout_head(repo, name)? else {
            return Ok(None);
        };
        self.db.write(|c| {
            let changed = c.execute(
                "INSERT INTO checkout_roots (repo, lease, attempt, cursor_seq) VALUES (?, ?, 1, 0)
                 ON CONFLICT (repo) DO UPDATE SET lease = excluded.lease, attempt = checkout_roots.attempt + 1
                 WHERE checkout_roots.lease <= excluded.lease",
                params![repo, lease],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let (attempt, after, previous) = c.query_row(
                "SELECT attempt, cursor_seq, published FROM checkout_roots WHERE repo = ?",
                [repo],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)?, r.get(2)?)),
            )?;
            // Coalesce the entire unread interval. The actual ref also covers
            // moves without a log record and gaps beyond log retention.
            let latest = c
                .query_row(
                    "SELECT seq, record FROM land_log WHERE repo = ? AND seq > ? ORDER BY seq DESC LIMIT 1",
                    params![repo, after],
                    |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            let (cursor, landing) = match latest {
                Some((seq, record)) => {
                    let event: crate::Landed = serde_json::from_str(&record)?;
                    (seq, (event.ref_name == name && event.changeset == head.id).then_some(event))
                }
                None => (after, None),
            };
            Ok(Some(Ticket {
                repo: repo.into(),
                name: name.into(),
                lease,
                attempt,
                cursor,
                previous,
                landing,
                head: head.clone(),
            }))
        })
    }

    /// Check the local lease deadline inside every retry, in addition to the
    /// persisted fencing token. No object writes in this transaction.
    pub fn publish_checkout(&self, t: &Ticket, signed: &str, held: impl Fn() -> bool) -> anyhow::Result<bool> {
        self.db.write(|c| {
            if !held() {
                return Ok(false);
            }
            // On Postgres keep the version stable to commit even against
            // a read-committed ref writer. SQLite already holds the writer.
            if self.db.pg_schema().is_some()
                && c.query_row(
                    "SELECT 1 FROM refs WHERE repo = ? AND name = ? FOR UPDATE",
                    params![t.repo, t.name],
                    |_| Ok(()),
                )
                .optional()?
                .is_none()
            {
                return Ok(false);
            }
            let n = c.execute(
                "UPDATE checkout_roots SET published = ?, cursor_seq = ?
                 WHERE repo = ? AND lease = ? AND attempt = ?
                 AND EXISTS (SELECT 1 FROM refs WHERE repo = ? AND name = ? AND version = ? AND cs = ? AND updated_at = ?)",
                params![
                    signed,
                    t.cursor,
                    t.repo,
                    t.lease,
                    t.attempt,
                    t.repo,
                    t.name,
                    t.head.version,
                    &t.head.id.0[..],
                    t.head.updated
                ],
            )?;
            anyhow::ensure!(held(), "checkout lease lost");
            Ok(n == 1)
        })
    }
}

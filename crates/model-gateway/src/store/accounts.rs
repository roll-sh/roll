//! Subscription accounts: a sign-in's tokens, as JSON, on the host only. Nothing here is ever
//! returned to a client or the relay; `Debug` of a row shows no token.

use super::{Store, from_sql, sql_int};
use rusqlite::params;
use zeroize::Zeroizing;

/// One stored account.
pub struct StoredAccount {
    pub id: String,
    pub provider: String,
    pub label: Option<String>,
    pub email: Option<String>,
    /// The provider's own id for the account (signing it in again replaces it).
    pub key: Option<String>,
    pub created_at: u64,
    /// Why the provider no longer takes the sign-in.
    pub signed_out: Option<String>,
    pub tokens: Zeroizing<String>,
}

impl std::fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAccount").field("id", &self.id).field("provider", &self.provider).finish_non_exhaustive()
    }
}

pub(super) fn list(store: &Store) -> anyhow::Result<Vec<StoredAccount>> {
    let db = store.db();
    let mut q = db.prepare("SELECT id, provider, label, email, key, created_at, signed_out, tokens FROM accounts ORDER BY created_at, id")?;
    let rows = q.query_map([], |r| {
        Ok(StoredAccount {
            id: r.get(0)?,
            provider: r.get(1)?,
            label: r.get(2)?,
            email: r.get(3)?,
            key: r.get(4)?,
            created_at: from_sql(r.get(5)?),
            signed_out: r.get(6)?,
            tokens: Zeroizing::new(r.get(7)?),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(super) fn put(store: &Store, a: &StoredAccount) -> anyhow::Result<()> {
    store.db().execute(
        "INSERT INTO accounts (id, provider, label, email, key, created_at, signed_out, tokens) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (id) DO UPDATE SET label = excluded.label, email = excluded.email, signed_out = excluded.signed_out, tokens = excluded.tokens",
        params![a.id, a.provider, a.label, a.email, a.key, sql_int(a.created_at), a.signed_out, a.tokens.as_str()],
    )?;
    Ok(())
}

pub(super) fn delete(store: &Store, id: &str) -> anyhow::Result<bool> {
    Ok(store.db().execute("DELETE FROM accounts WHERE id = ?1", [id])? > 0)
}

//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"; docs/accounts.md,
//! "Key rotation"): authenticator seeds, SSO connections' client secrets and enterprise sign-ins'
//! grants that only the previous key opens are sealed again with the current one, so
//! `ROLL_SECRET_KEY_PREVIOUS` can go. The pass is roll-keyring's ([`roll_keyring::reseal`]: pages
//! of 250, one write each, each value replaced only while it's still the one read, a cursor per
//! current key in `reseal_cursors`); every node may run it, a few pages a minute
//! ([`Accounts::start_reseal`]). The operator reads where it is in `GET /v1/accounts`'s answer.

use crate::twofactor::Sealer;
use crate::{Accounts, Result};
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reseal_cursors (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
";

/// Which of accounts' keys a column is sealed with: each purpose has its own.
#[derive(Clone, Copy)]
pub(crate) enum Purpose {
    Totp,
    Sso,
    Grant,
}

const COLUMNS: &[Column<Purpose>] = &[
    Column::new("totp", &["user_id"], "seed", Purpose::Totp, |v| v[0].clone()),
    Column::new("sso_connections", &["id"], "client_secret", Purpose::Sso, |v| v[0].clone()),
    // Sealed to its session, person and connection (`ema.rs`).
    Column::new("sessions", &["id"], "sso_grant", Purpose::Grant, |v| crate::ema::grant_bound(&v[0], &v[1], &v[2]))
        .more(&["user_id", "sso_connection"])
        .only("sso_connection IS NOT NULL"),
];

/// Accounts' three sealers, each a ring of the deployment keys.
struct Sealers {
    totp: Sealer,
    sso: Sealer,
    grant: Sealer,
}

impl roll_keyring::Resealer for Sealers {
    type Which = Purpose;

    fn key_id(&self) -> String {
        self.totp.ids().swap_remove(0)
    }

    fn opening_ids(&self) -> Vec<String> {
        self.totp.ids()
    }

    fn rotating(&self) -> bool {
        self.totp.rotating()
    }

    fn reseal(&self, which: Purpose, aad: &str, sealed: &str) -> roll_keyring::Reseal {
        match which {
            Purpose::Totp => self.totp.reseal(aad, sealed),
            Purpose::Sso => self.sso.reseal(aad, sealed),
            Purpose::Grant => self.grant.reseal(aad, sealed),
        }
    }
}

impl Accounts {
    /// The sealers, or none without a deployment key (nothing is sealed then).
    fn sealers(&self) -> Option<Sealers> {
        Some(Sealers { totp: self.sealer().ok()?, sso: self.sso_sealer().ok()?, grant: self.sso_grant_sealer().ok()? })
    }

    fn sweep<'a>(s: &'a Sealers) -> Sweep<'a, Sealers> {
        Sweep { sealer: s, columns: COLUMNS, table: "reseal_cursors", prefix: "accounts:reseal" }
    }

    /// This node's heartbeat, which says which key it seals with: started where the sealers are,
    /// on every node, rotating or not, and kept while accounts runs (roll-keyring's "Nodes still
    /// on the old key"). None without a deployment key.
    pub(crate) fn start_heartbeat(&self) -> Option<Heartbeat> {
        let s = self.sealers()?;
        Some(Heartbeat::start(self.db.clone(), "reseal_cursors", "accounts:reseal", &s))
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| roll_keyring::reseal::backdate_heartbeats(c, "reseal_cursors", "accounts:reseal", now))?)
    }

    /// The reseal under the current deployment key; none without one.
    pub fn resealed(&self) -> Result<Option<Status>> {
        let Some(s) = self.sealers() else { return Ok(None) };
        let now = self.db.now_ms()?;
        Ok(Some(self.db.read(|c| Accounts::sweep(&s).status_at(c, now))?))
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none is
    /// needed, or one waits for nodes on the old key). Every node may call it; each page is one
    /// write.
    pub fn reseal_page(&self) -> Result<bool> {
        let Some(s) = self.sealers().filter(|s| s.totp.rotating()) else { return Ok(false) };
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| Accounts::sweep(&s).page(c, now))?)
    }

    /// The reseal, a few pages a minute while a rotation leaves values under another key (a pass
    /// waiting for nodes on the old key picks up again once they're gone).
    pub fn start_reseal(self: &Arc<Self>) {
        if !self.sealers().is_some_and(|s| s.totp.rotating()) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(a) = weak.upgrade() else { return };
                let _ = tokio::task::spawn_blocking(move || {
                    for _ in 0..8 {
                        match a.reseal_page() {
                            Ok(true) => {}
                            Ok(false) => return,
                            Err(e) => {
                                tracing::warn!(error = %e, "accounts: resealing under the current deployment key");
                                return;
                            }
                        }
                    }
                })
                .await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }
}

//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"; docs/code/http-api.md,
//! `GET /v1/code`): everything roll code keeps sealed with the sealer that keeps owners' provider
//! keys ([`code_review::secret::Sealer`]) that only the previous key opens is sealed again with the
//! current one, so `ROLL_SECRET_KEY_PREVIOUS` can go: owners' reviewer keys, repo webhooks' and
//! review apps' URLs and signing secrets, chat installs' bot tokens, people's GitHub
//! authorizations, host connections' and plain remotes' tokens and webhook secrets, automations'
//! webhook secrets and secrets, Linear connections' tokens and secrets (and a sign-in's verifier
//! still waiting), and a sandbox's env until its backend has it.
//!
//! The pass is roll-keyring's ([`roll_keyring::reseal`]: pages of 250, one write each, each value
//! replaced only while it's still the one read, a cursor per current key in `reseal_cursors`). The
//! values are owners' and repos' but it reads and writes the database only, and every value it
//! writes is a compare-and-swap, so nothing about who owns an owner's agents or a repo matters:
//! like the other sweeps across every owner, one node runs it at a time (the cluster singleton
//! `reseal`), a few pages a minute ([`Code::start_reseal`]). On one node that's this one. Every
//! node keeps the sweep's heartbeat from when it opens, holding the singleton or not
//! ([`start_heartbeat`]; roll-keyring's "Nodes still on the old key").

use crate::{Code, Result};
use code_review::secret::Sealer;
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reseal_cursors (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

const SINGLETON: &str = "reseal";

/// Each column's associated data is what its own code seals it to (named beside each).
const COLUMNS: &[Column<()>] = &[
    // `ai/mod.rs`: the owner's id; a `roll://` reference keeps none.
    Column::new("owner_review_providers", &["owner_id"], "key_sealed", (), |v| v[0].clone()).only("key_sealed <> ''"),
    // `kept.rs`: sealed ones only (a server without the key kept some in the clear).
    Column::new("repo_webhooks", &["id"], "url", (), |v| format!("url:{}", v[0])).only("url_sealed = 1"),
    Column::new("repo_webhooks", &["id"], "secret", (), |v| format!("signing:{}", v[0])).only("secret_sealed = 1"),
    Column::new("review_apps", &["id"], "webhook_url", (), |v| format!("url:{}", v[0])).only("url_sealed = 1"),
    Column::new("review_apps", &["id"], "secret", (), |v| format!("signing:{}", v[0])).only("secret_sealed = 1"),
    // `chatops/mod.rs`.
    Column::new("chat_installs", &["id"], "token_sealed", (), |v| format!("chat:{}", v[0])),
    // `github/people.rs`.
    Column::new("github_people", &["owner_id"], "access_token", (), |v| format!("github-user:access:{}", v[0])),
    Column::new("github_people", &["owner_id"], "refresh_token", (), |v| format!("github-user:refresh:{}", v[0])),
    // `hosts/connections.rs`.
    Column::new("host_connections", &["id"], "token", (), |v| format!("host-token:{}", v[0])),
    Column::new("host_repo_keys", &["repo_id"], "token", (), |v| format!("host-git:{}", v[0])),
    Column::new("host_repo_keys", &["repo_id"], "hook_secret", (), |v| format!("host-hook:{}", v[0])),
    // `agents/automations/store.rs` (`secret_scope`).
    Column::new("automations", &["id"], "hook_secret", (), |v| format!("automation:{}:webhook", v[0])),
    Column::new("automation_secrets", &["automation_id", "name"], "sealed", (), |v| format!("automation:{}:{}", v[0], v[1])),
    // `agents/linear/client.rs` (`seal_scope`). A refresh's swap compares `token_rev`, which a
    // reseal leaves: the refresh's own token wins.
    Column::new("linear_connections", &["owner_id"], "token", (), |v| format!("linear:{}:token", v[0])),
    Column::new("linear_connections", &["owner_id"], "refresh", (), |v| format!("linear:{}:refresh", v[0])),
    Column::new("linear_connections", &["owner_id"], "hook_secret", (), |v| format!("linear:{}:hook", v[0])),
    Column::new("linear_oauth_states", &["hash"], "verifier", (), |v| format!("linear:{}:verifier", v[1])).more(&["owner_id"]),
    // `agents/sandbox/reconcile.rs` (`seal_scope`).
    Column::new("agent_sandboxes", &["id"], "sealed", (), |v| format!("sandbox:{}", v[0])),
];

fn sweep(sealer: &Sealer) -> Sweep<'_, Sealer> {
    Sweep { sealer, columns: COLUMNS, table: "reseal_cursors", prefix: "code:reseal" }
}

/// This node's heartbeat, which says which key it seals with: started where the sealer is, on
/// every node, holding the singleton or not (roll-keyring's "Nodes still on the old key"). None
/// without a deployment key.
pub(crate) fn start_heartbeat(db: &crate::db::Db, sealer: Option<&Sealer>) -> Option<Heartbeat> {
    Some(Heartbeat::start(db.sql().clone(), "reseal_cursors", "code:reseal", sealer?))
}

impl Code {
    /// The reseal under the current deployment key; none without one.
    pub fn resealed(&self) -> Result<Option<Status>> {
        let Some(sealer) = self.ai.sealer.as_ref() else { return Ok(None) };
        let now = self.db.sql().now_ms()?;
        Ok(Some(self.db.sql().read(|c| sweep(sealer).status_at(c, now))?))
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        Ok(self.db.sql().write(|c| roll_keyring::reseal::backdate_heartbeats(c, "reseal_cursors", "code:reseal"))?)
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none is
    /// needed, or one waits for nodes on the old key). Each page is one write.
    pub fn reseal_page(&self) -> Result<bool> {
        use roll_keyring::Resealer as _;
        let Some(sealer) = self.ai.sealer.as_ref().filter(|s| s.rotating()) else { return Ok(false) };
        let now = self.db.sql().now_ms()?;
        Ok(self.db.sql().write(|c| sweep(sealer).page(c, now))?)
    }

    /// The reseal, a few pages a minute on the node that holds the `reseal` singleton, while a
    /// rotation leaves values under another key (a pass waiting for nodes on the old key picks up
    /// again once they're gone).
    pub fn start_reseal(&self) {
        use roll_keyring::Resealer as _;
        let (Some(me), Ok(rt)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        if !self.ai.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        let weak = Arc::downgrade(&me);
        drop(me);
        rt.spawn(async move {
            loop {
                let Some(code) = weak.upgrade() else { return };
                let _ = tokio::task::spawn_blocking(move || {
                    if !code.singleton(SINGLETON) {
                        return;
                    }
                    for _ in 0..8 {
                        match code.reseal_page() {
                            Ok(true) => {}
                            Ok(false) => return,
                            Err(e) => {
                                tracing::warn!(error = %e, "roll code: resealing under the current deployment key");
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

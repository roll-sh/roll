//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"; docs/permissions.md,
//! "Key rotation"): what roll-access keeps sealed with rolld's deployment-key sealer
//! ([`code_review::secret::Sealer`]) that only another key opens is sealed again with the current
//! one, so `ROLL_SECRET_KEY_PREVIOUS` can go: audit sinks' signing secrets and collector headers,
//! MCP Events webhooks' signing secrets (and the one before a client's rotation), MCP tasks'
//! results, and the MCP gateway's upstreams (the operator's credential, roll's OAuth client secret,
//! a stdio server's bridge bearers, a hook's secret, people's tokens, a sign-in's verifier while
//! it's under way, and recorded calls).
//!
//! rolld seals each of them bound to `<prefix>:<binding>` ([`aad`]); the bindings are the ones
//! here and in `upstreams` (`hook_bound`, `tokens_bound`…) and `recordings::bound`, which roll-mcp's
//! gateway uses too, so the sweep reads exactly what was sealed.
//!
//! The pass is roll-keyring's ([`roll_keyring::reseal`]: pages of 250, one write each, each value
//! replaced only while it's still the one read, a cursor per current key in `reseal_cursors`).
//! Every node may run it, a few pages a minute ([`Access::start_reseal`]), as roll apps' and roll
//! accounts' do: a page is one write and every value it writes is a compare-and-swap. Only a node
//! that seals with the rotation's new key reseals. Every node keeps the sweep's heartbeat from when
//! access opens, rotating or not ([`start_heartbeat`]; roll-keyring's "Nodes still on the old
//! key"), so a pass counts only once no node sealing with the old key can be live. Admins read
//! where it is in the checkup's answer (`GET /v1/access/checkup`, `reseal`).

use crate::upstreams::{bridge_bound, client_bound, hook_bound, tokens_bound, verifier_bound};
use crate::{Access, Result};
use code_review::secret::Sealer;
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reseal_cursors (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
";

/// What an audit sink's secret and headers, and an MCP task's result, are sealed to before their
/// binding (`sinks::SinkTransport`).
pub const SINK: &str = "roll-access:sink";
/// An MCP Events webhook's signing secret's.
pub const EVENT_SUB: &str = "roll-access:mcp-event-sub";
/// Everything the MCP gateway seals (`roll_mcp::gateway::Seal`).
pub const UPSTREAM: &str = "roll-mcp:upstream";

/// The associated data a value is sealed with: its prefix and its own row's binding, so it opens
/// only as that row's.
pub fn aad(prefix: &str, bound: &str) -> String {
    format!("{prefix}:{bound}")
}

/// Each column's associated data is what its own code seals it to (named beside each).
const COLUMNS: &[Column<()>] = &[
    // `sinks.rs`: the secret to the sink's id, the headers to `<id>/headers`.
    Column::new("audit_sinks", &["id"], "secret", (), |v| aad(SINK, &v[0])),
    Column::new("audit_sinks", &["id"], "headers", (), |v| aad(SINK, &crate::sinks::headers_binding(&v[0]))),
    // roll-mcp's `tasks.rs`: through the sinks' transport, to the task id's hash.
    Column::new("mcp_tasks", &["id_hash"], "result", (), |v| aad(SINK, &v[0])),
    // `event_subs.rs`: the secret and, for a day after a client's rotation, the one before it.
    Column::new("mcp_event_subs", &["id"], "secret", (), |v| aad(EVENT_SUB, &v[0])),
    Column::new("mcp_event_subs", &["id"], "old_secret", (), |v| aad(EVENT_SUB, &v[0])),
    // roll-mcp's gateway: the operator's credential to the upstream's id, the rest to their own.
    Column::new("mcp_upstreams", &["id"], "cred_sealed", (), |v| aad(UPSTREAM, &v[0])),
    Column::new("mcp_upstreams", &["id"], "oauth_client_sealed", (), |v| aad(UPSTREAM, &client_bound(&v[0]))),
    Column::new("mcp_upstreams", &["id"], "bridge_sealed", (), |v| aad(UPSTREAM, &bridge_bound(&v[0]))),
    Column::new("mcp_upstreams", &["id"], "bridge_prev_sealed", (), |v| aad(UPSTREAM, &bridge_bound(&v[0]))),
    Column::new("mcp_upstreams", &["id"], "hook_sealed", (), |v| aad(UPSTREAM, &hook_bound(&v[0]))),
    // A refresh stores only over the `version` it read, which a reseal leaves: the refresh's
    // own tokens win.
    Column::new("mcp_upstream_connections", &["upstream_id", "user_id"], "sealed", (), |v| aad(UPSTREAM, &tokens_bound(&v[0], &v[1], &v[2]))).more(&["issuer"]),
    Column::new("mcp_upstream_connects", &["state_hash"], "verifier_sealed", (), |v| aad(UPSTREAM, &verifier_bound(&v[1], &v[2]))).more(&["upstream_id", "user_id"]),
    Column::new("mcp_upstream_recordings", &["id"], "sealed", (), |v| aad(UPSTREAM, &crate::recordings::bound(&v[1], &v[0]))).more(&["upstream_id"]),
];

fn sweep(sealer: &Sealer) -> Sweep<'_, Sealer> {
    Sweep { sealer, columns: COLUMNS, table: "reseal_cursors", prefix: "access:reseal" }
}

/// This node's heartbeat, which says which key it seals with: started where access gets its sealer,
/// on every node, rotating or not, and kept while access runs (roll-keyring's "Nodes still on the
/// old key"). None without a deployment key.
pub(crate) fn start_heartbeat(db: &code_sql::Db, sealer: Option<&Sealer>) -> Option<Heartbeat> {
    Some(Heartbeat::start(db.clone(), "reseal_cursors", "access:reseal", sealer?))
}

impl Access {
    /// The reseal under the current deployment key; none without one. Not "all" while a read
    /// region's spool may hold rows MACed under another key ([`Access::spool_pending`]).
    pub fn resealed(&self) -> Result<Option<Status>> {
        use roll_keyring::Resealer as _;
        let Some(sealer) = self.config.sealer.as_ref() else { return Ok(None) };
        let now = self.store.db.now_ms()?;
        let mut status = self.store.db.read(|c| sweep(sealer).status_at(c, now))?;
        if status.all && self.store.spool_pending(&sealer.key_id())?.values().any(Option::is_some) {
            status.all = false;
        }
        Ok(Some(status))
    }

    /// Each read region whose spool holds the reseal back, and why (empty with one region, or none
    /// waiting).
    pub fn spool_pending(&self) -> Result<std::collections::BTreeMap<String, String>> {
        use roll_keyring::Resealer as _;
        let Some(sealer) = self.config.sealer.as_ref() else { return Ok(Default::default()) };
        Ok(self.store.spool_pending(&sealer.key_id())?.into_iter().filter_map(|(r, why)| Some((r, why?))).collect())
    }

    /// The home: merge one read region's spooled rows (rolld's `access:spool-merge:<region>`), and
    /// note what's left for the reseal.
    pub fn merge_spool(&self, reader: &roll_region::spool::Reader) -> Result<roll_region::spool::Merged> {
        use roll_keyring::Resealer as _;
        let key = self.config.sealer.as_ref().map(|s| s.key_id()).unwrap_or_default();
        self.store.merge_spool(reader, &key)
    }

    /// A read region the operator retired through roll secrets (`POST /v1/secrets/regions/{region}/retire`):
    /// what its nodes hadn't merged here is a gap (a `spool_gap` row per node, a `spool_retired`
    /// row), and it stops holding the reseal back.
    pub fn retire_spool_region(&self, region: &str, by: &str) -> Result<serde_json::Value> {
        self.store.retire_spool_region(region, by)
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        let now = self.store.db.now_ms()?;
        Ok(self.store.db.write(|c| roll_keyring::reseal::backdate_heartbeats(c, "reseal_cursors", "access:reseal", now))?)
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none is
    /// needed, or one waits for nodes on the old key). Every node may call it; each page is one
    /// write.
    pub fn reseal_page(&self) -> Result<bool> {
        use roll_keyring::Resealer as _;
        let Some(sealer) = self.config.sealer.as_ref().filter(|s| s.rotating()) else { return Ok(false) };
        let now = self.store.db.now_ms()?;
        Ok(self.store.db.write(|c| sweep(sealer).page(c, now))?)
    }

    /// The reseal, a few pages a minute while a rotation leaves values under another key (a pass
    /// waiting for nodes on the old key picks up again once they're gone).
    pub fn start_reseal(self: &Arc<Self>) {
        use roll_keyring::Resealer as _;
        if !self.config.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            code_sql::started().await;
            loop {
                let Some(a) = weak.upgrade() else { return };
                let _ = a
                    .in_background(|a| {
                        for _ in 0..8 {
                            match a.reseal_page() {
                                Ok(true) => {}
                                Ok(false) => break,
                                Err(e) => {
                                    tracing::warn!(error = %e, "access: resealing under the current deployment key");
                                    break;
                                }
                            }
                        }
                        Ok(())
                    })
                    .await;
                drop(a);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }
}

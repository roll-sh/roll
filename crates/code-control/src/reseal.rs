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
//!
//! Beside it, the same node has the sandbox backend reseal what it keeps sealed outside the
//! database ([`SandboxBackend::reseal_kept`]: on Fargate each stopped sandbox's env in S3, every
//! object replaced only while it's the one read), a page at a time after a cursor in
//! `reseal_cursors` (`code:reseal-kept:<key id>`) as the database's are. The reseal's status is
//! both: its counts summed, and `all` only once each pass is done. The kept pass follows the
//! heartbeats as the sweep does: it counts as done only if it started after every node on the old
//! key stopped being live, and begins again once they have; and, as the sweep's, a pass that
//! resealed anything is followed by another, and only one that resealed nothing counts (a start
//! that read an object before the pass and wrote it back after may have put the old key's bytes
//! back).
//!
//! [`SandboxBackend::reseal_kept`]: crate::agents::sandbox::SandboxBackend::reseal_kept

use crate::{Code, Result};
use code_review::secret::Sealer;
use code_sql::OptionalExtension as _;
use roll_keyring::Resealer as _;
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

/// The kept pass's cursor key before the key id.
const KEPT: &str = "code:reseal-kept";

/// Where the sandbox backend's pass is under one key, and what it did.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct KeptCursor {
    /// The last entry a page did.
    after: Option<String>,
    /// Moved onto the key by every pass under it.
    resealed: u64,
    /// Moved by this pass alone; none: a cursor from before passes counted their own, never clean.
    #[serde(default)]
    pass: Option<u64>,
    unopened: u64,
    started_at: i64,
    finished_at: Option<i64>,
    /// The keys the passes under this key opened with between them.
    #[serde(default)]
    opening: Vec<String>,
}

fn kept_cursor(c: &code_sql::Conn<'_>, at: &str) -> code_sql::Result<Option<String>> {
    c.query_row("SELECT value FROM reseal_cursors WHERE key = ?", [at], |r| r.get(0)).optional()
}

impl Code {
    /// The reseal under the current deployment key, the database's and the sandbox backend's
    /// together; none without one.
    pub fn resealed(&self) -> Result<Option<Status>> {
        let Some(sealer) = self.ai.sealer.as_ref() else { return Ok(None) };
        let at = format!("{KEPT}:{}", sealer.key_id());
        let now = self.db.sql().now_ms()?;
        let (db, kept, live_until) = self.db.sql().read(|c| {
            let s = sweep(sealer);
            Ok::<_, code_sql::Error>((s.status_at(c, now)?, kept_cursor(c, &at)?, s.old_keys_live_until(c)?))
        })?;
        let kept = kept.and_then(|v| serde_json::from_str::<KeptCursor>(&v).ok());
        Ok(Some(match kept {
            Some(k) => Status {
                all: db.all && k.finished_at.is_some() && k.unopened == 0 && k.pass == Some(0) && live_until.is_none_or(|l| k.started_at > l),
                resealed: db.resealed + k.resealed,
                unopened: db.unopened + k.unopened,
                finished_at: db.finished_at.zip(k.finished_at).map(|(a, b)| a.max(b)),
                key: db.key,
            },
            // No pass yet: only a node that reseals has one to make.
            None if sealer.rotating() => Status { all: false, finished_at: None, ..db },
            None => db,
        }))
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        let now = self.db.sql().now_ms()?;
        Ok(self.db.sql().write(|c| roll_keyring::reseal::backdate_heartbeats(c, "reseal_cursors", "code:reseal", now))?)
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none is
    /// needed, or one waits for nodes on the old key). Each page is one write.
    pub fn reseal_page(&self) -> Result<bool> {
        let Some(sealer) = self.ai.sealer.as_ref().filter(|s| s.rotating()) else { return Ok(false) };
        let now = self.db.sql().now_ms()?;
        Ok(self.db.sql().write(|c| sweep(sealer).page(c, now))?)
    }

    /// One page of the sandbox backend's reseal of what it keeps outside the database: `false`
    /// once a pass under the current key is finished (or none is needed, or one waits for nodes on
    /// the old key). Its cursor moves only from where this page read it.
    pub async fn reseal_kept_page(&self) -> Result<bool> {
        let Some(sealer) = self.ai.sealer.as_ref().filter(|s| s.rotating()) else { return Ok(false) };
        let (key, opening) = (sealer.key_id(), sealer.opening_ids());
        let at = format!("{KEPT}:{key}");
        let now = self.db.sql().now_ms()?;
        let (read, live_until) = self.db.sql().read(|c| Ok::<_, code_sql::Error>((kept_cursor(c, &at)?, sweep(sealer).old_keys_live_until(c)?)))?;
        let fresh = || KeptCursor { started_at: now, opening: opening.clone(), pass: Some(0), ..Default::default() };
        let mut cur = read.as_deref().and_then(|v| serde_json::from_str::<KeptCursor>(v).ok()).unwrap_or_else(fresh);
        if cur.finished_at.is_some() {
            // As the database's: wait while a node on the old key may be live, then once more; and
            // after a pass that moved anything, once more to confirm.
            match roll_keyring::reseal::again(cur.started_at, &cur.opening, cur.pass, cur.unopened, &opening, live_until, now) {
                Some(had) => cur = KeptCursor { opening: had, resealed: cur.resealed, ..fresh() },
                None => return Ok(false),
            }
        }
        let page = match &self.sandboxes.backend {
            Some(b) => b.reseal_kept(cur.after.as_deref()).await.map_err(|e| crate::Error::Internal(anyhow::anyhow!("the sandbox backend: {e}")))?,
            None => None,
        };
        let page = page.unwrap_or_default();
        cur.resealed += page.resealed;
        cur.pass = cur.pass.map(|p| p + page.resealed);
        cur.unopened += page.unopened;
        cur.after = page.last;
        if cur.after.is_none() {
            cur.finished_at = Some(now);
        }
        let more = cur.finished_at.is_none();
        let v = serde_json::to_string(&cur).expect("serializes");
        self.db.sql().write(|c| {
            if kept_cursor(c, &at)? != read {
                return Ok::<_, code_sql::Error>(());
            }
            c.execute("INSERT INTO reseal_cursors (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [at.as_str(), v.as_str()])?;
            Ok(())
        })?;
        Ok(more)
    }

    /// The reseal, a few pages a minute on the node that holds the `reseal` singleton, while a
    /// rotation leaves values under another key: the database's, then the sandbox backend's (a
    /// pass waiting for nodes on the old key picks up again once they're gone).
    pub fn start_reseal(&self) {
        let (Some(me), Ok(rt)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        if !self.ai.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        let weak = Arc::downgrade(&me);
        drop(me);
        rt.spawn(async move {
            loop {
                let Some(code) = weak.upgrade() else { return };
                let c = code.clone();
                let held = tokio::task::spawn_blocking(move || {
                    if !c.singleton(SINGLETON) {
                        return false;
                    }
                    for _ in 0..8 {
                        match c.reseal_page() {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => {
                                tracing::warn!(error = %e, "roll code: resealing under the current deployment key");
                                break;
                            }
                        }
                    }
                    true
                })
                .await
                .unwrap_or(false);
                if held {
                    for _ in 0..4 {
                        match code.reseal_kept_page().await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => {
                                tracing::warn!(error = %e, "roll code: resealing what sandboxes start with under the current deployment key");
                                break;
                            }
                        }
                    }
                }
                drop(code);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }
}

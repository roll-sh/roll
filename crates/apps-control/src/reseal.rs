//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"): every value roll
//! apps keeps sealed that opens only with a key other than the current one (the rotation's
//! previous or next key, or a node's former key file) is opened and sealed again with the current
//! one, so `ROLL_SECRET_KEY_PREVIOUS` can go. That's what is never written again: deployments'
//! variable snapshots (what a rollback restores), registry and Git logins, notification and drain
//! targets, link credentials, a template preview's passwords, saved queries' earlier versions, people's query history and a converge record's source,
//! beside the variables and tokens themselves. A saved query's links' kept results aren't resealed
//! but dropped (they can be megabytes, and their next read runs the query again).
//!
//! The pass is roll-keyring's ([`roll_keyring::reseal`]: pages of 250, one write each, a cursor
//! per current key in `state` as `apps:reseal:<key id>`, each value replaced only while it's still
//! the one read). Only a node that seals with the rotation's new key reseals ([`Sealer::rotating`]:
//! an older key opens, no next key is set).

use super::*;
use crate::data_source::aad_suffix;
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};

/// What [`Store::resealed`] says of the current key.
pub type Resealed = Status;

const COLUMNS: &[Column<()>] = &[
    Column::new("variables", &["service", "env", "name"], "sealed", (), |v| format!("{}/{}/{}", v[0], v[1], v[2])),
    Column::new("deploy_vars", &["deployment"], "sealed", (), |v| format!("snapshot:{}", v[0])),
    Column::new("deploy_overrides", &["deployment"], "vars", (), |v| format!("deploy-overrides:{}", v[0])),
    Column::new("registry_auth", &["service"], "sealed", (), |v| format!("registry:{}", v[0])),
    Column::new("git_auth", &["service"], "sealed", (), |v| format!("git:{}", v[0])),
    Column::new("notify_targets", &["id"], "url_sealed", (), |v| format!("notify:{}:url", v[0])),
    Column::new("notify_targets", &["id"], "secret_sealed", (), |v| format!("notify:{}:secret", v[0])),
    Column::new("log_drains", &["id"], "url_sealed", (), |v| format!("drain:{}:url", v[0])),
    Column::new("log_drains", &["id"], "secret_sealed", (), |v| format!("drain:{}:secret", v[0])),
    Column::new("log_drains", &["id"], "headers_sealed", (), |v| format!("drain:{}:headers", v[0])),
    Column::new("links", &["service", "kind", "ref"], "minted", (), |v| format!("link:{}:{}:{}", v[0], v[1], v[2])),
    Column::new("link_revocations", &["service", "kind", "ref", "hash"], "sealed", (), |v| format!("link-revoke:{}:{}:{}", v[0], v[1], v[2])),
    Column::new("env_branches", &["service", "env", "kind", "ref"], "vars", (), |v| format!("branch:{}:{}:{}:{}", v[0], v[1], v[2], v[3])),
    Column::new("copy_follows", &["id"], "source", (), |v| format!("copy-follow:{}", v[0])),
    Column::new("trace_ingest", &["service", "env"], "sealed", (), |v| format!("trace:{}:{}", v[0], v[1])),
    Column::new("runtime_config", &["service", "env"], "sealed", (), |v| format!("config:{}:{}", v[0], v[1])),
    Column::new("runtime_config", &["service", "env"], "previous", (), |v| format!("config:{}:{}", v[0], v[1])),
    Column::new("oidc_access", &["service", "env"], "sealed", (), |v| format!("oidc:{}:{}", v[0], v[1])),
    Column::new("next_cache_tokens", &["service", "env"], "sealed", (), |v| format!("next-cache:{}:{}", v[0], v[1])),
    Column::new("build_cache_tokens", &["project", "ns"], "sealed", (), |v| format!("build-cache:{}:{}", v[0], v[1])),
    Column::new("provenance_keys", &["project"], "sealed", (), |v| format!("provenance:{}", v[0])),
    // Each bound to its source past a template's (`data_source.rs`).
    Column::new("saved_queries", &["id"], "sealed", (), |v| format!("saved-query:{}/{}/{}{}", v[1], v[2], v[0], aad_suffix(&v[3]))).more(&["service", "env", "source"]),
    Column::new("saved_query_versions", &["id"], "sealed", (), |v| format!("saved-query-version:{}/{}/{}/{}{}", v[1], v[2], v[3], v[0], aad_suffix(&v[4]))).more(&["service", "env", "saved", "source"]),
    Column::new("query_history", &["id"], "sealed", (), |v| format!("query-history:{}/{}/{}/{}{}", v[1], v[2], v[3], v[0], aad_suffix(&v[4]))).more(&["service", "env", "person", "source"]),
    Column::new("form_submissions", &["id"], "fields_sealed", (), |v| format!("form:{}/{}/{}/{}", v[1], v[2], v[3], v[0])).more(&["service", "env", "form"]),
    Column::new("state", &["key"], "value", (), |_| "ssh:host_key".to_string()).only("key = 'ssh_host_key'"),
    // A converge record (`template_rotate.rs`): its source, sealed for its service, environment and id.
    Column {
        inner: Some("source"),
        ..Column::new("state", &["key"], "value", (), |v| {
            let (svc_env, id) = (v[0].strip_prefix("template-converge:").unwrap_or(""), v.get(1).map_or("", String::as_str));
            format!("template-converge:{svc_env}:{id}")
        })
        .only("key LIKE 'template-converge:%'")
    },
];

impl roll_keyring::Resealer for Sealer {
    type Which = ();

    fn key_id(&self) -> String {
        Sealer::key_id(self)
    }

    fn opening_ids(&self) -> Vec<String> {
        Sealer::opening_ids(self)
    }

    fn rotating(&self) -> bool {
        Sealer::rotating(self)
    }

    fn reseal(&self, _: (), aad: &str, sealed: &str) -> roll_keyring::Reseal {
        if self.opens_current(aad, sealed) {
            return roll_keyring::Reseal::Current;
        }
        match self.open(aad, sealed) {
            Ok(value) => roll_keyring::Reseal::New(self.seal(aad, &zeroize::Zeroizing::new(value))),
            Err(_) => roll_keyring::Reseal::Unopened,
        }
    }
}

impl Store {
    fn sweep(&self) -> Sweep<'_, Sealer> {
        Sweep { sealer: &self.sealer, columns: COLUMNS, table: "state", prefix: "apps:reseal" }
    }

    /// This node's heartbeat, which says which key it seals with: started with the store, on
    /// every node, rotating or not (roll-keyring's "Nodes still on the old key").
    pub(crate) fn start_heartbeat(db: &Db, sealer: &Sealer) -> Heartbeat {
        Heartbeat::start(db.clone(), "state", "apps:reseal", sealer)
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        self.write(|c| Ok(roll_keyring::reseal::backdate_heartbeats(c, "state", "apps:reseal", now)?))
    }

    /// The reseal's state under the current key.
    pub fn resealed(&self) -> Result<Resealed> {
        let now = self.db.now_ms()?;
        Ok(self.db.read(|c| self.sweep().status_at(c, now))?)
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none
    /// is needed, or one waits for nodes on the old key). Every node may call it; each page is one
    /// write.
    pub fn reseal_page(&self) -> Result<bool> {
        if !self.sealer.rotating() {
            return Ok(false);
        }
        let now = self.db.now_ms()?;
        self.execute("DELETE FROM query_results WHERE key_id <> ?", [self.sealer.key_id()])?;
        self.write(|c| Ok(self.sweep().page(c, now)?))
    }
}

//! Rotating a project's data key (docs/secrets.md, "Rotating a project's data key").
//!
//! A project holds one current data key, which seals, and older ones kept only until nothing is
//! sealed under them. The ring is stored sealed in `projects.dek` (`v2:`, crypto.rs), wrapped by the
//! customer's key as before where one wraps it. Each value sealed by a key other than the project's
//! first names that key's id in front of its ciphertext; associated data stays bound to the row.
//!
//! A rotation makes a new current key. The sweeper then re-encrypts everything sealed under the
//! project's data key ([`SEALED`]: values and their history, change requests' pending values,
//! managed credentials' parts, registrations' keys and credentials, …) in bounded batches, each
//! claimed for one node in the write that stores the batch before the next is acted on, every row
//! a compare-and-swap so a concurrent write wins. Once a whole round finds every row under the
//! current key, and it began [`Secrets::rekey_grace_ms`] after the rotation (longer than any
//! request holds a key ring it read), the older keys are destroyed and that's in the audit log. A
//! row that opens with no key held keeps the older keys (nothing is destroyed while one can't be
//! read) and is counted in the project's answer.
//!
//! Projects take turns: each sweep takes those whose turn came longest ago, and each gets a share
//! of the sweep's rows. A project whose pass got nowhere (its ring didn't open: a customer's key
//! revoked mid-rotation; or a round found nothing to move but rows that open with no key) waits
//! before its next turn, a minute doubling up to an hour, and says why in its answer and in
//! health: it never holds back another tenant's rotation.

use crate::access::{Action, Caller, Scope};
use crate::crypto::{CryptoError, Dek, Rekeyed};
use crate::{Error, Result, Secrets, audit, kms};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use code_sql::{OptionalExtension, Value as Cell, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// Rows of one table a batch reads, re-encrypts and writes back in one write.
const BATCH: usize = 500;
/// Rows a node looks at in one sweep (30 s apart in rolld), across projects.
pub(crate) const ROWS_PER_PASS: usize = 20_000;
/// How long a node's claim on a project's re-encryption lasts without a batch renewing it.
const CLAIM_MS: i64 = 120_000;
/// Projects one sweep takes turns on.
const PROJECTS_PER_PASS: usize = 20;
/// A stuck project's first wait before its next turn; it doubles up to [`STUCK_MAX_MS`].
const STUCK_FIRST_MS: i64 = 60_000;
const STUCK_MAX_MS: i64 = 3_600_000;
/// The default of [`Secrets::rekey_grace_ms`].
pub(crate) const GRACE_MS: i64 = 600_000;

/// Who the audit log says destroyed the older keys.
const ROLL: &str = "roll:data-key";

/// How a sealed column is read back.
enum Form {
    /// The column's bytes are one value sealed with the data key, bound to what `aad` makes of the
    /// project and the row's `order` then `with` columns.
    Bytes(fn(&str, &[Cell]) -> String),
    /// JSON (text, or bytes) holding sealed values in base64: `rekey` re-encrypts those inside it
    /// and says whether any changed.
    Json(fn(&Dek, &str, &[Cell], &mut Json) -> std::result::Result<bool, CryptoError>),
}

/// One column sealed with a project's data key.
struct Sealed {
    table: &'static str,
    column: &'static str,
    /// Unique within a project together, in an index after `project_id` where the table is big: a
    /// round reads the table in this order and resumes after the last row it read.
    order: &'static [&'static str],
    /// Other columns the associated data names.
    with: &'static [&'static str],
    form: Form,
}

fn text(r: &[Cell], i: usize) -> &str {
    match r.get(i) {
        Some(Cell::Text(s)) => s,
        _ => "",
    }
}

fn int(r: &[Cell], i: usize) -> i64 {
    match r.get(i) {
        Some(Cell::Int(n)) => *n,
        _ => -1,
    }
}

/// Everything sealed with a project's data key. The X25519 boxes of value requests' answers and
/// one-time shares are sealed to someone else's key, backups to their recipient's, and the
/// issuer's and digest keys have data keys of their own: none of them is here.
/// `every_seal_with_a_project_data_key_is_re_encrypted` checks no file seals with one unlisted.
const SEALED: &[Sealed] = &[
    Sealed { table: "secrets", column: "value", order: &["id"], with: &["version"], form: Form::Bytes(|p, r| crate::crypto::value_aad(p, text(r, 0), int(r, 1))) },
    // In the index on (project_id, seq), which ends in the key: a project's history in order.
    Sealed { table: "versions", column: "value", order: &["seq", "secret_id", "version"], with: &[], form: Form::Bytes(|p, r| crate::crypto::value_aad(p, text(r, 1), int(r, 2))) },
    Sealed { table: "secrets", column: "link_state", order: &["id"], with: &[], form: Form::Json(credential_parts) },
    Sealed { table: "requests", column: "ops", order: &["id"], with: &[], form: Form::Json(pending_values) },
    Sealed { table: "leases", column: "handle", order: &["id"], with: &["link"], form: Form::Json(github_token) },
    Sealed { table: "transit_keys", column: "versions", order: &["id"], with: &[], form: Form::Json(transit_versions) },
    Sealed { table: "environments", column: "notify_url", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::notices::notify_aad(p, text(r, 0))) },
    Sealed { table: "value_requests", column: "seal_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::value_requests::key_aad(p, text(r, 0))) },
    Sealed { table: "cas", column: "private_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::pki::aad(p, text(r, 0))) },
    // A root's older keys, while their certificates last (a renewal with a new key).
    Sealed { table: "ca_previous", column: "private_key", order: &["ca_id", "generation"], with: &[], form: Form::Bytes(|p, r| crate::pki::previous_aad(p, text(r, 0), int(r, 1) as u32)) },
    Sealed { table: "ssh_cas", column: "private_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::ssh::aad(p, text(r, 0))) },
    Sealed { table: "acme_bindings", column: "hmac", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::acme::bindings::eab_aad(p, text(r, 0))) },
    Sealed { table: "est_bindings", column: "secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::est::secret_aad(p, text(r, 0))) },
    Sealed { table: "est_proxies", column: "secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::est_proxy::secret_aad(p, text(r, 0))) },
    Sealed { table: "scep_ras", column: "private_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::scep::ra_aad(p, text(r, 0))) },
    Sealed { table: "scep_bindings", column: "webhook_url", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::scep::webhook_aad(p, text(r, 0), "url")) },
    Sealed { table: "scep_bindings", column: "webhook_secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::scep::webhook_aad(p, text(r, 0), "secret")) },
    Sealed { table: "saas_rotators", column: "credential", order: &["id"], with: &["vendor", "target"], form: Form::Bytes(|p, r| crate::saas::aad(p, text(r, 0), text(r, 1), text(r, 2))) },
    Sealed {
        table: "public_certs",
        column: "dns_credential",
        order: &["id"],
        with: &["dns_provider"],
        form: Form::Bytes(|p, r| crate::public_certs::aad(p, text(r, 0), &format!("dns:{}", text(r, 1)))),
    },
    Sealed {
        table: "public_certs",
        column: "eab_key",
        order: &["id"],
        with: &["directory"],
        form: Form::Bytes(|p, r| crate::public_certs::aad(p, text(r, 0), &format!("eab:{}", text(r, 1)))),
    },
    Sealed { table: "public_certs", column: "certificate", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::public_certs::aad(p, text(r, 0), "certificate")) },
    // A renewal moves the certificate here as it was sealed.
    Sealed { table: "public_certs", column: "previous_certificate", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::public_certs::aad(p, text(r, 0), "certificate")) },
    Sealed { table: "public_cert_accounts", column: "credentials", order: &["directory"], with: &[], form: Form::Bytes(|p, r| crate::public_certs::account_aad(p, text(r, 0))) },
    Sealed { table: "rotators", column: "url", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::rotators::aad(p, text(r, 0), "url")) },
    Sealed { table: "rotators", column: "secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::rotators::aad(p, text(r, 0), "secret")) },
    Sealed { table: "outside_dbs", column: "url", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::outside::aad(p, text(r, 0))) },
    Sealed { table: "outside_dbs", column: "url_next", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::outside::next_aad(p, text(r, 0))) },
    Sealed { table: "github_apps", column: "private_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::github_app::key_aad(p, text(r, 0))) },
    Sealed { table: "syncs", column: "secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::syncs::secret_aad(p, text(r, 0))) },
    Sealed { table: "syncs", column: "urls", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::syncs::urls_aad(p, text(r, 0))) },
    Sealed { table: "audit_sinks", column: "secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::sinks::sink_aad(p, text(r, 0))) },
    Sealed { table: "audit_sinks", column: "token", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::sinks::token_aad(p, text(r, 0))) },
    Sealed { table: "snowflake_accounts", column: "admin_key", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::snowflake::aad(p, text(r, 0))) },
    Sealed { table: "atlas_projects", column: "client_secret", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::atlas::aad(p, text(r, 0))) },
    Sealed { table: "directories", column: "bind_password", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::directories::aad(p, text(r, 0))) },
    Sealed { table: "kubernetes_clusters", column: "token", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::kubernetes::aad(p, text(r, 0), "token")) },
    Sealed { table: "kubernetes_clusters", column: "ca", order: &["id"], with: &[], form: Form::Bytes(|p, r| crate::kubernetes::aad(p, text(r, 0), "ca")) },
];

/// One base64 field of a JSON document, re-encrypted in place when an older key sealed it.
fn field(dek: &Dek, aad: &str, j: &mut Json, name: &str, url_safe: bool) -> std::result::Result<bool, CryptoError> {
    let Some(s) = j.get(name).and_then(Json::as_str) else { return Ok(false) };
    let ct = if url_safe { URL_SAFE_NO_PAD.decode(s) } else { STANDARD.decode(s) }.map_err(|_| CryptoError::Open)?;
    match dek.rekey(aad, &ct)? {
        Rekeyed::Current => Ok(false),
        Rekeyed::New(n) => {
            j[name] = Json::String(if url_safe { URL_SAFE_NO_PAD.encode(n) } else { STANDARD.encode(n) });
            Ok(true)
        }
    }
}

/// A managed credential's parts (write.rs, `seal_parts`).
fn credential_parts(dek: &Dek, p: &str, _: &[Cell], j: &mut Json) -> std::result::Result<bool, CryptoError> {
    let Some(id) = j.get("credential").and_then(Json::as_str).map(String::from) else { return Ok(false) };
    field(dek, &format!("roll-secrets:credential:{p}:{id}"), j, "sealed", false)
}

/// A change request's proposed values (requests.rs), each bound to the request and its place.
fn pending_values(dek: &Dek, _: &str, r: &[Cell], j: &mut Json) -> std::result::Result<bool, CryptoError> {
    let mut changed = false;
    for (n, op) in j.as_array_mut().into_iter().flatten().enumerate() {
        changed |= field(dek, &crate::crypto::request_aad(text(r, 0), n), op, "value", false)?;
    }
    Ok(changed)
}

/// A GitHub App lease's token, kept to revoke it (github_app.rs).
fn github_token(dek: &Dek, p: &str, r: &[Cell], j: &mut Json) -> std::result::Result<bool, CryptoError> {
    let Ok(link) = serde_json::from_str::<crate::links::Link>(text(r, 1)) else { return Ok(false) };
    if link.kind != crate::github_app::KIND {
        return Ok(false);
    }
    field(dek, &crate::github_app::token_aad(p, &link.r#ref), j, "token", false)
}

/// An encryption key's versions (transit.rs).
fn transit_versions(dek: &Dek, p: &str, r: &[Cell], j: &mut Json) -> std::result::Result<bool, CryptoError> {
    let mut changed = false;
    for v in j.as_array_mut().into_iter().flatten() {
        let Some(n) = v.get("v").and_then(Json::as_u64).and_then(|n| u32::try_from(n).ok()) else { return Err(CryptoError::Open) };
        changed |= field(dek, &crate::transit::version_aad(p, text(r, 0), n), v, "key", true)?;
    }
    Ok(changed)
}

/// What a row's sealed cell holds now.
enum Found {
    Current,
    /// Sealed again under the current key: the cell to store.
    New(Cell),
    /// Opens with no key held, or isn't what it should be.
    Broken,
}

fn rekey_cell(s: &Sealed, dek: &Dek, project: &str, row: &[Cell], cell: &Cell) -> Found {
    match (&s.form, cell) {
        (Form::Bytes(aad), Cell::Blob(ct)) => match dek.rekey(&aad(project, row), ct) {
            Ok(Rekeyed::Current) => Found::Current,
            Ok(Rekeyed::New(n)) => Found::New(Cell::Blob(n)),
            Err(_) => Found::Broken,
        },
        (Form::Json(rekey), Cell::Text(_) | Cell::Blob(_)) => {
            let bytes: &[u8] = match cell {
                Cell::Text(t) => t.as_bytes(),
                Cell::Blob(b) => b,
                _ => unreachable!(),
            };
            let Ok(mut j) = serde_json::from_slice::<Json>(bytes) else { return Found::Broken };
            match rekey(dek, project, row, &mut j) {
                Ok(false) => Found::Current,
                Ok(true) => {
                    let out = serde_json::to_string(&j).expect("JSON");
                    Found::New(if matches!(cell, Cell::Blob(_)) { Cell::Blob(out.into_bytes()) } else { Cell::Text(out) })
                }
                Err(_) => Found::Broken,
            }
        }
        _ => Found::Broken,
    }
}

fn to_cell(j: &Json) -> Cell {
    match j {
        Json::Number(n) => n.as_i64().map_or(Cell::Null, Cell::Int),
        Json::String(s) => Cell::Text(s.clone()),
        _ => Cell::Null,
    }
}

fn to_json(c: &Cell) -> Json {
    match c {
        Cell::Int(n) => Json::from(*n),
        Cell::Text(s) => Json::String(s.clone()),
        _ => Json::Null,
    }
}

/// Where a project's re-encryption is (`projects.rekey_cursor`): the table of [`SEALED`] and the
/// row it resumes after, and what this round found so far.
#[derive(Serialize, Deserialize, Default)]
struct Cursor {
    #[serde(default)]
    e: usize,
    #[serde(default)]
    after: Vec<Json>,
    /// Some row this round wasn't under the current key (re-encrypted, or a concurrent write won).
    #[serde(default)]
    dirty: bool,
    /// Rows this round that open with no key held.
    #[serde(default)]
    broken: u64,
    /// The last whole round's broken rows, for the project's answer.
    #[serde(default)]
    last_broken: u64,
    /// When this round began.
    #[serde(default)]
    started: i64,
}

/// A project's data keys, as `GET …/kms` answers them (no key material).
#[derive(Debug, Serialize)]
pub struct DataKeys {
    /// The current key's id: 0 is the project's first.
    pub current: u32,
    /// Older keys still held, until nothing is sealed under them.
    pub older: Vec<u32>,
    /// When the current key was made by a rotation (unix ms).
    pub rotated_at: Option<i64>,
    /// Sealed things still under an older key (rows of values and history, requests, credentials…).
    pub left: u64,
    /// Of those, ones that open with no key the project holds: the older keys are kept for them.
    pub unreadable: u64,
    /// Why re-encrypting got nowhere on its last turn, and when it's tried again (unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stuck: Option<Stuck>,
}

/// A project whose re-encryption got nowhere on its last turn.
#[derive(Debug, Clone, Serialize)]
pub struct Stuck {
    pub why: String,
    pub retry_at: i64,
}

/// How a project's turn ended.
enum Turn {
    /// It moved rows, or read on through a round: its next turn comes as usual.
    Going,
    /// A clean round, before the grace after the rotation ended: nothing to do until then.
    Waiting(i64),
    /// It got nowhere: why.
    Stuck(String),
}

impl Secrets {
    /// How long after a rotation the older keys may be destroyed at the earliest (tests shorten it).
    pub fn set_rekey_grace_ms(&self, ms: i64) {
        self.rekey_grace_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    fn rekey_grace_ms(&self) -> i64 {
        self.rekey_grace_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `project`'s data keys and how far a rotation's re-encryption is (admin).
    pub fn data_keys(&self, project: &str, caller: &Caller) -> Result<DataKeys> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let dek = self.project(project)?;
        let (rotated_at, cursor, why, retry_at): (Option<i64>, Option<String>, Option<String>, Option<i64>) =
            self.db.read(|c| c.query_row("SELECT dek_rotated_at, rekey_cursor, rekey_stuck, rekey_retry_at FROM projects WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        let older = dek.old_ids();
        let left = if older.is_empty() { 0 } else { self.left_under_older(project, &dek)? };
        let unreadable = cursor.and_then(|c| serde_json::from_str::<Cursor>(&c).ok()).map_or(0, |c| c.last_broken.max(c.broken));
        let stuck = why.filter(|_| !older.is_empty()).map(|why| Stuck { why, retry_at: retry_at.unwrap_or(0) });
        Ok(DataKeys { current: dek.current_id(), older, rotated_at, left, unreadable: if left == 0 { 0 } else { unreadable }, stuck })
    }

    /// Projects whose re-encryption got nowhere on their last turn (health): `(project, why, retry_at)`.
    pub(crate) fn rekey_stuck(&self) -> Result<Vec<(String, Stuck)>> {
        Ok(self.db.read(|c| {
            c.query("SELECT project_id, rekey_stuck, COALESCE(rekey_retry_at, 0) FROM projects WHERE rekey_since IS NOT NULL AND rekey_stuck IS NOT NULL ORDER BY project_id", (), |r| {
                Ok((r.get(0)?, Stuck { why: r.get(1)?, retry_at: r.get(2)? }))
            })
        })?)
    }

    /// How many sealed things of `project` an older key still seals: by the key id in front of
    /// each (JSON ones opened to read it), nothing decrypted.
    fn left_under_older(&self, project: &str, dek: &Dek) -> Result<u64> {
        let (mut n, current) = (0, dek.current_only());
        for s in SEALED {
            let mut after: Vec<Cell> = vec![];
            loop {
                let rows = self.db.read(|c| page(c, s, project, &after, 2_000))?;
                for (row, cell) in &rows {
                    n += match (&s.form, cell) {
                        (Form::Bytes(_), Cell::Blob(ct)) => u64::from(!dek.is_current(ct)),
                        _ => u64::from(!matches!(rekey_cell(s, &current, project, row, cell), Found::Current)),
                    };
                }
                match rows.last() {
                    Some((row, _)) if rows.len() == 2_000 => after = row[..s.order.len()].to_vec(),
                    _ => break,
                }
            }
        }
        Ok(n)
    }

    /// Make a new current data key for `project` and start re-encrypting what older keys sealed
    /// (admin, audited). The new ring is sealed as the project's data key is: by the deployment key,
    /// and wrapped again by the customer's key where one wraps it (asked now, outside any write).
    /// 409 while a rotation's re-encryption is still under way.
    pub fn rotate_data_key(&self, project: &str, caller: &Caller) -> Result<DataKeys> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let keys = self.keys()?;
        let stored: String = self.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get(0)))?;
        let inner = self.unwrap.inner_fresh(project, &stored)?;
        let (dek, _) = keys.open_dek(project, &inner)?;
        if !dek.old_ids().is_empty() {
            return Err(Error::Conflict("rekeying", "the project's last data key rotation is still re-encrypting what the older key sealed: rotate again once it's done (GET …/kms says how much is left)".into()));
        }
        let next = dek.rotated();
        let ring = keys.seal_ring(project, &next);
        let sealed = match kms::wrapped_by(&stored) {
            Some(k) => self.unwrap.rewrap(&k, project, keys.current_id(), &ring)?,
            None => ring,
        };
        let now = self.db.now_ms()?;
        let summary = format!("rotated the project's data key: data key {} seals from now on; data key {} is kept until everything it sealed is re-encrypted, then destroyed", next.current_id(), dek.current_id());
        self.db.write(|c| {
            let n = c.execute(
                "UPDATE projects SET dek = ?, kek_id = ?, dek_rotated_at = ?, rekey_since = ?, rekey_claim = NULL, rekey_claimed_at = NULL, rekey_cursor = NULL, rekey_retry_at = NULL, rekey_failures = 0, rekey_stuck = NULL WHERE project_id = ? AND dek = ?",
                params![sealed, keys.current_id(), now, now, project, stored],
            )?;
            if n == 0 {
                return Err(Error::Conflict("conflict", "the project's data key changed meanwhile: try again".into()));
            }
            audit::record(c, keys, project, caller, "project.data_key", None, None, &[], &summary, now)
        })?;
        self.unwrap.forget(&stored);
        self.data_keys(project, caller)
    }

    /// One sweep's re-encryption: projects whose older data keys are still held, those whose turn
    /// came longest ago first (one that got nowhere waits out its backoff), each claimed for this
    /// node and given a share of the [`ROWS_PER_PASS`] rows looked at, [`BATCH`] rows at a time.
    /// How many rows it re-encrypted (the sweeper's step; public for the bench).
    pub fn rekey_data_keys(&self) -> usize {
        let Ok(now) = self.db.now_ms() else { return 0 };
        let rows: Vec<String> = self
            .db
            .read(|c| {
                c.query(
                    &format!("SELECT project_id FROM projects WHERE rekey_since IS NOT NULL AND COALESCE(rekey_claimed_at, 0) < ? AND COALESCE(rekey_retry_at, 0) <= ? ORDER BY COALESCE(rekey_turn_at, 0), rekey_since LIMIT {PROJECTS_PER_PASS}"),
                    [now - CLAIM_MS, now],
                    |r| r.get(0),
                )
            })
            .unwrap_or_default();
        let (mut budget, mut moved, mut left) = (ROWS_PER_PASS, 0, rows.len());
        for project in rows {
            if budget == 0 {
                break;
            }
            // Its share of what's left; what it doesn't use goes to those after it.
            let mut share = (budget / left.max(1)).max(BATCH).min(budget);
            let before = share;
            left -= 1;
            match self.rekey_project(&project, &mut share) {
                Ok(n) => moved += n,
                Err(e) => tracing::warn!(%project, "re-encrypting a project's values after its data key rotated: {e}"),
            }
            budget -= before - share;
        }
        moved
    }

    fn rekey_project(&self, project: &str, budget: &mut usize) -> Result<usize> {
        let now = self.db.now_ms()?;
        let token = crate::names::new_id("rk", 16);
        // Claimed before anything is read: two nodes never work on one project at once.
        let claimed = self.db.write(|c| {
            c.execute(
                "UPDATE projects SET rekey_claim = ?, rekey_claimed_at = ? WHERE project_id = ? AND rekey_since IS NOT NULL AND COALESCE(rekey_claimed_at, 0) < ?",
                params![token, now, project, now - CLAIM_MS],
            )
        })?;
        if claimed != 1 {
            return Ok(0);
        }
        let res = self.rekey_claimed(project, &token, budget);
        let (moved, turn) = match &res {
            Ok((n, turn)) => (*n, turn),
            Err(e) => (0, &Turn::Stuck(format!("its data key didn't open: {e}").chars().take(300).collect())),
        };
        // Let go at the end of the turn (one that destroyed the older key already did), so the next
        // sweep of any node goes on from the cursor; a node that dies lets go when it lapses. Its
        // next turn comes after the others', later still when this one got nowhere.
        let at = self.db.now_ms()?;
        self.db.write(|c| match turn {
            Turn::Stuck(why) => {
                let failures: i64 = c.query_row("SELECT COALESCE(rekey_failures, 0) FROM projects WHERE project_id = ? AND rekey_claim = ?", [project, &token], |r| r.get(0)).optional()?.unwrap_or(0);
                let wait = STUCK_FIRST_MS.saturating_mul(1 << failures.clamp(0, 10)).min(STUCK_MAX_MS);
                c.execute(
                    "UPDATE projects SET rekey_claim = NULL, rekey_claimed_at = NULL, rekey_turn_at = ?, rekey_failures = ?, rekey_retry_at = ?, rekey_stuck = ? WHERE project_id = ? AND rekey_claim = ?",
                    params![at, failures + 1, at + wait, why, project, token],
                )
            }
            Turn::Waiting(until) => c.execute(
                "UPDATE projects SET rekey_claim = NULL, rekey_claimed_at = NULL, rekey_turn_at = ?, rekey_failures = 0, rekey_retry_at = ?, rekey_stuck = NULL WHERE project_id = ? AND rekey_claim = ?",
                params![at, until, project, token],
            ),
            Turn::Going => c.execute(
                "UPDATE projects SET rekey_claim = NULL, rekey_claimed_at = NULL, rekey_turn_at = ?, rekey_failures = 0, rekey_retry_at = NULL, rekey_stuck = NULL WHERE project_id = ? AND rekey_claim = ?",
                params![at, project, token],
            ),
        })?;
        res.map(|_| moved)
    }

    fn rekey_claimed(&self, project: &str, token: &str, budget: &mut usize) -> Result<(usize, Turn)> {
        let keys = self.keys()?;
        let now = self.db.now_ms()?;
        let (since, cursor): (i64, Option<String>) = self.db.read(|c| c.query_row("SELECT rekey_since, rekey_cursor FROM projects WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut cur = cursor.and_then(|c| serde_json::from_str::<Cursor>(&c).ok()).unwrap_or(Cursor { started: now, ..Default::default() });
        // The ring as stored now (a deleted project's too, in its window): the claim holder alone
        // changes which keys it holds from here on.
        let dek = self.stored_key(project)?;
        let mut moved = 0;
        if dek.old_ids().is_empty() {
            self.db.write(|c| c.execute("UPDATE projects SET rekey_since = NULL, rekey_claim = NULL, rekey_claimed_at = NULL, rekey_cursor = NULL, rekey_stuck = NULL WHERE project_id = ? AND rekey_claim = ?", params![project, token]))?;
            return Ok((0, Turn::Going));
        }
        while *budget > 0 {
            let Some(s) = SEALED.get(cur.e) else {
                // A round is over.
                let clean = !cur.dirty && cur.broken == 0;
                let grace = since + self.rekey_grace_ms();
                if clean && cur.started >= grace {
                    self.destroy_older(project, token, keys)?;
                    return Ok((moved, Turn::Going));
                }
                // Rows that don't open keep the older keys: say how many, and wait for a change.
                let (wait, broken) = (!cur.dirty, cur.broken);
                // A clean round before the grace ends: the next one isn't read before it (its turn
                // waits), so that's when it begins.
                let now = self.db.now_ms()?;
                let started = if wait && broken == 0 { now.max(grace) } else { now };
                cur = Cursor { started, last_broken: broken, ..Default::default() };
                if wait {
                    // Nothing more to move until the grace passes, or a row that doesn't open is
                    // written again: the next round starts then (a stuck one after its backoff).
                    self.store_cursor(project, token, &cur)?;
                    let turn = match broken {
                        0 => Turn::Waiting(grace),
                        n => Turn::Stuck(format!("{} open{} with no key the project holds, so its older data key is kept", crate::write::plural(n as usize, "sealed row"), if n == 1 { "s" } else { "" })),
                    };
                    return Ok((moved, turn));
                }
                continue;
            };
            let after: Vec<Cell> = cur.after.iter().map(to_cell).collect();
            let take = BATCH.min(*budget);
            let rows = self.db.read(|c| page(c, s, project, &after, take))?;
            *budget = budget.saturating_sub(rows.len().max(1));
            let mut writes: Vec<(Vec<Cell>, Cell, Cell)> = vec![];
            for (row, cell) in &rows {
                match rekey_cell(s, &dek, project, row, cell) {
                    Found::Current => {}
                    Found::New(n) => writes.push((row[..s.order.len()].to_vec(), cell.clone(), n)),
                    Found::Broken => cur.broken += 1,
                }
            }
            cur.dirty |= !writes.is_empty();
            match rows.last() {
                Some((row, _)) if rows.len() == take => cur.after = row[..s.order.len()].iter().map(to_json).collect(),
                _ => {
                    cur.e += 1;
                    cur.after.clear();
                }
            }
            let at = self.db.now_ms()?;
            let cursor = serde_json::to_string(&cur).expect("JSON");
            let wrote = self.db.write(|c| {
                // The claim, renewed in the write that acts on it: a node that lost it writes nothing.
                if c.execute("UPDATE projects SET rekey_claimed_at = ?, rekey_cursor = ? WHERE project_id = ? AND rekey_claim = ?", params![at, cursor, project, token])? != 1 {
                    return Ok::<_, Error>(None);
                }
                let keyed = s.order.iter().map(|o| format!("{o} = ?")).collect::<Vec<_>>().join(" AND ");
                // Only where the row still holds what was read: a write since then wins. One round
                // trip for the batch on Postgres.
                let sql = format!("UPDATE {} SET {col} = ? WHERE project_id = ? AND {keyed} AND {col} = ?", s.table, col = s.column);
                let rows = writes.iter().map(|(key, old, new)| {
                    let mut p = vec![new.clone(), Cell::Text(project.to_string())];
                    p.extend(key.iter().cloned());
                    p.push(old.clone());
                    p
                });
                Ok(Some(if writes.is_empty() { 0 } else { c.execute_many(&sql, rows)? }))
            })?;
            match wrote {
                Some(n) => moved += n,
                None => return Ok((moved, Turn::Going)),
            }
        }
        Ok((moved, Turn::Going))
    }

    fn store_cursor(&self, project: &str, token: &str, cur: &Cursor) -> Result<()> {
        let cursor = serde_json::to_string(cur).expect("JSON");
        self.db.write(|c| c.execute("UPDATE projects SET rekey_cursor = ? WHERE project_id = ? AND rekey_claim = ?", params![cursor, project, token]))?;
        Ok(())
    }

    /// The project's older data keys destroyed: the ring sealed again with its current key alone
    /// (wrapped again by the customer's key first, outside the write), stored only if it's still
    /// what was read and this node still holds the claim, audited.
    fn destroy_older(&self, project: &str, token: &str, keys: &crate::Keyring) -> Result<()> {
        let stored: String = self.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get(0)))?;
        let inner = self.unwrap.inner_fresh(project, &stored)?;
        let (dek, _) = keys.open_dek(project, &inner)?;
        let older = dek.old_ids();
        let ring = keys.seal_ring(project, &dek.current_only());
        let sealed = match kms::wrapped_by(&stored) {
            Some(k) => self.unwrap.rewrap(&k, project, keys.current_id(), &ring)?,
            None => ring,
        };
        let now = self.db.now_ms()?;
        let ids = older.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        let summary = format!("destroyed data key {ids}: nothing in the project is sealed under it any more, so a value it sealed no longer opens with anything roll holds");
        let done = self.db.write(|c| {
            let n = c.execute(
                "UPDATE projects SET dek = ?, kek_id = ?, rekey_since = NULL, rekey_claim = NULL, rekey_claimed_at = NULL, rekey_cursor = NULL, rekey_retry_at = NULL, rekey_failures = 0, rekey_stuck = NULL WHERE project_id = ? AND dek = ? AND rekey_claim = ?",
                params![sealed, keys.current_id(), project, stored, token],
            )?;
            if n == 1 && !older.is_empty() {
                audit::record(c, keys, project, &Caller::consumer(ROLL), "project.data_key", None, None, &[], &summary, now)?;
            }
            Ok::<_, Error>(n == 1)
        })?;
        if done {
            self.unwrap.forget(&stored);
        }
        Ok(())
    }

    /// How many projects are re-encrypting after a data key rotation (health).
    pub(crate) fn rekeying(&self) -> Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT COUNT(*) FROM projects WHERE rekey_since IS NOT NULL", (), |r| r.get(0)))?)
    }
}

/// Up to `limit` of the project's rows of `s` after `after` (in `s.order`), with a sealed cell:
/// `(order then with columns, the sealed cell)`.
fn page(c: &code_sql::Conn<'_>, s: &Sealed, project: &str, after: &[Cell], limit: usize) -> std::result::Result<Vec<(Vec<Cell>, Cell)>, code_sql::Error> {
    let cols = [s.order, s.with, &[s.column]].concat();
    let order = s.order.join(", ");
    let resume = if after.is_empty() { String::new() } else { format!(" AND ({order}) > ({})", vec!["?"; after.len()].join(", ")) };
    let sql = format!("SELECT {} FROM {} WHERE project_id = ? AND {} IS NOT NULL{resume} ORDER BY {order} LIMIT {limit}", cols.join(", "), s.table, s.column);
    let mut p = vec![Cell::Text(project.to_string())];
    p.extend(after.iter().cloned());
    let n = cols.len();
    c.query(&sql, p, |r| {
        let mut row: Vec<Cell> = (0..n - 1).map(|i| r.get::<_, Cell>(i)).collect::<std::result::Result<_, _>>()?;
        let cell = r.get::<_, Cell>(n - 1)?;
        row.shrink_to_fit();
        Ok((row, cell))
    })
}

#[cfg(test)]
mod tests {
    /// Every column sealed with a project's data key has a row in [`super::SEALED`]: a new sealed
    /// column without one would keep an older key alive forever (its rows never re-encrypted) or,
    /// worse, be unreadable once it's destroyed. Each `dek.seal(&<aad>(…` names the function that
    /// binds what it seals; that function must be one this file re-encrypts with. A file already
    /// listed gains no new column unnoticed (#2175's `ca_previous` did, under a file-level check).
    #[test]
    fn every_seal_with_a_project_data_key_is_re_encrypted() {
        // Seals that aren't a project data key's columns, and why.
        const NOT_HERE: &[(&str, &str)] = &[
            ("audit_key::aad", "the digest keys have a data key of their own"),
            ("issuer::aad", "the issuer's keys have a data key of their own"),
            ("backup_rows::aad", "a restore seals a carried column with its table's own function, each listed"),
            ("write::format!", "a managed credential's parts: `credential_parts` reads them inside link_state"),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let here = std::fs::read_to_string(src.join("data_keys.rs")).unwrap();
        let here = &here[..here.find("#[cfg(test)]").unwrap()];
        let seal = regex::Regex::new(r"dek\.seal\(\s*&\s*((?:crate::)?[\w:]+!?)\(").unwrap();
        let mut unknown = vec![];
        for dir in [src.clone(), src.join("acme")] {
            for e in std::fs::read_dir(&dir).unwrap() {
                let path = e.unwrap().path();
                let name = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if path.extension().is_none_or(|x| x != "rs") || name == "crypto.rs" || name == "data_keys.rs" {
                    continue;
                }
                let module = name.trim_end_matches(".rs").trim_end_matches("/mod").replace('/', "::");
                let body = std::fs::read_to_string(&path).unwrap();
                for m in seal.captures_iter(&body) {
                    let f = &m[1];
                    // Where the function is: its own path, a `use crate::…` of it, or this file.
                    let path = match f.strip_prefix("crate::") {
                        Some(p) => p.to_string(),
                        None => regex::Regex::new(&format!(r"use crate::([\w:]+)::(?:\{{[^}}]*\b{f}\b|{f}\b)", f = regex::escape(f)))
                            .unwrap()
                            .captures(&body)
                            .map_or_else(|| format!("{module}::{f}"), |u| format!("{}::{f}", &u[1])),
                    };
                    let listed = here.contains(&format!("crate::{path}(")) || NOT_HERE.iter().any(|(p, _)| *p == path);
                    if !listed && !unknown.contains(&path) {
                        unknown.push(path);
                    }
                }
            }
        }
        assert!(unknown.is_empty(), "{unknown:?} seal with a project's data key: add their columns to SEALED (data_keys.rs), or the function to NOT_HERE with why");
    }
}

//! Encrypted backup and restore (docs/secrets.md, "Backup and restore"): a project's environments,
//! folders, own keys, imports, policies, required keys, encryption keys, the registrations its
//! links name (CAs' and SSH CAs' private keys among them; `backup_rows.rs`), its identities, syncs
//! and settings as one archive, sealed to a key only the caller holds (`roll-seal-v1`), and loaded
//! back into an empty project, on this server or another.
//!
//! Linked keys carry their link and no value: a restore issues its own credentials, from the
//! restored registrations. Personal values, history, leases and tokens aren't in it. `verify`
//! compares an opened archive with the live project and writes nothing: the restore drill.

use crate::access::{Action, Caller, Scope, Takes};
use crate::backup_rows::{self, IDENTITIES, REGISTRATIONS, Row, SYNCS, Table};
use crate::envs::{self, Kind};
use crate::{Error, Import, Link, Op, Required, Result, Secrets, Value, audit, from_json, names};
use code_sql::{OptionalExtension, Value as Cell, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::BTreeMap;

/// The archive's version: 2 carries registrations, identities, syncs and settings. A restore
/// reads 1 too.
const V: u8 = 2;

/// The columns a restore writes as checked, over the archive's ([`Secrets::admit`]).
type Checked = Vec<(&'static str, Cell)>;

/// A restore's last step, in the write that restores identities and syncs (given their counts).
type Finish<'a> = dyn Fn(&code_sql::Conn<'_>, (usize, usize)) -> Result<()> + 'a;

/// Why a restored identity or sync waits: it acts as its maker, and a backup carries none.
const RESTORED: &str = "restored from a backup: an admin resumes it, and acts as its maker from then on";

#[derive(Debug, Serialize, Deserialize)]
pub struct Archive {
    pub v: u8,
    /// The project it was taken from (a restore may load it into another).
    pub project: String,
    pub at: i64,
    pub environments: Vec<ArchivedEnvironment>,
    #[serde(default)]
    pub required: Vec<Required>,
    /// Encryption keys (transit.rs): their bytes, so a restore still opens what they encrypted. A
    /// token's archive holds them by name only (no versions), and names them in `left_out`.
    #[serde(default)]
    pub encryption_keys: Vec<crate::transit::ArchivedKey>,
    /// The registrations links name, with their keys and credentials (v2): CAs, SSH CAs, SaaS
    /// rotators, public certificates, rotators, databases outside roll, GitHub Apps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registrations: Vec<Row>,
    /// The project's ACME accounts, by directory (v2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acme_accounts: Vec<AcmeAccount>,
    /// Restored disabled, with no maker (v2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<Row>,
    /// Restored paused, with no maker (v2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syncs: Vec<Row>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// The registrations the project had that a backup doesn't carry, by name ("AWS role deploy").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
    /// Each machine identity's machines live or waiting at the backup, by its name: a count only.
    /// Their credentials are roll-access's and never in a backup, so a restored identity has none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub machines: BTreeMap<String, usize>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AcmeAccount {
    pub directory: String,
    pub credentials: Value,
}

/// The project's own settings (`PATCH …/settings`).
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    pub history_days: Option<i64>,
    #[serde(default)]
    pub validity_checks: bool,
    /// `leaks.rotate`: `managed` or `off`.
    pub leak_rotate: Option<String>,
    /// Who may push past a pre-receive hook (`breakglass`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakglass: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedEnvironment {
    pub slug: String,
    pub name: String,
    pub kind: Kind,
    pub base: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub trusted: bool,
    /// An ephemeral environment's branched resources: restored with it, or it isn't restored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<crate::Branch>,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub approvals: i64,
    #[serde(default)]
    pub approvers: Vec<String>,
    /// How long an approval counts, in days; absent (a backup from before it): the default.
    #[serde(default)]
    pub approval_ttl_days: Option<i64>,
    /// Who alone may apply without approval; absent: the environment's standing admins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<Vec<String>>,
    /// Its protection asks a session for a recent proof (step-up); absent: it doesn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub step_up: bool,
    /// Its protection makes people's reveals wait on an approval; absent: it doesn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reveal_approval: bool,
    /// Days its lasting approvals last; absent: until removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lasting_days: Option<i64>,
    /// Days before a lasting-access row with no use is flagged; absent: 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unused_after_days: Option<i64>,
    pub max_age_days: Option<i64>,
    #[serde(default)]
    pub folders: Vec<String>,
    /// Folders' own change policies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_policies: Vec<ArchivedFolderPolicy>,
    /// By folder.
    #[serde(default)]
    pub imports: BTreeMap<String, Vec<Import>>,
    #[serde(default)]
    pub secrets: Vec<ArchivedSecret>,
}

/// A folder's change policy: (path, approvals, approvers, approval_ttl_days). A backup from before
/// `approval_ttl_days` has the first three: the default.
#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedFolderPolicy(pub String, pub i64, pub Vec<String>, #[serde(default)] pub Option<i64>);

#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedSecret {
    pub path: String,
    pub key: String,
    /// None for a linked key (its link is restored and issues its own credential).
    pub value: Option<Value>,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub link: Option<Link>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// What a restore did.
#[derive(Debug, Serialize)]
pub struct Restored {
    pub environments: usize,
    pub secrets: usize,
    pub registrations: usize,
    /// Restored disabled: an admin enables each.
    pub identities: usize,
    /// Restored paused: an admin resumes each.
    pub syncs: usize,
    /// It finished a restore of the same backup that stopped part-way (`environments` and the
    /// rest count what this attempt wrote).
    pub resumed: bool,
    /// What couldn't be restored and why (an import of another project's folder, a link to a
    /// resource this project doesn't have): names, never values.
    pub warnings: Vec<String>,
}

/// One part of an archive against the live project, by name: never a value. A token's answer
/// has counts only: its lists are empty ([`Verified::names`]).
#[derive(Debug, Default, Serialize)]
pub struct Diff {
    pub archive: usize,
    pub live: usize,
    /// In the archive, not in the project.
    pub missing: Vec<String>,
    /// In the project, not in the archive.
    pub extra: Vec<String>,
    /// In both, different: another value, link, key or certificate.
    pub changed: Vec<String>,
    /// How many are missing, extra and changed: the lists' lengths, or a token's whole answer.
    pub counts: Counts,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub missing: usize,
    pub extra: usize,
    pub changed: usize,
}

/// A sealed backup, and what it left out for this caller (a token's carries no registration's key).
#[derive(Debug)]
pub struct Backup {
    pub sealed: crate::crypto::Sealed,
    pub warnings: Vec<String>,
}

/// What `verify` found (`POST …/backup/verify`).
#[derive(Debug, Serialize)]
pub struct Verified {
    /// The project the backup was taken from, when, and its version.
    pub project: String,
    pub at: i64,
    pub v: u8,
    pub environments: Diff,
    pub keys: Diff,
    pub registrations: Diff,
    pub identities: Diff,
    pub syncs: Diff,
    /// What a restore would leave out, and why: a registration or an identity that fails the
    /// checks making it runs (names, never values). Empty for a token's answer.
    pub refused: Vec<String>,
    /// Whether the parts name what differs: only for a person or the operator. A token gets counts.
    pub names: bool,
    /// The settings that differ (`history_days`, `validity_checks`, `leaks.rotate`).
    pub settings: Vec<String>,
    /// The registrations the archive says it doesn't carry.
    pub left_out: Vec<String>,
    /// The archive's machine identities, each restored with no machines: every one of them needs a
    /// new bootstrap token. Empty for a token's answer.
    pub machines: Vec<String>,
    /// The keys the project has now: a restore goes only into a project with none.
    pub live_keys: usize,
}

/// A backup and a verify reach every value of the project, protected environments' and the
/// registrations' keys included: only a caller who may manage and reveal all of it, as a schedule's
/// maker must (`backup_schedule.rs`). `admin` alone never includes `reveal`.
pub(crate) fn need_whole(caller: &Caller, project: &str) -> Result<()> {
    caller.need(Action::Admin, &Scope::whole(project).takes(Takes::All))?;
    caller.need(Action::Reveal, &Scope::whole(project))
}

/// Whether registrations' keys and credentials (CAs', SSH CAs' and GitHub Apps' private keys, SaaS
/// and DNS credentials, ACME accounts, rotators' and outside databases' URLs), syncs' signing
/// secrets and URLs, and encryption keys' bytes may leave in this caller's backup, and per-key
/// answers come back from its verify: a person (their session) or the operator, never a token,
/// which no route answers them to either.
pub(crate) fn carries_keys(caller: &Caller) -> bool {
    caller.principal == "operator" || crate::access::is_person(&caller.principal)
}

/// The most verifies a caller makes a minute: each reads every value of the project.
pub const VERIFIES_PER_MINUTE: i64 = 10;

/// Why a token's backup holds a registration by name only.
const NO_KEYS: &str = "a token's backup carries no registration's key: back it up signed in, or as the operator, to keep it";

/// Why a token's backup holds an encryption key by name only.
const NO_BYTES: &str = "a token's backup carries no encryption key's bytes: what it encrypted can't be decrypted after a restore from this backup; back it up signed in, or as the operator, to keep it";

impl Secrets {
    /// The project's archive sealed to `recipient` (a seal key: X25519, or P-256 in `roll-seal-v2-p256`). Every value of the
    /// project leaves in it, and its registrations' keys, so it's for a caller who may manage and
    /// reveal all of it ([`need_whole`]), and audited.
    /// A token's carries the project's registrations by name only ([`carries_keys`]).
    pub fn backup(&self, project: &str, recipient: &str, caller: &Caller) -> Result<Backup> {
        need_whole(caller, project)?;
        self.backup_as(project, recipient, caller, carries_keys(caller))
    }

    /// [`Secrets::backup`], checked: `keys` says whether registrations leave with their keys. The
    /// audit row names the registrations that did (its `keys`), for reach and offboarding.
    pub(crate) fn backup_as(&self, project: &str, recipient: &str, caller: &Caller, keys: bool) -> Result<Backup> {
        // Refused before anything is read (a FIPS build refuses an X25519 key).
        roll_seal::check_public(recipient).map_err(|e| Error::BadRequest(format!("recipient: {e}")))?;
        let mut archive = self.archive(project)?;
        let mut warnings = vec![];
        if !keys && !(archive.registrations.is_empty() && archive.acme_accounts.is_empty()) {
            let mut held: Vec<String> = archive.registrations.drain(..).map(|r| registration_label(&r)).collect();
            held.extend(archive.acme_accounts.drain(..).map(|a| format!("ACME account at {}", a.directory)));
            warnings.push(format!("left out {}: {NO_KEYS}", held.join(", ")));
            archive.left_out.extend(held.into_iter().map(|h| format!("{h} ({NO_KEYS})")));
        }
        if !keys {
            let bare = strip_credentials(&mut archive);
            if !bare.is_empty() {
                warnings.push(format!("left out the credentials of {}: {}", bare.join(", "), crate::syncs::NO_CREDENTIAL));
            }
            let held: Vec<String> = archive.encryption_keys.iter().map(|k| format!("encryption key {}", k.name)).collect();
            if !held.is_empty() {
                warnings.push(format!("left out the bytes of {}: {NO_BYTES}", held.join(", ")));
                archive.left_out.extend(held.into_iter().map(|h| format!("{h} ({NO_BYTES})")));
            }
        }
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(&archive).expect("JSON"));
        // Nothing roll writes may fail to come back: restore and verify take up to this.
        if plain.len() > ARCHIVE_MAX {
            return Err(Error::Conflict(
                "limit",
                format!("the backup would be {} MiB, over the {} MiB a restore takes: it isn't made. Move large values out of the project (a value is at most 64 KiB), or end the certificates its CAs hold", plain.len() >> 20, ARCHIVE_MAX >> 20),
            ));
        }
        let sealed = crate::crypto::seal_to(recipient, &context(project), &plain).map_err(Error::BadRequest)?;
        let n: usize = archive.environments.iter().map(|e| e.secrets.len()).sum();
        let carried: Vec<String> = archive.registrations.iter().map(registration_label).chain(archive.acme_accounts.iter().map(|a| format!("ACME account at {}", a.directory))).collect();
        let summary = format!(
            "backed up {} environments, {} keys, {} registrations{}, {} identities and {} syncs, sealed to a key of the caller's",
            archive.environments.len(),
            n,
            archive.registrations.len(),
            if keys { " with their keys" } else { " (by name only: a token's)" },
            archive.identities.len(),
            archive.syncs.len()
        );
        self.audit_read(project, caller, "project.backup", None, None, &carried, &summary)?;
        Ok(Backup { sealed, warnings })
    }

    /// The project as an archive, every value and registration key opened (it's sealed or
    /// compared at once, never kept).
    fn archive(&self, project: &str) -> Result<Archive> {
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        type Row = (String, String, i64, Option<Vec<u8>>, String, String, String, Option<String>, Option<i64>);
        let archive = self.db.read(|c| {
            let rows = envs::all(c, project)?;
            let slugs: BTreeMap<String, String> = rows.iter().map(|e| (e.id.clone(), e.slug.clone())).collect();
            let mut environments = vec![];
            for e in &rows {
                let folders: Vec<String> = c.query("SELECT path FROM folders WHERE env_id = ? ORDER BY path", [&e.id], |r| r.get(0))?;
                let mut imports = BTreeMap::new();
                for f in &folders {
                    let list = envs::imports_of(c, &e.id, f)?;
                    if !list.is_empty() {
                        imports.insert(f.clone(), list);
                    }
                }
                let secrets: Vec<Row> = c.query(
                    "SELECT id, path, version, value, key, comment, tags, link, expires_at FROM secrets WHERE env_id = ? AND owner = '' ORDER BY path, key",
                    [&e.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )?;
                let mut out = vec![];
                for (id, path, version, ct, key, comment, tags, link, expires_at) in secrets {
                    let link: Option<Link> = link.and_then(|l| serde_json::from_str(&l).ok());
                    // A sensitive key's value never leaves roll for a person, a backup included:
                    // it's restored by name, to be set again.
                    let sensitive = crate::names::sensitive(&from_json::<Vec<String>>(&tags));
                    let value = match (&link, ct) {
                        _ if sensitive => None,
                        (None, Some(ct)) => Some(dek.open(&crate::crypto::value_aad(project, &id, version), &ct)?),
                        _ => None,
                    };
                    out.push(ArchivedSecret { path, key, value, comment, tags: from_json(&tags), link, expires_at });
                }
                environments.push(ArchivedEnvironment {
                    slug: e.slug.clone(),
                    name: e.name.clone(),
                    kind: e.kind,
                    base: e.base_id.as_ref().and_then(|b| slugs.get(b).cloned()),
                    labels: e.labels.clone(),
                    expires_at: e.expires_at,
                    trusted: e.trusted,
                    branches: e.branches.clone(),
                    protected: e.protected,
                    approvals: e.approvals,
                    approvers: e.approvers.clone(),
                    approval_ttl_days: Some(e.approval_ttl_days),
                    bypass: e.bypass.clone(),
                    step_up: e.step_up,
                    reveal_approval: e.reveal_approval,
                    lasting_days: e.lasting_days.filter(|_| e.protected && e.reveal_approval),
                    unused_after_days: e.unused_after_days,
                    max_age_days: e.max_age_days,
                    folders,
                    folder_policies: crate::folder_policy::all(c, &e.id)?.into_iter().map(|p| ArchivedFolderPolicy(p.path, p.approvals, p.approvers, Some(p.approval_ttl_days))).collect(),
                    imports,
                    secrets: out,
                });
            }
            let mut registrations = vec![];
            for t in REGISTRATIONS {
                registrations.extend(backup_rows::export(c, t, project, &dek, now)?);
            }
            let accounts: Vec<(String, Vec<u8>)> = c.query("SELECT directory, credentials FROM public_cert_accounts WHERE project_id = ? ORDER BY directory", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut acme_accounts = vec![];
            for (directory, ct) in accounts {
                acme_accounts.push(AcmeAccount { credentials: dek.open(&crate::public_certs::account_aad(project, &directory), &ct)?, directory });
            }
            let mut syncs = backup_rows::export(c, &SYNCS, project, &dek, now)?;
            for s in &mut syncs {
                let env = s.columns.remove("env_id").and_then(|id| id.as_str().and_then(|id| slugs.get(id)).cloned()).unwrap_or_default();
                s.columns.insert("environment".into(), Json::String(env));
            }
            let settings = c.query_row("SELECT history_days, validity_checks, leak_rotate, breakglass FROM projects WHERE project_id = ?", [project], |r| {
                let breakglass = r.get::<_, Option<String>>(3)?.map(|b| crate::from_json(&b)).unwrap_or_default();
                Ok(Settings { history_days: r.get(0)?, validity_checks: r.get::<_, Option<i64>>(1)? == Some(1), leak_rotate: r.get(2)?, breakglass })
            })?;
            Ok::<_, Error>(Archive {
                v: V,
                project: project.to_string(),
                at: now,
                environments,
                required: crate::required::of(c, project)?,
                encryption_keys: vec![],
                registrations,
                acme_accounts,
                identities: backup_rows::export(c, &IDENTITIES, project, &dek, now)?,
                syncs,
                settings: Some(settings),
                left_out: backup_rows::left_out(c, project)?,
                machines: BTreeMap::new(),
            })
        })?;
        let mut archive = archive;
        archive.encryption_keys = self.transit_export(project)?;
        archive.machines = self.live_machines(project)?;
        Ok(archive)
    }

    /// Each machine identity's machines that are live or waiting now (roll-access's), by name.
    fn live_machines(&self, project: &str) -> Result<BTreeMap<String, usize>> {
        let rows: Vec<(String, String)> = self.db.read(|c| c.query("SELECT i.name, m.chain FROM machine_chains m JOIN identities i ON i.id = m.identity WHERE m.project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut out = BTreeMap::new();
        let Some(w) = self.workloads.as_ref().filter(|_| !rows.is_empty()) else { return Ok(out) };
        let chains: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
        let live: std::collections::BTreeSet<String> = w.chains(&chains)?.into_iter().filter(|s| matches!(s.state, "waiting" | "live")).map(|s| s.chain).collect();
        for (name, chain) in rows {
            *out.entry(name).or_insert(0) += usize::from(live.contains(&chain));
        }
        Ok(out)
    }

    /// Load `archive` into `project`, which has no secrets yet. Registrations come first (links
    /// name them), made by the caller; values are written before any protection is set (a restore
    /// isn't a change request); identities and syncs come last, waiting for an admin. What can't
    /// be restored is a warning.
    ///
    /// Resumable: the first write checks the project is empty and marks it restoring this backup
    /// (`projects.restoring`), and the last (identities, syncs, the audit row) clears the mark. A
    /// restore cut off between them (a restart, a proxy's timeout) finishes when the same backup is
    /// restored again: every step in between is one a second run repeats safely (registrations by
    /// name, keys an earlier run wrote kept as they are, settings and policies set again).
    pub fn restore(&self, project: &str, archive: Archive, caller: &Caller) -> Result<Restored> {
        caller.need(Action::Admin, &Scope::project(project).takes(Takes::All))?;
        caller.kept(Action::Write, &Scope::project(project).takes(Takes::All))?;
        if !(1..=V).contains(&archive.v) {
            return Err(Error::BadRequest(format!("an archive of version {} (this server reads 1 to {V})", archive.v)));
        }
        // An archive that sets who must approve (protection, approvers, bypass, folder policies) or
        // who may push past the leak hook decides for others, as setting each does (D16): asked
        // before anything is written, so it never stops part-way on it. One without them is any
        // admin's, as before.
        let decides = archive.environments.iter().any(|e| e.protected || !e.folder_policies.is_empty()) || archive.settings.as_ref().is_some_and(|s| !s.breakglass.is_empty());
        if decides {
            self.decides_for_others(caller, &Scope::project(project), &format!("/dashboard/projects/{project}/secrets"), "restoring a backup that sets who must approve or who may push past the leak hook")?;
        }
        let dek = self.project(project)?;
        let marker = format!("{}@{}", archive.project.chars().take(64).collect::<String>(), archive.at);
        // In one write, so two restores at once can't both find the project empty.
        let resumed = self.db.write(|c| {
            let used: i64 = c.query_row("SELECT COUNT(*) FROM secrets WHERE project_id = ?", [project], |r| r.get(0))?;
            let restoring: Option<String> = c.query_row("SELECT restoring FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
            if restoring.as_deref() == Some(marker.as_str()) {
                return Ok(true);
            }
            if used > 0 {
                return Err(match restoring {
                    Some(other) => Error::Conflict("conflict", format!("a restore of another backup ({other}) stopped part-way here: restore that backup again to finish it")),
                    None => Error::Conflict("conflict", "a restore goes into a project with no secrets yet".into()),
                });
            }
            c.execute("UPDATE projects SET restoring = ? WHERE project_id = ?", params![marker, project])?;
            Ok::<_, Error>(false)
        })?;
        let mut warnings = vec![];
        if resumed {
            warnings.push(format!("resumed the restore of {marker} that stopped part-way: what it wrote is kept as it is"));
        }
        let (moved, registrations, breakglass) = self.restore_registrations(project, &archive, &dek, resumed, caller, &mut warnings)?;
        let (mut environments, mut secrets) = (0, 0);
        // Standard environments first (bases), then ephemeral ones; each as it was.
        let mut order: Vec<&ArchivedEnvironment> = archive.environments.iter().filter(|e| e.kind == Kind::Standard).collect();
        order.extend(archive.environments.iter().filter(|e| e.kind == Kind::Ephemeral));
        // roll previews' own (its label) are previews' to make: it ensures them again, and nobody
        // else may set the label.
        for e in order.iter().filter(|e| !e.labels.contains_key(envs::PREVIEW_LABEL)) {
            let ensure = crate::Ensure { name: Some(e.name.clone()), kind: Some(e.kind), base: e.base.clone(), labels: Some(e.labels.clone()), expires_at: e.expires_at, trusted: e.trusted, branches: (!e.branches.is_empty()).then(|| e.branches.clone()), ..Default::default() };
            match self.ensure_environment(project, &e.slug, ensure, caller) {
                Ok(_) => environments += 1,
                Err(err) => {
                    warnings.push(format!("{}: {err}", e.slug));
                    continue;
                }
            }
            for f in &e.folders {
                if f != "/" && let Err(err) = self.create_folder(project, &e.slug, f, caller) {
                    // An earlier attempt's folder is this one.
                    if !(resumed && matches!(err, Error::Conflict(..))) {
                        warnings.push(format!("{}:{f}: {err}", e.slug));
                    }
                }
            }
            // Keys an earlier attempt wrote stay as they are: written again, a linked one would
            // issue another credential.
            let written: std::collections::BTreeSet<(String, String)> = if resumed {
                self.db.read(|c| {
                    let env = envs::by_slug(c, project, &e.slug)?;
                    Ok::<_, Error>(c.query("SELECT path, key FROM secrets WHERE env_id = ? AND owner = ''", [&env.id], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
                })?
            } else {
                Default::default()
            };
            let mut by_path: BTreeMap<&str, Vec<Op>> = BTreeMap::new();
            for s in e.secrets.iter().filter(|s| !written.contains(&(s.path.clone(), s.key.clone()))) {
                by_path.entry(&s.path).or_default().push(Op::Set {
                    key: s.key.clone(),
                    value: s.value.as_ref().map(|v| v.expose().to_string()),
                    comment: Some(s.comment.clone()),
                    tags: Some(s.tags.clone()),
                    kind: None,
                    // To the restored registration, which has an id of its own.
                    link: s.link.clone().map(|mut l| {
                        if let Some(id) = moved.get(&l.r#ref) {
                            l.r#ref = id.clone();
                        }
                        Some(l)
                    }),
                    path: None,
                    expires_at: s.expires_at.map(Some),
                    if_version: None,
                });
            }
            for (path, ops) in by_path {
                let write = |ops: Vec<Op>| self.batch_via(project, &e.slug, crate::Batch { path: Some(path.to_string()), message: Some("restored from a backup".into()), ops, if_seq: None, confirm: None }, crate::write::Via::Restore, caller);
                let n = ops.len();
                let linked = |o: &Op| matches!(o, Op::Set { link: Some(Some(_)), .. });
                match write(ops.clone()) {
                    Ok(_) => secrets += n,
                    // A link this project can't make (its resource isn't on the canvas) mustn't
                    // cost the folder's plain values: those go in alone, each link is a warning.
                    Err(err) if ops.iter().any(linked) => {
                        let (links, plain): (Vec<Op>, Vec<Op>) = ops.into_iter().partition(linked);
                        let keys: Vec<String> = links.iter().map(|o| match o {
                            Op::Set { key, .. } | Op::Delete { key, .. } | Op::Move { key, .. } => key.clone(),
                        }).collect();
                        warnings.push(format!("{}:{path}: links not restored ({}): {err}", e.slug, keys.join(", ")));
                        if !plain.is_empty() {
                            let m = plain.len();
                            match write(plain) {
                                Ok(_) => secrets += m,
                                Err(err) => warnings.push(format!("{}:{path}: {err}", e.slug)),
                            }
                        }
                    }
                    Err(err) => warnings.push(format!("{}:{path}: {err}", e.slug)),
                }
            }
            if let Some(d) = e.max_age_days
                && let Err(err) = self.update_environment(project, &e.slug, crate::EnvChange { max_age_days: Some(Some(d)), ..Default::default() }, caller)
            {
                warnings.push(format!("{}: {err}", e.slug));
            }
        }
        for e in &order {
            for (path, list) in &e.imports {
                if let Err(err) = self.set_imports(project, &e.slug, path, list.clone(), caller) {
                    warnings.push(format!("{}:{path} imports: {err}", e.slug));
                }
            }
        }
        if !archive.required.is_empty()
            && let Err(err) = self.set_required(project, archive.required, caller)
        {
            warnings.push(format!("required keys: {err}"));
        }
        // Protection last: it would turn the writes above into change requests.
        for e in &order {
            for ArchivedFolderPolicy(path, approvals, approvers, ttl) in &e.folder_policies {
                let p = crate::folder_policy::SetFolderPolicy { approvals: Some(*approvals), approvers: Some(approvers.clone()), approval_ttl_days: *ttl };
                if let Err(err) = self.set_folder_policy_as(project, &e.slug, path, p, false, caller) {
                    warnings.push(format!("{} {path} policy: {err}", e.slug));
                }
            }
        }
        // A production below roll secrets' policy comes back at its floor (guardrails.rs).
        let floor = self.floors()?.production_approvals.unwrap_or(0);
        for e in order.iter().filter(|e| e.protected) {
            let approvals = if e.slug == crate::PRODUCTION { e.approvals.max(floor) } else { e.approvals };
            let p = envs::Policy { protected: true, approvals: Some(approvals), approvers: Some(e.approvers.clone()), notify_url: None, approval_ttl_days: Some(e.approval_ttl_days), bypass: Some(e.bypass.clone()), step_up: e.step_up.then_some(true), reveal_approval: e.reveal_approval.then_some(true), lasting_days: e.lasting_days.map(Some), unused_after_days: e.unused_after_days.map(Some) };
            if let Err(err) = self.set_policy_as(project, &e.slug, p, false, caller) {
                warnings.push(format!("{} policy: {err}", e.slug));
            }
        }
        let transit = self.transit_import(project, archive.encryption_keys, caller)?;
        // An earlier attempt's encryption keys are these.
        warnings.extend(transit.into_iter().filter(|w| !(resumed && w.ends_with("the project has one by that name"))));
        let now = self.db.now_ms()?;
        // The last write: identities, syncs, the audit row, and the mark cleared, together.
        let finish = |c: &code_sql::Conn<'_>, (identities, syncs): (usize, usize)| {
            let restoring: Option<String> = c.query_row("SELECT restoring FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
            if restoring.as_deref() != Some(marker.as_str()) {
                return Err(Error::Conflict("conflict", format!("another attempt at restoring {marker} finished it first")));
            }
            c.execute("UPDATE projects SET restoring = NULL WHERE project_id = ?", [project])?;
            let summary = format!(
                "restored {environments} environments, {secrets} keys, {registrations} registrations, {identities} identities (disabled) and {syncs} syncs (paused){}{} from {}'s backup",
                if breakglass { ", and its break-glass list" } else { "" },
                if resumed { ", resuming an attempt that stopped part-way" } else { "" },
                archive.project
            );
            audit::record(c, self.keys()?, project, caller, "project.restore", None, None, &[], &summary, now)
        };
        let (identities, syncs) = self.restore_workloads(project, &archive.identities, &archive.syncs, &archive.machines, &dek, caller, &mut warnings, &finish)?;
        Ok(Restored { environments, secrets, registrations, identities, syncs, resumed, warnings })
    }

    /// The archive's registrations, ACME accounts and settings, in one write, made by the caller
    /// (as [`Secrets::maker_of`] records it). Each is checked first as registering it would,
    /// without asking its service (that happens at its first use); one this project already has
    /// by name is kept as it is (resuming, it's the earlier attempt's, and links name it). The
    /// break-glass list goes through [`Secrets::set_breakglass`], its checks and audit row, after.
    /// Returns the new id of each restored one by its old id, how many, and whether break glass
    /// came back.
    fn restore_registrations(&self, project: &str, archive: &Archive, dek: &crate::crypto::Dek, resumed: bool, caller: &Caller, warnings: &mut Vec<String>) -> Result<(BTreeMap<String, String>, usize, bool)> {
        if !archive.left_out.is_empty() {
            warnings.push(format!("not in the backup, registered again by hand: {}", archive.left_out.join(", ")));
        }
        let by = if archive.registrations.is_empty() { String::new() } else { self.maker_of(caller)? };
        let mut admitted: Vec<(&Table, &Row, String, Checked)> = vec![];
        for r in &archive.registrations {
            let Some(t) = backup_rows::table(&r.kind) else {
                warnings.push(format!("a {} registration isn't one a backup carries: left out", r.kind.chars().take(40).collect::<String>()));
                continue;
            };
            match self.admit(t, r) {
                Ok(checked) => admitted.push((t, r, names::new_id(t.prefix, t.len), checked)),
                Err(e) => warnings.push(format!("{} {}: {e}; not restored", t.what, r.text("name"))),
            }
        }
        let settings = archive.settings.clone().filter(|s| {
            let ok = s.history_days.is_none_or(|d| (1..=3650).contains(&d)) && s.leak_rotate.as_deref().is_none_or(|r| crate::leaks::LeakRotate::parse(r).is_some()) && crate::leaks::breakglass_ok(&s.breakglass);
            if !ok {
                warnings.push("the project's settings aren't ones roll takes: not restored".into());
            }
            ok
        });
        if admitted.is_empty() && archive.acme_accounts.is_empty() && settings.is_none() {
            return Ok((BTreeMap::new(), 0, false));
        }
        let now = self.db.now_ms()?;
        let (moved, kept) = self.db.write(|c| {
            let (mut moved, mut kept) = (BTreeMap::new(), vec![]);
            for (t, r, id, checked) in &admitted {
                let name = r.text("name");
                if let Some(have) = c.query_row(&format!("SELECT id FROM {} WHERE project_id = ? AND name = ?", t.table), [project, name], |r| r.get::<_, String>(0)).optional()? {
                    if resumed {
                        moved.insert(r.id.clone(), have);
                    } else {
                        kept.push(format!("{} {name}: this project has one by that name, kept as it is", t.what));
                    }
                    continue;
                }
                backup_rows::import(c, t, project, id, &by, now, r, dek, checked)?;
                moved.insert(r.id.clone(), id.clone());
            }
            for a in &archive.acme_accounts {
                if c.query_row("SELECT 1 FROM public_cert_accounts WHERE project_id = ? AND directory = ?", [project, a.directory.as_str()], |_| Ok(())).optional()?.is_none() {
                    let sealed = dek.seal(&crate::public_certs::account_aad(project, &a.directory), &a.credentials);
                    c.execute("INSERT INTO public_cert_accounts (project_id, directory, credentials, created_at) VALUES (?, ?, ?, ?)", params![project, a.directory, sealed, now])?;
                }
            }
            if let Some(s) = &settings {
                // Under roll secrets' policy, a restore comes back at its floors (guardrails.rs).
                let mut leak_rotate = s.leak_rotate.clone();
                if crate::guardrails::read(c)?.leaks_rotate == Some(crate::leaks::LeakRotate::Managed) && leak_rotate.as_deref() != Some("managed") {
                    leak_rotate = Some("managed".into());
                    kept.push("leaks.rotate: roll secrets' policy keeps it managed, so it's restored as managed".into());
                }
                c.execute("UPDATE projects SET history_days = ?, validity_checks = ?, leak_rotate = ? WHERE project_id = ?", params![s.history_days, s.validity_checks as i64, leak_rotate, project])?;
            }
            Ok::<_, Error>((moved, kept))
        })?;
        warnings.extend(kept);
        // Who may push past the hook, as setting it checks and audits it: a login binds to the hook
        // token that named it here, and one no hook here has named (or a list the policy forbids)
        // isn't restored. The whole list or none: nobody gets through that the list didn't name.
        let breakglass = match settings.as_ref().filter(|s| !s.breakglass.is_empty()) {
            None => false,
            Some(s) => match self.set_breakglass(project, s.breakglass.clone(), caller) {
                Ok(_) => true,
                Err(e) => {
                    warnings.push(format!("breakglass ({}) not restored, so no one may push past the hook: {e}", s.breakglass.join(", ")));
                    false
                }
            },
        };
        let n = moved.len();
        Ok((moved, n, breakglass))
    }

    /// A registration from an archive checked as registering it would be, without its service:
    /// a name roll takes, the columns its kind needs, its URLs and settings within what roll
    /// allows; a CA's or SSH CA's certificate, chain, name constraints and key as installing or
    /// making it checks them. The archive is the caller's own JSON, so nothing in it is taken on
    /// trust. Answers the columns to write as checked (over the archive's). `verify` asks it too.
    fn admit(&self, t: &Table, r: &Row) -> Result<Checked> {
        let bad = |why: &str| Err(Error::BadRequest(why.to_string()));
        let name = r.text("name");
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
            return bad("its name isn't one roll takes");
        }
        let needs = |columns: &[&str]| match columns.iter().find(|c| !r.sealed.contains_key(**c)) {
            Some(c) => Err(Error::BadRequest(format!("the backup holds no {c} for it"))),
            None => Ok(()),
        };
        let json = |column: &str| serde_json::from_str::<Json>(r.text(column)).map_err(|_| Error::BadRequest(format!("its {column} isn't JSON")));
        match t.table {
            "cas" => {
                let policy: crate::pki::Policy = serde_json::from_value(json("policy")?).map_err(|_| Error::BadRequest("its policy isn't one roll reads".into()))?;
                needs(&["private_key"])?;
                let unconstrained = r.columns.get("unconstrained").and_then(Json::as_i64).is_some_and(|n| n != 0);
                let text = |c: &str| Some(r.text(c)).filter(|t| !t.is_empty());
                let a = crate::pki::admit_archived(text("certificate"), text("csr"), text("chain"), unconstrained, policy, r.sealed["private_key"].expose())?;
                // A root renewed with a new key: its number, and its older keys while they last.
                let generation = r.columns.get("generation").and_then(Json::as_i64).unwrap_or(1);
                let root = a.chain.is_none() && !a.certificate.is_empty();
                if !(1..=10_000).contains(&generation) || (!root && (generation != 1 || !r.older.is_empty())) {
                    return bad("its keys' numbers aren't ones roll takes");
                }
                let generation = generation as u32;
                let older: Vec<crate::pki::Older<'_>> = r.older.iter().map(|o| (o.generation, o.certificate.as_str(), o.key.expose(), o.cross_signed.as_deref())).collect();
                let (_, cross) = if older.is_empty() && generation == 1 { (vec![], false) } else { crate::pki::admit_older(&a.certificate, r.sealed["private_key"].expose(), generation, &older, text("cross_signed"))? };
                Ok(vec![
                    ("certificate", Cell::Text(a.certificate)),
                    ("chain", a.chain.map_or(Cell::Null, Cell::Text)),
                    ("policy", Cell::Text(serde_json::to_string(&a.policy).expect("JSON"))),
                    ("unconstrained", Cell::Int(i64::from(a.unconstrained))),
                    ("generation", Cell::Int(i64::from(generation))),
                    ("cross_signed", if cross { text("cross_signed").map_or(Cell::Null, |c| Cell::Text(c.to_string())) } else { Cell::Null }),
                ])
            }
            "ssh_cas" => {
                needs(&["private_key"])?;
                let policy = crate::ssh::admit_archived(r.text("public_key"), r.text("policy"), r.sealed["private_key"].expose())?;
                Ok(vec![("policy", Cell::Text(serde_json::to_string(&policy).expect("JSON")))])
            }
            "saas_rotators" => {
                crate::saas::Vendor::parse(r.text("vendor"), json("target")?)?.checked()?;
                needs(&["credential"]).map(|_| vec![])
            }
            "public_certs" => {
                if !self.public_ca()?.allows(r.text("directory")) {
                    return bad("its CA isn't one this server orders from (ROLL_SECRETS_ACME_ALLOW)");
                }
                let Some(dns) = crate::public_certs::DnsProvider::parse(r.text("dns_provider")) else { return bad("its DNS provider isn't one roll takes") };
                needs(&["dns_credential"])?;
                // RFC 2136's server and zone, checked as registering them checks them.
                crate::public_certs::restored_target(dns, r.columns.get("dns_target").and_then(Json::as_str), &serde_json::from_value::<Vec<String>>(json("domains")?).unwrap_or_default())
                    .map(|t| vec![("dns_target", t.map_or(Cell::Null, |t| Cell::Text(crate::json(&t))))])
            }
            "rotators" => {
                needs(&["url", "secret"])?;
                let deliver = self.deliver.as_ref().ok_or_else(|| Error::BadRequest("rotators aren't on this server".into()))?;
                // Its URL may hold a token: refused without saying what it is.
                deliver.check(r.sealed["url"].expose()).map_err(|_| Error::BadRequest("its URL isn't one roll calls".into()))?;
                // A backup made before rotators could test carries no `test`: off, as they were.
                Ok(vec![("test", Cell::Int(r.columns.get("test").and_then(Json::as_i64).unwrap_or(0)))])
            }
            "outside_dbs" => {
                if self.outside.is_none() {
                    return bad("databases outside roll aren't on this server");
                }
                if r.columns.get("gateway").is_some_and(|g| !g.is_null()) {
                    return bad("it's reached through a gateway, which a backup doesn't carry: register it again with a new one");
                }
                needs(&["url"])?;
                crate::outside::check_url(r.sealed["url"].expose()).map_err(|_| Error::BadRequest("its URL isn't one roll connects to".into()))?;
                crate::outside::check_ca(r.columns.get("ca").and_then(Json::as_str).map(str::to_string)).map(|_| vec![])
            }
            "github_apps" => {
                let github = self.github.as_ref().ok_or_else(|| Error::BadRequest("GitHub App tokens aren't on this server".into()))?;
                github.check(r.text("api_base")).map_err(Error::BadRequest)?;
                crate::github_app::check_repositories(&serde_json::from_value::<Vec<String>>(json("repositories")?).map_err(|_| Error::BadRequest("its repositories aren't a list".into()))?)?;
                crate::github_app::check_permissions(&serde_json::from_value(json("permissions")?).map_err(|_| Error::BadRequest("its permissions aren't a map".into()))?)?;
                needs(&["private_key"]).map(|_| vec![])
            }
            _ => bad("it isn't one a backup carries"),
        }
    }

    /// The archive's identities and syncs, in one write, with no maker: each waits (disabled,
    /// paused) until an admin resumes it, who becomes its maker then. Each identity is checked
    /// first as making it is ([`Secrets::admit_archived_identity`]); one that fails, or needs what
    /// isn't here (an environment, a gateway), is a warning.
    #[allow(clippy::too_many_arguments)]
    fn restore_workloads(
        &self,
        project: &str,
        identities: &[Row],
        syncs: &[Row],
        machines: &BTreeMap<String, usize>,
        dek: &crate::crypto::Dek,
        caller: &Caller,
        warnings: &mut Vec<String>,
        finish: &Finish,
    ) -> Result<(usize, usize)> {
        let complete = |r: &Row, columns: &[&str]| columns.iter().all(|c| r.columns.get(*c).is_some_and(|v| v.is_string() || v.is_number()));
        // Outside the write: an issuer's URL is checked through the guarded client.
        let mut admitted: Vec<(&Row, Checked)> = vec![];
        for r in identities {
            match self.admit_archived_identity(project, r, Some(caller)) {
                Ok(checked) => admitted.push((r, checked)),
                Err(e) => warnings.push(format!("identity {}: {e}; not restored", r.text("name"))),
            }
        }
        let now = self.db.now_ms()?;
        let (made, skipped) = self.db.write(|c| {
            let (mut made, mut skipped) = ((0, 0), vec![]);
            let mut count: i64 = c.query_row("SELECT COUNT(*) FROM identities WHERE project_id = ?", [project], |r| r.get(0))?;
            for (r, checked) in &admitted {
                let name = r.text("name");
                let envs: Vec<String> = serde_json::from_str(r.text("environments")).unwrap_or_default();
                let why = if let Some(e) = envs.iter().find(|e| envs::by_slug(c, project, e).is_err()) {
                    Some(format!("its environment {e} wasn't restored"))
                } else if count >= crate::identities::IDENTITIES_MAX {
                    Some(format!("a project has at most {} identities", crate::identities::IDENTITIES_MAX))
                } else {
                    None
                };
                if let Some(why) = why {
                    skipped.push(format!("identity {name}: {why}; not restored"));
                    continue;
                }
                let id = names::new_id(IDENTITIES.prefix, IDENTITIES.len);
                let mut extra = vec![("disabled_at", Cell::Int(now)), ("disabled_why", Cell::Text(RESTORED.into()))];
                extra.extend(checked.iter().cloned());
                backup_rows::import(c, &IDENTITIES, project, &id, "", now, r, dek, &extra)?;
                count += 1;
                made.0 += 1;
                if let Some(note) = machines_note(machines, r) {
                    skipped.push(note);
                }
            }
            let mut count: i64 = c.query_row("SELECT COUNT(*) FROM syncs WHERE project_id = ?", [project], |r| r.get(0))?;
            let floors = crate::guardrails::read(c)?;
            // A sync roll secrets' policy wouldn't let the project make isn't restored either (a
            // product's own kinds aren't covered, as on create).
            let off_policy = |r: &Row| {
                let kind = r.text("kind");
                let target = self.syncs.get(kind).ok();
                if target.is_some_and(|t| t.internal()) {
                    return None;
                }
                let stored = target.and_then(|t| t.stored_cloud_key(&serde_json::from_str(r.text("target")).unwrap_or_default()));
                floors.sync(kind, stored).err().map(|e| e.to_string())
            };
            // Its names' template and keep_removed, as making it checks them (syncs.rs).
            let shaped = |r: &Row| {
                let template = r.columns.get("template").and_then(Json::as_str).filter(|t| !t.is_empty());
                if let Some(Err(e)) = template.map(crate::syncs::check_template) {
                    return Some(e.to_string());
                }
                let keep_removed = r.columns.get("keep_removed").is_some_and(|v| v.as_i64().is_some_and(|n| n != 0) || v.as_bool() == Some(true));
                let certificate = self.syncs.get(r.text("kind")).is_ok_and(|t| t.certificate());
                (certificate && (template.is_some_and(|t| t != crate::syncs::DEFAULT_TEMPLATE) || keep_removed)).then(|| format!("a {} sync has no template or keep_removed: it pushes one certificate", r.text("kind")))
            };
            for r in syncs {
                let label = sync_label(r);
                let env = envs::by_slug(c, project, r.text("environment"));
                let why = if !complete(r, &["path", "kind", "target", "prefix", "state"]) {
                    Some("the backup doesn't hold all of it".to_string())
                } else if let Some(why) = shaped(r) {
                    Some(why)
                } else if let Some(why) = off_policy(r) {
                    Some(why)
                } else if env.is_err() {
                    Some("its environment wasn't restored".into())
                } else if count >= crate::syncs::PER_PROJECT {
                    Some(format!("a project has at most {} syncs", crate::syncs::PER_PROJECT))
                } else {
                    None
                };
                let (Ok(env), None) = (env, why.clone()) else {
                    skipped.push(format!("{label}: {}; not restored", why.unwrap_or_default()));
                    continue;
                };
                if r.without_credential {
                    skipped.push(format!("{label}: {}", crate::syncs::NO_CREDENTIAL));
                }
                let why = if r.without_credential { crate::syncs::NO_CREDENTIAL } else { RESTORED };
                let id = names::new_id(SYNCS.prefix, SYNCS.len);
                // Nothing at its target: what it made and pushed there (`made`, the stamps an older
                // sync's count as made) and the certificate it replaces (`remote_id`) are an
                // archive's claim, and an admin who can't read the folder's credential writes the
                // archive. A GitHub sync then touches only names it makes again (syncs.rs,
                // `Owned`), and a certificate sync imports a new certificate.
                let extra = [
                    ("env_id", Cell::Text(env.id)),
                    ("made", Cell::Text("[]".into())),
                    ("state", Cell::Text("{}".into())),
                    ("remote_id", Cell::Null),
                    ("status", Cell::Text("pending".into())),
                    ("running_until", Cell::Int(0)),
                    ("retry_at", Cell::Int(0)),
                    ("paused_at", Cell::Int(now)),
                    ("paused_why", Cell::Text(why.into())),
                ];
                backup_rows::import(c, &SYNCS, project, &id, "", now, r, dek, &extra)?;
                count += 1;
                made.1 += 1;
            }
            finish(c, made)?;
            Ok::<_, Error>((made, skipped))
        })?;
        warnings.extend(skipped);
        Ok(made)
    }

    /// An archived identity checked as making it is ([`Secrets::admit_identity`]: the shared-issuer
    /// rule, the issuer URL, the TTL range, an AWS one's ARN, a machine one's empty fields), its
    /// address list and scope as they're read (the scope only what `caller` may grant, when it's a
    /// restore's), and none that logs a gateway in. Answers the columns to write as checked.
    fn admit_archived_identity(&self, project: &str, r: &Row, caller: Option<&Caller>) -> Result<Checked> {
        let complete = ["name", "issuer", "audience", "subject", "claims", "actions", "ttl_minutes"].iter().all(|c| r.columns.get(*c).is_some_and(|v| v.is_string() || v.is_number()));
        if !complete {
            return Err(Error::BadRequest("the backup doesn't hold all of it".into()));
        }
        if r.columns.get("gateway").is_some_and(|g| !g.is_null()) {
            return Err(Error::BadRequest("it logs a gateway in, which a backup doesn't carry".into()));
        }
        let name = r.text("name");
        if name.trim().is_empty() || name.chars().count() > 64 {
            return Err(Error::BadRequest("its name isn't one roll takes".into()));
        }
        let read = |column: &str| Error::BadRequest(format!("its {column} isn't one roll reads"));
        let kind = crate::identities::IdentityKind::from_stored(r.columns.get("kind").and_then(Json::as_str)).ok_or_else(|| read("kind"))?;
        let claims: BTreeMap<String, String> = serde_json::from_str(r.text("claims")).map_err(|_| read("claims"))?;
        let ttl = r.columns.get("ttl_minutes").and_then(Json::as_i64).ok_or_else(|| read("ttl_minutes"))?;
        let jwks = Some(r.text("jwks").to_string()).filter(|j| !j.is_empty());
        let (issuer, audience, subject, jwks, _) = self.admit_identity(project, kind, r.text("issuer").into(), r.text("audience").into(), r.text("subject").into(), &claims, jwks, ttl)?;
        let list = |column: &str| -> Result<Option<Vec<String>>> {
            match r.columns.get(column).and_then(Json::as_str) {
                None => Ok(None),
                Some(s) => serde_json::from_str(s).map(Some).map_err(|_| read(column)),
            }
        };
        let allowed_ips = crate::caller::allowed(list("allowed_ips")?)?;
        let actions: Vec<Action> = serde_json::from_str(r.text("actions")).map_err(|_| read("actions"))?;
        let (environments, paths, actions) = match caller {
            Some(caller) => {
                // Restored disabled and with no maker: enabling it asks again, and records that.
                let trust = crate::reveal_requests::Trust::of(kind.as_str(), &issuer, &audience, &subject, &claims, jwks.as_deref(), allowed_ips.as_deref());
                let (environments, paths, actions, lasted) = crate::caller::scope(project, name, list("environments")?, list("paths")?, actions, &trust, caller)?;
                lasted.not_kept();
                (environments, paths, actions)
            }
            None => (list("environments")?, list("paths")?, actions),
        };
        let text = |v: Option<String>| v.map_or(Cell::Null, Cell::Text);
        let json_of = |v: &Option<Vec<String>>| text(v.as_ref().map(|l| serde_json::to_string(l).expect("JSON")));
        Ok(vec![
            ("issuer", Cell::Text(issuer)),
            ("audience", Cell::Text(audience)),
            ("subject", Cell::Text(subject)),
            ("jwks", text(jwks)),
            ("allowed_ips", json_of(&allowed_ips)),
            ("environments", json_of(&environments)),
            ("paths", json_of(&paths)),
            ("actions", Cell::Text(serde_json::to_string(&actions).expect("JSON"))),
            ("kind", text(kind.stored().map(str::to_string))),
        ])
    }

    /// Compare an opened archive with the live project, writing nothing: what a restore would
    /// bring back, what changed since, what the backup doesn't hold, what a restore would refuse.
    /// By names and counts only: values, keys and certificates are compared here and never
    /// answered. For a caller who may back the project up, and audited (it reads every value to
    /// compare). A token gets counts only, its registrations, encryption keys and syncs compared
    /// without their keys, bytes and credentials (it can't take those out either: [`carries_keys`]), and [`VERIFIES_PER_MINUTE`] calls a minute, as
    /// `/scan` limits a scanner: so it can't confirm guesses at what it can't read.
    pub fn verify_backup(&self, project: &str, archive: Archive, caller: &Caller) -> Result<Verified> {
        need_whole(caller, project)?;
        if !(1..=V).contains(&archive.v) {
            return Err(Error::BadRequest(format!("an archive of version {} (this server reads 1 to {V})", archive.v)));
        }
        if caller.principal != "operator" {
            let (calls, _) = self.count_calls(&format!("backup.verify:{}", caller.principal), 1)?;
            if calls > VERIFIES_PER_MINUTE {
                self.audit_now(project, caller, "backup.verify", None, None, &[], &format!("refused a verify: over {VERIFIES_PER_MINUTE} a minute"));
                return Err(Error::TooMany(format!("at most {VERIFIES_PER_MINUTE} verifies a minute: try again in a minute")));
            }
        }
        let names = carries_keys(caller);
        // What a restore would refuse, as it would: never the identities' scope (that's the restorer's).
        let mut refused = vec![];
        if names {
            for r in &archive.registrations {
                if let Some(t) = backup_rows::table(&r.kind)
                    && let Err(e) = self.admit(t, r)
                {
                    refused.push(format!("{}: {e}", registration_label(r)));
                }
            }
            for r in &archive.identities {
                if let Err(e) = self.admit_archived_identity(project, r, None) {
                    refused.push(format!("identity {}: {e}", r.text("name")));
                }
            }
        }
        // What the archive holds by name only (a token's) is compared by name on both sides, as is
        // everything for a token: never by material it can't take out.
        let bare_keys: std::collections::BTreeSet<String> = archive.encryption_keys.iter().filter(|k| k.versions.is_empty()).map(|k| k.name.clone()).collect();
        let bare_syncs: std::collections::BTreeSet<String> = archive.syncs.iter().filter(|r| r.without_credential).map(sync_label).collect();
        let live = self.archive(project)?;
        let live_keys: usize = self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT COUNT(*) FROM secrets WHERE project_id = ?", [project], |r| r.get::<_, i64>(0))? as usize))?;
        let envs = |a: &Archive| -> BTreeMap<String, [u8; 32]> { a.environments.iter().map(|e| (e.slug.clone(), fingerprint(&(&e.base, &e.labels, e.protected, e.approvals, &e.approvers, &e.folders, e.approval_ttl_days.unwrap_or(crate::folder_policy::APPROVAL_TTL_DAYS), &e.bypass)))).collect() };
        let keys = |a: &Archive| -> BTreeMap<String, [u8; 32]> {
            a.environments
                .iter()
                .flat_map(|e| e.secrets.iter().map(move |s| (key_label(&e.slug, &s.path, &s.key), fingerprint(&(s.link.as_ref().map(Link::fingerprint), &s.value)))))
                .collect()
        };
        let registrations = |a: &Archive| -> BTreeMap<String, [u8; 32]> {
            let mut out: BTreeMap<String, [u8; 32]> = a.registrations.iter().map(|r| (registration_label(r), fingerprint(&(&r.columns, names.then_some(&r.sealed), &r.certificates)))).collect();
            out.extend(a.encryption_keys.iter().map(|k| (format!("encryption key {}", k.name), fingerprint(&(names && !bare_keys.contains(&k.name)).then_some(&k.versions)))));
            out
        };
        let identities = |a: &Archive| -> BTreeMap<String, [u8; 32]> { a.identities.iter().map(|r| (format!("identity {}", r.text("name")), fingerprint(&r.columns))).collect() };
        let syncs = |a: &Archive| -> BTreeMap<String, [u8; 32]> {
            a.syncs
                .iter()
                .map(|r| {
                    let label = sync_label(r);
                    if !names {
                        return (label, fingerprint(&()));
                    }
                    let mut target = r.columns.get("target").and_then(Json::as_str).and_then(|t| serde_json::from_str::<Json>(t).ok()).unwrap_or_default();
                    if bare_syncs.contains(&label) {
                        crate::syncs::mask_target(&mut target);
                    }
                    (label, fingerprint(&(target, r.columns.get("keys"), r.columns.get("prefix"))))
                })
                .collect()
        };
        let (a, l) = (archive.settings.clone().unwrap_or_default(), live.settings.clone().unwrap_or_default());
        let mut settings = vec![];
        if archive.settings.is_some() {
            if a.history_days != l.history_days {
                settings.push("history_days".to_string());
            }
            if a.validity_checks != l.validity_checks {
                settings.push("validity_checks".into());
            }
            if a.leak_rotate.as_deref().unwrap_or("off") != l.leak_rotate.as_deref().unwrap_or("off") {
                settings.push("leaks.rotate".into());
            }
            if a.breakglass != l.breakglass {
                settings.push("breakglass".into());
            }
        }
        let v = Verified {
            environments: diff(envs(&archive), envs(&live), names),
            keys: diff(keys(&archive), keys(&live), names),
            registrations: diff(registrations(&archive), registrations(&live), names),
            identities: diff(identities(&archive), identities(&live), names),
            syncs: diff(syncs(&archive), syncs(&live), names),
            refused,
            names,
            settings,
            machines: if names { archive.identities.iter().filter_map(|r| machines_note(&archive.machines, r)).collect() } else { vec![] },
            left_out: archive.left_out,
            live_keys,
            project: archive.project,
            at: archive.at,
            v: archive.v,
        };
        let summary = format!(
            "checked a backup of {} against the project: {} keys missing, {} changed, {} registrations missing, {} changed (nothing written)",
            v.project, v.keys.counts.missing, v.keys.counts.changed, v.registrations.counts.missing, v.registrations.counts.changed
        );
        self.audit_now(project, caller, "backup.verify", None, None, &[], &summary);
        Ok(v)
    }

    /// The newest scheduled backup in the project's bucket, still sealed (`{sealed, context,
    /// key}`): for `roll secrets backup verify --latest-from-bucket`, which opens it where the key
    /// is. roll can't open it either.
    pub fn latest_backup(&self, project: &str, caller: &Caller) -> Result<Json> {
        let schedule = self.backup_schedule(project, caller)?.ok_or_else(|| Error::NotFound("the project isn't backed up on a schedule".into()))?;
        let key = schedule.last_key.ok_or_else(|| Error::NotFound("no scheduled backup has landed yet".into()))?;
        let deliver = self.deliver.as_ref().ok_or_else(|| Error::BadRequest("scheduled backups aren't on this server".into()))?;
        // As a run does: only from a bucket the project still has.
        if !self.members(project)?.contains(&("bucket".to_string(), schedule.bucket.clone())) {
            return Err(Error::BadRequest(self.not_linkable(project, "bucket", &schedule.bucket)));
        }
        let mut v = deliver.get_object(&schedule.bucket, &key, BODY_MAX)?;
        if !v.is_object() || !v["sealed"].is_object() {
            return Err(Error::Link(format!("{key} in {} isn't a sealed backup", schedule.bucket)));
        }
        v["key"] = Json::String(key);
        Ok(v)
    }
}

/// A backup someone took (or, asked for, a verify they ran), as its audit row says: who, when,
/// and the registrations it carried with their keys (by name: `CA internal`).
pub(crate) struct Taken {
    /// Who took it: a person (an admin's session too, as the row's actor; on a row from before
    /// that, its `taken_by`), `operator` (the deployment's token, or an admin's session before
    /// either was recorded: nothing tells whose), `token:…`; a scheduled one is its schedule's
    /// maker's.
    pub actor: String,
    pub at: i64,
    pub registrations: Vec<String>,
}

/// How far back health and offboarding look for backups someone took: the project's history
/// (`history_days`), or 90 days where it keeps everything.
pub(crate) fn taken_days(history_days: Option<i64>) -> i64 {
    history_days.unwrap_or(90)
}

/// The most backup rows read for reach, health and offboarding.
const TAKEN_MAX: i64 = 10_000;

impl Secrets {
    /// The project's backups since `since` (ms), newest first; with `verifies`, its verifies too
    /// (they read every value to compare). For reach, health and offboarding: what left, with whom.
    pub(crate) fn backups_taken(&self, project: &str, since: i64, verifies: bool) -> Result<Vec<Taken>> {
        // Backups alone name the one action, so the partial index `audit_backups` serves it.
        let actions = if verifies { "IN ('project.backup', 'backup.verify')" } else { "= 'project.backup'" };
        let (rows, schedule): (Vec<(String, i64, String)>, Option<String>) = self.db.read(|c| {
            let rows = c.query(&format!("SELECT COALESCE(taken_by, actor), at, keys FROM audit WHERE project_id = ? AND at >= ? AND action {actions} ORDER BY id DESC LIMIT ?"), params![project, since, TAKEN_MAX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let schedule = c.query_row("SELECT created_by FROM backup_schedules WHERE project_id = ?", [project], |r| r.get(0)).optional()?;
            Ok::<_, Error>((rows, schedule))
        })?;
        let scheduled = format!("backup:{project}");
        Ok(rows
            .into_iter()
            .map(|(actor, at, keys)| {
                let actor = if actor == scheduled { schedule.clone().unwrap_or(actor) } else { actor };
                Taken { actor, at, registrations: crate::from_json(&keys) }
            })
            .collect())
    }
}

/// What to do about a registration a backup carried out, now its taker has left: a CA is
/// re-issued (a new CA, its certificates moved to it), a credential is rotated at its service.
pub(crate) fn advice(registration: &str) -> String {
    if registration.starts_with("CA ") || registration.starts_with("SSH CA ") {
        format!("{registration}: re-issue it (its key left in the backup)")
    } else if registration.starts_with("ACME account") {
        format!("{registration}: deactivate it at the CA")
    } else {
        format!("{registration}: rotate its credential at its service")
    }
}

/// The most a backup's archive is (its JSON, before sealing): a backup over it is refused
/// ([`Secrets::backup`], a schedule's run, which Health lists as `backup_failing`), so everything
/// roll writes restores and verifies. Bodies aren't streamed: the archive is one JSON document.
pub const ARCHIVE_MAX: usize = 48 << 20;

/// The most `…/restore` and `…/backup/verify` take, and of a scheduled backup `latest_backup`
/// reads: [`ARCHIVE_MAX`] sealed (base64, 4/3 of it) with room for its envelope. A restore's body
/// is the opened archive, so this also takes one made before the cap, up to 64 MiB. Only the
/// bytes received are buffered (axum's limit), and nothing is sized from a count in the archive.
pub const BODY_MAX: usize = ARCHIVE_MAX / 3 * 4 + (1 << 20);

/// A SHA-256 of what's compared: never answered, and the serialization is wiped.
fn fingerprint(v: &impl Serialize) -> [u8; 32] {
    use roll_crypto::sha2::Digest;
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(v).expect("JSON"));
    roll_crypto::sha2::Sha256::digest(&*bytes).into()
}

/// `archive` against `live`, by name; with `names` false, counts only.
fn diff(archive: BTreeMap<String, [u8; 32]>, live: BTreeMap<String, [u8; 32]>, names: bool) -> Diff {
    let missing: Vec<String> = archive.keys().filter(|k| !live.contains_key(*k)).cloned().collect();
    let extra: Vec<String> = live.keys().filter(|k| !archive.contains_key(*k)).cloned().collect();
    let changed: Vec<String> = archive.iter().filter(|(k, v)| live.get(*k).is_some_and(|l| l != *v)).map(|(k, _)| k.clone()).collect();
    let counts = Counts { missing: missing.len(), extra: extra.len(), changed: changed.len() };
    let named = |l: Vec<String>| if names { l } else { vec![] };
    Diff { archive: archive.len(), live: live.len(), missing: named(missing), extra: named(extra), changed: named(changed), counts }
}

fn key_label(env: &str, path: &str, key: &str) -> String {
    format!("{env}:{}{key}", if path == "/" { "/".to_string() } else { format!("{path}/") })
}

/// What a restore of a machine identity leaves behind: its machines (`None`: it isn't one).
fn machines_note(machines: &BTreeMap<String, usize>, r: &Row) -> Option<String> {
    let kind = crate::identities::IdentityKind::from_stored(r.columns.get("kind").and_then(Json::as_str));
    if kind != Some(crate::identities::IdentityKind::Machine) {
        return None;
    }
    let name = r.text("name");
    let live = machines.get(name).map_or(String::new(), |n| format!(" ({n} {} live at the backup)", if *n == 1 { "was" } else { "were" }));
    Some(format!("identity {name}: its machines don't come back with it (a backup holds no machine credential): each needs a new bootstrap token{live}"))
}

fn sync_label(r: &Row) -> String {
    format!("{} sync on {}:{}", r.text("kind"), r.text("environment"), r.text("path"))
}

/// A token's archive ([`carries_keys`]): syncs without their signing secret and with their
/// targets' URLs by host only, encryption keys by name only. Answers the syncs that lost something.
fn strip_credentials(archive: &mut Archive) -> Vec<String> {
    let mut bare = vec![];
    for r in &mut archive.syncs {
        let mut target = serde_json::from_str::<Json>(r.text("target")).unwrap_or_default();
        let urls = crate::syncs::mask_target(&mut target);
        if urls {
            r.columns.insert("target".into(), Json::String(target.to_string()));
        }
        if urls || !r.sealed.is_empty() {
            r.sealed.clear();
            r.without_credential = true;
            bare.push(sync_label(r));
        }
    }
    for k in &mut archive.encryption_keys {
        k.versions.clear();
        k.vault.clear();
        k.imported.clear();
    }
    bare
}

fn registration_label(r: &Row) -> String {
    let what = backup_rows::table(&r.kind).map_or(r.kind.as_str(), |t| t.what);
    format!("{what} {}", r.text("name"))
}

/// The associated data of a backup: bound to the project it was taken from.
pub fn context(project: &str) -> String {
    format!("roll-secrets-backup:{project}")
}

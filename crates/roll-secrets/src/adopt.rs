//! Adopting what the operator account made (docs/secrets.md, "Health": `operator_made`): a
//! registration whose maker is `operator` (an admin's session before roll recorded the person, or
//! the deployment's own token; nothing tells which) acts whoever made it. A standing admin of the
//! project, signed in or with their own token, adopts it: it's theirs from then on and acts only
//! while they may, as everything a person made does (`maker_reaches`, `registration_reaches`). Or
//! they remove it where it's registered. Only `operator`'s: never another person's.

use crate::access::{Action, Caller, Scope};
use crate::caller::Origin;
use crate::{Error, Result, Secrets, audit};
use code_sql::params;
use serde::{Deserialize, Serialize};

/// A kind of registration that can carry `operator` as its maker.
pub(crate) struct Kind {
    /// Its name in a finding's `adopt` and the route's body.
    pub name: &'static str,
    pub table: &'static str,
    /// The column naming one within the project (its id; an environment's slug; a key's id).
    pub id: &'static str,
    /// Its maker's column.
    pub maker: &'static str,
    /// How Health and the audit log name one.
    pub what: &'static str,
    /// How a person removes one instead.
    pub remove: &'static str,
}

/// Every kind that acts later as its maker and can be adopted. Syncs, folder shares, secret
/// requests and share links aren't: each pins what its maker may do when it's made, so it's made
/// again instead.
pub(crate) const KINDS: &[Kind] = &[
    Kind { name: "audit_sink", table: "audit_sinks", id: "id", maker: "created_by", what: "audit sink", remove: "delete it (DELETE …/audit/sinks/{id})" },
    Kind { name: "notify_url", table: "environments", id: "slug", maker: "notify_by", what: "approval notices' URL", remove: "clear it (PATCH …/environments/{env} {\"notify_url\": null})" },
    Kind { name: "host_binding", table: "key_hosts", id: "secret_id", maker: "set_by", what: "host binding", remove: "clear it (DELETE …/secrets/{key}/hosts)" },
    Kind { name: "gateway", table: "gateways", id: "id", maker: "created_by", what: "gateway", remove: "delete it (DELETE …/gateways/{id})" },
    Kind { name: "acme_binding", table: "acme_bindings", id: "id", maker: "created_by", what: "ACME binding", remove: "revoke it" },
    Kind { name: "est_binding", table: "est_bindings", id: "id", maker: "created_by", what: "EST binding", remove: "revoke it" },
    Kind { name: "scep_binding", table: "scep_bindings", id: "id", maker: "created_by", what: "SCEP binding", remove: "revoke it" },
    Kind { name: "est_proxy", table: "est_proxies", id: "id", maker: "created_by", what: "EST TLS proxy", remove: "remove it" },
    Kind { name: "identity", table: "identities", id: "id", maker: "created_by", what: "workload identity", remove: "delete it (DELETE …/identities/{id})" },
    Kind { name: "backup_schedule", table: "backup_schedules", id: "project_id", maker: "created_by", what: "backup schedule", remove: "delete it (DELETE …/backup/schedule)" },
    Kind { name: "placeholder", table: "placeholders", id: "id", maker: "issued_by", what: "placeholder", remove: "revoke it" },
    Kind { name: "ca", table: "cas", id: "id", maker: "created_by", what: "CA", remove: "delete it once no key links to it" },
    Kind { name: "ssh_ca", table: "ssh_cas", id: "id", maker: "created_by", what: "SSH CA", remove: "delete it once no key links to it" },
    Kind { name: "saas_rotator", table: "saas_rotators", id: "id", maker: "created_by", what: "SaaS rotator", remove: "delete it once no key links to it" },
    Kind { name: "public_cert", table: "public_certs", id: "id", maker: "created_by", what: "public certificate", remove: "delete it once no key links to it" },
    Kind { name: "rotator", table: "rotators", id: "id", maker: "created_by", what: "rotator", remove: "delete it once no key links to it" },
    Kind { name: "outside_database", table: "outside_dbs", id: "id", maker: "created_by", what: "database outside roll", remove: "delete it once no key links to it" },
    Kind { name: "github_app", table: "github_apps", id: "id", maker: "created_by", what: "GitHub App", remove: "delete it once no key links to it" },
    Kind { name: "aws_role", table: "aws_roles", id: "id", maker: "created_by", what: "AWS role", remove: "delete it once no key links to it" },
    Kind { name: "aws_user", table: "aws_users", id: "id", maker: "created_by", what: "AWS IAM user", remove: "delete it once no key links to it" },
    Kind { name: "cloud_account", table: "cloud_accounts", id: "id", maker: "created_by", what: "cloud account", remove: "delete it once no key links to it" },
    Kind { name: "kubernetes_cluster", table: "kubernetes_clusters", id: "id", maker: "created_by", what: "Kubernetes cluster", remove: "delete it once no key links to it" },
    Kind { name: "snowflake_account", table: "snowflake_accounts", id: "id", maker: "created_by", what: "Snowflake account", remove: "delete it once no key links to it" },
    Kind { name: "atlas_project", table: "atlas_projects", id: "id", maker: "created_by", what: "Atlas project", remove: "delete it once no key links to it" },
    Kind { name: "directory", table: "directories", id: "id", maker: "created_by", what: "directory", remove: "delete it once no key links to it" },
];

/// The registrations a link names (its provider's `maker`): Health lists them by name.
pub(crate) const PROVIDERS: &[&str] = &["ca", "ssh_ca", "saas_rotator", "public_cert", "rotator", "outside_database", "github_app", "aws_role", "aws_user", "cloud_account", "kubernetes_cluster", "snowflake_account", "atlas_project", "directory"];

pub(crate) fn kind(name: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.name == name)
}

/// `POST …/adopt`: which registration.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adopt {
    pub kind: String,
    pub id: String,
}

/// What was adopted, and whose it is now.
#[derive(Debug, Serialize)]
pub struct Adopted {
    pub kind: String,
    pub id: String,
    pub by: String,
}

impl Secrets {
    /// The project's registrations links act through ([`PROVIDERS`]) and its backup schedule whose
    /// maker is `operator`: `(kind, id, name)`, for Health's `operator_made`.
    pub(crate) fn operator_registrations(&self, project: &str) -> Result<Vec<(&'static str, String, String)>> {
        self.db.read(|c| {
            let mut out = vec![];
            for k in KINDS.iter().filter(|k| PROVIDERS.contains(&k.name)) {
                let rows: Vec<(String, String)> = c.query(&format!("SELECT id, name FROM {} WHERE project_id = ? AND created_by = 'operator' ORDER BY name", k.table), [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
                out.extend(rows.into_iter().map(|(id, name)| (k.name, id, name)));
            }
            let backup: Vec<(String, String)> = c.query("SELECT project_id, bucket FROM backup_schedules WHERE project_id = ? AND created_by = 'operator'", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            out.extend(backup.into_iter().map(|(id, bucket)| ("backup_schedule", id, format!("to bucket {bucket}"))));
            Ok(out)
        })
    }

    /// Make a registration the operator account made the caller's: a standing admin of the
    /// project who is a person (signed in, or their own token). In one write, only while its maker
    /// is still `operator`. Audited as `registration.adopt`.
    pub fn adopt(&self, project: &str, a: &Adopt, caller: &Caller) -> Result<Adopted> {
        caller.need(Action::Admin, &Scope::whole(project))?;
        let k = kind(&a.kind).ok_or_else(|| Error::BadRequest(format!("kind is one of {}", KINDS.iter().map(|k| k.name).collect::<Vec<_>>().join(", "))))?;
        if a.id.is_empty() || a.id.len() > 200 {
            return Err(Error::BadRequest("id names the registration, as Health lists it".into()));
        }
        // What it does from now on is the adopter's to answer for, on their standing rules (D16).
        if !self.standing_allows(caller, Action::Admin, &Scope::whole(project))? {
            return Err(Error::Forbidden("adopting a registration is a standing admin's: an elevation ends, and what it adopted would act past it".into()));
        }
        let by = self.maker_of(caller)?;
        if !matches!(self.maker(&by)?, Origin::Person(_)) {
            return Err(Error::BadRequest("adopting binds a registration to a person: adopt it signed in, or with your own token".into()));
        }
        self.project(project)?;
        // An approval notices' URL set before roll recorded who has no maker either.
        let unknown = if k.name == "notify_url" { format!("({m} = 'operator' OR {m} IS NULL) AND notify_url IS NOT NULL", m = k.maker) } else { format!("{} = 'operator'", k.maker) };
        let session = k.name == "notify_url" && self.sees_decoys(project, caller);
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let set = if k.name == "notify_url" { format!("{} = ?, notify_set_by_session = {}", k.maker, session as i64) } else { format!("{} = ?", k.maker) };
            let n = c.execute(&format!("UPDATE {} SET {set} WHERE project_id = ? AND {} = ? AND {unknown}", k.table, k.id), params![by, project, a.id])?;
            if n == 0 {
                return Err(Error::NotFound(format!("no {} {} of this project made by the operator account", k.what, a.id)));
            }
            audit::record(c, self.keys()?, project, caller, "registration.adopt", None, None, &[], &format!("adopted {} {} made by the operator account: it acts as {by} from now on", k.what, a.id), now)
        })?;
        Ok(Adopted { kind: k.name.to_string(), id: a.id.clone(), by })
    }
}

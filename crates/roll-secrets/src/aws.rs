//! Dynamic AWS credentials (docs/secrets.md, "AWS"): a project registers a role in its own AWS
//! account, and a `dynamic` link to it gets a short-lived session per lease (STS AssumeRole), as
//! Vault's AWS engine does: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`.
//!
//! A role trusts roll one of two ways:
//! - **ExternalId** (`trust: "external_id"`): roll's own AWS role assumes it with ExternalId
//!   `roll-secrets:<project>`.
//! - **roll's issuer** (`trust: "oidc"`): `AssumeRoleWithWebIdentity` with a token roll's OIDC issuer
//!   (issuer.rs) signs for the project (`sub` `roll-secrets:<project>`, `aud` `sts.amazonaws.com`),
//!   as GCP and Azure work: roll holds no AWS credential at all.
//!
//! Either way registering a role proves its trust pins this project: a made-up project's ExternalId,
//! or token, must be refused. So no tenant can register (and assume) another customer's role that
//! trusts roll. STS can't end one session early: a lease that ends is valid at AWS until its
//! session expires (its TTL plus five minutes at most).

use crate::access::{Action, Caller, Scope};
use crate::links::{Field, Issued, Link, LinkProvider, Mode};
use crate::{Error, Result, Secrets, Value, audit, names};
use code_sql::{Db, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS aws_roles (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    role_arn TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
";

pub(crate) const KIND: &str = "aws";

/// A session from STS AssumeRole. `expires_at`: unix ms.
pub struct Session {
    pub access_key_id: Value,
    pub secret_access_key: Value,
    pub session_token: Value,
    pub expires_at: i64,
}

/// STS, and IAM as a role roll assumed (rolld: the AWS SDK, with roll's own credentials). Calls
/// block; errors are AWS's code or reason, never a credential. `policy`: an inline session policy
/// (STS's `Policy`), so the session may do only what both it and the role allow.
pub trait Sts: Send + Sync {
    fn assume(&self, role_arn: &str, external_id: &str, session_name: &str, seconds: i32, policy: Option<&str>) -> std::result::Result<Session, String>;
    /// AssumeRoleWithWebIdentity with `token` (roll's issuer's): no AWS credential of roll's.
    fn assume_web_identity(&self, role_arn: &str, token: &str, session_name: &str, seconds: i32, policy: Option<&str>) -> std::result::Result<Session, String> {
        let _ = (role_arn, token, session_name, seconds, policy);
        Err("web identity isn't on this server".into())
    }
    /// An IAM user's access key ids, as `role_arn` (iam.rs).
    fn iam_keys(&self, role_arn: &str, external_id: &str, user: &str) -> std::result::Result<Vec<String>, String> {
        let _ = (role_arn, external_id, user);
        Err("IAM isn't on this server".into())
    }
    /// A new access key for `user`: its id and secret.
    fn iam_create_key(&self, role_arn: &str, external_id: &str, user: &str) -> std::result::Result<(Value, Value), String> {
        let _ = (role_arn, external_id, user);
        Err("IAM isn't on this server".into())
    }
    /// Delete one of `user`'s keys (one that's gone already is fine).
    fn iam_delete_key(&self, role_arn: &str, external_id: &str, user: &str, key_id: &str) -> std::result::Result<(), String> {
        let _ = (role_arn, external_id, user, key_id);
        Err("IAM isn't on this server".into())
    }
}

/// The ExternalId roll presents for `project`.
pub fn external_id(project: &str) -> String {
    format!("roll-secrets:{project}")
}

/// Whether STS's error is a refusal of the caller (the trust policy said no), not a failure to ask.
fn refused(why: &str) -> bool {
    matches!(why, "AccessDenied" | "InvalidIdentityToken")
}

/// The audience of the token roll's issuer signs for AWS (IAM's OIDC provider names it).
pub const AWS_AUDIENCE: &str = "sts.amazonaws.com";

/// How a role trusts roll.
const TRUSTS: &[&str] = &["external_id", "oidc"];

/// roll's issuer, for roles that trust it: its URL and the keyring that opens its signing key.
#[derive(Clone)]
pub(crate) struct Issuing {
    pub url: String,
    pub keys: crate::crypto::Keyring,
}

/// What a session of a project's role takes on this server: STS, and roll's issuer for roles that
/// trust it.
#[derive(Clone)]
pub(crate) struct Aws {
    pub sts: Arc<dyn Sts>,
    pub issuing: Option<Issuing>,
}

impl Aws {
    /// A session of the project's role `id` (`awr_…`) named `roll-<label>`, narrowed by the inline
    /// session policy `policy` makes from the role's ARN, for STS's shortest 15 minutes. The role
    /// must be the project's.
    pub(crate) fn role_session(&self, db: &Db, project: &str, id: &str, label: &str, policy: impl FnOnce(&str) -> Result<String>) -> Result<Session> {
        let (name, arn, trust): (String, String, String) = db
            .read(|c| c.query_row("SELECT name, role_arn, COALESCE(trust, 'external_id') FROM aws_roles WHERE id = ? AND project_id = ?", [id, project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?
            .ok_or_else(|| Error::Link(format!("AWS role {id} isn't one of the project's any more")))?;
        let policy = policy(&arn)?;
        session(&*self.sts, db, self.issuing.as_ref(), project, &arn, &trust, &session_name(label), 900, Some(&policy)).map_err(|why| Error::Link(format!("AWS didn't let roll assume {name}: {why}")))
    }
}

/// The 12-digit account of a role's ARN (checked by [`check_role`] when it was registered).
pub(crate) fn role_account(arn: &str) -> Option<&str> {
    arn.split(':').nth(4).filter(|a| a.len() == 12 && a.bytes().all(|b| b.is_ascii_digit()))
}

/// What roll still has to revoke as registration `id` of link kind `kind`: the keys linked to it
/// (each holds the credential it issued last), else how many retired credentials wait out their
/// grace period. `None` when nothing does.
pub(crate) fn issued_through(c: &code_sql::Conn<'_>, project: &str, kind: &str, id: &str) -> Result<Option<String>> {
    let (kind_like, ref_like) = (format!("%\"kind\":\"{kind}\"%"), format!("%\"ref\":\"{id}\"%"));
    let linked: Vec<String> = c.query("SELECT key FROM secrets WHERE project_id = ? AND link LIKE ? AND link LIKE ? ORDER BY key LIMIT 5", params![project, kind_like, ref_like], |r| r.get(0))?;
    if !linked.is_empty() {
        return Ok(Some(format!("linked to {}", linked.join(", "))));
    }
    let waiting: i64 = c.query_row("SELECT COUNT(*) FROM leases WHERE project_id = ? AND revoked_at IS NULL AND link LIKE ? AND link LIKE ?", params![project, kind_like, ref_like], |r| r.get(0))?;
    Ok((waiting > 0).then(|| format!("{waiting} retired credential(s) still to revoke after their grace period")))
}

/// What roll issued through role `id` and revokes through it: an IAM user's access keys, a Cognito
/// client's secrets. Named for a 409.
fn issued_through_role(c: &code_sql::Conn<'_>, project: &str, id: &str) -> Result<Option<String>> {
    let users: Vec<(String, String)> = c.query("SELECT id, name FROM aws_users WHERE project_id = ? AND role_id = ? ORDER BY name", [project, id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for (user, name) in users {
        if let Some(why) = issued_through(c, project, crate::iam::KIND, &user)? {
            return Ok(Some(format!("IAM user {name}'s keys ({why})")));
        }
    }
    let cognito: Vec<(String, String)> = c.query("SELECT id, name FROM saas_rotators WHERE project_id = ? AND vendor = 'cognito' AND target LIKE ? ORDER BY name", params![project, format!("%\"aws_role\":\"{id}\"%")], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for (rotator, name) in cognito {
        if let Some(why) = issued_through(c, project, crate::saas::KIND, &rotator)? {
            return Ok(Some(format!("Cognito rotator {name}'s client secrets ({why})")));
        }
    }
    Ok(None)
}

/// 409 for a role moving to another account while `why` still depends on the one it's in.
fn moved_away(old: &AwsRole, to: &str, why: &str) -> Error {
    let account = |arn: &str| role_account(arn).unwrap_or("?").to_string();
    Error::Conflict(
        "in_use",
        format!("{} is in AWS account {} and roll revokes {why} through it there: it can't move to account {} until they're unlinked and revoked (or register the new account's role as another role)", old.name, account(&old.role_arn), account(to)),
    )
}

/// SigV4 for a `POST /` to an AWS service's JSON or query API: the `Authorization` header and
/// `X-Amz-Date`, signing content-type, host, the date and every header in `extra` (lowercase names,
/// such as `x-amz-target` and a session's `x-amz-security-token`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sigv4(host: &str, region: &str, service: &str, content_type: &str, extra: &[(&str, &str)], body: &[u8], key_id: &str, secret: &str, now: time::OffsetDateTime) -> (Value, String) {
    use roll_crypto::hmac::{Hmac, Mac};
    use roll_crypto::sha2::{Digest, Sha256};
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    // Each key of the chain (`kDate`, `kRegion`, `kService`, `kSigning`) is zeroed as it's dropped.
    let hmac = |k: &[u8], m: &str| {
        let mut h = <Hmac<Sha256> as Mac>::new_from_slice(k).expect("any key length");
        h.update(m.as_bytes());
        zeroize::Zeroizing::new(h.finalize().into_bytes().to_vec())
    };
    let date = format!("{:04}{:02}{:02}", now.year(), now.month() as u8, now.day());
    let amz = format!("{date}T{:02}{:02}{:02}Z", now.hour(), now.minute(), now.second());
    let mut headers: Vec<(&str, &str)> = vec![("content-type", content_type), ("host", host), ("x-amz-date", &amz)];
    headers.extend_from_slice(extra);
    headers.sort();
    let signed = headers.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let canonical = format!("POST\n/\n\n{lines}\n{signed}\n{}", hex(&Sha256::digest(body)));
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}", hex(&Sha256::digest(canonical.as_bytes())));
    let k = zeroize::Zeroizing::new(format!("AWS4{secret}"));
    let k_date = hmac(k.as_bytes(), &date);
    let k_region = hmac(&k_date, region);
    let k_service = hmac(&k_region, service);
    let k = hmac(&k_service, "aws4_request");
    let sig = hex(&hmac(&k, &to_sign));
    (Value::new(format!("AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed}, Signature={sig}")), amz)
}

/// A session for `project` as role `arn`, the way the role trusts roll (`policy`: STS's inline
/// session policy, narrowing it).
#[allow(clippy::too_many_arguments)]
fn session(sts: &dyn Sts, db: &Db, issuing: Option<&Issuing>, project: &str, arn: &str, trust: &str, session_name: &str, seconds: i32, policy: Option<&str>) -> std::result::Result<Session, String> {
    if trust != "oidc" {
        return sts.assume(arn, &external_id(project), session_name, seconds, policy);
    }
    let i = issuing.ok_or("roll's issuer isn't on this server (it needs a public URL)")?;
    let token = crate::issuer::Issuer { url: i.url.clone() }.sign(db, &i.keys, project, AWS_AUDIENCE).map_err(|e| e.to_string())?;
    sts.assume_web_identity(arn, token.expose(), session_name, seconds, policy)
}

/// An IAM role's ARN: `arn:aws:iam::<12 digits>:role/<path/name>`.
pub fn check_role(arn: &str) -> Result<()> {
    let ok = arn.len() <= 256
        && arn.split(':').nth(4).is_some_and(|account| account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()))
        && arn.starts_with("arn:aws")
        && arn.split(':').nth(2) == Some("iam")
        && arn.split(':').nth(5).is_some_and(|r| r.starts_with("role/") && r.len() > 5)
        && arn.chars().all(|c| c.is_ascii_graphic());
    if ok { Ok(()) } else { Err(Error::BadRequest("a role is an IAM role's ARN: arn:aws:iam::123456789012:role/name".into())) }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct AwsRole {
    pub id: String,
    pub name: String,
    pub role_arn: String,
    /// `external_id` (roll's AWS role with the project's ExternalId) or `oidc` (roll's issuer).
    pub trust: String,
    pub created_at: i64,
    pub created_by: String,
}

/// A role's name: letters, digits, - and _, 64 at most.
fn check_role_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(Error::BadRequest("a role's name is letters, digits, - and _ (64 at most)".into()));
    }
    Ok(())
}

/// `PATCH …/aws-roles/{id}`: what changes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AwsRoleChange {
    pub name: Option<String>,
    pub role_arn: Option<String>,
    pub trust: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAwsRole {
    pub name: String,
    pub role_arn: String,
    /// `external_id` (the default) or `oidc`.
    #[serde(default)]
    pub trust: Option<String>,
}

const FIELDS: &[Field] = &[
    Field { field: "access_key_id", label: "Access key id", modes: &[Mode::Dynamic], secret: false, suggest: "AWS_ACCESS_KEY_ID", credential: Some("session") },
    Field { field: "secret_access_key", label: "Secret access key", modes: &[Mode::Dynamic], secret: true, suggest: "AWS_SECRET_ACCESS_KEY", credential: Some("session") },
    Field { field: "session_token", label: "Session token", modes: &[Mode::Dynamic], secret: true, suggest: "AWS_SESSION_TOKEN", credential: Some("session") },
];

/// The link provider for `aws`: registered by [`Secrets::new`] when rolld can reach STS.
pub(crate) struct Provider {
    pub db: Db,
    pub sts: Arc<dyn Sts>,
    pub issuing: Option<Issuing>,
}

impl Provider {
    fn role(&self, id: &str) -> Result<(String, String, String, String)> {
        self.db
            .read(|c| c.query_row("SELECT project_id, name, role_arn, COALESCE(trust, 'external_id') FROM aws_roles WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?
            .ok_or_else(|| Error::Link(format!("AWS role {id} doesn't exist any more")))
    }
}

/// A session name AWS accepts (`[\w+=,.@-]`, 2–64): roll's label for the lease, cut to fit.
fn session_name(label: &str) -> String {
    let s: String = format!("roll-{label}").chars().map(|c| if c.is_ascii_alphanumeric() || "+=,.@-_".contains(c) { c } else { '-' }).take(64).collect();
    s
}

impl LinkProvider for Provider {
    fn kind(&self) -> &str {
        KIND
    }

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("access_key_id", Mode::Dynamic), ("secret_access_key", Mode::Dynamic), ("session_token", Mode::Dynamic)]
    }

    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        self.db.read(|c| c.query_row("SELECT project_id, created_by FROM aws_roles WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten()
    }

    fn name(&self, r#ref: &str) -> Option<String> {
        self.role(r#ref).ok().map(|(_, name, _, _)| name)
    }

    fn read(&self, _: &str, _: &str, _: &Link) -> Result<Value> {
        Err(Error::BadRequest("AWS credentials are dynamic: each lease gets a session of its own".into()))
    }

    fn issue(&self, r#ref: &str, _credential: &str, _link: &Link, label: &str, ttl_minutes: Option<u64>) -> Result<Issued> {
        let (project, name, arn, trust) = self.role(r#ref)?;
        // The lease's TTL and a few minutes' margin should a revoke be late; STS's own bounds.
        let seconds = ((ttl_minutes.unwrap_or(60) + 5) * 60).clamp(900, 43_200) as i32;
        let s = session(&*self.sts, &self.db, self.issuing.as_ref(), &project, &arn, &trust, &session_name(label), seconds, None).map_err(|why| Error::Link(format!("AWS didn't let roll assume {name}: {why}")))?;
        let parts = BTreeMap::from([("access_key_id".to_string(), s.access_key_id), ("secret_access_key".to_string(), s.secret_access_key), ("session_token".to_string(), s.session_token)]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "expires_at": s.expires_at }) })
    }

    /// STS has no way to end one session early: it ends at its own expiry.
    fn revoke(&self, _: &str, _: &Json) -> Result<()> {
        Ok(())
    }

    /// A session's expiry is set when it's made: resolve again for a new one.
    fn renew(&self, _: &str, _: &Json, _: i64) -> Result<()> {
        Err(Error::BadRequest("AWS sessions can't be renewed: resolve again for a new one".into()))
    }
}

impl Secrets {
    pub fn aws_roles(&self, project: &str, caller: &Caller) -> Result<Vec<AwsRole>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.db.read(|c| {
            Ok(c.query("SELECT id, name, role_arn, created_at, created_by, COALESCE(trust, 'external_id') FROM aws_roles WHERE project_id = ? ORDER BY name", [project], |r| {
                Ok(AwsRole { id: r.get(0)?, name: r.get(1)?, role_arn: r.get(2)?, created_at: r.get(3)?, created_by: r.get(4)?, trust: r.get(5)? })
            })?)
        })
    }

    /// Register a role, after proving roll can assume it for this project (its ExternalId, or a
    /// token of roll's issuer for it) and that its trust refuses another project.
    pub fn add_aws_role(&self, project: &str, n: NewAwsRole, caller: &Caller) -> Result<AwsRole> {
        caller.need(Action::Admin, &Scope::project(project))?;
        check_role_name(&n.name)?;
        let trust = n.trust.unwrap_or_else(|| "external_id".into());
        self.project(project)?;
        self.verify_role(project, &n.role_arn, &trust)?;
        let now = self.db.now_ms()?;
        let r = AwsRole { id: names::new_id("awr", 16), name: n.name, role_arn: n.role_arn, trust, created_at: now, created_by: caller.made_by().to_string() };
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM aws_roles WHERE project_id = ? AND name = ?", [project, &r.name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("an AWS role named {} exists", r.name)));
            }
            c.execute("INSERT INTO aws_roles (id, project_id, name, role_arn, trust, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?)", params![r.id, project, r.name, r.role_arn, r.trust, now, r.created_by])?;
            audit::record(c, self.keys()?, project, caller, "aws_role.add", None, None, &[], &format!("added AWS role {} ({})", r.name, r.role_arn), now)
        })?;
        Ok(r)
    }

    /// Change a role in place: its name, ARN or trust (a role made again, a move to roll's issuer).
    /// A new ARN or trust is proved as a new role is (roll assumes it for this project, and its
    /// trust refuses another) before anything changes; leases issued under the old one run out.
    pub fn update_aws_role(&self, project: &str, id: &str, ch: AwsRoleChange, caller: &Caller) -> Result<AwsRole> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let old = self.aws_roles(project, caller)?.into_iter().find(|r| r.id == id).ok_or_else(|| Error::NotFound(format!("no AWS role {id}")))?;
        let name = ch.name.unwrap_or_else(|| old.name.clone());
        check_role_name(&name)?;
        let (role_arn, trust) = (ch.role_arn.unwrap_or_else(|| old.role_arn.clone()), ch.trust.unwrap_or_else(|| old.trust.clone()));
        // IAM users rotate through an ExternalId role (iam.rs): said before AWS is asked anything.
        let user = |c: &code_sql::Conn<'_>| c.query_row("SELECT name FROM aws_users WHERE role_id = ? LIMIT 1", [id], |r| r.get::<_, String>(0)).optional();
        if trust != "external_id"
            && let Some(u) = self.db.read(user)?
        {
            return Err(Error::Conflict("in_use", format!("{u} rotates its keys through {}: IAM users need a role that trusts roll by ExternalId", old.name)));
        }
        // What roll issued through the role is revoked through it: in another account the keys
        // wouldn't be found, so they'd count as deleted while they stay live.
        let moves_account = role_account(&role_arn) != role_account(&old.role_arn);
        if moves_account && let Some(why) = self.db.read(|c| issued_through_role(c, project, id))? {
            return Err(moved_away(&old, &role_arn, &why));
        }
        // A new ARN or trust is the role registered again: it acts at its new maker's rights.
        let remade = role_arn != old.role_arn || trust != old.trust;
        let replacer = remade.then(|| self.replacer(caller)).transpose()?;
        if remade {
            self.verify_role(project, &role_arn, &trust)?;
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM aws_roles WHERE project_id = ? AND name = ? AND id <> ?", [project, &name, id], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("an AWS role named {name} exists")));
            }
            // Again in the write: a user added, or a key issued, meanwhile.
            if trust != "external_id"
                && let Some(u) = user(c)?
            {
                return Err(Error::Conflict("in_use", format!("{u} rotates its keys through {}: IAM users need a role that trusts roll by ExternalId", old.name)));
            }
            if moves_account && let Some(why) = issued_through_role(c, project, id)? {
                return Err(moved_away(&old, &role_arn, &why));
            }
            if c.execute("UPDATE aws_roles SET name = ?, role_arn = ?, trust = ? WHERE id = ? AND project_id = ?", params![name, role_arn, trust, id, project])? == 0 {
                return Err(Error::NotFound(format!("no AWS role {id}")));
            }
            let moved = match &replacer {
                Some(by) => crate::caller::remake_aws_role(c, id, by)?,
                None => String::new(),
            };
            // Public certificates name the role they write Route 53's records as: renamed with it.
            c.execute("UPDATE public_certs SET aws_role = ? WHERE project_id = ? AND aws_role = ?", params![name, project, old.name])?;
            audit::record(c, self.keys()?, project, caller, "aws_role.update", None, None, &[], &format!("changed AWS role {name} ({role_arn}, trust {trust}){moved}"), now)
        })?;
        let created_by = self.db.read(|c| c.query_row("SELECT created_by FROM aws_roles WHERE id = ?", [id], |r| r.get::<_, String>(0)))?;
        Ok(AwsRole { name, role_arn, trust, created_by, ..old })
    }

    /// That roll can assume `role_arn` for this project with `trust`, and that its trust refuses
    /// another project (only AWS refusing a made-up project proves it pins this one).
    fn verify_role(&self, project: &str, role_arn: &str, trust: &str) -> Result<()> {
        let sts = self.sts.clone().ok_or_else(|| Error::BadRequest("AWS roles aren't on this server".into()))?;
        check_role(role_arn)?;
        if !TRUSTS.contains(&trust) {
            return Err(Error::BadRequest("trust is external_id or oidc".into()));
        }
        let trust = trust.to_string();
        let issuing = match (&self.clouds, &self.keys) {
            (Some(c), Ok(keys)) => Some(Issuing { url: c.issuer.clone(), keys: keys.clone() }),
            _ => None,
        };
        let pinned = if trust == "oidc" {
            format!("a federated principal for roll's issuer ({}) with the conditions aud = {AWS_AUDIENCE} and sub = {}", issuing.as_ref().map(|i| i.url.as_str()).unwrap_or("not on this server"), crate::issuer::subject(project))
        } else {
            format!("roll's role with sts:ExternalId = {}", external_id(project))
        };
        // A role kept for public certificates takes only their sessions (its trust's
        // `sts:RoleSessionName` is `roll-public-cert-*`, docs/secrets.md): refused as `roll-check`,
        // it's checked again under the name a certificate's check uses, the probe included (a
        // refusal by name alone proves nothing about the project).
        let mut first = None;
        for name in ["roll-check".to_string(), session_name(crate::public_certs::CHECK_LABEL)] {
            let probe = format!("prj_probe_{}", names::new_id("p", 12));
            match session(&*sts, &self.db, issuing.as_ref(), &probe, role_arn, &trust, &name, 900, None) {
                Ok(_) => return Err(Error::BadRequest(format!("{}'s trust takes any of roll's projects: trust {pinned}, so roll assumes it for this project and nobody else's", role_arn))),
                // Only AWS refusing the made-up project shows the trust pins this one: any other error
                // (throttling, AWS unable to fetch roll's keys) proves nothing, and nothing is registered.
                Err(why) if !refused(&why) => return Err(Error::BadRequest(format!("roll couldn't check {}'s trust: {why}; try again", role_arn))),
                Err(_) => {}
            }
            match session(&*sts, &self.db, issuing.as_ref(), project, role_arn, &trust, &name, 900, None) {
                Ok(_) => return Ok(()),
                Err(why) if refused(&why) && first.is_none() => first = Some(why),
                Err(why) => return Err(Error::BadRequest(format!("roll couldn't assume {}: {why} (its trust policy must trust {pinned})", role_arn))),
            }
        }
        let why = first.unwrap_or_default();
        Err(Error::BadRequest(format!(
            "roll couldn't assume {role_arn}: {why} (its trust policy must trust {pinned}; a condition on sts:RoleSessionName must take roll-check, or roll-public-cert-* for a role kept for public certificates)"
        )))
    }

    /// Delete a role no key links to.
    pub fn delete_aws_role(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM aws_roles WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no AWS role {id}")))?;
            let linked: Vec<String> =
                c.query("SELECT key FROM secrets WHERE project_id = ? AND link LIKE ? AND link LIKE ? ORDER BY key LIMIT 5", params![project, format!("%\"kind\":\"{KIND}\"%"), format!("%\"ref\":\"{id}\"%")], |r| r.get(0))?;
            if !linked.is_empty() {
                return Err(Error::Conflict("in_use", format!("{name} still issues {}: unlink them first", linked.join(", "))));
            }
            let users: Vec<String> = c.query("SELECT name FROM aws_users WHERE role_id = ? ORDER BY name LIMIT 5", [id], |r| r.get(0))?;
            if !users.is_empty() {
                return Err(Error::Conflict("in_use", format!("{name} still rotates the keys of {}: delete those first", users.join(", "))));
            }
            let cognito: Vec<String> = c.query("SELECT name FROM saas_rotators WHERE project_id = ? AND vendor = 'cognito' AND target LIKE ? ORDER BY name LIMIT 5", params![project, format!("%\"aws_role\":\"{id}\"%")], |r| r.get(0))?;
            if !cognito.is_empty() {
                return Err(Error::Conflict("in_use", format!("{name} still rotates the Cognito client secrets of {}: delete those first", cognito.join(", "))));
            }
            let certs: Vec<String> = c.query("SELECT name FROM public_certs WHERE project_id = ? AND aws_role = ? ORDER BY name LIMIT 5", [project, name.as_str()], |r| r.get(0))?;
            if !certs.is_empty() {
                return Err(Error::Conflict("in_use", format!("{name} still proves the names of public certificates {} in Route 53: give them another role or key first", certs.join(", "))));
            }
            c.execute("DELETE FROM aws_roles WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "aws_role.delete", None, None, &[], &format!("deleted AWS role {name}"), now)
        })
    }

    /// A session of the project's role `name` for one push of sync `sync` (syncs.rs,
    /// [`crate::syncs::SyncTarget::aws_role`]): the shortest STS gives, as a link's issue would,
    /// and only while the role's maker may still manage the project.
    pub(crate) fn sync_aws_session(&self, project: &str, name: &str, sync: &str) -> Result<Session> {
        self.aws_role_session(project, name, &format!("sync-{sync}"), None)
    }

    /// A session of the project's role `name` for one use `label` names (a sync's push, a public
    /// certificate's Route 53 records; the session name is `roll-<label>`, which IAM conditions can
    /// match): the shortest STS gives, narrowed by `policy` (STS's inline session policy), and only
    /// while the role's maker may still manage the project.
    pub(crate) fn aws_role_session(&self, project: &str, name: &str, label: &str, policy: Option<&str>) -> Result<Session> {
        let id: String = self
            .db
            .read(|c| c.query_row("SELECT id FROM aws_roles WHERE project_id = ? AND name = ?", [project, name], |r| r.get(0)).optional())?
            .ok_or_else(|| Error::BadRequest(format!("the project has no AWS role named {name} (…/aws-roles)")))?;
        self.provider_for(KIND, &id)?;
        let aws = self.aws().ok_or_else(|| Error::BadRequest("AWS roles aren't on this server".into()))?;
        let (arn, trust): (String, String) = self.db.read(|c| c.query_row("SELECT role_arn, COALESCE(trust, 'external_id') FROM aws_roles WHERE id = ?", [&id], |r| Ok((r.get(0)?, r.get(1)?))))?;
        session(&*aws.sts, &self.db, aws.issuing.as_ref(), project, &arn, &trust, &session_name(label), 900, policy).map_err(|why| Error::Link(format!("AWS didn't let roll assume {name}: {why}")))
    }

    /// STS and roll's issuer, when AWS roles are on this server.
    pub(crate) fn aws(&self) -> Option<Aws> {
        let issuing = match (&self.clouds, &self.keys) {
            (Some(c), Ok(keys)) => Some(Issuing { url: c.issuer.clone(), keys: keys.clone() }),
            _ => None,
        };
        Some(Aws { sts: self.sts.clone()?, issuing })
    }

    /// The project's roles, as link targets' (kind, ref).
    pub(crate) fn aws_role_refs(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.db.read(|c| Ok(c.query("SELECT id, name FROM aws_roles WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?)))?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_arn_is_checked_and_session_names_fit_aws() {
        assert!(check_role("arn:aws:iam::123456789012:role/roll-deploy").is_ok());
        assert!(check_role("arn:aws:iam::123456789012:role/path/to/roll").is_ok());
        assert!(check_role("arn:aws:iam::12345:role/x").is_err() && check_role("arn:aws:s3:::bucket").is_err() && check_role("arn:aws:iam::123456789012:user/x").is_err());
        assert_eq!(session_name("app:web via prod"), "roll-app-web-via-prod");
        assert_eq!(session_name(&"x".repeat(100)).len(), 64);
    }
}

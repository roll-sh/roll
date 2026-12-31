//! SaaS rotators (docs/secrets.md, "SaaS rotators"): a vendor's own keys, issued and revoked by
//! roll through the vendor's public API with a credential the project registers. A link kind like
//! a rotator's: a key linked to one in `managed` mode gets a fresh vendor secret on every
//! rotation, and the old one is revoked after the grace period, through the managed-link
//! machinery (write.rs, sweep.rs). The difference is who speaks to the vendor: roll does, so there
//! is no endpoint to write.
//!
//! A self-rotating vendor (Paddle) can't make or revoke a key: a key can only rotate itself. Its
//! registration holds the key itself, each rotation is made with it and replaces it there
//! ([`Provider::self_rotate`]), and the old key ends on the vendor's schedule, never roll's.
//!
//! Cognito's registration holds no credential: roll acts as one of the project's AWS roles, its
//! session narrowed to the one user pool (cognito.rs).
//!
//! Requests go out through rolld ([`Deliver::request`]): HTTPS to a public address, no redirects,
//! the answer bounded, a timeout. Hosts are the vendors' own, except Okta's and Auth0's tenant
//! domains, a self-managed GitLab's host, a Databricks workspace's, a SonarQube Server's, a
//! Jenkins controller's and a Salesforce org's My Domain host, which are checked as hostnames and
//! then go through the same guard; Datadog's site and Prisma Cloud's API host are one of their
//! documented ones, Paddle's follows from the key (live or sandbox), and Cognito's from the pool's
//! region. The credential is sealed with the project's data key, bound to the registration's
//! vendor and target, so a row pointed somewhere else no longer opens. Errors name the vendor and the status, never what a
//! vendor answered.

use crate::access::{Action, Caller, Scope};
use crate::aws::Aws;
use crate::caller::{Registration, replace_registration_credential};
use crate::crypto::Keyring;
use crate::links::{Field, Issued, Link, LinkProvider, Mode, named};
use crate::sinks::Deliver;
use crate::{Error, Result, Secrets, Value, audit, cognito, names};
use code_sql::{Db, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS saas_rotators (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    vendor TEXT NOT NULL,
    target TEXT NOT NULL,
    credential BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
";

pub(crate) const KIND: &str = "saas";
/// The most of a vendor's answer read: a key and its JSON (an Auth0 client is the largest).
const ANSWER_MAX: usize = 64 * 1024;
/// The longest label a vendor is sent (Twilio's `FriendlyName` takes 64).
const LABEL_MAX: usize = 64;

/// A vendor and what of its account a registration names: `{vendor, target}` on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "vendor", content = "target", rename_all = "lowercase", deny_unknown_fields)]
pub enum Vendor {
    /// The credential is an API key allowed to manage API keys.
    Sendgrid {
        /// The scopes each key gets (none: SendGrid's full access).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes: Vec<String>,
    },
    /// The credential is the account's Auth Token, or a main API key as `SK…:secret`.
    Twilio { account_sid: String },
    /// The credential is an API token (`SSWS`) that may manage the app.
    Okta { domain: String, app_id: String },
    /// The credential is a client secret of `client_id`, an app that may add passwords to the
    /// application `object_id` (`Application.ReadWrite.OwnedBy`).
    Entra { tenant: String, client_id: String, object_id: String },
    /// The credential is the client secret of `client_id`, a machine-to-machine app of the
    /// Management API with `update:client_keys`; `app_client_id` is the app whose secret rotates.
    Auth0 { domain: String, client_id: String, app_client_id: String },
    /// The credential is an access token with the `api` scope of a Maintainer or Owner of `project`
    /// or `group` (one of them), on gitlab.com or a self-managed `host`. Each key is a new project
    /// or group access token; the old one is revoked after the grace period (not GitLab's rotate,
    /// which ends the old token at once).
    Gitlab {
        #[serde(default = "gitlab_com")]
        host: String,
        /// A project's numeric id or its path (`group/project`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// A group's numeric id or its path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        scopes: Vec<String>,
        /// GitLab's role number (10 guest … 40 maintainer, 50 owner for a group); GitLab's own
        /// default, 40, when left out.
        #[serde(default = "gitlab_level")]
        access_level: u8,
        /// Each token's lifetime in days (GitLab needs one; 365 is its default cap).
        #[serde(default = "gitlab_days")]
        expires_days: u16,
    },
    /// The credential is an organization's Admin API key. Each key is the API key of a new
    /// service account in `project_id`; deleting the old service account revokes its key.
    Openai { project_id: String },
    /// The credential is `<API key>:<application key>`, the application key allowed to manage the
    /// kind of key that rotates (`api_keys_write`, or its user's `user_app_keys`).
    Datadog {
        #[serde(default = "datadog_site")]
        site: String,
        key: DatadogKey,
        /// The scopes each application key gets (none: its user's permissions).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes: Vec<String>,
    },
    /// The credential is an API token that may manage API tokens (`API Tokens Write`, the user's or
    /// `account_id`'s). Each key is a new token with `template`'s policies and conditions; the old
    /// one is deleted after the grace period (not Cloudflare's roll, which ends the old value at
    /// once).
    Cloudflare {
        /// An account whose account-owned tokens rotate (none: the user's own tokens).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        /// The id of the token whose policies each new token copies (it may be disabled).
        template: String,
    },
    /// The credential is a personal access token (or a service principal's) on the workspace
    /// `host`; each key is a new token of the same identity, `lifetime_days` long.
    Databricks {
        host: String,
        #[serde(default = "databricks_days")]
        lifetime_days: u16,
    },
    /// The credential is a Cloud API key as `KEY:SECRET` of an OrganizationAdmin (or one that may
    /// manage `owner`'s keys). Each key is a new API key of `owner` for `resource` (a Kafka cluster,
    /// Schema Registry…, in `environment`), or a Cloud API key when `resource` is left out.
    Confluent {
        owner: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resource: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
    },
    /// The credential is a user token of the user whose tokens rotate (on a Server, one that may
    /// run analysis for the kind that rotates), on SonarQube Cloud (`sonarcloud.io`, user tokens
    /// only) or a SonarQube Server `host`. Each key is a new token of `kind` with a name of its own
    /// (SonarQube revokes by name); the old one is revoked after the grace period.
    Sonarqube {
        #[serde(default = "sonarcloud")]
        host: String,
        #[serde(default)]
        kind: SonarToken,
        /// The project a `project_analysis` token analyses (its key).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// Each token's lifetime in days (none: it lives until revoked, unless the server caps it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_days: Option<u16>,
    },
    /// The credential is an API token of `user` on the Jenkins controller `host` (Jenkins lets only
    /// a user make their own). Each key is a new API token of `user`, checked to work before it's
    /// kept; the old one is revoked after the grace period.
    Jenkins { host: String, user: String },
    /// The credential is another external client app's consumer key and secret as `KEY:SECRET`
    /// (client credentials flow, its run-as user allowed to manage `app_id`'s OAuth credentials),
    /// on the org's My Domain host `domain`. Each key is a new staged consumer key and secret of
    /// `consumer_id`, working beside the current one; revoking the old one after the grace period
    /// promotes the new one, which is what ends the old (Salesforce's own rotation).
    Salesforce { domain: String, app_id: String, consumer_id: String },
    /// Palo Alto Networks' Prisma Cloud. The credential is a System Admin's access key as
    /// `ACCESS_KEY_ID:SECRET` on the API host `api` (one of Prisma Cloud's own). Each key is a new
    /// access key of the service account `service_account`, checked to sign in before it's kept;
    /// the old one is deleted after the grace period. A service account has two keys at most, so
    /// one environment per registration.
    Prismacloud {
        api: String,
        service_account: String,
        /// The tenant's Prisma id, for an access key that reaches more than one tenant.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prisma_id: Option<String>,
        /// Each key's lifetime in days (none: it lives until deleted).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_days: Option<u16>,
    },
    /// Self-rotating: the credential is the rotatable API key `api_key_id` itself (live or
    /// sandbox, as its prefix says). Paddle can't make or revoke a key over its API, only rotate
    /// the one a request is made with: each rotation makes a new secret of the same key with the
    /// current one, keeps it as the registration's credential, and checks it, which starts the old
    /// secret's grace at Paddle (the link's `grace_minutes`, 24 hours at most). Paddle ends the old
    /// secret then; roll can't end it sooner.
    Paddle {
        api_key_id: String,
        /// Each new secret's lifetime in days (none: the key keeps the expiry it has).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_days: Option<u16>,
    },
    /// Amazon Cognito: the secrets of app client `client_id` in user pool `user_pool_id`
    /// (cognito.rs). No credential: roll acts as the project's AWS role `aws_role` (`awr_…`), whose
    /// policy allows `cognito-idp:ListUserPoolClientSecrets`, `AddUserPoolClientSecret` and
    /// `DeleteUserPoolClientSecret` on the pool. Each key is a new secret Cognito generates; the
    /// old one is deleted after the grace period. A client has two secrets at most, so one
    /// environment per registration.
    Cognito { region: String, user_pool_id: String, client_id: String, aws_role: String },
}

/// Prisma Cloud's API hosts (pan.dev's "API URLs").
const PRISMA_APIS: &[&str] = &[
    "api.prismacloud.io",
    "api2.prismacloud.io",
    "api3.prismacloud.io",
    "api4.prismacloud.io",
    "api.anz.prismacloud.io",
    "api.eu.prismacloud.io",
    "api2.eu.prismacloud.io",
    "api.gov.prismacloud.io",
    "api.prismacloud.cn",
    "api.ca.prismacloud.io",
    "api.sg.prismacloud.io",
    "api.uk.prismacloud.io",
    "api.ind.prismacloud.io",
    "api.jp.prismacloud.io",
    "api.fr.prismacloud.io",
    "api.id.prismacloud.io",
];

/// The longest grace Paddle keeps an old secret after its replacement is first used.
const PADDLE_GRACE_MAX_SECONDS: u64 = 86_400;
/// How long a self-rotation's claim on its registration holds if the node doing it stops.
const SELF_ROTATE_CLAIM_MS: i64 = 5 * 60_000;

/// Which of SonarQube's tokens a registration rotates.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SonarToken {
    /// A user token: the user's own permissions.
    #[default]
    User,
    /// A global analysis token: runs analysis on any project the user may analyse (Server only).
    GlobalAnalysis,
    /// A project analysis token: runs analysis on `project` only (Server only).
    ProjectAnalysis,
}

/// SonarQube Cloud's host; any other is a SonarQube Server.
const SONARCLOUD: &str = "sonarcloud.io";

fn sonarcloud() -> String {
    SONARCLOUD.into()
}

fn databricks_days() -> u16 {
    90
}

/// An Entra password's lifetime when none is asked for (Microsoft's default: two years).
const ENTRA_DAYS: u64 = 730;
/// How long Salesforce keeps a staged consumer key and secret that isn't promoted.
const SALESFORCE_STAGED_DAYS: u64 = 30;
/// The Connect REST API version of Salesforce's staged credentials (Winter '26's, the first).
const SALESFORCE_API: &str = "v65.0";
/// How long before a vendor ends a key roll rotates it at the latest (health's `expiring` window).
const EXPIRY_MARGIN_DAYS: u64 = crate::insights::EXPIRING_DAYS as u64;

/// Which of Datadog's keys a registration rotates.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DatadogKey {
    /// An organization API key.
    Api,
    /// An application key of the user the credential's application key belongs to.
    Application,
}

fn gitlab_com() -> String {
    "gitlab.com".into()
}

fn gitlab_level() -> u8 {
    40
}

fn gitlab_days() -> u16 {
    365
}

fn datadog_site() -> String {
    "datadoghq.com".into()
}

/// Datadog's documented sites; its API is `api.<site>`.
const DATADOG_SITES: &[&str] = &["datadoghq.com", "us3.datadoghq.com", "us5.datadoghq.com", "datadoghq.eu", "ap1.datadoghq.com", "ap2.datadoghq.com", "ddog-gov.com"];

impl Vendor {
    pub fn name(&self) -> &'static str {
        match self {
            Vendor::Sendgrid { .. } => "sendgrid",
            Vendor::Twilio { .. } => "twilio",
            Vendor::Okta { .. } => "okta",
            Vendor::Entra { .. } => "entra",
            Vendor::Auth0 { .. } => "auth0",
            Vendor::Gitlab { .. } => "gitlab",
            Vendor::Openai { .. } => "openai",
            Vendor::Datadog { .. } => "datadog",
            Vendor::Cloudflare { .. } => "cloudflare",
            Vendor::Databricks { .. } => "databricks",
            Vendor::Confluent { .. } => "confluent",
            Vendor::Sonarqube { .. } => "sonarqube",
            Vendor::Jenkins { .. } => "jenkins",
            Vendor::Salesforce { .. } => "salesforce",
            Vendor::Prismacloud { .. } => "prismacloud",
            Vendor::Paddle { .. } => "paddle",
            Vendor::Cognito { .. } => "cognito",
        }
    }

    /// The app client a vendor that signs in as one of the project's AWS roles rotates: it has no
    /// credential of its own.
    fn cognito(&self) -> Option<cognito::Client<'_>> {
        match self {
            Vendor::Cognito { region, user_pool_id, client_id, aws_role } => Some(cognito::Client { region, pool: user_pool_id, client: client_id, role: aws_role }),
            _ => None,
        }
    }

    /// The vendor only rotates the key a request is made with: the registration holds the key
    /// itself, and nothing is revoked (the vendor ends the old secret).
    fn self_rotating(&self) -> bool {
        matches!(self, Vendor::Paddle { .. })
    }

    fn target(&self) -> Json {
        serde_json::to_value(self).expect("JSON")["target"].take()
    }

    pub(crate) fn parse(vendor: &str, target: Json) -> Result<Vendor> {
        let target = if target.is_null() { json!({}) } else { target };
        serde_json::from_value(json!({ "vendor": vendor, "target": target })).map_err(|e| Error::BadRequest(format!("a {vendor} target: {e}")))
    }

    /// The registration as roll keeps it: domains lowercased, every part checked.
    pub(crate) fn checked(mut self) -> Result<Vendor> {
        let bad = |what: &str| Err(Error::BadRequest(what.to_string()));
        match &mut self {
            Vendor::Sendgrid { scopes } => {
                if scopes.len() > 200 || !scopes.iter().all(|s| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))) {
                    return bad("a sendgrid target is {scopes?: [\"mail.send\", …]}");
                }
            }
            Vendor::Twilio { account_sid } => {
                if !(account_sid.len() == 34 && account_sid.starts_with("AC") && account_sid[2..].chars().all(|c| c.is_ascii_hexdigit())) {
                    return bad("a twilio target is {account_sid: AC…}");
                }
            }
            Vendor::Okta { domain, app_id } => {
                *domain = domain.trim().to_ascii_lowercase();
                if !hostname(domain) || !id_ok(app_id) {
                    return bad("an okta target is {domain: your org's host (acme.okta.com), app_id}");
                }
            }
            Vendor::Entra { tenant, client_id, object_id } => {
                *tenant = tenant.trim().to_ascii_lowercase();
                if !(guid(tenant) || hostname(tenant)) || !guid(client_id) || !guid(object_id) {
                    return bad("an entra target is {tenant: a GUID or contoso.onmicrosoft.com, client_id: the app roll signs in as (a GUID), object_id: the application whose secret rotates (its object id)}");
                }
            }
            Vendor::Auth0 { domain, client_id, app_client_id } => {
                *domain = domain.trim().to_ascii_lowercase();
                if !hostname(domain) || !id_ok(client_id) || !id_ok(app_client_id) {
                    return bad("an auth0 target is {domain: the tenant's domain (acme.us.auth0.com), client_id: the Management API app roll signs in as, app_client_id: the app whose secret rotates}");
                }
                // Rotating it would end the credential roll signs in with.
                if client_id == app_client_id {
                    return bad("auth0's app_client_id is another app than the one roll signs in as");
                }
            }
            Vendor::Gitlab { host, project, group, scopes, access_level, expires_days } => {
                *host = host.trim().to_ascii_lowercase();
                let one = match (project.as_deref(), group.as_deref()) {
                    (Some(p), None) | (None, Some(p)) => gitlab_path(p),
                    _ => false,
                };
                let scopes_ok = !scopes.is_empty() && scopes.len() <= 20 && scopes.iter().all(|s| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
                let levels: &[u8] = if group.is_some() { &[10, 15, 20, 30, 40, 50] } else { &[10, 15, 20, 30, 40] };
                if !hostname(host) || !one || !scopes_ok || !levels.contains(&*access_level) || !(1..=400).contains(&*expires_days) {
                    return bad("a gitlab target is {host?: gitlab.com or your instance's host, project: an id or group/project | group: an id or path, scopes: [\"read_api\", …], access_level?: 10-40 (50 for a group; default 40), expires_days?: 1-400 (default 365)}");
                }
            }
            Vendor::Openai { project_id } => {
                if !(project_id.starts_with("proj_") && id_ok(project_id)) {
                    return bad("an openai target is {project_id: proj_…}");
                }
            }
            Vendor::Datadog { site, key, scopes } => {
                *site = site.trim().to_ascii_lowercase();
                let scopes_ok = scopes.len() <= 100 && scopes.iter().all(|s| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
                if !DATADOG_SITES.contains(&site.as_str()) || !scopes_ok || (*key == DatadogKey::Api && !scopes.is_empty()) {
                    return bad("a datadog target is {site?: one of Datadog's sites (datadoghq.com, us3.datadoghq.com, us5.datadoghq.com, datadoghq.eu, ap1.datadoghq.com, ap2.datadoghq.com, ddog-gov.com), key: \"api\" | \"application\", scopes?: [\"dashboards_read\", …] (application keys only)}");
                }
            }
            Vendor::Cloudflare { account_id, template } => {
                if !account_id.as_deref().is_none_or(id_ok) || !id_ok(template) {
                    return bad("a cloudflare target is {account_id?: the account whose tokens rotate (none: your user's), template: the id of the token whose policies each new token copies}");
                }
            }
            Vendor::Databricks { host, lifetime_days } => {
                *host = host.trim().to_ascii_lowercase();
                if !hostname(host) || !(1..=730).contains(&*lifetime_days) {
                    return bad("a databricks target is {host: the workspace's host (dbc-a1b2c3d4-e5f6.cloud.databricks.com), lifetime_days?: 1-730 (default 90)}");
                }
            }
            Vendor::Confluent { owner, resource, environment } => {
                let ok = id_ok(owner) && resource.as_deref().is_none_or(id_ok) && environment.as_deref().is_none_or(id_ok) && (resource.is_some() || environment.is_none());
                if !ok {
                    return bad("a confluent target is {owner: the service account or user (sa-…, u-…), resource?: lkc-… or another resource (none: a Cloud API key), environment?: env-… (with resource)}");
                }
            }
            Vendor::Sonarqube { host, kind, project, expires_days } => {
                *host = host.trim().to_ascii_lowercase();
                let project_ok = match (*kind, project.as_deref()) {
                    (SonarToken::ProjectAnalysis, Some(p)) => sonar_project(p),
                    (SonarToken::ProjectAnalysis, None) => false,
                    (_, p) => p.is_none(),
                };
                let cloud_ok = host.as_str() != SONARCLOUD || *kind == SonarToken::User;
                if !hostname(host) || !project_ok || !cloud_ok || !expires_days.is_none_or(|d| (1..=730).contains(&d)) {
                    return bad("a sonarqube target is {host?: sonarcloud.io or your SonarQube Server's host, kind?: \"user\" (default) | \"global_analysis\" | \"project_analysis\" (analysis tokens on a Server only), project?: the project's key (project_analysis only), expires_days?: 1-730 (none: no end)}");
                }
            }
            Vendor::Jenkins { host, user } => {
                *host = host.trim().to_ascii_lowercase();
                if !hostname(host) || !jenkins_user(user) {
                    return bad("a jenkins target is {host: the controller's host (ci.example.com), user: the Jenkins user whose API tokens rotate}");
                }
            }
            Vendor::Salesforce { domain, app_id, consumer_id } => {
                *domain = domain.trim().to_ascii_lowercase();
                if !hostname(domain) || !(sf_id(app_id) && app_id.starts_with("0x")) || !sf_id(consumer_id) {
                    return bad("a salesforce target is {domain: the org's My Domain host (acme.my.salesforce.com), app_id: the external client app's id (0xI…), consumer_id: its OAuth consumer's id}");
                }
            }
            Vendor::Prismacloud { api, service_account, prisma_id, expires_days } => {
                *api = api.trim().to_ascii_lowercase();
                let account_ok = !service_account.is_empty() && service_account.len() <= 128 && service_account.chars().all(|c| c.is_ascii_alphanumeric() || " ._@-".contains(c));
                if !PRISMA_APIS.contains(&api.as_str()) || !account_ok || !prisma_id.as_deref().is_none_or(id_ok) || !expires_days.is_none_or(|d| (1..=730).contains(&d)) {
                    return bad("a prismacloud target is {api: your tenant's API host (api.prismacloud.io, api2.eu.prismacloud.io, …), service_account: the service account whose access keys rotate, prisma_id?: the tenant's Prisma id, expires_days?: 1-730 (none: no end)}");
                }
            }
            Vendor::Paddle { api_key_id, expires_days } => {
                if !paddle_key_id(api_key_id) || !expires_days.is_none_or(|d| (1..=730).contains(&d)) {
                    return bad("a paddle target is {api_key_id: apikey_… (the rotatable key's id), expires_days?: 1-730 (none: each secret keeps the key's expiry)}");
                }
            }
            Vendor::Cognito { region, user_pool_id, client_id, aws_role } => {
                *region = region.trim().to_ascii_lowercase();
                if !cognito::region_ok(region) || !cognito::pool_ok(user_pool_id, region) || !cognito::client_ok(client_id) || !(aws_role.starts_with("awr_") && id_ok(aws_role)) {
                    return bad("a cognito target is {region: the pool's AWS region (eu-west-1), user_pool_id: <region>_…, client_id: the confidential app client whose secrets rotate, aws_role: the project's AWS role roll acts as (awr_…)}");
                }
            }
        }
        Ok(self)
    }

    /// What's shown of the target in a list and the audit log.
    fn label(&self) -> String {
        match self {
            Vendor::Sendgrid { .. } => "api.sendgrid.com".into(),
            Vendor::Twilio { account_sid } => account_sid.clone(),
            Vendor::Okta { domain, app_id } => format!("{app_id} on {domain}"),
            Vendor::Entra { object_id, tenant, .. } => format!("{object_id} in {tenant}"),
            Vendor::Auth0 { domain, app_client_id, .. } => format!("{app_client_id} on {domain}"),
            Vendor::Gitlab { host, project: Some(p), .. } => format!("project {p} on {host}"),
            Vendor::Gitlab { host, group, .. } => format!("group {} on {host}", group.as_deref().unwrap_or_default()),
            Vendor::Openai { project_id } => project_id.clone(),
            Vendor::Datadog { site, key: DatadogKey::Api, .. } => format!("API keys on {site}"),
            Vendor::Datadog { site, key: DatadogKey::Application, .. } => format!("application keys on {site}"),
            Vendor::Cloudflare { account_id: Some(a), template } => format!("like {template} in account {a}"),
            Vendor::Cloudflare { template, .. } => format!("like {template}"),
            Vendor::Databricks { host, .. } => host.clone(),
            Vendor::Confluent { owner, resource: Some(r), .. } => format!("{owner} on {r}"),
            Vendor::Confluent { owner, .. } => format!("{owner} (Cloud API keys)"),
            Vendor::Sonarqube { host, project: Some(p), .. } => format!("analysis tokens of {p} on {host}"),
            Vendor::Sonarqube { host, kind: SonarToken::GlobalAnalysis, .. } => format!("global analysis tokens on {host}"),
            Vendor::Sonarqube { host, .. } => format!("user tokens on {host}"),
            Vendor::Jenkins { host, user } => format!("{user}'s API tokens on {host}"),
            Vendor::Salesforce { domain, app_id, .. } => format!("{app_id} on {domain}"),
            Vendor::Prismacloud { api, service_account, .. } => format!("{service_account}'s access keys on {api}"),
            Vendor::Paddle { api_key_id, .. } => api_key_id.clone(),
            Vendor::Cognito { user_pool_id, client_id, .. } => format!("{client_id} in {user_pool_id}"),
        }
    }

    /// The vendor keeps one secret per app at a time (Auth0), two at most (Okta, a Prisma Cloud
    /// service account, a Cognito app client) or one staged beside the current one (Salesforce),
    /// or the registration is the key itself (a self-rotating vendor's): one environment per
    /// registration, or one would end or block another's.
    fn exclusive(&self) -> bool {
        matches!(self, Vendor::Okta { .. } | Vendor::Auth0 { .. } | Vendor::Salesforce { .. } | Vendor::Prismacloud { .. } | Vendor::Cognito { .. }) || self.self_rotating()
    }

    /// Days each key lives at the vendor, when the vendor ends it by itself: GitLab's
    /// `expires_days`, Databricks' `lifetime_days`, SonarQube's, Prisma Cloud's and Paddle's
    /// `expires_days` when set, Entra's two
    /// years, Salesforce's 30 days for a staged set (the first key after linking stays staged until
    /// the next rotation). The rest live until revoked.
    fn lifetime_days(&self) -> Option<u64> {
        match self {
            Vendor::Gitlab { expires_days, .. } => Some(u64::from(*expires_days)),
            Vendor::Databricks { lifetime_days, .. } => Some(u64::from(*lifetime_days)),
            Vendor::Sonarqube { expires_days, .. } | Vendor::Prismacloud { expires_days, .. } | Vendor::Paddle { expires_days, .. } => expires_days.map(u64::from),
            Vendor::Entra { .. } => Some(ENTRA_DAYS),
            Vendor::Salesforce { .. } => Some(SALESFORCE_STAGED_DAYS),
            _ => None,
        }
    }

    /// The longest `rotate_days` a key of `lifetime_days` may have: rotated two weeks before it
    /// ends (before health's `expiring` would show it, with a weekly `rotate_window`'s wait
    /// covered), or at half its life when it lives under four weeks. Zero: too short to rotate.
    fn rotate_within(lifetime_days: u64) -> u64 {
        if lifetime_days >= 2 * EXPIRY_MARGIN_DAYS { lifetime_days - EXPIRY_MARGIN_DAYS } else { lifetime_days / 2 }
    }

    fn fields(&self) -> Vec<Field> {
        let (secret, id) = match self {
            Vendor::Sendgrid { .. } => ("SENDGRID_API_KEY", "SENDGRID_API_KEY_ID"),
            Vendor::Twilio { .. } => ("TWILIO_API_SECRET", "TWILIO_API_KEY"),
            Vendor::Okta { .. } => ("OKTA_CLIENT_SECRET", "OKTA_CLIENT_SECRET_ID"),
            Vendor::Entra { .. } => ("AZURE_CLIENT_SECRET", "AZURE_CLIENT_SECRET_ID"),
            Vendor::Auth0 { .. } => ("AUTH0_CLIENT_SECRET", "AUTH0_CLIENT_ID"),
            Vendor::Gitlab { .. } => ("GITLAB_TOKEN", "GITLAB_TOKEN_ID"),
            Vendor::Openai { .. } => ("OPENAI_API_KEY", "OPENAI_SERVICE_ACCOUNT_ID"),
            Vendor::Datadog { key: DatadogKey::Api, .. } => ("DD_API_KEY", "DD_API_KEY_ID"),
            Vendor::Datadog { key: DatadogKey::Application, .. } => ("DD_APP_KEY", "DD_APP_KEY_ID"),
            Vendor::Cloudflare { .. } => ("CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_TOKEN_ID"),
            Vendor::Databricks { .. } => ("DATABRICKS_TOKEN", "DATABRICKS_TOKEN_ID"),
            Vendor::Confluent { .. } => ("CONFLUENT_API_SECRET", "CONFLUENT_API_KEY"),
            Vendor::Sonarqube { .. } => ("SONAR_TOKEN", "SONAR_TOKEN_NAME"),
            Vendor::Jenkins { .. } => ("JENKINS_API_TOKEN", "JENKINS_API_TOKEN_ID"),
            Vendor::Salesforce { .. } => ("SALESFORCE_CLIENT_SECRET", "SALESFORCE_CLIENT_ID"),
            Vendor::Prismacloud { .. } => ("PRISMA_CLOUD_SECRET_KEY", "PRISMA_CLOUD_ACCESS_KEY"),
            Vendor::Paddle { .. } => ("PADDLE_API_KEY", "PADDLE_API_KEY_ID"),
            Vendor::Cognito { .. } => ("COGNITO_CLIENT_SECRET", "COGNITO_CLIENT_ID"),
        };
        FIELDS.iter().cloned().zip([secret, id]).map(|(f, suggest)| Field { suggest, ..f }).collect()
    }
}

/// A DNS name a tenant chose (no IP literal, no port): rolld's guard decides where it resolves.
fn hostname(s: &str) -> bool {
    let labels: Vec<&str> = s.split('.').collect();
    s.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        && !labels.last().is_some_and(|l| l.chars().all(|c| c.is_ascii_digit()))
}

/// An id that goes into a vendor's URL path.
fn id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

/// A GitLab project or group: its numeric id, or its full path (`group/sub/project`).
fn gitlab_path(s: &str) -> bool {
    s.len() <= 1024 && s.split('/').all(|seg| !seg.is_empty() && seg.len() <= 255 && seg != "." && seg != ".." && seg.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
}

/// A SonarQube project key: letters, digits, `-_.:`, not only digits.
fn sonar_project(s: &str) -> bool {
    !s.is_empty() && s.len() <= 400 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c)) && !s.chars().all(|c| c.is_ascii_digit())
}

/// A Jenkins user id as it goes in a URL path (`@` encoded where it's used).
fn jenkins_user(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
}

/// A Salesforce record id: 15 letters and digits, or 18 (the same with a case-safe suffix).
fn sf_id(s: &str) -> bool {
    (s.len() == 15 || s.len() == 18) && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Two Salesforce ids of one record, whichever form each is in.
fn same_sf_id(a: &str, b: &str) -> bool {
    sf_id(a) && sf_id(b) && a[..15] == b[..15]
}

/// A Salesforce consumer key (the OAuth client id): letters, digits, `._-`.
fn consumer_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// A Paddle API key's id: `apikey_` and 26 lowercase letters and digits.
fn paddle_key_id(s: &str) -> bool {
    s.strip_prefix("apikey_").is_some_and(|r| r.len() == 26 && r.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// A Paddle API key's host and id, from the key (`pdl_live_apikey_<26>_<secret>` or
/// `pdl_sdbx_apikey_…`): live keys go to Paddle's API, sandbox keys to its sandbox.
fn paddle_key(key: &str) -> Option<(&'static str, String)> {
    let (host, rest) = if let Some(r) = key.strip_prefix("pdl_live_apikey_") {
        ("api.paddle.com", r)
    } else {
        ("sandbox-api.paddle.com", key.strip_prefix("pdl_sdbx_apikey_")?)
    };
    let (id, secret) = (rest.get(..26)?, rest.get(26..)?.strip_prefix('_')?);
    let id = format!("apikey_{id}");
    (paddle_key_id(&id) && !secret.is_empty() && secret.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some((host, id))
}

fn guid(s: &str) -> bool {
    s.len() == 36 && s.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

#[derive(Debug, Serialize, PartialEq)]
pub struct SaasRotator {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub vendor: Vendor,
    /// When the registered credential itself ends at the vendor (unix ms), as the admin said:
    /// health warns two weeks before. Only the date; never the credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_expires_at: Option<i64>,
    pub created_at: i64,
    pub created_by: String,
    /// Cognito only, set by the registration's maker: a rotation that finds the app client's two
    /// slots full deletes the secret that isn't roll's current one, once that one's grace period
    /// has passed ([`Provider::cognito_issue`]). Off: roll never deletes a secret it didn't make.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retire_original: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSaasRotator {
    pub name: String,
    pub vendor: String,
    #[serde(default)]
    pub target: Json,
    /// Sealed at once; never answered, logged or audited. None for a vendor that acts as one of
    /// the project's AWS roles (Cognito).
    #[serde(default)]
    pub credential: Option<Value>,
    /// When `credential` ends at the vendor (unix ms; a GitLab or Databricks token's expiry, an
    /// Entra client secret's end date), for health's `expiring` and `expired`.
    #[serde(default)]
    pub credential_expires_at: Option<i64>,
    /// See [`SaasRotator::retire_original`].
    #[serde(default)]
    pub retire_original: bool,
}

/// `PATCH …/saas/{id}`: a new name, a replacement credential, or when it ends. The vendor and
/// target stay (another account is another registration).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaasRotatorChange {
    #[serde(default)]
    pub name: Option<String>,
    /// The replacement, checked with the vendor as registering checks one, then sealed in the old
    /// one's place; never answered, logged or audited.
    #[serde(default)]
    pub credential: Option<Value>,
    /// Absent: unchanged, except that a new credential drops the old one's date (it was that
    /// credential's end); `null`: no date.
    #[serde(default, deserialize_with = "some")]
    pub credential_expires_at: Option<Option<i64>>,
    /// See [`SaasRotator::retire_original`]: only the registration's maker turns it on; anyone who
    /// may change the registration turns it off.
    #[serde(default)]
    pub retire_original: Option<bool>,
}

fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(Error::BadRequest("a SaaS rotator's name is letters, digits, - and _ (64 at most)".into()));
    }
    Ok(())
}

/// The credential as kept: trimmed, one line; a self-rotating vendor's, the key the target names.
fn check_credential<'a>(vendor: &Vendor, credential: &'a Value) -> Result<&'a str> {
    let credential = credential.expose().trim();
    if credential.is_empty() || credential.len() > 4096 || credential.contains(['\r', '\n']) {
        return Err(Error::BadRequest(format!("credential is the {} credential roll issues keys with, one line", vendor.name())));
    }
    if let Vendor::Paddle { api_key_id, .. } = vendor
        && paddle_key(credential).is_none_or(|(_, id)| id != *api_key_id)
    {
        return Err(Error::BadRequest(format!("a paddle credential is the rotatable API key {api_key_id} itself (pdl_live_apikey_… or pdl_sdbx_apikey_…)")));
    }
    Ok(credential)
}

fn check_expiry(at: Option<i64>, now: i64) -> Result<()> {
    if let Some(t) = at
        && !(now..=names::MAX_TIME).contains(&t)
    {
        return Err(Error::BadRequest("credential_expires_at is when the credential ends, a future time in ms since 1970".into()));
    }
    Ok(())
}

/// Bound to the vendor and target too: a row pointed at another host doesn't open.
pub(crate) fn aad(project: &str, id: &str, vendor: &str, target: &str) -> String {
    format!("roll-secrets:saas:{project}:{id}:{vendor}:{target}")
}

const FIELDS: &[Field] = &[
    Field { field: "secret", label: "Secret", modes: &[Mode::Managed], secret: true, suggest: "", credential: Some("key") },
    Field { field: "id", label: "Key id", modes: &[Mode::Managed], secret: false, suggest: "", credential: Some("key") },
];

/// The link provider for `saas`: registered by [`Secrets::new`] when rolld can call out.
pub(crate) struct Provider {
    pub db: Db,
    pub keys: Keyring,
    pub unwrap: crate::kms::Unwrapper,
    pub deliver: Arc<dyn Deliver>,
    /// STS, for a vendor that acts as one of the project's AWS roles (Cognito).
    pub aws: Option<Aws>,
}

impl Provider {
    fn vendor(&self, id: &str) -> Option<Vendor> {
        let row: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT vendor, target FROM saas_rotators WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten();
        let (vendor, target) = row?;
        Vendor::parse(&vendor, serde_json::from_str(&target).ok()?).ok()
    }

    /// The registration and its credential.
    fn open(&self, id: &str) -> Result<(Vendor, Value)> {
        let row: Option<(String, String, String, Vec<u8>, String)> = self.db.read(|c| {
            Ok::<_, Error>(
                c.query_row(
                    "SELECT s.project_id, s.vendor, s.target, s.credential, p.dek FROM saas_rotators s JOIN projects p ON p.project_id = s.project_id WHERE s.id = ?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?,
            )
        })?;
        let (project, vendor, target, credential, dek) = row.ok_or_else(|| Error::Link(format!("SaaS rotator {id} doesn't exist any more")))?;
        let inner = self.unwrap.inner(&project, &dek)?;
        let (dek, _) = self.keys.open_dek(&project, &inner)?;
        let credential = dek.open(&aad(&project, id, &vendor, &target), &credential)?;
        let target = serde_json::from_str(&target).map_err(|_| Error::Internal(format!("SaaS rotator {id}'s target isn't JSON")))?;
        Ok((Vendor::parse(&vendor, target)?, credential))
    }

    /// A self-rotating vendor's new key, sealed as the registration's credential in place of the
    /// one it rotated (the maker stays: it's the same registration's own key).
    fn keep(&self, id: &str, key: &Value) -> Result<()> {
        let row: Option<(String, String, String, String)> = self.db.read(|c| {
            Ok::<_, Error>(
                c.query_row("SELECT s.project_id, s.vendor, s.target, p.dek FROM saas_rotators s JOIN projects p ON p.project_id = s.project_id WHERE s.id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .optional()?,
            )
        })?;
        let (project, vendor, target, dek) = row.ok_or_else(|| Error::Link(format!("SaaS rotator {id} doesn't exist any more")))?;
        let inner = self.unwrap.inner(&project, &dek)?;
        let (dek, _) = self.keys.open_dek(&project, &inner)?;
        let sealed = dek.seal(&aad(&project, id, &vendor, &target), key);
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE saas_rotators SET credential = ? WHERE id = ? AND vendor = ? AND target = ?", params![sealed, id, vendor, target])?))?;
        Ok(())
    }

    /// A self-rotating vendor's rotation ([`Vendor::self_rotating`]): claimed on the registration
    /// first, as two rotations made with one key would undo each other at the vendor (a second
    /// Paddle rotation cancels a pending one). The new key is kept as the registration's
    /// credential before it's checked: from the vendor's answer on, it's the key every later
    /// rotation needs, whatever happens to this one. Checking it with a request of its own starts
    /// the old secret's grace at the vendor (the link's `grace_minutes`, a leak's 0). Nothing is
    /// left to revoke: the handle is the claim (`claim`, its time), held until the write storing
    /// the new key is done ([`LinkProvider::settled`]). A rotation that read the secret before
    /// another's write would otherwise rotate the key that write stored, and leave the secret on
    /// it while the vendor ends it.
    fn self_rotate(&self, id: &str, vendor: &Vendor, key: &Value, link: &Link) -> Result<Issued> {
        let d = self.deliver.as_ref();
        let now = now_ms();
        let claimed = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE saas_rotators SET rotating_at = ? WHERE id = ? AND (rotating_at IS NULL OR rotating_at < ?)", params![now, id, now - SELF_ROTATE_CLAIM_MS])?))?;
        if claimed == 0 {
            return Err(Error::Conflict("rotating", format!("{} key {} is being rotated already: try again in a few minutes", vendor.name(), vendor.label())));
        }
        let grace = (link.grace_minutes() * 60).min(PADDLE_GRACE_MAX_SECONDS);
        let out = paddle_rotate(d, vendor, key, grace).and_then(|(new, rotation, expires_at)| {
            self.keep(id, &new)?;
            paddle_check(d, vendor, &new, &rotation)?;
            let Vendor::Paddle { api_key_id, .. } = vendor else { unreachable!("only Paddle rotates itself") };
            names::value(new.expose()).map_err(|_| Error::Link("paddle answered a secret roll can't keep (over 64 KiB)".into()))?;
            Ok(Issued { parts: BTreeMap::from([("secret".to_string(), new), ("id".to_string(), Value::new(api_key_id.clone()))]), handle: json!({ "claim": now }), expires_at })
        });
        if out.is_err() {
            self.release(id, now);
        }
        out
    }

    /// A session of a Cognito rotator's AWS role, narrowed to its pool.
    fn cognito_session(&self, id: &str, client: &cognito::Client) -> Result<crate::aws::Session> {
        let aws = self.aws.as_ref().ok_or_else(|| Error::Link("AWS roles aren't on this server".into()))?;
        let project: String = self.db.read(|c| c.query_row("SELECT project_id FROM saas_rotators WHERE id = ?", [id], |r| r.get(0)).optional())?.ok_or_else(|| Error::Link(format!("SaaS rotator {id} doesn't exist any more")))?;
        client.session(aws, &self.db, &project, id)
    }

    /// A new secret in the app client's free slot. `id` is the client's id, which an app needs
    /// beside the secret. Two slots full is a 409, unless a leak's rotation ([`Link::leak`]) or the
    /// registration's `retire_original` makes room ([`Provider::retire_other`]).
    fn cognito_issue(&self, id: &str, client: &cognito::Client, link: &Link) -> Result<Issued> {
        let s = self.cognito_session(id, client)?;
        let d = self.deliver.as_ref();
        let secrets = client.list(d, &s)?;
        if secrets.len() >= 2 {
            self.retire_other(id, client, &s, &secrets, link)?;
        }
        let (secret_id, secret) = client.add(d, &s)?;
        Ok(Issued { parts: BTreeMap::from([("secret".to_string(), secret), ("id".to_string(), Value::new(client.client))]), handle: json!({ "secret_id": secret_id }), expires_at: None })
    }

    /// Both of the app client's slots are full (`secrets`): make room, or refuse with the 409 that
    /// names the flag. roll's stored current secret must be one of the two (its `secret_id`), so
    /// roll knows which is its own.
    /// - A leak's rotation ([`Link::leak`]): delete roll's current secret, which is compromised and
    ///   ends at once anyway. The other one (the client's original) stays. Only a leak's: a link
    ///   configured with `grace_minutes: 0` goes the way below, so the secret apps use is deleted
    ///   only once its replacement is stored (retired with no grace), never before it exists.
    /// - With the registration's `retire_original`, once the current secret's grace period has
    ///   passed since roll issued it: delete the other one. Audited. This is the only way roll
    ///   deletes a secret it didn't make.
    fn retire_other(&self, id: &str, client: &cognito::Client, s: &crate::aws::Session, secrets: &[String], link: &Link) -> Result<()> {
        let name = self.name(id).unwrap_or_else(|| id.to_string());
        let full = |why: &str| {
            Error::Conflict(
                "in_use",
                format!("{name}: app client {} has two client secrets ({}), so there's no slot for a new one. {why}", client.client, secrets.join(", ")),
            )
        };
        let row: Option<(String, bool, String)> = self.db.read(|c| c.query_row("SELECT project_id, retire_original, created_by FROM saas_rotators WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))).optional())?;
        let (project, retire, maker) = row.ok_or_else(|| Error::Link(format!("SaaS rotator {id} doesn't exist any more")))?;
        // Roll's current secret: what the keys linked to this registration's `secret` hold (one
        // environment).
        let (kind_like, ref_like) = (format!("%\"kind\":\"{KIND}\"%"), format!("%\"ref\":\"{id}\"%"));
        let states: Vec<String> = self.db.read(|c| {
            Ok::<_, Error>(c.query(
                "SELECT link_state FROM secrets WHERE project_id = ? AND owner = '' AND link LIKE ? AND link LIKE ? AND link LIKE '%\"field\":\"secret\"%' AND link_state IS NOT NULL",
                params![project, kind_like, ref_like],
                |r| r.get(0),
            )?)
        })?;
        let mut current: Vec<(String, i64)> = states
            .iter()
            .filter_map(|st| serde_json::from_str::<Json>(st).ok())
            .filter_map(|st| Some((st["handle"]["secret_id"].as_str()?.to_string(), st["issued_at"].as_i64()?)))
            .collect();
        current.sort();
        current.dedup();
        let ours = match current.as_slice() {
            [(ours, issued_at)] if secrets.contains(ours) => Some((ours, *issued_at)),
            _ => None,
        };
        // A leak: the secret being replaced is compromised and ends now, so it makes the room.
        if let Some((ours, _)) = ours
            && link.leak()
        {
            return client.delete(self.deliver.as_ref(), s, ours);
        }
        if !retire {
            return Err(full("The previous secret's grace period may not have ended yet; otherwise delete the one that isn't in use (the client's first secret, once roll's is), or have the registration's maker turn on retire_original (roll secrets saas update --retire-original) so roll deletes it"));
        }
        let Some((ours, issued_at)) = ours else {
            return Err(full("Neither is a current secret roll keeps for this client, so it can't tell which is the original: delete the one that isn't in use"));
        };
        let ready = issued_at.saturating_add(i64::try_from(link.grace_minutes()).unwrap_or(i64::MAX).saturating_mul(60_000));
        let now = now_ms();
        if now < ready {
            return Err(full(&format!("The other one can be retired once roll's current secret's grace period ends, {} minutes from now", (ready - now + 59_999) / 60_000)));
        }
        let Some(other) = secrets.iter().find(|x| *x != ours) else { return Err(full("Cognito listed roll's secret twice: delete the one that isn't in use")) };
        client.delete(self.deliver.as_ref(), s, other)?;
        self.db.write(|c| {
            let summary = format!("deleted client secret {other} of app client {} in {} for SaaS rotator {name}: it wasn't roll's current one (retire_original, set by {maker})", client.client, client.pool);
            audit::record(c, &self.keys, &project, &Caller::consumer("roll:rotation"), "saas.retire_original", None, None, &[], &summary, now)
        })
    }

    /// A self-rotation's claim made at `at`, given up (a later claim is left alone).
    fn release(&self, id: &str, at: i64) {
        if let Err(e) = self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE saas_rotators SET rotating_at = NULL WHERE id = ? AND rotating_at = ?", params![id, at])?)) {
            tracing::warn!(rotator = %id, "releasing a self-rotation's claim failed (it lapses by itself): {e}");
        }
    }
}

impl LinkProvider for Provider {
    fn kind(&self) -> &str {
        KIND
    }

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn fields_for(&self, r#ref: &str) -> Vec<Field> {
        self.vendor(r#ref).map(|v| v.fields()).unwrap_or_else(|| FIELDS.to_vec())
    }

    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        self.db.read(|c| c.query_row("SELECT project_id, created_by FROM saas_rotators WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten()
    }

    fn name(&self, r#ref: &str) -> Option<String> {
        self.db.read(|c| c.query_row("SELECT name FROM saas_rotators WHERE id = ?", [r#ref], |r| r.get::<_, String>(0)).optional()).ok().flatten()
    }

    fn read(&self, _: &str, _: &str, _: &Link) -> Result<Value> {
        Err(Error::BadRequest("a SaaS rotator's key is managed: roll keeps what it issued".into()))
    }

    fn issue(&self, r#ref: &str, _credential: &str, link: &Link, label: &str, _ttl: Option<u64>) -> Result<Issued> {
        if let Some(v) = self.vendor(r#ref)
            && let Some(client) = v.cognito()
        {
            return self.cognito_issue(r#ref, &client, link);
        }
        let (vendor, credential) = self.open(r#ref)?;
        if vendor.self_rotating() {
            return self.self_rotate(r#ref, &vendor, &credential, link);
        }
        issue(self.deliver.as_ref(), &vendor, &credential, label)
    }

    fn revoke(&self, r#ref: &str, handle: &Json) -> Result<()> {
        if let Some(v) = self.vendor(r#ref)
            && let Some(client) = v.cognito()
        {
            let secret = named(handle, "secret_id", &format!("Cognito client {ref}"))?;
            let s = self.cognito_session(r#ref, &client)?;
            return client.delete(self.deliver.as_ref(), &s, secret);
        }
        let (vendor, credential) = self.open(r#ref)?;
        revoke(self.deliver.as_ref(), &vendor, &credential, handle)
    }

    /// A Cognito rotator acts as the project's AWS role: that role's maker counts too.
    fn through(&self, r#ref: &str) -> Option<(String, String)> {
        self.vendor(r#ref)?.cognito().map(|c| (crate::aws::KIND.to_string(), c.role.to_string()))
    }

    fn exclusive_for(&self, r#ref: &str) -> bool {
        self.vendor(r#ref).is_some_and(|v| v.exclusive())
    }

    /// A self-rotating vendor's old secret ends on the vendor's schedule: revoking it only ends
    /// roll's lease.
    fn revocable(&self, link: &Link) -> bool {
        !self.vendor(&link.r#ref).is_some_and(|v| v.self_rotating())
    }

    fn supersedes(&self, link: &Link) -> bool {
        self.vendor(&link.r#ref).is_some_and(|v| v.self_rotating())
    }

    fn settled(&self, r#ref: &str, handle: &Json) {
        if let Some(at) = handle.get("claim").and_then(Json::as_i64) {
            self.release(r#ref, at);
        }
    }

    /// A vendor that ends its keys by itself: the link rotates them before that, or the key
    /// would stop working at the vendor with nothing in roll noticing.
    fn check(&self, link: &Link) -> Result<()> {
        let Some(vendor) = self.vendor(&link.r#ref) else { return Ok(()) };
        let v = vendor.name();
        // Paddle keeps an old secret 24 hours at most after the new one is used.
        if vendor.self_rotating() && link.grace_minutes() * 60 > PADDLE_GRACE_MAX_SECONDS {
            return Err(Error::BadRequest(format!("{v} keeps an old key {} minutes at most after a rotation: grace_minutes is at most that", PADDLE_GRACE_MAX_SECONDS / 60)));
        }
        let Some(life) = vendor.lifetime_days() else { return Ok(()) };
        let most = Vendor::rotate_within(life);
        if most == 0 {
            return Err(Error::BadRequest(format!("{v} keys from this rotator end after {life} day: too soon to rotate one before it ends (register it with a longer lifetime)")));
        }
        match link.rotate_days() {
            Some(d) if d <= most => Ok(()),
            Some(d) => Err(Error::BadRequest(format!("rotate_days is {d}, but {v} ends these keys after {life} days: at most {most}, so roll replaces each one before it stops working"))),
            None => Err(Error::BadRequest(format!("{v} ends these keys after {life} days: set rotate_days (at most {most}) so roll replaces each one before it stops working"))),
        }
    }
}

// ── the vendors' APIs ──

const JSON_TYPE: &str = "application/json";
const FORM_TYPE: &str = "application/x-www-form-urlencoded";

/// One request to `vendor`: the 2xx answer, or (with `gone_ok`) `None` for a 404 (revoking what's
/// already gone). Any other status is an error naming the vendor, the step and the status only.
#[allow(clippy::too_many_arguments)]
fn send(d: &dyn Deliver, vendor: &Vendor, step: &str, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, gone_ok: bool) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let v = vendor.name();
    let accept = Value::new(JSON_TYPE);
    let mut all: Vec<(&str, &Value)> = vec![("accept", &accept)];
    all.extend_from_slice(headers);
    let (status, answer) = d.request(method, url, &all, body, ANSWER_MAX).map_err(|e| Error::Link(format!("{v} {step}: {e}")))?;
    match status {
        200..=299 => Ok(Some(answer)),
        404 if gone_ok => Ok(None),
        s => Err(Error::Link(format!("{v} answered {s} {step}"))),
    }
}

/// An answer's JSON, or an error that names what was expected (never what came).
fn parse<T: serde::de::DeserializeOwned>(vendor: &Vendor, step: &str, answer: &[u8]) -> Result<T> {
    serde_json::from_slice(answer).map_err(|_| Error::Link(format!("{} answered something roll didn't expect {step}", vendor.name())))
}

/// `application/x-www-form-urlencoded`, zeroized on drop (it may hold a secret).
fn form(pairs: &[(&str, &str)]) -> Value {
    let enc = |s: &str| -> String {
        s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    };
    Value::new(pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&"))
}

fn bearer(token: &Value) -> Value {
    Value::new(format!("Bearer {}", token.expose()))
}

fn short(label: &str) -> String {
    label.chars().take(LABEL_MAX).collect()
}

/// An OAuth client credentials token (Entra's and Auth0's management APIs, Salesforce's REST API).
fn token(d: &dyn Deliver, vendor: &Vendor, credential: &Value) -> Result<Value> {
    #[derive(Deserialize)]
    struct Token {
        access_token: Value,
    }
    let answer = match vendor {
        Vendor::Entra { tenant, client_id, .. } => {
            let body = form(&[("client_id", client_id), ("client_secret", credential.expose()), ("scope", "https://graph.microsoft.com/.default"), ("grant_type", "client_credentials")]);
            send(d, vendor, "signing in", "POST", &format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"), &[], Some((FORM_TYPE, &body)), false)?
        }
        Vendor::Auth0 { domain, client_id, .. } => {
            let body = Value::new(json!({ "grant_type": "client_credentials", "client_id": client_id, "client_secret": credential.expose(), "audience": format!("https://{domain}/api/v2/") }).to_string());
            send(d, vendor, "signing in", "POST", &format!("https://{domain}/oauth/token"), &[], Some((JSON_TYPE, &body)), false)?
        }
        Vendor::Salesforce { domain, .. } => {
            let (key, secret) = salesforce_pair(credential)?;
            let body = form(&[("grant_type", "client_credentials"), ("client_id", key), ("client_secret", secret)]);
            send(d, vendor, "signing in", "POST", &format!("https://{domain}/services/oauth2/token"), &[], Some((FORM_TYPE, &body)), false)?
        }
        _ => unreachable!("only Entra, Auth0 and Salesforce sign in"),
    };
    let t: Token = parse(vendor, "signing in", &answer.unwrap_or_default())?;
    Ok(t.access_token)
}

/// A key id the vendor answered: checked before it names anything in a URL later.
fn key_id(vendor: &Vendor, id: String) -> Result<String> {
    if id_ok(&id) { Ok(id) } else { Err(Error::Link(format!("{} answered a key id roll can't use", vendor.name()))) }
}

/// A new key from the vendor, labelled `label` where the vendor keeps one.
pub(crate) fn issue(d: &dyn Deliver, vendor: &Vendor, credential: &Value, label: &str) -> Result<Issued> {
    let label = short(label);
    let step = "issuing a key";
    let days_ms = |days: u64| now_ms() + days as i64 * 86_400_000;
    // When the vendor ends the key by itself.
    let mut expires_at = None;
    // What revoking it takes, where that's more than its id.
    let mut handle = None;
    let (secret, id): (Value, String) = match vendor {
        Vendor::Sendgrid { scopes } => {
            #[derive(Deserialize)]
            struct A {
                api_key: Value,
                api_key_id: String,
            }
            let mut body = json!({ "name": label });
            if !scopes.is_empty() {
                body["scopes"] = json!(scopes);
            }
            let answer = send(d, vendor, step, "POST", "https://api.sendgrid.com/v3/api_keys", &[("authorization", &bearer(credential))], Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.api_key, a.api_key_id)
        }
        Vendor::Twilio { account_sid } => {
            #[derive(Deserialize)]
            struct A {
                sid: String,
                secret: Value,
            }
            let answer = send(d, vendor, step, "POST", &format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Keys.json"), &[("authorization", &twilio_auth(account_sid, credential))], Some((FORM_TYPE, &form(&[("FriendlyName", &label)]))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.secret, a.sid)
        }
        Vendor::Okta { domain, app_id } => {
            #[derive(Deserialize)]
            struct A {
                id: String,
                client_secret: Value,
            }
            let auth = Value::new(format!("SSWS {}", credential.expose()));
            let answer = send(d, vendor, step, "POST", &format!("https://{domain}/api/v1/apps/{app_id}/credentials/secrets"), &[("authorization", &auth)], Some((JSON_TYPE, &Value::new("{}"))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.client_secret, a.id)
        }
        Vendor::Entra { object_id, .. } => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct A {
                key_id: String,
                secret_text: Value,
                #[serde(default)]
                end_date_time: Option<String>,
            }
            let token = token(d, vendor, credential)?;
            let body = Value::new(json!({ "passwordCredential": { "displayName": label } }).to_string());
            let answer = send(d, vendor, step, "POST", &format!("https://graph.microsoft.com/v1.0/applications/{object_id}/addPassword"), &[("authorization", &bearer(&token))], Some((JSON_TYPE, &body)), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            // The end Microsoft gave it (a tenant's policy may shorten the default two years).
            expires_at = Some(a.end_date_time.as_deref().and_then(utc_ms).unwrap_or_else(|| days_ms(ENTRA_DAYS)));
            (a.secret_text, a.key_id)
        }
        Vendor::Auth0 { domain, app_client_id, .. } => {
            #[derive(Deserialize)]
            struct A {
                client_secret: Value,
            }
            let token = token(d, vendor, credential)?;
            let answer = send(d, vendor, step, "POST", &format!("https://{domain}/api/v2/clients/{app_client_id}/rotate-secret"), &[("authorization", &bearer(&token))], None, false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.client_secret, app_client_id.clone())
        }
        Vendor::Gitlab { scopes, access_level, expires_days, .. } => {
            #[derive(Deserialize)]
            struct A {
                id: u64,
                token: Value,
            }
            let day = in_days(*expires_days);
            let body = json!({ "name": label, "scopes": scopes, "access_level": access_level, "expires_at": format!("{:04}-{:02}-{:02}", day.year(), u8::from(day.month()), day.day()) });
            let answer = send(d, vendor, step, "POST", &gitlab_tokens(vendor), &[("private-token", credential)], Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            // GitLab ends it as that day starts (UTC).
            expires_at = Some(day.midnight().assume_utc().unix_timestamp() * 1000);
            (a.token, a.id.to_string())
        }
        Vendor::Openai { project_id } => {
            #[derive(Deserialize)]
            struct Key {
                value: Value,
            }
            #[derive(Deserialize)]
            struct A {
                id: String,
                api_key: Key,
            }
            let body = Value::new(json!({ "name": label }).to_string());
            let answer = send(d, vendor, step, "POST", &format!("{OPENAI_PROJECTS}/{project_id}/service_accounts"), &[("authorization", &bearer(credential))], Some((JSON_TYPE, &body)), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.api_key.value, a.id)
        }
        Vendor::Datadog { site, key, scopes } => {
            #[derive(Deserialize)]
            struct Attributes {
                key: Value,
            }
            #[derive(Deserialize)]
            struct Data {
                id: String,
                attributes: Attributes,
            }
            #[derive(Deserialize)]
            struct A {
                data: Data,
            }
            let (api, app) = datadog_auth(credential)?;
            let (path, kind) = match key {
                DatadogKey::Api => ("api_keys", "api_keys"),
                DatadogKey::Application => ("current_user/application_keys", "application_keys"),
            };
            let mut attributes = json!({ "name": label });
            if !scopes.is_empty() {
                attributes["scopes"] = json!(scopes);
            }
            let body = Value::new(json!({ "data": { "type": kind, "attributes": attributes } }).to_string());
            let answer = send(d, vendor, step, "POST", &format!("https://api.{site}/api/v2/{path}"), &[("dd-api-key", &api), ("dd-application-key", &app)], Some((JSON_TYPE, &body)), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.data.attributes.key, a.data.id)
        }
        Vendor::Cloudflare { .. } => {
            #[derive(Deserialize)]
            struct Made {
                id: String,
                value: Value,
            }
            #[derive(Deserialize)]
            struct A {
                result: Made,
            }
            let auth = [("authorization", &bearer(credential))];
            let mut body = cloudflare_template(d, vendor, credential, step)?;
            body["name"] = json!(label);
            let answer = send(d, vendor, step, "POST", &cloudflare_tokens(vendor), &auth, Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.result.value, a.result.id)
        }
        Vendor::Databricks { host, lifetime_days } => {
            #[derive(Deserialize)]
            struct Info {
                token_id: String,
                /// Unix ms; -1 for a token that doesn't end.
                #[serde(default)]
                expiry_time: Option<i64>,
            }
            #[derive(Deserialize)]
            struct A {
                token_value: Value,
                token_info: Info,
            }
            let body = Value::new(json!({ "comment": label, "lifetime_seconds": u64::from(*lifetime_days) * 86_400 }).to_string());
            let answer = send(d, vendor, step, "POST", &format!("https://{host}/api/2.0/token/create"), &[("authorization", &bearer(credential))], Some((JSON_TYPE, &body)), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            expires_at = Some(a.token_info.expiry_time.filter(|t| *t > 0).unwrap_or_else(|| days_ms(u64::from(*lifetime_days))));
            (a.token_value, a.token_info.token_id)
        }
        Vendor::Confluent { owner, resource, environment } => {
            #[derive(Deserialize)]
            struct Spec {
                secret: Value,
            }
            #[derive(Deserialize)]
            struct A {
                id: String,
                spec: Spec,
            }
            let mut spec = json!({ "display_name": label, "owner": { "id": owner } });
            if let Some(r) = resource {
                spec["resource"] = json!({ "id": r });
                if let Some(e) = environment {
                    spec["resource"]["environment"] = json!(e);
                }
            }
            let body = Value::new(json!({ "spec": spec }).to_string());
            let answer = send(d, vendor, step, "POST", CONFLUENT_KEYS, &[("authorization", &confluent_auth(credential)?)], Some((JSON_TYPE, &body)), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            (a.spec.secret, a.id)
        }
        Vendor::Sonarqube { host, kind, project, expires_days } => {
            #[derive(Deserialize)]
            struct A {
                token: Value,
            }
            // SonarQube keeps one token per name and revokes by name: each gets a name of its own,
            // which is its id.
            let name = format!("{}-{}", label.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(40).collect::<String>(), names::new_id("", 10).trim_start_matches('_'));
            let kind = match kind {
                SonarToken::User => "USER_TOKEN",
                SonarToken::GlobalAnalysis => "GLOBAL_ANALYSIS_TOKEN",
                SonarToken::ProjectAnalysis => "PROJECT_ANALYSIS_TOKEN",
            };
            let day = expires_days.map(in_days);
            let date = day.map(|day| format!("{:04}-{:02}-{:02}", day.year(), u8::from(day.month()), day.day()));
            let mut pairs = vec![("name", name.as_str()), ("type", kind)];
            if let Some(p) = project {
                pairs.push(("projectKey", p.as_str()));
            }
            if let Some(date) = &date {
                pairs.push(("expirationDate", date.as_str()));
            }
            let answer = send(d, vendor, step, "POST", &format!("https://{host}/api/user_tokens/generate"), &[("authorization", &sonar_auth(credential))], Some((FORM_TYPE, &form(&pairs))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            // Ended as that day starts (UTC), the earliest SonarQube might.
            expires_at = day.map(|day| day.midnight().assume_utc().unix_timestamp() * 1000);
            (a.token, name)
        }
        Vendor::Jenkins { host, user } => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Data {
                token_uuid: String,
                token_value: Value,
            }
            #[derive(Deserialize)]
            struct A {
                data: Data,
            }
            let auth = jenkins_auth(user, credential);
            let crumb = jenkins_crumb(d, vendor, &auth, step)?;
            let mut headers = vec![("authorization", &auth)];
            headers.extend(crumb.iter().map(|(h, v)| (h.as_str(), v)));
            let answer = send(d, vendor, step, "POST", &format!("{}/generateNewToken", jenkins_tokens(host, user)), &headers, Some((FORM_TYPE, &form(&[("newTokenName", &label)]))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            let uuid = key_id(vendor, a.data.token_uuid)?;
            // The new token must work before roll keeps it (and, later, revokes the old one): one
            // that doesn't is taken back, and the rotation fails with the old token in place.
            if let Err(e) = jenkins_whoami(d, vendor, &jenkins_auth(user, &a.data.token_value), "verifying the new token") {
                let _ = revoke(d, vendor, credential, &json!({ "id": uuid }));
                return Err(e);
            }
            (a.data.token_value, uuid)
        }
        Vendor::Salesforce { .. } => {
            let auth = bearer(&token(d, vendor, credential)?);
            // Salesforce keeps one staged set beside the current one. One still staged (the first
            // key after linking, which no revocation promoted, or one from a rotation inside the
            // last grace period) is promoted first: that ends the consumer's credential before it.
            for s in salesforce_staged(d, vendor, &auth, step)?.into_iter().filter(|s| s.state == "active") {
                salesforce_promote(d, vendor, &auth, &key_id(vendor, s.id)?, step)?;
            }
            let s = salesforce_stage(d, vendor, &auth, step)?;
            let id = key_id(vendor, s.id)?;
            let (Some(key), Some(secret)) = (s.key.filter(|k| consumer_key(k)), s.secret) else {
                // Staged, but its secret wasn't answered (the org doesn't allow it over REST): taken back.
                let _ = send(d, vendor, step, "DELETE", &format!("{}/staged/{id}", salesforce_consumer(vendor)), &[("authorization", &auth)], None, true);
                return Err(Error::Link(format!("salesforce didn't answer the staged consumer key and secret {step}: allow access to External Client App consumer secrets via REST API in its settings")));
            };
            // A staged set ends after 30 days unless it's promoted (as the next revocation does).
            expires_at = Some(s.expiration_date.as_deref().and_then(utc_ms).unwrap_or_else(|| days_ms(SALESFORCE_STAGED_DAYS)));
            handle = Some(json!({ "id": id, "key": key }));
            (secret, key)
        }
        Vendor::Prismacloud { service_account, expires_days, .. } => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct A {
                id: String,
                secret_key: Value,
            }
            let auth = prisma_login(d, vendor, credential, step)?;
            // Prisma Cloud refuses a name it has already: each key gets one of its own.
            let name = format!("{}-{}", label.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(29).collect::<String>(), names::new_id("", 10).trim_start_matches('_'));
            let mut body = json!({ "name": name, "serviceAccountName": service_account });
            if let Some(days) = expires_days {
                let at = days_ms(u64::from(*days));
                body["expiresOn"] = json!(at);
                expires_at = Some(at);
            }
            let answer = send(d, vendor, step, "POST", &format!("{}/access_keys", prisma_api(vendor)), &[("x-redlock-auth", &auth)], Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            let id = key_id(vendor, a.id)?;
            // The new key must sign in before roll keeps it (and, later, deletes the old one): one
            // that doesn't is deleted, and the rotation fails with the old key in place.
            let pair = Value::new(format!("{id}:{}", a.secret_key.expose()));
            if let Err(e) = prisma_login(d, vendor, &pair, "verifying the new key") {
                let _ = send(d, vendor, step, "DELETE", &format!("{}/access_keys/{id}", prisma_api(vendor)), &[("x-redlock-auth", &auth)], None, true);
                return Err(e);
            }
            (a.secret_key, id)
        }
        Vendor::Paddle { .. } => unreachable!("Paddle rotates itself: Provider::self_rotate"),
        Vendor::Cognito { .. } => return Err(Error::Link("cognito issues as the project's AWS role (Provider::cognito_issue)".into())),
    };
    if secret.expose().is_empty() {
        return Err(Error::Link(format!("{} answered an empty secret", vendor.name())));
    }
    names::value(secret.expose()).map_err(|_| Error::Link(format!("{} answered a secret roll can't keep (over 64 KiB)", vendor.name())))?;
    // Salesforce's id is the consumer key, checked with its handle.
    let id = if handle.is_some() { id } else { key_id(vendor, id)? };
    // Auth0 replaced the old secret already: there's nothing to revoke later.
    let handle = handle.unwrap_or_else(|| if matches!(vendor, Vendor::Auth0 { .. }) { json!({}) } else { json!({ "id": id }) });
    Ok(Issued { parts: BTreeMap::from([("secret".to_string(), secret), ("id".to_string(), Value::new(id))]), handle, expires_at })
}

/// Revoke a key [`issue`] made; one that's already gone is revoked.
pub(crate) fn revoke(d: &dyn Deliver, vendor: &Vendor, credential: &Value, handle: &Json) -> Result<()> {
    // Auth0 replaced the old secret, and a self-rotating vendor ends it, by itself.
    if matches!(vendor, Vendor::Auth0 { .. }) || vendor.self_rotating() {
        return Ok(());
    }
    let id = handle["id"].as_str().filter(|id| id_ok(id)).ok_or_else(|| Error::Link(format!("a {} key without its id can't be revoked", vendor.name())))?;
    let step = "revoking a key";
    match vendor {
        Vendor::Sendgrid { .. } => {
            send(d, vendor, step, "DELETE", &format!("https://api.sendgrid.com/v3/api_keys/{id}"), &[("authorization", &bearer(credential))], None, true)?;
        }
        Vendor::Twilio { account_sid } => {
            send(d, vendor, step, "DELETE", &format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Keys/{id}.json"), &[("authorization", &twilio_auth(account_sid, credential))], None, true)?;
        }
        Vendor::Okta { domain, app_id } => {
            // An active secret can't be deleted: deactivated first. A retry after a failed delete
            // finds it inactive already, so only the delete's outcome counts.
            let auth = Value::new(format!("SSWS {}", credential.expose()));
            let url = format!("https://{domain}/api/v1/apps/{app_id}/credentials/secrets/{id}");
            let deactivated = send(d, vendor, step, "POST", &format!("{url}/lifecycle/deactivate"), &[("authorization", &auth)], None, true);
            if let Err(e) = send(d, vendor, step, "DELETE", &url, &[("authorization", &auth)], None, true) {
                return Err(deactivated.err().unwrap_or(e));
            }
        }
        Vendor::Entra { object_id, .. } => {
            let token = token(d, vendor, credential)?;
            let body = Value::new(json!({ "keyId": id }).to_string());
            send(d, vendor, step, "POST", &format!("https://graph.microsoft.com/v1.0/applications/{object_id}/removePassword"), &[("authorization", &bearer(&token))], Some((JSON_TYPE, &body)), true)?;
        }
        Vendor::Gitlab { .. } => {
            send(d, vendor, step, "DELETE", &format!("{}/{id}", gitlab_tokens(vendor)), &[("private-token", credential)], None, true)?;
        }
        Vendor::Openai { project_id } => {
            // The key is the service account's: deleting the account revokes it.
            send(d, vendor, step, "DELETE", &format!("{OPENAI_PROJECTS}/{project_id}/service_accounts/{id}"), &[("authorization", &bearer(credential))], None, true)?;
        }
        Vendor::Datadog { site, key, .. } => {
            let (api, app) = datadog_auth(credential)?;
            let path = match key {
                DatadogKey::Api => "api_keys",
                DatadogKey::Application => "current_user/application_keys",
            };
            send(d, vendor, step, "DELETE", &format!("https://api.{site}/api/v2/{path}/{id}"), &[("dd-api-key", &api), ("dd-application-key", &app)], None, true)?;
        }
        Vendor::Cloudflare { .. } => {
            send(d, vendor, step, "DELETE", &format!("{}/{id}", cloudflare_tokens(vendor)), &[("authorization", &bearer(credential))], None, true)?;
        }
        Vendor::Databricks { host, .. } => {
            let body = Value::new(json!({ "token_id": id }).to_string());
            send(d, vendor, step, "POST", &format!("https://{host}/api/2.0/token/delete"), &[("authorization", &bearer(credential))], Some((JSON_TYPE, &body)), true)?;
        }
        Vendor::Confluent { .. } => {
            send(d, vendor, step, "DELETE", &format!("{CONFLUENT_KEYS}/{id}"), &[("authorization", &confluent_auth(credential)?)], None, true)?;
        }
        Vendor::Sonarqube { host, .. } => {
            send(d, vendor, step, "POST", &format!("https://{host}/api/user_tokens/revoke"), &[("authorization", &sonar_auth(credential))], Some((FORM_TYPE, &form(&[("name", id)]))), true)?;
        }
        Vendor::Jenkins { host, user } => {
            let auth = jenkins_auth(user, credential);
            let crumb = jenkins_crumb(d, vendor, &auth, step)?;
            let mut headers = vec![("authorization", &auth)];
            headers.extend(crumb.iter().map(|(h, v)| (h.as_str(), v)));
            send(d, vendor, step, "POST", &format!("{}/revoke", jenkins_tokens(host, user)), &headers, Some((FORM_TYPE, &form(&[("tokenUuid", id)]))), true)?;
        }
        Vendor::Salesforce { .. } => {
            let key = handle["key"].as_str().filter(|k| consumer_key(k)).ok_or_else(|| Error::Link("a salesforce key without its consumer key can't be revoked".into()))?;
            let auth = bearer(&token(d, vendor, credential)?);
            let staged = salesforce_staged(d, vendor, &auth, step)?;
            if staged.iter().any(|s| s.state == "active" && same_sf_id(&s.id, id)) {
                // Never promoted: deleting it ends it, and the consumer's credential stays.
                send(d, vendor, step, "DELETE", &format!("{}/staged/{id}", salesforce_consumer(vendor)), &[("authorization", &auth)], None, true)?;
            } else if salesforce_key(d, vendor, &auth, step)? == key {
                // It's the consumer's credential: promoting the set staged after it ends it. That's
                // the one the rotation staged; with none (the link went away), a new one roll doesn't
                // keep, as an app always has a credential.
                let next = match staged.into_iter().find(|s| s.state == "active") {
                    Some(s) => s.id,
                    None => salesforce_stage(d, vendor, &auth, step)?.id,
                };
                salesforce_promote(d, vendor, &auth, &key_id(vendor, next)?, step)?;
            }
            // Otherwise a later promotion ended it already.
        }
        Vendor::Prismacloud { .. } => {
            let auth = prisma_login(d, vendor, credential, step)?;
            send(d, vendor, step, "DELETE", &format!("{}/access_keys/{id}", prisma_api(vendor)), &[("x-redlock-auth", &auth)], None, true)?;
        }
        Vendor::Auth0 { .. } | Vendor::Paddle { .. } => unreachable!("returned above"),
        Vendor::Cognito { .. } => return Err(Error::Link("cognito revokes as the project's AWS role (Provider::revoke)".into())),
    }
    Ok(())
}

/// That the credential works for what roll will do with it, read only (nothing is made): a
/// registration with a credential the vendor refuses, or that can't manage keys, is refused at
/// once instead of at the first rotation.
pub(crate) fn probe(d: &dyn Deliver, vendor: &Vendor, credential: &Value) -> Result<()> {
    let step = "checking the credential";
    match vendor {
        Vendor::Sendgrid { .. } => {
            #[derive(Deserialize)]
            struct A {
                scopes: Vec<String>,
            }
            let answer = send(d, vendor, step, "GET", "https://api.sendgrid.com/v3/scopes", &[("authorization", &bearer(credential))], None, false)?;
            let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
            if let Some(missing) = ["api_keys.create", "api_keys.delete"].into_iter().find(|s| !a.scopes.iter().any(|x| x == s)) {
                return Err(Error::Link(format!("this SendGrid key can't manage API keys: it lacks the {missing} scope")));
            }
        }
        Vendor::Twilio { account_sid } => {
            send(d, vendor, step, "GET", &format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Keys.json?PageSize=1"), &[("authorization", &twilio_auth(account_sid, credential))], None, false)?;
        }
        Vendor::Okta { domain, app_id } => {
            let auth = Value::new(format!("SSWS {}", credential.expose()));
            send(d, vendor, step, "GET", &format!("https://{domain}/api/v1/apps/{app_id}/credentials/secrets"), &[("authorization", &auth)], None, false)?;
        }
        Vendor::Entra { object_id, .. } => {
            let token = token(d, vendor, credential)?;
            send(d, vendor, step, "GET", &format!("https://graph.microsoft.com/v1.0/applications/{object_id}?$select=id"), &[("authorization", &bearer(&token))], None, false)?;
        }
        Vendor::Auth0 { domain, app_client_id, .. } => {
            let token = token(d, vendor, credential)?;
            send(d, vendor, step, "GET", &format!("https://{domain}/api/v2/clients/{app_client_id}?fields=client_id"), &[("authorization", &bearer(&token))], None, false)?;
        }
        Vendor::Gitlab { .. } => {
            // Listing the access tokens takes the role that makes them.
            send(d, vendor, step, "GET", &format!("{}?per_page=1", gitlab_tokens(vendor)), &[("private-token", credential)], None, false)?;
        }
        Vendor::Openai { project_id } => {
            send(d, vendor, step, "GET", &format!("{OPENAI_PROJECTS}/{project_id}/service_accounts?limit=1"), &[("authorization", &bearer(credential))], None, false)?;
        }
        Vendor::Datadog { site, key, .. } => {
            let (api, app) = datadog_auth(credential)?;
            let path = match key {
                DatadogKey::Api => "api_keys",
                DatadogKey::Application => "current_user/application_keys",
            };
            send(d, vendor, step, "GET", &format!("https://api.{site}/api/v2/{path}?page%5Bsize%5D=1"), &[("dd-api-key", &api), ("dd-application-key", &app)], None, false)?;
        }
        Vendor::Cloudflare { .. } => {
            // The template, read: what every rotation copies.
            cloudflare_template(d, vendor, credential, step)?;
        }
        Vendor::Databricks { host, .. } => {
            send(d, vendor, step, "GET", &format!("https://{host}/api/2.0/token/list"), &[("authorization", &bearer(credential))], None, false)?;
        }
        Vendor::Confluent { owner, .. } => {
            send(d, vendor, step, "GET", &format!("{CONFLUENT_KEYS}?spec.owner={owner}&page_size=1"), &[("authorization", &confluent_auth(credential)?)], None, false)?;
        }
        Vendor::Sonarqube { host, .. } => {
            // The credential's own user's tokens: what generating and revoking act on.
            send(d, vendor, step, "GET", &format!("https://{host}/api/user_tokens/search"), &[("authorization", &sonar_auth(credential))], None, false)?;
        }
        Vendor::Jenkins { user, .. } => {
            jenkins_whoami(d, vendor, &jenkins_auth(user, credential), step)?;
        }
        Vendor::Salesforce { app_id, .. } => {
            let auth = bearer(&token(d, vendor, credential)?);
            // The consumer's current key, and its staged sets: what rotating reads and changes.
            if salesforce_key(d, vendor, &auth, step)? == salesforce_pair(credential)?.0 {
                return Err(Error::Link(format!("salesforce app {app_id} is the app roll signs in as: rotating it would end roll's own credential (register another external client app's)")));
            }
            salesforce_staged(d, vendor, &auth, step)?;
        }
        Vendor::Prismacloud { .. } => {
            // Signing in, and the access keys (a System Admin sees every one): what rotating makes
            // and deletes.
            let auth = prisma_login(d, vendor, credential, step)?;
            send(d, vendor, step, "GET", &format!("{}/access_keys", prisma_api(vendor)), &[("x-redlock-auth", &auth)], None, false)?;
        }
        Vendor::Paddle { api_key_id, .. } => {
            // The key's own rotations: a read that needs no permission, made with the key itself
            // (Paddle refuses another key's), which activates nothing.
            send(d, vendor, step, "GET", &format!("{}/rotations", paddle_url(credential, api_key_id)?), &[("authorization", &bearer(credential))], None, false)?;
        }
        Vendor::Cognito { .. } => return Err(Error::Link("cognito is checked as the project's AWS role (Secrets::add_saas_rotator)".into())),
    }
    Ok(())
}

/// Prisma Cloud's API on the registration's host.
fn prisma_api(vendor: &Vendor) -> String {
    let Vendor::Prismacloud { api, .. } = vendor else { unreachable!("only Prisma Cloud has access keys there") };
    format!("https://{api}")
}

/// A Prisma Cloud session (`x-redlock-auth`) signed in with the access key `ID:SECRET`.
fn prisma_login(d: &dyn Deliver, vendor: &Vendor, pair: &Value, step: &str) -> Result<Value> {
    let Vendor::Prismacloud { prisma_id, .. } = vendor else { unreachable!("only Prisma Cloud signs in there") };
    #[derive(Deserialize)]
    struct A {
        token: Value,
    }
    let (id, secret) = match pair.expose().split_once(':') {
        Some((id, secret)) if !id.is_empty() && !secret.is_empty() => (id, secret),
        _ => return Err(Error::Link("a prismacloud credential is an access key as ACCESS_KEY_ID:SECRET".into())),
    };
    let mut body = json!({ "username": id, "password": secret });
    if let Some(p) = prisma_id {
        body["prismaId"] = json!(p);
    }
    let answer = send(d, vendor, step, "POST", &format!("{}/login", prisma_api(vendor)), &[], Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
    let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
    if a.token.expose().is_empty() {
        return Err(Error::Link(format!("prismacloud answered no session {step}")));
    }
    Ok(a.token)
}

/// A Paddle key's own URL (`https://{api}/api-keys/{id}`), its host from the key: the key must be
/// the registration's.
fn paddle_url(key: &Value, api_key_id: &str) -> Result<String> {
    match paddle_key(key.expose()) {
        Some((host, id)) if id == api_key_id => Ok(format!("https://{host}/api-keys/{id}")),
        _ => Err(Error::Link(format!("a paddle credential is the rotatable API key {api_key_id} itself"))),
    }
}

/// A new secret of the registration's Paddle key, made with the current one: the secret, the
/// rotation's id, and when the new secret ends (with `expires_days`). The old secret keeps working
/// until the new one is first used, then `grace_seconds` more.
fn paddle_rotate(d: &dyn Deliver, vendor: &Vendor, key: &Value, grace_seconds: u64) -> Result<(Value, String, Option<i64>)> {
    let Vendor::Paddle { api_key_id, expires_days } = vendor else { unreachable!("only Paddle rotates itself") };
    #[derive(Deserialize)]
    struct Rotation {
        id: String,
        new_key: Value,
    }
    #[derive(Deserialize)]
    struct A {
        data: Rotation,
    }
    let step = "rotating the key";
    let mut body = json!({ "grace_period_seconds": grace_seconds });
    let day = expires_days.map(in_days);
    if let Some(day) = day {
        body["new_key_expires_at"] = json!(format!("{:04}-{:02}-{:02}T00:00:00Z", day.year(), u8::from(day.month()), day.day()));
    }
    let answer = send(d, vendor, step, "POST", &format!("{}/rotations", paddle_url(key, api_key_id)?), &[("authorization", &bearer(key))], Some((JSON_TYPE, &Value::new(body.to_string()))), false)?;
    let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
    // The same key with a new secret: anything else isn't one roll can keep.
    if a.data.new_key.expose() == key.expose() || paddle_key(a.data.new_key.expose()).is_none_or(|(_, id)| id != *api_key_id) {
        return Err(Error::Link(format!("paddle answered a key roll can't use {step}")));
    }
    let rotation = key_id(vendor, a.data.id)?;
    Ok((a.data.new_key, rotation, day.map(|day| day.midnight().assume_utc().unix_timestamp() * 1000)))
}

/// That the new secret works: its rotation read with it. Paddle takes this first use as the new
/// secret's activation, which starts the old one's grace.
fn paddle_check(d: &dyn Deliver, vendor: &Vendor, new: &Value, rotation: &str) -> Result<()> {
    let Vendor::Paddle { api_key_id, .. } = vendor else { unreachable!("only Paddle rotates itself") };
    send(d, vendor, "verifying the new key", "GET", &format!("{}/rotations/{rotation}", paddle_url(new, api_key_id)?), &[("authorization", &bearer(new))], None, false)?;
    Ok(())
}

/// A Salesforce credential's consumer key and secret, from `KEY:SECRET`.
fn salesforce_pair(credential: &Value) -> Result<(&str, &str)> {
    match credential.expose().split_once(':') {
        Some((k, s)) if consumer_key(k) && !s.is_empty() => Ok((k, s)),
        _ => Err(Error::Link("a salesforce credential is an external client app's consumer key and secret as KEY:SECRET".into())),
    }
}

/// The registration's OAuth consumer in Salesforce's Connect REST API.
fn salesforce_consumer(vendor: &Vendor) -> String {
    let Vendor::Salesforce { domain, app_id, consumer_id } = vendor else { unreachable!("only Salesforce has consumers") };
    format!("https://{domain}/services/data/{SALESFORCE_API}/apps/oauth/credentials/{app_id}/{consumer_id}")
}

/// A staged consumer key and secret, as Salesforce answers one (`state` is `active` until it's
/// promoted, `rotated` after).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Staged {
    id: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    secret: Option<Value>,
    #[serde(default)]
    expiration_date: Option<String>,
}

/// The consumer's staged sets.
fn salesforce_staged(d: &dyn Deliver, vendor: &Vendor, auth: &Value, step: &str) -> Result<Vec<Staged>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct A {
        #[serde(default)]
        staged_credentials: Vec<Staged>,
    }
    let answer = send(d, vendor, step, "GET", &format!("{}/staged", salesforce_consumer(vendor)), &[("authorization", auth)], None, false)?;
    Ok(parse::<A>(vendor, step, &answer.unwrap_or_default())?.staged_credentials)
}

/// A new staged set: answered as itself or in a `stagedCredentials` list.
fn salesforce_stage(d: &dyn Deliver, vendor: &Vendor, auth: &Value, step: &str) -> Result<Staged> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum A {
        List {
            #[serde(rename = "stagedCredentials")]
            staged_credentials: Vec<Staged>,
        },
        One(Staged),
    }
    let answer = send(d, vendor, step, "POST", &format!("{}/staged", salesforce_consumer(vendor)), &[("authorization", auth)], None, false)?;
    let staged = match parse(vendor, step, &answer.unwrap_or_default())? {
        A::List { staged_credentials } => staged_credentials.into_iter().find(|s| s.state != "rotated"),
        A::One(s) => Some(s),
    };
    staged.ok_or_else(|| Error::Link(format!("salesforce answered something roll didn't expect {step}")))
}

/// Promote a staged set: it becomes the consumer's credential, and the one before it ends.
fn salesforce_promote(d: &dyn Deliver, vendor: &Vendor, auth: &Value, id: &str, step: &str) -> Result<()> {
    let body = Value::new(json!({ "command": "rotate" }).to_string());
    send(d, vendor, step, "PATCH", &format!("{}/staged/{id}", salesforce_consumer(vendor)), &[("authorization", auth)], Some((JSON_TYPE, &body)), false)?;
    Ok(())
}

/// The consumer's current key (its client id), from the app's consumers.
fn salesforce_key(d: &dyn Deliver, vendor: &Vendor, auth: &Value, step: &str) -> Result<String> {
    let Vendor::Salesforce { domain, app_id, consumer_id } = vendor else { unreachable!("only Salesforce has consumers") };
    #[derive(Deserialize)]
    struct Consumer {
        id: String,
        key: String,
    }
    #[derive(Deserialize)]
    struct A {
        #[serde(default)]
        consumers: Vec<Consumer>,
    }
    let answer = send(d, vendor, step, "GET", &format!("https://{domain}/services/data/{SALESFORCE_API}/apps/oauth/credentials/{app_id}"), &[("authorization", auth)], None, false)?;
    let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
    a.consumers.into_iter().find(|c| same_sf_id(&c.id, consumer_id)).map(|c| c.key).ok_or_else(|| Error::Link(format!("salesforce has no consumer {consumer_id} on app {app_id} {step}")))
}

const CONFLUENT_KEYS: &str = "https://api.confluent.cloud/iam/v2/api-keys";

/// SonarQube's basic auth: the token as the login, no password (every Server version and Cloud).
fn sonar_auth(credential: &Value) -> Value {
    use base64::Engine;
    Value::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:", credential.expose()))))
}

/// Jenkins' basic auth: `user` and one of their API tokens.
fn jenkins_auth(user: &str, token: &Value) -> Value {
    use base64::Engine;
    Value::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{}", token.expose()))))
}

/// `user`'s API token actions on the controller `host`.
fn jenkins_tokens(host: &str, user: &str) -> String {
    format!("https://{host}/user/{}/descriptorByName/jenkins.security.ApiTokenProperty", user.replace('@', "%40"))
}

/// That `auth` signs in as the registration's user: Jenkins answers `whoami` for anyone, anonymous
/// included, so the name is what counts.
fn jenkins_whoami(d: &dyn Deliver, vendor: &Vendor, auth: &Value, step: &str) -> Result<()> {
    let Vendor::Jenkins { host, user } = vendor else { unreachable!("only Jenkins has whoami") };
    #[derive(Deserialize)]
    struct A {
        name: String,
        #[serde(default)]
        anonymous: bool,
    }
    let answer = send(d, vendor, step, "GET", &format!("https://{host}/whoami/api/json"), &[("authorization", auth)], None, false)?;
    let a: A = parse(vendor, step, &answer.unwrap_or_default())?;
    if a.anonymous || !a.name.eq_ignore_ascii_case(user) {
        return Err(Error::Link(format!("jenkins didn't sign this token in as {user} {step}")));
    }
    Ok(())
}

/// Jenkins' CSRF crumb for a POST, as `(header, value)`; none where the controller issues none
/// (404). Requests signed with an API token take it whether or not they need it.
fn jenkins_crumb(d: &dyn Deliver, vendor: &Vendor, auth: &Value, step: &str) -> Result<Option<(String, Value)>> {
    let Vendor::Jenkins { host, .. } = vendor else { unreachable!("only Jenkins has crumbs") };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct A {
        crumb: Value,
        crumb_request_field: String,
    }
    let Some(answer) = send(d, vendor, step, "GET", &format!("https://{host}/crumbIssuer/api/json"), &[("authorization", auth)], None, true)? else { return Ok(None) };
    let a: A = parse(vendor, step, &answer)?;
    let field_ok = !a.crumb_request_field.is_empty() && a.crumb_request_field.len() <= 64 && a.crumb_request_field.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let crumb_ok = !a.crumb.expose().is_empty() && a.crumb.expose().len() <= 256 && a.crumb.expose().chars().all(|c| c.is_ascii_graphic());
    if !field_ok || !crumb_ok {
        return Err(Error::Link(format!("jenkins answered a crumb roll can't send {step}")));
    }
    Ok(Some((a.crumb_request_field.to_ascii_lowercase(), a.crumb)))
}

/// A Cloudflare registration's tokens: the user's, or the account's.
fn cloudflare_tokens(vendor: &Vendor) -> String {
    match vendor {
        Vendor::Cloudflare { account_id: Some(a), .. } => format!("https://api.cloudflare.com/client/v4/accounts/{a}/tokens"),
        Vendor::Cloudflare { .. } => "https://api.cloudflare.com/client/v4/user/tokens".into(),
        _ => unreachable!("only Cloudflare has tokens there"),
    }
}

/// A new token's body from the template's: its policies (each permission group by id) and its
/// conditions, nothing else (not its name, status or expiry).
fn cloudflare_template(d: &dyn Deliver, vendor: &Vendor, credential: &Value, step: &str) -> Result<Json> {
    let Vendor::Cloudflare { template, .. } = vendor else { unreachable!("only Cloudflare has templates") };
    let answer = send(d, vendor, step, "GET", &format!("{}/{template}", cloudflare_tokens(vendor)), &[("authorization", &bearer(credential))], None, false)?;
    let t: Json = parse(vendor, step, &answer.unwrap_or_default())?;
    let unexpected = || Error::Link(format!("cloudflare answered something roll didn't expect {step}"));
    let policies = t["result"]["policies"].as_array().filter(|p| !p.is_empty()).ok_or_else(unexpected)?;
    let policies = policies
        .iter()
        .map(|p| {
            let groups = p["permission_groups"].as_array().ok_or_else(unexpected)?.iter().map(|g| g["id"].as_str().map(|id| json!({ "id": id })).ok_or_else(unexpected)).collect::<Result<Vec<_>>>()?;
            Ok(json!({ "effect": p["effect"], "resources": p["resources"], "permission_groups": groups }))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut body = json!({ "policies": policies });
    if let Some(c) = t["result"].get("condition").filter(|c| !c.is_null()) {
        body["condition"] = c.clone();
    }
    Ok(body)
}

/// Basic auth for Confluent Cloud from `KEY:SECRET`.
fn confluent_auth(credential: &Value) -> Result<Value> {
    use base64::Engine;
    match credential.expose().split_once(':') {
        Some((k, s)) if !k.is_empty() && !s.is_empty() => Ok(Value::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(credential.expose())))),
        _ => Err(Error::Link("a confluent credential is a Cloud API key as KEY:SECRET".into())),
    }
}

const OPENAI_PROJECTS: &str = "https://api.openai.com/v1/organization/projects";

/// A GitLab registration's access tokens: `https://{host}/api/v4/{projects|groups}/{id}/access_tokens`,
/// a path's slashes encoded as GitLab asks.
fn gitlab_tokens(vendor: &Vendor) -> String {
    let Vendor::Gitlab { host, project, group, .. } = vendor else { unreachable!("only GitLab has access tokens") };
    let (kind, id) = match (project, group) {
        (Some(p), _) => ("projects", p),
        (None, Some(g)) => ("groups", g),
        (None, None) => unreachable!("checked: one of them"),
    };
    format!("https://{host}/api/v4/{kind}/{}/access_tokens", id.replace('/', "%2F"))
}

/// The date `days` from now (UTC), as GitLab's `expires_at` takes it.
fn in_days(days: u16) -> time::Date {
    (time::OffsetDateTime::now_utc() + time::Duration::days(i64::from(days))).date()
}

fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

/// A UTC time as Microsoft Graph writes it (`2028-11-23T10:24:31.123Z`), as unix ms; `None` for
/// anything else.
fn utc_ms(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z').unwrap_or(s);
    let (date, clock) = s.split_once('T')?;
    let clock = clock.split('.').next()?;
    let num = |p: &str| p.parse::<u16>().ok();
    let d: Vec<u16> = date.split('-').map(num).collect::<Option<_>>()?;
    let t: Vec<u16> = clock.split(':').map(num).collect::<Option<_>>()?;
    let ([y, m, day], [h, min, sec]) = (d.as_slice(), t.as_slice()) else { return None };
    let date = time::Date::from_calendar_date(i32::from(*y), time::Month::try_from(u8::try_from(*m).ok()?).ok()?, u8::try_from(*day).ok()?).ok()?;
    let at = date.with_hms(u8::try_from(*h).ok()?, u8::try_from(*min).ok()?, u8::try_from(*sec).ok()?).ok()?;
    Some(at.assume_utc().unix_timestamp() * 1000)
}

/// Datadog's two headers' values from `<API key>:<application key>`.
fn datadog_auth(credential: &Value) -> Result<(Value, Value)> {
    match credential.expose().split_once(':') {
        Some((api, app)) if !api.is_empty() && !app.is_empty() && !app.contains(':') => Ok((Value::new(api), Value::new(app))),
        _ => Err(Error::Link("a datadog credential is <API key>:<application key>".into())),
    }
}

/// Basic auth for Twilio: the account and its Auth Token, or a main API key given as `SK…:secret`.
fn twilio_auth(account_sid: &str, credential: &Value) -> Value {
    use base64::Engine;
    let pair = match credential.expose().split_once(':') {
        Some((key, _)) if key.starts_with("SK") => Value::new(credential.expose()),
        _ => Value::new(format!("{account_sid}:{}", credential.expose())),
    };
    Value::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair.expose())))
}

impl Secrets {
    pub fn saas_rotators(&self, project: &str, caller: &Caller) -> Result<Vec<SaasRotator>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        // (id, name, vendor, target, credential_expires_at, created_at, created_by, retire_original)
        type Row = (String, String, String, String, Option<i64>, i64, String, i64);
        let rows: Vec<Row> = self.db.read(|c| {
            Ok::<_, Error>(c.query("SELECT id, name, vendor, target, credential_expires_at, created_at, created_by, retire_original FROM saas_rotators WHERE project_id = ? ORDER BY name", [project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
            })?)
        })?;
        rows.into_iter()
            .map(|(id, name, vendor, target, credential_expires_at, created_at, created_by, retire)| {
                let vendor = Vendor::parse(&vendor, serde_json::from_str(&target).unwrap_or(Json::Null))?;
                Ok(SaasRotator { id, name, vendor, credential_expires_at, created_at, created_by, retire_original: retire != 0 })
            })
            .collect()
    }

    /// Register a vendor credential roll issues and revokes keys with. The answer never holds it.
    pub fn add_saas_rotator(&self, project: &str, n: NewSaasRotator, caller: &Caller) -> Result<SaasRotator> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if self.deliver.is_none() {
            return Err(Error::BadRequest("SaaS rotators aren't on this server".into()));
        }
        check_name(&n.name)?;
        let vendor = Vendor::parse(&n.vendor, n.target)?.checked()?;
        let credential = match (vendor.cognito(), &n.credential) {
            (Some(_), None) if n.credential_expires_at.is_none() => "",
            (Some(_), _) => return Err(Error::BadRequest(format!("{} acts as the project's AWS role aws_role: no credential (nor its end)", vendor.name()))),
            (None, Some(c)) => check_credential(&vendor, c)?,
            (None, None) => return Err(Error::BadRequest(format!("credential is the {} credential roll issues keys with", vendor.name()))),
        };
        if n.retire_original && vendor.cognito().is_none() {
            return Err(Error::BadRequest(format!("retire_original is cognito's: {} keeps no secret roll didn't make", vendor.name())));
        }
        let now = self.db.now_ms()?;
        check_expiry(n.credential_expires_at, now)?;
        let dek = self.project(project)?;
        // Asked of the vendor before anything is kept (outside any transaction).
        let deliver = self.deliver.clone().ok_or_else(|| Error::BadRequest("SaaS rotators aren't on this server".into()))?;
        let id = names::new_id("sas", 16);
        match vendor.cognito() {
            // The role, as its maker may use it now, lists the client's secrets with the session
            // every rotation will take.
            Some(client) => {
                self.provider_for(crate::aws::KIND, client.role)?;
                let aws = self.aws().ok_or_else(|| Error::BadRequest("AWS roles aren't on this server".into()))?;
                client.session(&aws, &self.db, project, &id).and_then(|s| client.list(deliver.as_ref(), &s)).map_err(|e| Error::BadRequest(format!("roll couldn't list the app client's secrets: {e}")))?;
            }
            None => probe(deliver.as_ref(), &vendor, &Value::new(credential)).map_err(|e| Error::BadRequest(format!("roll couldn't use this credential: {e}")))?,
        }
        let target = vendor.target().to_string();
        let sealed = dek.seal(&aad(project, &id, vendor.name(), &target), &Value::new(credential));
        let r = SaasRotator { id: id.clone(), name: n.name, vendor, credential_expires_at: n.credential_expires_at, created_at: now, created_by: caller.made_by().to_string(), retire_original: n.retire_original };
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM saas_rotators WHERE project_id = ? AND name = ?", [project, &r.name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("a SaaS rotator named {} exists", r.name)));
            }
            c.execute(
                "INSERT INTO saas_rotators (id, project_id, name, vendor, target, credential, credential_expires_at, created_at, created_by, retire_original) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, r.name, r.vendor.name(), target, sealed, r.credential_expires_at, now, r.created_by, i64::from(r.retire_original)],
            )?;
            let retire = if r.retire_original { "; retire_original: a rotation that finds the client's slots full deletes the secret that isn't roll's" } else { "" };
            audit::record(c, self.keys()?, project, caller, "saas.add", None, None, &[], &format!("added SaaS rotator {} ({}, {}){retire}", r.name, r.vendor.name(), r.vendor.label()), now)
        })?;
        Ok(r)
    }

    fn saas_rotator(&self, project: &str, id: &str) -> Result<SaasRotator> {
        type Row = (String, String, String, Option<i64>, i64, String, i64);
        let row: Option<Row> = self.db.read(|c| {
            Ok::<_, Error>(
                c.query_row("SELECT name, vendor, target, credential_expires_at, created_at, created_by, retire_original FROM saas_rotators WHERE id = ? AND project_id = ?", [id, project], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
                })
                .optional()?,
            )
        })?;
        let (name, vendor, target, credential_expires_at, created_at, created_by, retire) = row.ok_or_else(|| Error::NotFound(format!("no SaaS rotator {id}")))?;
        let vendor = Vendor::parse(&vendor, serde_json::from_str(&target).unwrap_or(Json::Null))?;
        Ok(SaasRotator { id: id.to_string(), name, vendor, credential_expires_at, created_at, created_by, retire_original: retire != 0 })
    }

    /// Change a registration in place: its name, when its credential ends, or the credential
    /// itself, checked with the vendor first (outside the write) as registering checks one. Links
    /// keep working: every issue and revocation from then on, retired keys' included, uses the new
    /// credential. A new credential also makes the caller the registration's maker (its links act at
    /// the caller's rights now); a name or expiry change keeps the maker. A credential the vendor
    /// refuses changes nothing.
    pub fn update_saas_rotator(&self, project: &str, id: &str, ch: SaasRotatorChange, caller: &Caller) -> Result<SaasRotator> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let deliver = self.deliver.clone().ok_or_else(|| Error::BadRequest("SaaS rotators aren't on this server".into()))?;
        let dek = self.project(project)?;
        let r = self.saas_rotator(project, id)?;
        if let Some(n) = &ch.name {
            check_name(n)?;
        }
        let now = self.db.now_ms()?;
        if let Some(at) = ch.credential_expires_at {
            check_expiry(at, now)?;
        }
        let target = r.vendor.target().to_string();
        if (ch.credential.is_some() || ch.credential_expires_at.is_some()) && r.vendor.cognito().is_some() {
            return Err(Error::BadRequest(format!("{} acts as the project's AWS role: it has no credential to replace (another role is another registration)", r.vendor.name())));
        }
        // The opt-in deletes a secret roll didn't make: only the one whose links act (the maker,
        // while they may manage the project, as every rotation checks) turns it on.
        if let Some(on) = ch.retire_original {
            if r.vendor.cognito().is_none() {
                return Err(Error::BadRequest(format!("retire_original is cognito's: {} keeps no secret roll didn't make", r.vendor.name())));
            }
            if on && caller.made_by() != r.created_by {
                return Err(Error::Forbidden(format!("only {}, who registered {}, turns on retire_original (another admin registers the client again)", r.created_by, r.name)));
            }
        }
        let replacer = ch.credential.as_ref().map(|_| self.replacer(caller)).transpose()?;
        let sealed = match &ch.credential {
            Some(credential) => {
                let credential = check_credential(&r.vendor, credential)?;
                probe(deliver.as_ref(), &r.vendor, &Value::new(credential)).map_err(|e| Error::BadRequest(format!("roll couldn't use this credential: {e}")))?;
                Some(dek.seal(&aad(project, id, r.vendor.name(), &target), &Value::new(credential)))
            }
            None => None,
        };
        // A new credential's end isn't the old one's.
        let expires_at = ch.credential_expires_at.or(sealed.as_ref().map(|_| None));
        let mut changed: Vec<&str> = vec![];
        self.db.write(|c| {
            changed.clear();
            // Sealed for this vendor and target: the row must still be the one checked.
            let row: Option<(String, String, String, String)> = c.query_row("SELECT name, vendor, target, created_by FROM saas_rotators WHERE id = ? AND project_id = ?", [id, project], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?))).optional()?;
            let (name, vendor, now_target, maker) = row.ok_or_else(|| Error::NotFound(format!("no SaaS rotator {id}")))?;
            if vendor != r.vendor.name() || now_target != target || (ch.retire_original == Some(true) && maker != r.created_by) {
                return Err(Error::Conflict("changed", format!("SaaS rotator {name} changed meanwhile: try again")));
            }
            if let Some(n) = ch.name.as_ref().filter(|n| **n != name) {
                if c.query_row("SELECT 1 FROM saas_rotators WHERE project_id = ? AND name = ?", [project, n.as_str()], |_| Ok(())).optional()?.is_some() {
                    return Err(Error::Conflict("exists", format!("a SaaS rotator named {n} exists")));
                }
                c.execute("UPDATE saas_rotators SET name = ? WHERE id = ?", [n.as_str(), id])?;
                changed.push("name");
            }
            let mut moved = String::new();
            if let (Some(sealed), Some(by)) = (&sealed, &replacer) {
                moved = replace_registration_credential(c, Registration::Saas, id, sealed, by)?;
                changed.push("credential");
            }
            if let Some(at) = expires_at
                && at != r.credential_expires_at
            {
                c.execute("UPDATE saas_rotators SET credential_expires_at = ? WHERE id = ?", params![at, id])?;
                changed.push("credential expiry");
            }
            if let Some(on) = ch.retire_original.filter(|on| *on != r.retire_original) {
                c.execute("UPDATE saas_rotators SET retire_original = ? WHERE id = ?", params![i64::from(on), id])?;
                changed.push(if on { "retire_original (on: a rotation that finds the client's slots full deletes the secret that isn't roll's)" } else { "retire_original (off)" });
            }
            if !changed.is_empty() {
                audit::record(c, self.keys()?, project, caller, "saas.update", None, None, &[], &format!("changed SaaS rotator {name}'s {} ({}, {}){moved}", changed.join(", "), r.vendor.name(), r.vendor.label()), now)?;
            }
            Ok(())
        })?;
        self.saas_rotator(project, id)
    }

    /// Delete a SaaS rotator no key links to and no retired key waits on.
    pub fn delete_saas_rotator(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM saas_rotators WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no SaaS rotator {id}")))?;
            crate::rotators::in_use(c, project, KIND, id, &name)?;
            c.execute("DELETE FROM saas_rotators WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "saas.delete", None, None, &[], &format!("deleted SaaS rotator {name}"), now)
        })
    }

    /// The project's SaaS rotators whose registered credential ends before `before` (unix ms), as
    /// (name, vendor, when): health's `expiring` and `expired`.
    pub(crate) fn saas_credentials_ending(&self, project: &str, before: i64) -> Result<Vec<(String, String, i64)>> {
        self.db.read(|c| {
            Ok(c.query(
                "SELECT name, vendor, credential_expires_at FROM saas_rotators WHERE project_id = ? AND credential_expires_at IS NOT NULL AND credential_expires_at < ? ORDER BY credential_expires_at, name",
                params![project, before],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
    }

    /// The project's SaaS rotators, as link targets' (ref, name).
    pub(crate) fn saas_refs(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.db.read(|c| Ok(c.query("SELECT id, name FROM saas_rotators WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?)))?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// docs/secrets.md's SaaS rotator table names every vendor, and only those: the Terraform
    /// provider's vendor list is checked against it (`TestSaasVendorsAreRolls`).
    #[test]
    fn the_vendor_table_is_every_vendor() {
        // serde names every variant when it meets an unknown one.
        let e = serde_json::from_value::<Vendor>(json!({ "vendor": "-", "target": {} })).unwrap_err().to_string();
        let mut ours: Vec<&str> = e.split_once("expected one of").expect("serde lists the variants").1.split('`').skip(1).step_by(2).collect();
        let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/secrets.md")).unwrap();
        let rows = doc.lines().skip_while(|l| !l.starts_with("| `vendor` | `target` |")).skip(2).take_while(|l| l.starts_with("| `"));
        let mut documented: Vec<&str> = rows.filter_map(|l| l.split('`').nth(1)).collect();
        ours.sort_unstable();
        documented.sort_unstable();
        assert!(!ours.is_empty());
        assert_eq!(ours, documented);
    }

    /// A vendor that answers each request from a script, and keeps what it was sent.
    struct Script(Mutex<Vec<(u16, &'static str)>>, Mutex<Vec<String>>);

    impl Deliver for Script {
        fn check(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn post(&self, _: &str, _: &str, _: &Value, _: &Json) -> Result<()> {
            Ok(())
        }
        fn request(&self, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, _: usize) -> Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
            let auth = headers.iter().find(|(h, _)| *h == "authorization").map(|(_, v)| v.expose().to_string()).unwrap_or_default();
            self.1.lock().unwrap().push(format!("{method} {url} [{auth}] {}", body.map(|(_, b)| b.expose().to_string()).unwrap_or_default()));
            let (status, answer) = self.0.lock().unwrap().remove(0);
            Ok((status, answer.as_bytes().to_vec().into()))
        }
    }

    fn run(answers: Vec<(u16, &'static str)>, f: impl FnOnce(&Script)) -> Vec<String> {
        let s = Script(Mutex::new(answers), Mutex::default());
        f(&s);
        assert!(s.0.lock().unwrap().is_empty(), "every answer used");
        s.1.into_inner().unwrap()
    }

    /// The vendors that sign in first or revoke in two steps, request by request.
    #[test]
    fn okta_entra_and_auth0_requests() {
        let cred = Value::new("c&s=1");
        let okta = Vendor::Okta { domain: "acme.okta.com".into(), app_id: "0oa1".into() };
        let sent = run(vec![(201, r#"{"id":"ocs2","client_secret":"okta-secret","status":"ACTIVE"}"#), (400, "{}"), (204, "")], |d| {
            let i = issue(d, &okta, &cred, "roll secrets production OKTA").unwrap();
            assert_eq!((i.parts["secret"].expose(), i.parts["id"].expose()), ("okta-secret", "ocs2"));
            // Deactivating failed (already inactive), the delete worked: revoked.
            revoke(d, &okta, &cred, &i.handle).unwrap();
        });
        assert_eq!(sent, [
            "POST https://acme.okta.com/api/v1/apps/0oa1/credentials/secrets [SSWS c&s=1] {}",
            "POST https://acme.okta.com/api/v1/apps/0oa1/credentials/secrets/ocs2/lifecycle/deactivate [SSWS c&s=1] ",
            "DELETE https://acme.okta.com/api/v1/apps/0oa1/credentials/secrets/ocs2 [SSWS c&s=1] ",
        ]);

        let guid = "11111111-2222-3333-4444-555555555555";
        let entra = Vendor::Entra { tenant: "contoso.onmicrosoft.com".into(), client_id: guid.into(), object_id: guid.into() };
        let token = (200, r#"{"access_token":"tok","token_type":"Bearer","expires_in":3599}"#);
        let sent = run(vec![token, (200, r#"{"keyId":"k-1","secretText":"entra-secret","endDateTime":"2028-11-23T10:24:31.1234567Z"}"#), token, (404, "{}")], |d| {
            let i = issue(d, &entra, &cred, "label").unwrap();
            assert_eq!((i.parts["secret"].expose(), i.parts["id"].expose()), ("entra-secret", "k-1"));
            // The end Microsoft gave the password: the key's expiry.
            assert_eq!(i.expires_at, Some(1_858_587_871_000));
            revoke(d, &entra, &cred, &i.handle).unwrap();
        });
        assert_eq!(sent[0], format!("POST https://login.microsoftonline.com/contoso.onmicrosoft.com/oauth2/v2.0/token [] client_id={guid}&client_secret=c%26s%3D1&scope=https%3A%2F%2Fgraph.microsoft.com%2F.default&grant_type=client_credentials"));
        assert_eq!(sent[1], format!(r#"POST https://graph.microsoft.com/v1.0/applications/{guid}/addPassword [Bearer tok] {{"passwordCredential":{{"displayName":"label"}}}}"#));
        assert_eq!(sent[3], format!(r#"POST https://graph.microsoft.com/v1.0/applications/{guid}/removePassword [Bearer tok] {{"keyId":"k-1"}}"#));

        let auth0 = Vendor::Auth0 { domain: "acme.us.auth0.com".into(), client_id: "mgmt".into(), app_client_id: "web".into() };
        let sent = run(vec![(200, r#"{"access_token":"tok"}"#), (200, r#"{"client_id":"web","client_secret":"auth0-secret"}"#)], |d| {
            let i = issue(d, &auth0, &cred, "label").unwrap();
            assert_eq!((i.parts["secret"].expose(), i.parts["id"].expose(), &i.handle), ("auth0-secret", "web", &json!({})));
            // Auth0 replaced the old secret itself: nothing is sent.
            revoke(d, &auth0, &cred, &i.handle).unwrap();
        });
        let body: Json = serde_json::from_str(sent[0].split("[] ").nth(1).unwrap()).unwrap();
        assert_eq!(body, json!({ "grant_type": "client_credentials", "client_id": "mgmt", "client_secret": "c&s=1", "audience": "https://acme.us.auth0.com/api/v2/" }));
        assert_eq!(sent[1], "POST https://acme.us.auth0.com/api/v2/clients/web/rotate-secret [Bearer tok] ");

        // Registering checks the credential read only: Okta's app secrets, Entra's application and
        // Auth0's client, each after signing in where the vendor needs it.
        let sent = run(vec![(200, "[]"), (200, r#"{"access_token":"tok"}"#), (200, r#"{"id":"x"}"#), (200, r#"{"access_token":"tok"}"#), (200, r#"{"client_id":"web"}"#)], |d| {
            probe(d, &okta, &cred).unwrap();
            probe(d, &entra, &cred).unwrap();
            probe(d, &auth0, &cred).unwrap();
        });
        assert_eq!(sent[0], "GET https://acme.okta.com/api/v1/apps/0oa1/credentials/secrets [SSWS c&s=1] ");
        assert_eq!(sent[2], format!("GET https://graph.microsoft.com/v1.0/applications/{guid}?$select=id [Bearer tok] "));
        assert_eq!(sent[4], "GET https://acme.us.auth0.com/api/v2/clients/web?fields=client_id [Bearer tok] ");

        // An error names the vendor and the status, never what it answered.
        let e = run(vec![(401, r#"{"errorSummary":"Invalid token c&s=1"}"#)], |d| {
            let e = issue(d, &okta, &cred, "x").unwrap_err().to_string();
            assert_eq!(e, "okta answered 401 issuing a key");
        });
        assert_eq!(e.len(), 1);
    }

    #[test]
    fn tenant_domains_are_hostnames() {
        for ok in ["acme.okta.com", "login.acme.example"] {
            assert!(hostname(ok), "{ok}");
        }
        for bad in ["localhost", "10.0.0.1", "acme.okta.com:8443", "acme.okta.com/x", "-a.com", "a..com", "a.com.", "user@acme.okta.com", "[::1]"] {
            assert!(!hostname(bad), "{bad}");
        }
    }
}

//! Amazon Cognito user pool app client secrets, the `cognito` vendor of saas.rs (docs/secrets.md,
//! "SaaS rotators"). Cognito keeps up to two secrets per app client
//! (https://docs.aws.amazon.com/cognito-user-identity-pools/latest/APIReference/API_AddUserPoolClientSecret.html):
//! each issue lists them, adds one Cognito generates, and the one it replaces is deleted when its
//! grace period ends (at once after a leak), as an IAM user's two access keys take turns (iam.rs).
//! A client with two secrets already is refused, never pruned: one of them may be in use.
//!
//! No credential is stored: roll signs in as one of the project's AWS roles (aws.rs), each time a
//! session of its own named `roll-cognito-<rotator id>` whose inline session policy allows only
//! the three client secret actions on the one pool. Requests go to Cognito's own regional host
//! (`cognito-idp.<region>.amazonaws.com`, never a URL a tenant chose) through rolld's guarded
//! client. Errors name the step, the status and AWS's error code, never what else it answered.

use crate::aws::{Aws, Session, role_account};
use crate::sinks::Deliver;
use crate::{Error, Result, Value};
use code_sql::Db;
use serde::Deserialize;
use serde_json::{Value as Json, json};

const SERVICE: &str = "cognito-idp";
const CONTENT_TYPE: &str = "application/x-amz-json-1.1";
/// The most of an answer read: two secrets' descriptors, or an error.
const ANSWER_MAX: usize = 16 * 1024;

/// A commercial AWS region (`eu-west-1`, `ap-southeast-2`): roll's roles are `arn:aws:` ones, so
/// China's and GovCloud's partitions are out.
pub(crate) fn region_ok(r: &str) -> bool {
    let parts: Vec<&str> = r.split('-').collect();
    r.len() <= 32
        && parts.len() == 3
        && parts[0].len() == 2
        && parts[0] != "cn"
        && parts[..2].iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        && (1..=2).contains(&parts[2].len())
        && parts[2].bytes().all(|b| b.is_ascii_digit())
}

/// A user pool's id in `region`: `<region>_` and letters and digits (Cognito's
/// `[\w-]+_[0-9a-zA-Z]+`, 55 at most).
pub(crate) fn pool_ok(pool: &str, region: &str) -> bool {
    pool.len() <= 55 && pool.strip_prefix(region).and_then(|r| r.strip_prefix('_')).is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// An app client's id (Cognito's `[\w+]+`, 128 at most; roll takes letters and digits).
pub(crate) fn client_ok(client: &str) -> bool {
    (1..=128).contains(&client.len()) && client.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The session name's label (`roll-cognito-<rotator id>`), which a trust policy's
/// `sts:RoleSessionName` condition can match as `roll-cognito-*`.
pub(crate) fn label(rotator: &str) -> String {
    format!("cognito-{rotator}")
}

/// The inline session policy of every session a rotator takes: the three client secret actions on
/// the one pool, in the role's own account. Nothing else the role may do reaches the session.
pub(crate) fn session_policy(region: &str, account: &str, pool: &str) -> String {
    json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Effect": "Allow",
            "Action": ["cognito-idp:ListUserPoolClientSecrets", "cognito-idp:AddUserPoolClientSecret", "cognito-idp:DeleteUserPoolClientSecret"],
            "Resource": format!("arn:aws:cognito-idp:{region}:{account}:userpool/{pool}"),
        }],
    })
    .to_string()
}

/// One app client of one pool, and the project role roll acts as for it.
pub(crate) struct Client<'a> {
    pub region: &'a str,
    pub pool: &'a str,
    pub client: &'a str,
    pub role: &'a str,
}

impl Client<'_> {
    /// A session of the role for rotator `rotator` of `project`, narrowed to this pool.
    pub(crate) fn session(&self, aws: &Aws, db: &Db, project: &str, rotator: &str) -> Result<Session> {
        aws.role_session(db, project, self.role, &label(rotator), |arn| {
            let account = role_account(arn).ok_or_else(|| Error::Internal(format!("AWS role {}'s ARN names no account", self.role)))?;
            Ok(session_policy(self.region, account, self.pool))
        })
    }

    /// One call of Cognito's JSON API as `s`: the 2xx answer, or (with `gone_ok`) `None` for
    /// `ResourceNotFoundException` (deleting what's gone already).
    fn call(&self, d: &dyn Deliver, s: &Session, action: &str, body: Json, step: &str, gone_ok: bool) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
        let host = format!("{SERVICE}.{}.amazonaws.com", self.region);
        let target = format!("AWSCognitoIdentityProviderService.{action}");
        let body = body.to_string();
        let token = s.session_token.expose();
        let extra = [("x-amz-security-token", token), ("x-amz-target", target.as_str())];
        let (auth, date) = crate::aws::sigv4(&host, self.region, SERVICE, CONTENT_TYPE, &extra, body.as_bytes(), s.access_key_id.expose(), s.secret_access_key.expose(), time::OffsetDateTime::now_utc());
        let (date, target, body) = (Value::new(date), Value::new(target), Value::new(body));
        let headers: [(&str, &Value); 4] = [("authorization", &auth), ("x-amz-date", &date), ("x-amz-security-token", &s.session_token), ("x-amz-target", &target)];
        let (status, answer) = d.request("POST", &format!("https://{host}/"), &headers, Some((CONTENT_TYPE, &body)), ANSWER_MAX).map_err(|e| Error::Link(format!("cognito {step}: {e}")))?;
        if (200..300).contains(&status) {
            return Ok(Some(answer));
        }
        let code = error_code(&answer);
        if gone_ok && code == "ResourceNotFoundException" {
            return Ok(None);
        }
        Err(Error::Link(format!("cognito answered {status} ({code}) {step}")))
    }

    fn ids(&self) -> Json {
        json!({ "UserPoolId": self.pool, "ClientId": self.client })
    }

    /// The client's secrets' ids (never their values: Cognito doesn't answer them).
    pub(crate) fn list(&self, d: &dyn Deliver, s: &Session) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Listed {
            #[serde(rename = "ClientSecrets", default)]
            secrets: Vec<Descriptor>,
        }
        let step = "listing the app client's secrets";
        let answer = self.call(d, s, "ListUserPoolClientSecrets", self.ids(), step, false)?.unwrap_or_default();
        let listed: Listed = serde_json::from_slice(&answer).map_err(|_| unexpected(step))?;
        Ok(listed.secrets.into_iter().filter_map(|d| d.id).collect())
    }

    /// A new secret Cognito generates: its id and value.
    pub(crate) fn add(&self, d: &dyn Deliver, s: &Session) -> Result<(String, Value)> {
        #[derive(Deserialize)]
        struct Added {
            #[serde(rename = "ClientSecretDescriptor")]
            secret: Descriptor,
        }
        let step = "adding a client secret";
        let answer = self.call(d, s, "AddUserPoolClientSecret", self.ids(), step, false)?.unwrap_or_default();
        let added: Added = serde_json::from_slice(&answer).map_err(|_| unexpected(step))?;
        match (added.secret.id, added.secret.value) {
            (Some(id), Some(value)) if secret_id_ok(&id) => Ok((id, value)),
            _ => Err(unexpected(step)),
        }
    }

    /// Delete secret `id` (one that's gone already is fine).
    pub(crate) fn delete(&self, d: &dyn Deliver, s: &Session, id: &str) -> Result<()> {
        let mut body = self.ids();
        body["ClientSecretId"] = json!(id);
        self.call(d, s, "DeleteUserPoolClientSecret", body, "deleting a client secret", true).map(|_| ())
    }
}

/// `ClientSecretDescriptorType`.
#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "ClientSecretId")]
    id: Option<String>,
    #[serde(rename = "ClientSecretValue")]
    value: Option<Value>,
}

/// A secret's id (`<client id>--<epoch>`), checked before it's kept as a handle.
fn secret_id_ok(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn unexpected(step: &str) -> Error {
    Error::Link(format!("cognito answered something roll didn't expect {step}"))
}

/// AWS's error code from a JSON error (`{"__type": "…#LimitExceededException", "message": …}`):
/// the name only, never the message.
fn error_code(answer: &[u8]) -> String {
    let v: Json = serde_json::from_slice(answer).unwrap_or_default();
    let t = v["__type"].as_str().unwrap_or_default();
    let code: String = t.rsplit('#').next().unwrap_or_default().chars().take(64).collect();
    if !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric()) { code } else { "no error code".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_pools_and_clients_are_checked() {
        for ok in ["eu-west-1", "us-east-1", "ap-southeast-2", "me-central-1"] {
            assert!(region_ok(ok), "{ok}");
        }
        for bad in ["", "eu-west", "cn-north-1", "us-gov-west-1", "EU-west-1", "eu-west-1.evil.com", "eu-west-123"] {
            assert!(!region_ok(bad), "{bad}");
        }
        assert!(pool_ok("eu-west-1_AbC123", "eu-west-1"));
        assert!(!pool_ok("us-east-1_AbC123", "eu-west-1"), "a pool lives in its region");
        assert!(!pool_ok("eu-west-1_", "eu-west-1") && !pool_ok("eu-west-1_a/b", "eu-west-1"));
        assert!(client_ok("1example23456789abcdefghij") && !client_ok("") && !client_ok("a b"));
        assert_eq!(error_code(br#"{"__type":"com.amazonaws#LimitExceededException","message":"x"}"#), "LimitExceededException");
        assert_eq!(error_code(b"<html>"), "no error code");
    }
}

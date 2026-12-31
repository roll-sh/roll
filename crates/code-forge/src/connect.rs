//! One way in for every host: a connection's kind, base URL and login become an
//! `Arc<dyn Forge>` ([`connect`]), and a webhook delivery goes to its host's `verify` and `parse`
//! ([`verify`], [`parse`], [`delivery_id`], [`delivery_repository`]).

use crate::event::{Event, Headers};
use crate::forge::{Features, Forge, HostKind, Login};
use crate::{ForgeError, Result};
use roll_crypto::sha2::Digest;
use std::sync::Arc;

impl HostKind {
    /// How people name it.
    pub fn display(self) -> &'static str {
        match self {
            HostKind::GitHub => "GitHub",
            HostKind::GitLab => "GitLab",
            HostKind::Bitbucket => "Bitbucket Cloud",
            HostKind::BitbucketDc => "Bitbucket Data Center",
            HostKind::Gitea => "Gitea",
            HostKind::Azure => "Azure DevOps",
            HostKind::Git => "the git remote",
        }
    }

    /// The public host's web address, where there is one: a connection's base URL when it
    /// names none. Gitea and Forgejo are always someone's own server, Azure DevOps's base names
    /// the organization, and a plain remote's base is the remote's.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            HostKind::GitHub => Some("https://github.com"),
            HostKind::GitLab => Some("https://gitlab.com"),
            HostKind::Bitbucket => Some("https://bitbucket.org"),
            // Azure DevOps's names the organization: `https://dev.azure.com/<organization>`.
            HostKind::Azure | HostKind::BitbucketDc | HostKind::Gitea | HostKind::Git => None,
        }
    }

    /// A connection names the host's grouping it's to (Bitbucket's workspace).
    pub fn needs_workspace(self) -> bool {
        matches!(self, HostKind::Bitbucket)
    }

    /// roll connects to it with an owner's token (GitHub goes through roll's GitHub App).
    pub fn takes_token(self) -> bool {
        !matches!(self, HostKind::GitHub)
    }
}

/// Whether [`connect`] can reach this kind of host in this build (GitHub goes through roll's
/// App instead).
pub fn available(kind: HostKind) -> bool {
    kind != HostKind::GitHub
}

/// What a connection to this kind of host can do, for listing hosts before anyone connects
/// (a connection's own [`Forge::features`] is the answer once there is one).
pub fn features(kind: HostKind) -> Features {
    match kind {
        HostKind::Git => Features::default(),
        HostKind::GitHub | HostKind::GitLab | HostKind::Gitea => Features { issues: true, changes: true, hooks: true, statuses: true, listing: true },
        // Bitbucket Cloud's issue tracker is gone, Data Center's issues are Jira's, and Azure
        // Boards' work items belong to a project.
        HostKind::Bitbucket | HostKind::BitbucketDc | HostKind::Azure => Features { issues: false, changes: true, hooks: true, statuses: true, listing: true },
    }
}

/// A connection to a host. `http` is the caller's guarded client (public addresses only, no
/// redirects): every request goes through it. `base` is the host's web address (the kind's
/// [`HostKind::default_base_url`] when the person gave none; Azure DevOps's names the
/// organization). What each host reads of the [`Login`]:
///
/// - GitLab: `scheme` `oauth` sends the token as a Bearer, anything else as `PRIVATE-TOKEN`.
/// - Bitbucket: `workspace` (required); `scheme` `api` or a `username` (the account's email)
///   makes it an API token, else an access token.
/// - Bitbucket Data Center: the token (a person's, a project's or a repository's, sent as a
///   Bearer); `username` is the person's, for git with a personal token.
/// - Gitea and Forgejo: the token.
/// - Azure DevOps: `scheme` `entra` sends a Microsoft Entra token as a Bearer, else a personal
///   access token.
/// - A git remote: the username (default `git`) and token as HTTP Basic, or nothing.
pub fn connect(kind: HostKind, http: reqwest::Client, base: &str, login: Option<Login>) -> Result<Arc<dyn Forge>> {
    let needs = |what: &str| ForgeError::Invalid(format!("{} needs {what}", kind.display()));
    let scheme = login.as_ref().and_then(|l| l.scheme.as_deref()).map(str::to_ascii_lowercase);
    match kind {
        HostKind::Git => Ok(Arc::new(crate::git::Remote::new(base, login)?)),
        HostKind::GitHub => Err(ForgeError::Invalid("GitHub connects through roll's GitHub App, not a token".into())),
        HostKind::GitLab => {
            let l = login.ok_or_else(|| needs("a token"))?;
            let token = if scheme.as_deref() == Some("oauth") { crate::gitlab::Token::OAuth(l.token) } else { crate::gitlab::Token::Access(l.token) };
            Ok(Arc::new(crate::gitlab::Client::new(http, base, token)?))
        }
        HostKind::Bitbucket => {
            let l = login.ok_or_else(|| needs("a token"))?;
            let workspace = l.workspace.clone().filter(|w| !w.trim().is_empty()).ok_or_else(|| needs("the workspace"))?;
            let credentials = if scheme.as_deref() == Some("api") || l.username.is_some() {
                crate::bitbucket::Credentials::ApiToken { email: l.username, token: l.token }
            } else {
                crate::bitbucket::Credentials::AccessToken(l.token)
            };
            let public = HostKind::Bitbucket.default_base_url().is_some_and(|d| d.trim_end_matches('/') == base.trim_end_matches('/'));
            if public {
                Ok(Arc::new(crate::bitbucket::Client::new(http, workspace, credentials)))
            } else {
                // Only Bitbucket Cloud: another base is its API's address (a test's mock).
                Ok(Arc::new(crate::bitbucket::Client::with_api(http, base, workspace, credentials)?))
            }
        }
        HostKind::BitbucketDc => {
            let l = login.ok_or_else(|| needs("a token"))?;
            Ok(Arc::new(crate::bitbucket_dc::Client::new(http, base, l.token, l.username)?))
        }
        HostKind::Gitea => {
            let l = login.ok_or_else(|| needs("a token"))?;
            Ok(Arc::new(crate::gitea::Client::new(http, base, l.token)?))
        }
        HostKind::Azure => {
            let l = login.ok_or_else(|| needs("a token"))?;
            let credential = if scheme.as_deref() == Some("entra") { crate::azure::Credential::Entra(l.token) } else { crate::azure::Credential::Pat(l.token) };
            Ok(Arc::new(crate::azure::Client::new(http, base, credential)?))
        }
    }
}

fn no_hooks(kind: HostKind) -> ForgeError {
    match kind {
        HostKind::GitHub => ForgeError::Invalid("GitHub's deliveries go to the GitHub App's webhook".into()),
        _ => ForgeError::Unsupported { what: "webhooks", host: kind },
    }
}

/// Check a delivery came from the host: the host module's `verify`, in constant time, with every
/// header of the request.
pub fn verify(kind: HostKind, headers: &Headers<'_>, body: &[u8], secret: &str) -> Result<()> {
    match kind {
        HostKind::GitLab => crate::gitlab::verify(headers, body, secret),
        HostKind::Bitbucket => crate::bitbucket::verify(headers, body, secret),
        HostKind::BitbucketDc => crate::bitbucket_dc::verify(headers, body, secret),
        HostKind::Gitea => crate::gitea::verify(headers, body, secret),
        HostKind::Azure => crate::azure::verify(headers, body, secret),
        HostKind::GitHub | HostKind::Git => Err(no_hooks(kind)),
    }
}

/// What [`verify`] can tell before the body is here: the whole of it where the host sends a password (GitLab, Azure DevOps), else
/// that the delivery has a signature, and a well-formed one.
pub fn verify_headers(kind: HostKind, headers: &Headers<'_>, secret: &str) -> Result<()> {
    match kind {
        HostKind::GitLab => crate::gitlab::verify_token(headers, secret),
        HostKind::Bitbucket => crate::bitbucket::signature(headers).map(drop),
        HostKind::BitbucketDc => crate::bitbucket_dc::signature(headers).map(drop),
        HostKind::Gitea => crate::gitea::signatures(headers).map(drop),
        HostKind::Azure => crate::azure::verify(headers, &[], secret),
        HostKind::GitHub | HostKind::Git => Err(no_hooks(kind)),
    }
}

/// The headers a delivery of this kind is parsed with ([`parse`], [`delivery_id`],
/// [`delivery_repository`]): all a caller keeps of one it records. Never the secret a host
/// authenticates deliveries with (GitLab's `X-Gitlab-Token`, Azure's `Authorization`).
pub fn kept_headers(kind: HostKind) -> &'static [&'static str] {
    match kind {
        HostKind::GitLab => crate::gitlab::PARSE_HEADERS,
        HostKind::Bitbucket => crate::bitbucket::PARSE_HEADERS,
        HostKind::BitbucketDc => crate::bitbucket_dc::PARSE_HEADERS,
        HostKind::Gitea => crate::gitea::PARSE_HEADERS,
        HostKind::Azure => crate::azure::PARSE_HEADERS,
        HostKind::GitHub | HostKind::Git => &[],
    }
}

/// Read a verified delivery: every event in it, the host module's `parse_all`.
pub fn parse(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> Result<Vec<Event>> {
    match kind {
        HostKind::GitLab => crate::gitlab::parse_all(headers, body),
        HostKind::Bitbucket => crate::bitbucket::parse_all(headers, body),
        HostKind::BitbucketDc => crate::bitbucket_dc::parse_all(headers, body),
        HostKind::Gitea => crate::gitea::parse_all(headers, body),
        HostKind::Azure => crate::azure::parse_all(headers, body),
        HostKind::GitHub | HostKind::Git => Err(no_hooks(kind)),
    }
}

/// The host's id of the repository a delivery is about: the host module's `repository_id`.
/// `None` where it can't tell.
pub fn delivery_repository(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> Option<String> {
    match kind {
        HostKind::GitLab => crate::gitlab::repository_id(headers, body),
        HostKind::Bitbucket => crate::bitbucket::repository_id(headers, body),
        HostKind::BitbucketDc => crate::bitbucket_dc::repository_id(headers, body),
        HostKind::Gitea => crate::gitea::repository_id(headers, body),
        HostKind::Azure => crate::azure::repository_id(headers, body),
        HostKind::GitHub | HostKind::Git => None,
    }
}

/// What a delivery is recorded under, so one delivered twice is handled once: the host's own
/// delivery id (each module's `delivery_id`) where it sends one, else the body's SHA-256 (two
/// deliveries with one body say the same thing).
pub fn delivery_id(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> String {
    let id = match kind {
        HostKind::GitLab => crate::gitlab::delivery_id(headers, body),
        HostKind::Bitbucket => crate::bitbucket::delivery_id(headers, body),
        HostKind::BitbucketDc => crate::bitbucket_dc::delivery_id(headers, body),
        HostKind::Gitea => crate::gitea::delivery_id(headers, body),
        HostKind::Azure => crate::azure::delivery_id(headers, body),
        HostKind::GitHub => headers.get("x-github-delivery").map(str::to_owned),
        HostKind::Git => None,
    };
    id.map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && v.len() <= 200)
        .map(|v| format!("{kind}:{v}"))
        .unwrap_or_else(|| format!("sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(body))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_is_known_by_its_id_or_its_body() {
        let h = [("X-Gitlab-Event-UUID".to_string(), "abc".to_string())];
        assert_eq!(delivery_id(HostKind::GitLab, &Headers(&h), b"{}"), "gitlab:abc");
        let none = delivery_id(HostKind::Git, &Headers(&h), b"{}");
        assert!(none.starts_with("sha256:") && none == delivery_id(HostKind::Git, &Headers(&[]), b"{}"));
    }

    #[test]
    fn a_login_becomes_each_hosts_client() {
        let http = reqwest::Client::new();
        let token = |scheme: Option<&str>, workspace: Option<&str>| {
            Some(Login { scheme: scheme.map(str::to_owned), token: crate::Secret::new("t"), workspace: workspace.map(str::to_owned), ..Default::default() })
        };
        assert!(connect(HostKind::GitLab, http.clone(), "https://gitlab.com", token(Some("oauth"), None)).is_ok());
        assert!(connect(HostKind::Gitea, http.clone(), "https://codeberg.org", token(None, None)).is_ok());
        assert!(connect(HostKind::Azure, http.clone(), "https://dev.azure.com/acme", token(None, None)).is_ok());
        assert!(connect(HostKind::Bitbucket, http.clone(), "https://bitbucket.org", token(None, Some("acme"))).is_ok());
        assert!(connect(HostKind::Bitbucket, http.clone(), "https://bitbucket.org", token(None, None)).is_err(), "Bitbucket needs the workspace");
        assert!(connect(HostKind::BitbucketDc, http.clone(), "https://git.example.com/bitbucket", token(None, None)).is_ok());
        assert!(connect(HostKind::BitbucketDc, http.clone(), "https://git.example.com", None).is_err());
        assert!(connect(HostKind::GitLab, http.clone(), "https://gitlab.com", None).is_err());
        assert!(connect(HostKind::GitHub, http.clone(), "https://github.com", token(None, None)).is_err());
        assert!(connect(HostKind::Git, http, "https://example.com", None).is_ok());
    }
}

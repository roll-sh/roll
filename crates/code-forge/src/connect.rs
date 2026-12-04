//! One way in for every host: a connection's kind, base URL and login become an
//! `Arc<dyn Forge>` ([`connect`]), and a webhook delivery goes to its host's `verify` and `parse`
//! ([`verify`], [`parse`], [`delivery_id`]). Hosts whose module isn't wired in yet answer
//! [`ForgeError::Unavailable`].

use crate::event::{Event, Headers};
use crate::forge::{Features, Forge, HostKind, Login};
use crate::{ForgeError, Result};
use sha2::Digest;
use std::sync::Arc;

impl HostKind {
    /// How people name it.
    pub fn display(self) -> &'static str {
        match self {
            HostKind::GitHub => "GitHub",
            HostKind::GitLab => "GitLab",
            HostKind::Bitbucket => "Bitbucket",
            HostKind::Gitea => "Gitea",
            HostKind::Azure => "Azure DevOps",
            HostKind::Git => "the git remote",
        }
    }

    /// The public host's web address, where there is one: a connection's base URL when it
    /// names none. Gitea and Forgejo are always someone's own server, and a plain remote's base
    /// is the remote's.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            HostKind::GitHub => Some("https://github.com"),
            HostKind::GitLab => Some("https://gitlab.com"),
            HostKind::Bitbucket => Some("https://bitbucket.org"),
            HostKind::Azure => Some("https://dev.azure.com"),
            HostKind::Gitea | HostKind::Git => None,
        }
    }

    /// Its tokens need the account's username next to them (Bitbucket's app passwords).
    pub fn needs_username(self) -> bool {
        matches!(self, HostKind::Bitbucket)
    }

    /// roll connects to it with an owner's token (GitHub goes through roll's GitHub App).
    pub fn takes_token(self) -> bool {
        !matches!(self, HostKind::GitHub)
    }
}

/// Whether [`connect`] can reach this kind of host in this build.
pub fn available(kind: HostKind) -> bool {
    matches!(kind, HostKind::Git)
}

/// What a connection to this kind of host can do, for listing hosts before anyone connects
/// (a connection's own [`Forge::features`] is the answer once there is one).
pub fn features(kind: HostKind) -> Features {
    match kind {
        HostKind::Git => Features::default(),
        HostKind::GitHub | HostKind::GitLab | HostKind::Gitea => Features { issues: true, changes: true, hooks: true, statuses: true, listing: true },
        HostKind::Bitbucket | HostKind::Azure => Features { issues: false, changes: true, hooks: true, statuses: true, listing: true },
    }
}

/// A connection to a host. `http` is the caller's guarded client (public addresses only, no
/// redirects): every request goes through it. `base` is the host's web address (the kind's
/// [`HostKind::default_base_url`] when the person gave none); each host derives its API from it.
pub fn connect(kind: HostKind, http: reqwest::Client, base: &str, login: Option<Login>) -> Result<Arc<dyn Forge>> {
    let _ = &http;
    match kind {
        HostKind::Git => Ok(Arc::new(crate::git::Remote::new(base, login)?)),
        HostKind::GitHub => Err(ForgeError::Invalid("GitHub connects through roll's GitHub App, not a token".into())),
        HostKind::GitLab | HostKind::Bitbucket | HostKind::Gitea | HostKind::Azure => Err(ForgeError::Unavailable(kind)),
    }
}

/// Check a delivery came from the host: the host module's `verify`, in constant time.
pub fn verify(kind: HostKind, headers: &Headers<'_>, body: &[u8], secret: &str) -> Result<()> {
    let _ = (headers, body, secret);
    match kind {
        HostKind::Git => Err(ForgeError::Unsupported { what: "webhooks", host: kind }),
        HostKind::GitHub => Err(ForgeError::Invalid("GitHub's deliveries go to the GitHub App's webhook".into())),
        HostKind::GitLab | HostKind::Bitbucket | HostKind::Gitea | HostKind::Azure => Err(ForgeError::Unavailable(kind)),
    }
}

/// Read a verified delivery: every event in it, the host module's `parse_all`.
pub fn parse(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> Result<Vec<Event>> {
    let _ = (headers, body);
    match kind {
        HostKind::Git => Err(ForgeError::Unsupported { what: "webhooks", host: kind }),
        HostKind::GitHub => Err(ForgeError::Invalid("GitHub's deliveries go to the GitHub App's webhook".into())),
        HostKind::GitLab | HostKind::Bitbucket | HostKind::Gitea | HostKind::Azure => Err(ForgeError::Unavailable(kind)),
    }
}

/// The host's id of the repository a delivery is about: the host module's `repository_id`.
/// `None` where it can't tell.
pub fn delivery_repository(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> Option<String> {
    let _ = (headers, body);
    match kind {
        HostKind::GitHub | HostKind::GitLab | HostKind::Bitbucket | HostKind::Gitea | HostKind::Azure | HostKind::Git => None,
    }
}

/// What a delivery is recorded under, so one delivered twice is handled once: the host's own
/// delivery id where it sends one (each module's `delivery_id` once it's wired in; the headers
/// below until then), else the body's SHA-256 (two deliveries with one body say the same thing).
pub fn delivery_id(kind: HostKind, headers: &Headers<'_>, body: &[u8]) -> String {
    let names: &[&str] = match kind {
        HostKind::GitHub => &["x-github-delivery"],
        HostKind::GitLab => &["x-gitlab-event-uuid", "x-gitlab-webhook-uuid"],
        HostKind::Bitbucket => &["x-request-uuid", "x-request-id"],
        HostKind::Gitea => &["x-gitea-delivery", "x-forgejo-delivery", "x-gogs-delivery"],
        HostKind::Azure | HostKind::Git => &[],
    };
    names
        .iter()
        .find_map(|n| headers.get(n))
        .map(|v| v.trim())
        .filter(|v| !v.is_empty() && v.len() <= 200)
        .map(|v| format!("{kind}:{v}"))
        .unwrap_or_else(|| format!("sha256:{}", hex::encode(sha2::Sha256::digest(body))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_is_known_by_its_id_or_its_body() {
        let h = [("X-Gitlab-Event-UUID".to_string(), "abc".to_string())];
        assert_eq!(delivery_id(HostKind::GitLab, &Headers(&h), b"{}"), "gitlab:abc");
        let none = delivery_id(HostKind::Azure, &Headers(&h), b"{}");
        assert!(none.starts_with("sha256:") && none == delivery_id(HostKind::Azure, &Headers(&[]), b"{}"));
    }

    #[test]
    fn hosts_not_wired_in_say_so() {
        for k in [HostKind::GitLab, HostKind::Bitbucket, HostKind::Gitea, HostKind::Azure] {
            assert!(matches!(connect(k, reqwest::Client::new(), "https://example.com", None), Err(ForgeError::Unavailable(_))));
        }
        assert!(connect(HostKind::Git, reqwest::Client::new(), "https://example.com", None).is_ok());
    }
}

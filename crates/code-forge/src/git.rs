//! Any git remote over HTTPS, and nothing else: no API, so no issues, merge requests, hooks or
//! statuses ([`Features`] all off). roll fetches, pushes and reads its refs (`ls-refs`), and polls
//! for what changed. Its connection is the remote's origin (`https://git.example.com`) and the
//! repository's path on it; the credentials, when there are any, are what git sends as HTTP
//! Basic.

use crate::forge::{Features, Forge, GitCredentials, HostKind, Login, RemoteRepo, RepoPath};
use crate::{ForgeError, Result};
use async_trait::async_trait;

pub struct Remote {
    base: url::Url,
    credentials: Option<GitCredentials>,
}

impl Remote {
    /// `base` is HTTPS (or HTTP where the caller allows private hosts: its guarded client is
    /// what decides where a request may go) and carries no credentials. Without a login the
    /// remote is read anonymously (a public repository) and pushes are refused by the remote.
    pub fn new(base: &str, login: Option<Login>) -> Result<Remote> {
        let base = crate::base_url(base)?;
        let credentials = login.map(|l| GitCredentials { username: l.username.unwrap_or_else(|| "git".into()), password: l.token });
        Ok(Remote { base, credentials })
    }
}

#[async_trait]
impl Forge for Remote {
    fn kind(&self) -> HostKind {
        HostKind::Git
    }

    fn features(&self) -> Features {
        Features::default()
    }

    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let path = repo.as_str().trim_matches('/');
        if path.is_empty() || path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
            return Err(ForgeError::Invalid("a repository path names a repository on the remote".into()));
        }
        let url = format!("{}/{path}", self.base.as_str().trim_end_matches('/'));
        Ok(RemoteRepo {
            id: url.clone(),
            path: repo.clone(),
            description: None,
            // Read from the remote's `HEAD` when roll fetches.
            default_branch: None,
            // Nothing says; roll keeps what the caller asked for.
            private: self.credentials.is_some(),
            web_url: url.trim_end_matches(".git").to_string(),
            clone_url: url,
            can_push: None,
            archived: false,
        })
    }

    async fn git_credentials(&self, _repo: &RepoPath) -> Result<Option<GitCredentials>> {
        Ok(self.credentials.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Secret;

    #[tokio::test]
    async fn a_path_becomes_the_clone_url() {
        let r = Remote::new("https://git.example.com/", None).unwrap();
        let repo = r.repository(&RepoPath("acme/app.git".into())).await.unwrap();
        assert_eq!(repo.clone_url, "https://git.example.com/acme/app.git");
        assert_eq!(repo.web_url, "https://git.example.com/acme/app");
        assert!(r.git_credentials(&repo.path).await.unwrap().is_none());
        for bad in ["", "/", "a//b", "a/../b"] {
            assert!(r.repository(&RepoPath(bad.into())).await.is_err(), "{bad}");
        }
        let login = Login { token: Secret::new("t"), ..Default::default() };
        let c = Remote::new("https://git.example.com", Some(login)).unwrap().git_credentials(&repo.path).await.unwrap().unwrap();
        assert_eq!((c.username.as_str(), c.password.expose()), ("git", "t"));
    }
}

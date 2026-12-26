//! Where runners register: an organisation's or a repository's URL (scaleset's `config.go`).

use crate::{Error, Result};
use url::Url;

/// An organisation (`https://github.com/acme`) or a repository (`https://github.com/acme/app`),
/// and the REST API that serves it. Not an enterprise: GitHub lets no App register runners there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigUrl {
    url: String,
    api: String,
    owner: String,
    repository: Option<String>,
}

impl ConfigUrl {
    /// An organisation or repository on github.com.
    pub fn github(url: &str) -> Result<Self> {
        let this = Self::with_api(url, "https://api.github.com")?;
        match Url::parse(url).ok().as_ref().and_then(Url::host_str) {
            Some("github.com" | "www.github.com") => Ok(this),
            _ => Err(Error::ConfigUrl("it isn't on github.com")),
        }
    }

    /// One served by another REST API: GitHub Enterprise Server's is `https://<host>/api/v3`.
    pub fn with_api(url: &str, api: &str) -> Result<Self> {
        let parsed = web_url(url.trim_matches('/'))?;
        let api = web_url(api)?;
        let segments: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
        let (owner, repository) = match segments[..] {
            [owner] => (owner, None),
            [first, _] if first.eq_ignore_ascii_case("enterprises") => {
                return Err(Error::ConfigUrl(
                    "a GitHub App can't register an enterprise's runners",
                ));
            }
            [owner, repository] => (owner, Some(repository.to_owned())),
            _ => {
                return Err(Error::ConfigUrl(
                    "it should be an organisation's or a repository's",
                ));
            }
        };
        Ok(ConfigUrl {
            owner: owner.to_owned(),
            repository,
            url: parsed.as_str().trim_end_matches('/').to_owned(),
            api: api.as_str().trim_end_matches('/').to_owned(),
        })
    }

    /// The URL itself, as GitHub is told it.
    pub fn as_str(&self) -> &str {
        &self.url
    }

    pub(crate) fn api(&self, path: &str) -> String {
        format!("{}{path}", self.api)
    }

    pub(crate) fn registration_token(&self) -> String {
        let scope = match &self.repository {
            Some(repository) => format!("repos/{}/{repository}", self.owner),
            None => format!("orgs/{}", self.owner),
        };
        self.api(&format!("/{scope}/actions/runners/registration-token"))
    }

    /// Whether a URL GitHub answered may be sent a token: HTTPS, unless the API itself isn't.
    pub(crate) fn trusts(&self, url: &Url) -> bool {
        url.has_host()
            && (url.scheme() == "https"
                || (url.scheme() == "http" && self.api.starts_with("http:")))
    }
}

fn web_url(s: &str) -> Result<Url> {
    let url = Url::parse(s).map_err(|_| Error::ConfigUrl("it isn't a URL"))?;
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !matches!(url.scheme(), "https" | "http") || !url.has_host() || !plain {
        return Err(Error::ConfigUrl(
            "it should be a web address with no login, query or fragment",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_organisation_a_repository_and_what_is_neither() {
        let org = ConfigUrl::github("https://github.com/acme/").unwrap();
        assert_eq!(org.as_str(), "https://github.com/acme");
        assert_eq!(
            org.registration_token(),
            "https://api.github.com/orgs/acme/actions/runners/registration-token"
        );
        let repo = ConfigUrl::with_api(
            "https://ghes.example/acme/app",
            "https://ghes.example/api/v3/",
        )
        .unwrap();
        assert_eq!(
            repo.registration_token(),
            "https://ghes.example/api/v3/repos/acme/app/actions/runners/registration-token"
        );
        for bad in [
            "https://github.com",
            "https://github.com/enterprises/acme",
            "https://github.com/acme/app/actions",
            "https://token@github.com/acme",
            "https://github.com/acme?x=1",
            "https://github.com.evil.example/acme",
            "acme/app",
        ] {
            assert!(ConfigUrl::github(bad).is_err(), "{bad}");
        }
    }
}

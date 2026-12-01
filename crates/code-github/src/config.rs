use crate::{Error, Result};

pub const DEFAULT_API_BASE: &str = "https://api.github.com";
pub const DEFAULT_WEB_BASE: &str = "https://github.com";

/// A GitHub App. `api_base` and `web_base` point at GitHub Enterprise Server or a test server.
#[derive(Clone)]
pub struct AppConfig {
    pub app_id: u64,
    pub private_key_pem: String,
    pub webhook_secret: String,
    /// The App's URL name (`github.com/apps/<slug>`); its bot commits as `<slug>[bot]`.
    pub slug: String,
    pub api_base: String,
    pub web_base: String,
    /// The App's OAuth client id and secret (`ROLL_GITHUB_CLIENT_ID`, `ROLL_GITHUB_CLIENT_SECRET`):
    /// with both, people authorize the App as themselves ([`crate::user`]), so roll can list and
    /// import only what each of them can reach on GitHub.
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("app_id", &self.app_id)
            .field("slug", &self.slug)
            .field("api_base", &self.api_base)
            .field("web_base", &self.web_base)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl AppConfig {
    pub fn new(
        app_id: u64,
        private_key_pem: impl Into<String>,
        webhook_secret: impl Into<String>,
        slug: impl Into<String>,
    ) -> Self {
        AppConfig {
            app_id,
            private_key_pem: private_key_pem.into(),
            webhook_secret: webhook_secret.into(),
            slug: slug.into(),
            api_base: DEFAULT_API_BASE.into(),
            web_base: DEFAULT_WEB_BASE.into(),
            client_id: None,
            client_secret: None,
        }
    }

    /// From `ROLL_GITHUB_APP_ID`, `ROLL_GITHUB_PRIVATE_KEY` (PEM) or `ROLL_GITHUB_PRIVATE_KEY_PATH`,
    /// `ROLL_GITHUB_WEBHOOK_SECRET`, `ROLL_GITHUB_APP_SLUG`, and optionally `ROLL_GITHUB_API_URL`,
    /// `ROLL_GITHUB_WEB_URL`, and `ROLL_GITHUB_CLIENT_ID` with `ROLL_GITHUB_CLIENT_SECRET` (people's
    /// own authorization; one without the other is an error). `Ok(None)` when no App id is set: GitHub isn't configured.
    pub fn from_env() -> Result<Option<Self>> {
        Self::from_lookup(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let Some(id) = get("ROLL_GITHUB_APP_ID") else {
            return Ok(None);
        };
        let app_id = id
            .trim()
            .parse()
            .map_err(|_| Error::Config("ROLL_GITHUB_APP_ID must be a number".into()))?;
        let private_key_pem = match (
            get("ROLL_GITHUB_PRIVATE_KEY"),
            get("ROLL_GITHUB_PRIVATE_KEY_PATH"),
        ) {
            // Env files often carry the PEM on one line with literal `\n`s.
            (Some(pem), _) => pem.replace("\\n", "\n"),
            (None, Some(path)) => std::fs::read_to_string(&path)
                .map_err(|e| Error::Config(format!("ROLL_GITHUB_PRIVATE_KEY_PATH {path}: {e}")))?,
            (None, None) => {
                return Err(Error::Config(
                    "set ROLL_GITHUB_PRIVATE_KEY or ROLL_GITHUB_PRIVATE_KEY_PATH".into(),
                ));
            }
        };
        let webhook_secret = get("ROLL_GITHUB_WEBHOOK_SECRET")
            .ok_or_else(|| Error::Config("set ROLL_GITHUB_WEBHOOK_SECRET".into()))?;
        let slug = get("ROLL_GITHUB_APP_SLUG")
            .ok_or_else(|| Error::Config("set ROLL_GITHUB_APP_SLUG".into()))?;
        let mut config = AppConfig::new(app_id, private_key_pem, webhook_secret, slug);
        if let Some(api) = get("ROLL_GITHUB_API_URL") {
            config.api_base = api.trim_end_matches('/').into();
        }
        if let Some(web) = get("ROLL_GITHUB_WEB_URL") {
            config.web_base = web.trim_end_matches('/').into();
        }
        match (get("ROLL_GITHUB_CLIENT_ID"), get("ROLL_GITHUB_CLIENT_SECRET")) {
            (Some(id), Some(secret)) => {
                config.client_id = Some(id.trim().into());
                config.client_secret = Some(secret.trim().into());
            }
            (None, None) => {}
            _ => {
                return Err(Error::Config(
                    "set both ROLL_GITHUB_CLIENT_ID and ROLL_GITHUB_CLIENT_SECRET, or neither".into(),
                ));
            }
        }
        Ok(Some(config))
    }

    /// Where a user installs the App. `state` comes back on the setup callback.
    pub fn install_url(&self, state: Option<&str>) -> String {
        let mut url = format!("{}/apps/{}/installations/new", self.web_base, self.slug);
        if let Some(state) = state {
            url.push_str("?state=");
            url.push_str(&percent_encode(state));
        }
        url
    }

    /// Whether people can authorize the App as themselves: its client id and secret are set.
    pub fn user_auth(&self) -> bool {
        self.client_id.is_some() && self.client_secret.is_some()
    }

    /// Where a person authorizes the App (GitHub's web flow). `state` comes back on
    /// `redirect_uri`, which must be one of the App's callback URLs. `None` without a client id.
    pub fn authorize_url(&self, state: &str, redirect_uri: &str) -> Option<String> {
        let id = self.client_id.as_deref()?;
        Some(format!(
            "{}/login/oauth/authorize?client_id={}&state={}&redirect_uri={}",
            self.web_base,
            percent_encode(id),
            percent_encode(state),
            percent_encode(redirect_uri)
        ))
    }

    /// The login the App's bot acts as (pushes, comments, check runs).
    pub fn bot_login(&self) -> String {
        format!("{}[bot]", self.slug)
    }
}

pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

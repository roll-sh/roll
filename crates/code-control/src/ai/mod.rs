//! roll's own reviewer (docs/code/reviews.md, "roll's reviewer"), driving code-review:
//!
//! - **When:** a change opens, gets a new revision or is marked ready ([`Code::ai_on_change`]),
//!   or someone writes `@roll …` in a thread ([`Code::ai_on_comment`]). Each is a job in
//!   `ai_jobs`, run by [`Code::start_reviewer`] with bounded concurrency; jobs that were running
//!   when the daemon stopped start over.
//! - **What:** the change's diff since its merge base, or since roll's last review of it
//!   (incremental), minus ignored files; the mode (`auto` scores the change's risk); the
//!   repository context from the codebase index for `deep` and `max`; the change's preview
//!   results at its head, when it has some (`preview.rs`; results that come after roll reviewed
//!   that head are read by a small job of their own, `preview_read`, not by a second review).
//! - **With whose key:** the owner's own provider when they set one (bring your own key), else
//!   the operator's hosted provider. Spending caps apply before a hosted review starts.
//! - **Result:** a roll review (verdict, body, inline threads with suggestions) with an `ai`
//!   record of how it was made, and a metered usage row.

pub mod api;
mod ask;
mod index;
pub mod index_copy;
mod preview;
mod run;
pub mod store;

use crate::model::{Change, ChangeState, RepoRow, Visibility};
use crate::review::{Reviewer, ReviewerKind, Thread};
use crate::{Caller, Code, Error, Result, new_id};
use code_review::pricing::{KeySource, Rates};
use code_review::provider::{Anthropic, OpenAiCompatible, Provider, RetryPolicy};
use code_review::secret::Sealer;
use code_review::settings::ReviewerSettings;
use code_review::{Mode, commands};
use serde_json::{Value, json};
use std::sync::Arc;

pub use ask::{ModelAnswer, ModelAsk};
use std::sync::atomic::{AtomicBool, Ordering};

pub use code_review::pricing;

/// The operator's provider (`ROLL_REVIEW_PROVIDER` …). `Debug` never shows the key.
#[derive(Clone)]
pub struct Hosted {
    /// `anthropic` or `openai_compatible`.
    pub provider: String,
    pub api_key: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub secondary_model: Option<String>,
}

/// `Debug` never shows `secret_key`.
#[derive(Clone)]
pub struct AiConfig {
    pub hosted: Option<Hosted>,
    /// Seals owners' own keys: the deployment key rolld holds (`ROLL_SECRET_KEY`, or a wrapped
    /// or sealed one; the previous and next ones open too). Without it bring-your-own-key is
    /// refused.
    pub secret_key: Option<roll_keyring::DeploymentKeys>,
    /// Reviews running at once.
    pub concurrency: usize,
    pub rates: Rates,
    /// Per-million-token rates of models roll doesn't know (`ROLL_REVIEW_MODEL_RATES`).
    pub model_rates: Vec<(String, (f64, f64, f64))>,
    /// Where an owner's Anthropic key is used (tests point it at a mock).
    pub anthropic_url: String,
    pub retry: RetryPolicy,
    /// Delay before retrying a failed review (then ×4), in milliseconds.
    pub retry_ms: i64,
    /// Build the codebase index (deep reviews, `/search`).
    pub index: bool,
    /// When an index is kept in object storage for the repo's next owner (in a cluster).
    pub index_copies: index_copy::IndexCopies,
    /// How long a running job's spend reservation lasts without being renewed (it's renewed
    /// every third of that): how soon a dead node's holds stop counting against caps.
    pub reservation_ttl_ms: i64,
}

impl std::fmt::Debug for Hosted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Hosted { provider, api_key: _, base_url, model, secondary_model } = self;
        f.debug_struct("Hosted")
            .field("provider", provider)
            .field("api_key", &crate::REDACTED)
            .field("base_url", base_url)
            .field("model", model)
            .field("secondary_model", secondary_model)
            .finish()
    }
}

impl std::fmt::Debug for AiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let AiConfig { hosted, secret_key, concurrency, rates, model_rates, anthropic_url, retry, retry_ms, index, index_copies, reservation_ttl_ms } = self;
        f.debug_struct("AiConfig")
            .field("hosted", hosted)
            .field("secret_key", &secret_key.as_ref().map(|_| crate::REDACTED))
            .field("concurrency", concurrency)
            .field("rates", rates)
            .field("model_rates", model_rates)
            .field("anthropic_url", anthropic_url)
            .field("retry", retry)
            .field("retry_ms", retry_ms)
            .field("index", index)
            .field("index_copies", index_copies)
            .field("reservation_ttl_ms", reservation_ttl_ms)
            .finish()
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            hosted: None,
            secret_key: None,
            concurrency: 2,
            rates: Rates::default(),
            model_rates: Vec::new(),
            anthropic_url: "https://api.anthropic.com".into(),
            retry: RetryPolicy::default(),
            retry_ms: 30_000,
            index: true,
            index_copies: Default::default(),
            reservation_ttl_ms: 5 * 60_000,
        }
    }
}

impl AiConfig {
    /// From the environment:
    /// - `ROLL_REVIEW_PROVIDER` (`anthropic` | `openai_compatible`; default `anthropic` when a key is set)
    /// - `ROLL_REVIEW_ANTHROPIC_API_KEY` or `ANTHROPIC_API_KEY`, `ROLL_REVIEW_MODEL`, `ROLL_REVIEW_SECONDARY_MODEL`
    /// - `ROLL_REVIEW_OPENAI_BASE_URL`, `ROLL_REVIEW_OPENAI_API_KEY`, `ROLL_REVIEW_OPENAI_MODEL`
    /// - `ROLL_SECRET_KEY`, `ROLL_REVIEW_CONCURRENCY`, `ROLL_REVIEW_PRICE_*`, `ROLL_REVIEW_MODEL_RATES`
    pub fn from_env() -> AiConfig {
        Self::from_lookup(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> AiConfig {
        let mut c = AiConfig { rates: Rates::from_lookup(&get), ..Default::default() };
        let provider = get("ROLL_REVIEW_PROVIDER").unwrap_or_else(|| "anthropic".into());
        c.hosted = match provider.as_str() {
            "openai_compatible" | "openai" => match (get("ROLL_REVIEW_OPENAI_BASE_URL"), get("ROLL_REVIEW_OPENAI_API_KEY")) {
                (Some(url), Some(key)) => Some(Hosted {
                    provider: "openai_compatible".into(),
                    api_key: key,
                    base_url: Some(url),
                    model: get("ROLL_REVIEW_OPENAI_MODEL").or_else(|| get("ROLL_REVIEW_MODEL")),
                    secondary_model: get("ROLL_REVIEW_SECONDARY_MODEL"),
                }),
                _ => None,
            },
            _ => get("ROLL_REVIEW_ANTHROPIC_API_KEY").or_else(|| get("ANTHROPIC_API_KEY")).map(|key| Hosted {
                provider: "anthropic".into(),
                api_key: key,
                base_url: get("ROLL_REVIEW_ANTHROPIC_BASE_URL"),
                model: get("ROLL_REVIEW_MODEL"),
                secondary_model: get("ROLL_REVIEW_SECONDARY_MODEL"),
            }),
        };
        if let Some(n) = get("ROLL_REVIEW_CONCURRENCY").and_then(|v| v.parse().ok()) {
            c.concurrency = n;
        }
        if let Some(r) = get("ROLL_REVIEW_MODEL_RATES") {
            c.model_rates = pricing::parse_model_rates(&r);
        }
        c
    }
}

/// The reviewer's runtime state on [`Code`].
pub struct Ai {
    pub index: Option<Arc<code_index::Index>>,
    pub(crate) sealer: Option<Sealer>,
    pub(crate) sealer_error: Option<String>,
    pub(crate) wake: tokio::sync::Notify,
    pub(crate) started: AtomicBool,
    pub(crate) index_dirty: parking_lot::Mutex<std::collections::BTreeSet<String>>,
    pub(crate) index_wake: tokio::sync::Notify,
    /// One index update at a time per repo.
    pub(crate) index_locks: parking_lot::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// First builds (a whole repo) run one at a time, so a few big repos can't add up in memory.
    pub(crate) first_builds: tokio::sync::Semaphore,
    /// Builds and updates running in the background, and whether each worked once it's done.
    pub(crate) building: parking_lot::Mutex<std::collections::HashMap<String, index::Done>>,
    /// Those that failed: how often in a row, and when the next may start.
    pub(crate) build_failed: parking_lot::Mutex<std::collections::HashMap<String, (u32, std::time::Instant)>>,
    /// The indexes' copies in object storage.
    pub(crate) copies: Arc<index_copy::Copies>,
    /// Code searches at once on this node; the others wait their turn.
    pub(crate) searches: Arc<tokio::sync::Semaphore>,
}

/// Spend (and possibly one of the month's free public reviews) held for a running job in an
/// `ai_reservations` row, which every node's cap checks count. Released when dropped, unless
/// [`Code::meter`] already released it with the job's usage; renewed while it's held (when there
/// is a runtime), so it lapses only when its node is gone.
pub(crate) struct Reservation {
    sql: code_sql::Db,
    id: String,
    /// What it holds.
    #[cfg_attr(not(test), allow(dead_code))]
    pub usd: f64,
    /// It claimed one of the month's free public reviews: it's metered as free, and nothing
    /// else can claim that one while it runs.
    pub free: bool,
    renew: Option<tokio::task::AbortHandle>,
    settled: bool,
}

impl Reservation {
    /// Reserve a job's price for the owner in `month` if metered spend plus what running jobs
    /// hold (on every node) plus the price stays within `cap` (`None`: no cap); `price` prices
    /// the job given the free public reviews used and held. `None` when the cap refuses it.
    pub(crate) fn take(
        db: &crate::db::Db,
        owner_id: &str,
        month: &str,
        cap: Option<f64>,
        ttl_ms: i64,
        price: impl Fn(u32) -> pricing::Price,
    ) -> Result<Option<Reservation>> {
        let ttl_ms = ttl_ms.max(1);
        let sql = db.sql().clone();
        let now = sql.now_ms()?;
        let id = new_id("air");
        let Some(p) = db.reserve_ai(&id, owner_id, month, cap, now, ttl_ms, &price)? else { return Ok(None) };
        let renew = tokio::runtime::Handle::try_current().ok().map(|rt| {
            let (sql, id) = (sql.clone(), id.clone());
            rt.spawn(async move {
                let every = std::time::Duration::from_millis((ttl_ms / 3).max(1) as u64);
                loop {
                    tokio::time::sleep(every).await;
                    let (sql, id) = (sql.clone(), id.clone());
                    // Off the runtime's threads: a database call blocks.
                    let r = tokio::task::spawn_blocking(move || {
                        let now = sql.now_ms()?;
                        store::renew_reservation(&sql, &id, now + ttl_ms)
                    })
                    .await;
                    match r {
                        Ok(Ok(true)) => {}
                        Ok(Ok(false)) => {
                            tracing::warn!("a running job's spend reservation lapsed; the owner's cap may be overrun by this job");
                            return;
                        }
                        Ok(Err(e)) => tracing::warn!(error = %e, "renewing a spend reservation"),
                        Err(_) => return,
                    }
                }
            })
            .abort_handle()
        });
        Ok(Some(Reservation { sql, id, usd: p.charged_usd, free: p.free, renew, settled: false }))
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The job was metered, and its row deleted in the same transaction.
    fn settled(&mut self) {
        self.settled = true;
        if let Some(r) = self.renew.take() {
            r.abort();
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(r) = self.renew.take() {
            r.abort();
        }
        if !self.settled
            && let Err(e) = store::release_reservation(&self.sql, &self.id)
        {
            // It lapses on its own.
            tracing::warn!(error = %e, "releasing a spend reservation");
        }
    }
}

impl Code {
    /// [`Reservation::take`] with the configured lifetime.
    pub(crate) fn reserve(&self, owner_id: &str, month: &str, cap: Option<f64>, price: impl Fn(u32) -> pricing::Price) -> Result<Option<Reservation>> {
        Reservation::take(&self.db, owner_id, month, cap, self.config.review.reservation_ttl_ms, price)
    }

    /// Record a metered job and release its reservation in one transaction.
    pub(crate) fn meter(&self, usage: &store::UsageRow, reservation: Option<&mut Reservation>) -> Result<()> {
        let id = reservation.as_deref().map(|r| r.id().to_string());
        self.db.meter(usage, id.as_deref())?;
        if let Some(r) = reservation {
            r.settled();
        }
        Ok(())
    }

    /// Spend held by running jobs for this owner, on every node.
    pub fn reserved_usd(&self, owner_id: &str) -> f64 {
        self.reserved(owner_id).0
    }

    /// Free public reviews claimed by running jobs for this owner, on every node.
    pub fn reserved_free(&self, owner_id: &str) -> u32 {
        self.reserved(owner_id).1
    }

    fn reserved(&self, owner_id: &str) -> (f64, u32) {
        let now = self.db.sql().now_ms().unwrap_or_else(|_| crate::db::now_ms());
        self.db.reserved(owner_id, now).unwrap_or_default()
    }
}

impl Ai {
    pub fn new(config: &crate::Config) -> Ai {
        let (sealer, sealer_error) = match config.review.secret_key.as_ref().map(Sealer::with_keys) {
            Some(Ok(s)) => (Some(s), None),
            Some(Err(e)) => (None, Some(e.to_string())),
            None => (None, None),
        };
        let index = if config.review.index {
            code_index::Index::open(&config.home.join("code").join("index")).map_err(|e| tracing::warn!(error = %e, "opening the codebase index")).ok().map(Arc::new)
        } else {
            None
        };
        Ai {
            index,
            sealer,
            sealer_error,
            wake: tokio::sync::Notify::new(),
            started: AtomicBool::new(false),
            index_dirty: parking_lot::Mutex::new(Default::default()),
            index_wake: tokio::sync::Notify::new(),
            index_locks: parking_lot::Mutex::new(Default::default()),
            first_builds: tokio::sync::Semaphore::new(1),
            building: parking_lot::Mutex::new(Default::default()),
            build_failed: parking_lot::Mutex::new(Default::default()),
            copies: Default::default(),
            searches: Arc::new(tokio::sync::Semaphore::new(index::SEARCHES)),
        }
    }
}

/// The provider a review runs on, and whose key it is.
pub(crate) struct Chosen {
    pub provider: Arc<dyn Provider>,
    pub key: KeySource,
    pub name: &'static str,
    pub secondary_model: Option<String>,
}

/// Is the change's author a person (not an agent)? Agents claim work items, or write as
/// `agent:<name>` / a GitHub App (`…[bot]`).
pub(crate) fn human_author(code: &Code, c: &Change) -> bool {
    let a = c.author.to_ascii_lowercase();
    if a.starts_with("agent:") || a.ends_with("[bot]") || a == "roll" {
        return false;
    }
    match c.work_item.as_deref().and_then(|w| code.db.work(w).ok().flatten()) {
        Some(w) => w.claimed_by.is_none(),
        None => true,
    }
}

pub(crate) fn month_of(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m").to_string()).unwrap_or_else(|| "1970-01".into())
}

impl Code {
    // ── settings ──

    /// The reviewer settings in force for a repo: defaults, then the repo's settings, then
    /// `.roll/review.yaml`'s `reviewer:` section. `(effective, repo settings, file section, errors)`.
    pub async fn reviewer_settings(&self, r: &RepoRow) -> (ReviewerSettings, Value, Option<Value>, Vec<String>) {
        let mut s = ReviewerSettings::default();
        let stored = self.db.reviewer_settings(&r.id).ok().flatten().unwrap_or_else(|| json!({}));
        let mut errors = s.overlay(&stored);
        let cfg = self.review_config(r).await;
        let file = cfg.file.as_ref().and_then(|f| f.reviewer.clone());
        if let Some(f) = &file {
            errors.extend(s.overlay(f).into_iter().map(|e| format!(".roll/review.yaml: {e}")));
        }
        (s, stored, file, errors)
    }

    pub async fn patch_reviewer_settings(&self, r: &RepoRow, caller: &Caller, patch: &Value) -> Result<Value> {
        self.check_manage(caller, r)?;
        let mut stored = self.db.reviewer_settings(&r.id)?.unwrap_or_else(|| json!({}));
        let mut check = ReviewerSettings::default();
        check.overlay(&stored);
        let errs = check.overlay(patch);
        if !errs.is_empty() {
            return Err(Error::Invalid(errs.join("; ")));
        }
        if let (Some(o), Some(p)) = (stored.as_object_mut(), patch.as_object()) {
            for (k, v) in p {
                o.insert(k.clone(), v.clone());
            }
        }
        self.db.set_reviewer_settings(&r.id, &stored)?;
        self.db.audit(&r.id, &caller.identity().unwrap_or_default(), "reviewer_settings", patch)?;
        self.reviewer_view(r).await
    }

    /// `GET /repos/{o}/{r}/reviewer`.
    pub async fn reviewer_view(&self, r: &RepoRow) -> Result<Value> {
        let (s, stored, file, errors) = self.reviewer_settings(r).await;
        let (queued, running, last) = self.db.ai_job_summary(&r.id)?;
        let provider = self.describe_provider(&r.owner_id);
        let index = match &self.ai.index {
            Some(_) => self.with_index(&r.id, |x| Ok(json!({ "head": x.head().ok().flatten(), "stats": x.stats().ok() }))).await.ok(),
            None => None,
        };
        Ok(json!({
            "effective": s.to_value(),
            "settings": stored,
            "file": file,
            "errors": errors,
            "provider": provider.map(|(key, name, model)| json!({ "source": key.as_str(), "provider": name, "model": model })),
            "jobs": { "queued": queued, "running": running, "last": last },
            "index": index,
        }))
    }

    // ── providers and keys ──

    /// Which provider and model the owner's reviews use, without reading a key (nothing is
    /// audited or decrypted): the reviewer's settings page.
    fn describe_provider(&self, owner_id: &str) -> Option<(KeySource, &'static str, String)> {
        match self.db.owner_provider(owner_id).ok()? {
            Some(p) if p.provider == "openai_compatible" => Some((KeySource::Byok, "openai_compatible", p.model.unwrap_or_default())),
            Some(p) => Some((KeySource::Byok, "anthropic", p.model.unwrap_or_else(|| code_review::provider::anthropic::DEFAULT_MODEL.to_string()))),
            None => {
                let c = hosted_provider(self.config.review.hosted.as_ref()?, &self.config.review.retry).ok()?;
                Some((c.key, c.name, c.provider.model().to_string()))
            }
        }
    }

    /// The owner's own key: opened here, or read from roll secrets as whoever chose it.
    async fn owner_key(&self, owner_id: &str, key: &store::OwnerKey) -> Result<String> {
        match key {
            store::OwnerKey::Sealed { sealed, .. } => {
                let sealer = self.ai.sealer.as_ref().ok_or_else(|| Error::Unprocessable("bring-your-own keys need ROLL_SECRET_KEY on the server".into()))?;
                sealer.open(owner_id, sealed).map_err(|e| Error::Unprocessable(e.to_string()))
            }
            store::OwnerKey::Reference { reference, maker } => {
                let owner = self.db.owner_by_id(owner_id)?.ok_or_else(|| Error::NotFound(format!("owner {owner_id}")))?;
                let secrets = self.secret_env.get().ok_or_else(|| Error::Unprocessable(format!("{}'s provider key is {reference}, and roll secrets isn't on this server", owner.name)))?;
                match secrets.owner_key(&owner.name, reference, maker).await {
                    Ok(v) => Ok(v.0),
                    Err(e) => Err(Error::Unprocessable(format!(
                        "{}'s provider key {reference} can't be read from roll secrets: {e:#}. Set the key again as someone who may reveal it (PUT /v1/code/owners/{}/review-provider)",
                        owner.name, owner.name
                    ))),
                }
            }
        }
    }

    /// The owner's own provider, else the hosted one. `byok_only`: the owner's or nothing.
    pub(crate) async fn choose_provider(&self, owner_id: &str, byok_only: bool) -> Result<Option<Chosen>> {
        let cfg = &self.config.review;
        if let Some(p) = self.db.owner_provider(owner_id)? {
            let key = self.owner_key(owner_id, &p.key).await?;
            // IP literals never reach the resolver: check them on every use too.
            if !self.private_providers_allowed()
                && let Some(u) = p.base_url.as_deref().and_then(|u| url::Url::parse(u).ok())
                && crate::review::apps::literal_private_host(&u)
            {
                return Err(Error::Unprocessable("the owner's provider base_url is a private address".into()));
            }
            let (provider, name): (Arc<dyn Provider>, &'static str) = match p.provider.as_str() {
                "openai_compatible" => {
                    let o = OpenAiCompatible::new(p.base_url.as_deref().unwrap_or_default(), &key, p.model.as_deref().unwrap_or_default())
                        .map_err(|e| Error::Unprocessable(e.to_string()))?
                        .with_http(self.byok_http()?)
                        .with_retry(cfg.retry.clone());
                    (Arc::new(o), "openai_compatible")
                }
                _ => {
                    let a = Anthropic::new(&key, p.model.as_deref())
                        .with_base_url(p.base_url.as_deref().unwrap_or(&cfg.anthropic_url))
                        .with_http(self.byok_http()?)
                        .with_retry(cfg.retry.clone());
                    (Arc::new(a), "anthropic")
                }
            };
            let secondary = p.secondary_model.clone().or_else(|| (name == "anthropic").then(|| code_review::provider::anthropic::DEFAULT_SECONDARY_MODEL.to_string()));
            return Ok(Some(Chosen { provider, key: KeySource::Byok, name, secondary_model: secondary }));
        }
        if byok_only {
            return Ok(None);
        }
        let Some(h) = &cfg.hosted else { return Ok(None) };
        Ok(Some(hosted_provider(h, &cfg.retry).map_err(|e| Error::Unprocessable(e.to_string()))?))
    }

    /// `PUT /owners/{owner}/review-provider`. `api_key` is the key itself (sealed here) or a
    /// `roll://ENV[/folder]/KEY` reference, bound to the caller by roll secrets (they must be able
    /// to reveal it) and read as them on every review.
    pub async fn set_owner_provider(&self, caller: &Caller, asker: &crate::SecretsAsker, owner: &str, body: &Value) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::Forbidden(format!("not allowed to configure {}", o.name)));
        }
        let s = |k: &str| body.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        let provider = s("provider").unwrap_or_else(|| "anthropic".into());
        let raw = body.get("api_key").and_then(Value::as_str).unwrap_or_default();
        if raw.len() > 4096 {
            return Err(Error::Invalid("api_key is too long".into()));
        }
        // roll secrets' own parser decides, on the value as sent (` roll://…` is an error).
        let reference = roll_secrets::Reference::parse(raw).map_err(|e| Error::Invalid(format!("api_key: {e}")))?.is_some();
        let key = s("api_key").ok_or_else(|| Error::Invalid("api_key is required".into()))?;
        let (base_url, model) = (s("base_url"), s("model"));
        // An owner's endpoint is the owner's to choose, but not this server's private network
        // (metadata, internal services): refused here when written, and on every connection.
        if let Some(u) = &base_url {
            let parsed = url::Url::parse(u).map_err(|e| Error::Invalid(format!("base_url: {e}")))?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(Error::Invalid("base_url can't carry credentials; set api_key".into()));
            }
            if !self.private_providers_allowed() && crate::review::apps::literal_private_host(&parsed) {
                return Err(Error::Invalid("base_url is a private address".into()));
            }
        }
        match provider.as_str() {
            "anthropic" => {
                if let Some(u) = &base_url
                    && !u.starts_with("https://")
                {
                    return Err(Error::Invalid("base_url must be https".into()));
                }
            }
            "openai_compatible" => {
                OpenAiCompatible::new(base_url.as_deref().unwrap_or_default(), &key, model.as_deref().unwrap_or_default()).map_err(|e| Error::Invalid(e.to_string()))?;
            }
            p => return Err(Error::Invalid(format!("provider is anthropic or openai_compatible, not {p}"))),
        }
        let key = if reference {
            let secrets = self.secret_env.get().ok_or_else(|| Error::Unprocessable("roll:// keys need roll secrets on this server".into()))?;
            let maker = secrets.bind_owner_key(&o.name, &key, asker).await?;
            store::OwnerKey::Reference { reference: key, maker }
        } else {
            let sealer = self.ai.sealer.as_ref().ok_or_else(|| {
                Error::Unprocessable(match &self.ai.sealer_error {
                    Some(e) => format!("bring-your-own keys are unavailable: {e}"),
                    None => "bring-your-own keys need ROLL_SECRET_KEY on the server".into(),
                })
            })?;
            store::OwnerKey::Sealed { sealed: sealer.seal(&o.id, &key), last4: code_review::secret::last4(&key) }
        };
        let row = store::OwnerProvider { provider, base_url, model, secondary_model: s("secondary_model"), key, updated_at: crate::db::now() };
        self.db.set_owner_provider(&o.id, Some(&row))?;
        self.owner_provider_view(caller, owner)
    }

    fn private_providers_allowed(&self) -> bool {
        self.config.allow_private_providers.unwrap_or(!self.config.locked())
    }

    /// The HTTP client for owners' own providers: no redirects, and (unless private providers
    /// are allowed) names that resolve to private addresses are refused on every connection, so
    /// DNS can't be rebound around the check made when the key was set.
    fn byok_http(&self) -> Result<reqwest::Client> {
        let mut b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if !self.private_providers_allowed() {
            b = b.dns_resolver(crate::review::apps::PublicOnly).no_proxy();
        }
        b.build().map_err(|e| Error::Internal(e.into()))
    }

    pub fn owner_provider_view(&self, caller: &Caller, owner: &str) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::NotFound(format!("review provider of {}", o.name)));
        }
        // No key of its own (hosted): the same shape with nulls, so the owner's own page doesn't
        // read a 404 (browsers log every one as an error). Outsiders still get the 404 above.
        let Some(p) = self.db.owner_provider(&o.id)? else {
            return Ok(json!({
                "owner": o.name, "provider": null, "base_url": null, "model": null,
                "secondary_model": null, "key_last4": null, "key_ref": null, "updated_at": null,
            }));
        };
        let (last4, reference) = match &p.key {
            store::OwnerKey::Sealed { last4, .. } => (Some(last4), None),
            store::OwnerKey::Reference { reference, .. } => (None, Some(reference)),
        };
        Ok(json!({
            "owner": o.name, "provider": p.provider, "base_url": p.base_url, "model": p.model,
            "secondary_model": p.secondary_model, "key_last4": last4, "key_ref": reference, "updated_at": p.updated_at,
        }))
    }

    pub fn clear_owner_provider(&self, caller: &Caller, owner: &str) -> Result<()> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::Forbidden(format!("not allowed to configure {}", o.name)));
        }
        self.db.set_owner_provider(&o.id, None)?;
        Ok(())
    }

    // ── billing ──

    pub fn billing_view(&self, caller: &Caller, owner: &str) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::NotFound(format!("billing of {}", o.name)));
        }
        let b = self.db.billing(&o.id)?;
        let month = month_of(crate::db::now());
        let (spent, _, _) = self.db.usage_month(&o.id, &month, "")?;
        Ok(json!({
            "owner": o.name,
            "monthly_cap_usd": b.monthly_cap_usd,
            "on_cap": b.on_cap,
            "month": month,
            "spent_usd": round2(spent),
            "remaining_usd": b.monthly_cap_usd.map(|c| round2((c - spent).max(0.0))),
            "updated_at": b.updated_at,
        }))
    }

    pub fn set_billing(&self, caller: &Caller, owner: &str, body: &Value) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::Forbidden(format!("not allowed to configure {}", o.name)));
        }
        let cur = self.db.billing(&o.id)?;
        let cap = match body.get("monthly_cap_usd") {
            None => cur.monthly_cap_usd,
            Some(Value::Null) => None,
            Some(v) => match v.as_f64() {
                Some(x) if x.is_finite() && x >= 0.0 => Some(x),
                _ => return Err(Error::Invalid("monthly_cap_usd is a number ≥ 0 or null".into())),
            },
        };
        let on_cap = match body.get("on_cap") {
            None | Some(Value::Null) => cur.on_cap,
            Some(Value::String(s)) if ["pause", "byok_fallback", "standard_only"].contains(&s.as_str()) => s.clone(),
            Some(_) => return Err(Error::Invalid("on_cap is pause, byok_fallback or standard_only".into())),
        };
        self.db.set_billing(&o.id, cap, &on_cap)?;
        self.billing_view(caller, owner)
    }

    pub fn usage_view(&self, caller: &Caller, owner: &str, month: Option<&str>) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::NotFound(format!("usage of {}", o.name)));
        }
        let month = match month {
            Some(m) if m.len() == 7 && m.as_bytes()[4] == b'-' && m.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit()) => m.to_string(),
            Some(m) => return Err(Error::Invalid(format!("month is YYYY-MM, not {m}"))),
            None => month_of(crate::db::now()),
        };
        let rows = self.db.usage_rows(&o.id, &month)?;
        let mut totals = json!({ "reviews": 0, "chats": 0, "price_usd": 0.0, "list_usd": 0.0, "provider_cost_usd": 0.0, "free_reviews": 0, "capped_reviews": 0,
            "tokens": { "input": 0, "output": 0, "cache_write": 0, "cache_read": 0 } });
        let mut by_repo: std::collections::BTreeMap<String, (u64, f64)> = Default::default();
        let mut by_mode: std::collections::BTreeMap<String, (u64, f64)> = Default::default();
        let mut by_key: std::collections::BTreeMap<String, (u64, f64)> = Default::default();
        let add = |v: &mut Value, k: &str, x: f64| v[k] = json!(v[k].as_f64().unwrap_or(0.0) + x);
        let inc = |v: &mut Value, k: &str, x: u64| v[k] = json!(v[k].as_u64().unwrap_or(0) + x);
        for u in &rows {
            // Other products' questions (`explain`) are priced and counted as chats.
            inc(&mut totals, if u.kind == "review" { "reviews" } else { "chats" }, 1);
            add(&mut totals, "price_usd", u.price_usd);
            add(&mut totals, "list_usd", u.list_usd);
            add(&mut totals, "provider_cost_usd", u.provider_cost_usd.unwrap_or(0.0));
            inc(&mut totals, "free_reviews", u.free as u64);
            inc(&mut totals, "capped_reviews", u.capped as u64);
            let t = &mut totals["tokens"];
            inc(t, "input", u.input_tokens);
            inc(t, "output", u.output_tokens);
            inc(t, "cache_write", u.cache_write_tokens);
            inc(t, "cache_read", u.cache_read_tokens);
            let e = by_repo.entry(u.repo_id.clone()).or_default();
            e.0 += 1;
            e.1 += u.price_usd;
            if u.kind == "review" {
                let e = by_mode.entry(u.mode.clone()).or_default();
                e.0 += 1;
                e.1 += u.price_usd;
            }
            let e = by_key.entry(u.key_source.clone()).or_default();
            e.0 += 1;
            e.1 += u.price_usd;
        }
        for k in ["price_usd", "list_usd", "provider_cost_usd"] {
            totals[k] = json!(round2(totals[k].as_f64().unwrap_or(0.0)));
        }
        let repos: Vec<Value> = by_repo
            .into_iter()
            .map(|(id, (n, p))| {
                let name = self.repo_by_id(&id).map(|r| r.full_name()).unwrap_or(id.clone());
                json!({ "repo": name, "repo_id": id, "count": n, "price_usd": round2(p) })
            })
            .collect();
        let modes: serde_json::Map<String, Value> = by_mode.into_iter().map(|(m, (n, p))| (m, json!({ "reviews": n, "price_usd": round2(p) }))).collect();
        let keys: serde_json::Map<String, Value> = by_key.into_iter().map(|(m, (n, p))| (m, json!({ "count": n, "price_usd": round2(p) }))).collect();
        let b = self.db.billing(&o.id)?;
        let spent = totals["price_usd"].as_f64().unwrap_or(0.0);
        Ok(json!({
            "owner": o.name,
            "month": month,
            "totals": totals,
            "by_repo": repos,
            "by_mode": modes,
            "by_key": keys,
            "cap": { "monthly_cap_usd": b.monthly_cap_usd, "on_cap": b.on_cap, "remaining_usd": b.monthly_cap_usd.map(|c| round2((c - spent).max(0.0))) },
            "recent": rows.iter().take(25).collect::<Vec<_>>(),
        }))
    }

    // ── triggers ──

    /// A change opened, got a new revision or was marked ready: review it if the repo's
    /// reviewer is on (and, when it's required, owe the change a review).
    pub(crate) fn ai_on_change(&self, r: &RepoRow, c: &Change) {
        let Some(me) = self.me.upgrade() else { return };
        let (r, c) = (r.clone(), c.clone());
        tokio::spawn(async move {
            if let Err(e) = me.ai_change(&r, &c).await {
                tracing::warn!(change = %c.id, error = %e, "scheduling roll's review");
            }
        });
    }

    async fn ai_change(&self, r: &RepoRow, c: &Change) -> Result<()> {
        if c.state != ChangeState::Open {
            return Ok(());
        }
        let (s, ..) = self.reviewer_settings(r).await;
        if !s.enabled {
            return Ok(());
        }
        if s.required {
            self.request_review(r, c, &Reviewer::roll(), true, None)?;
        }
        let eligible = s.auto_review && (!c.draft || s.drafts) && (c.trusted || c.run_approved) && !self.db.ai_paused(&c.id)?;
        if eligible {
            self.enqueue_review(r, c, None, false, None)?;
        }
        Ok(())
    }

    /// Queue a review of the change (one queued review per change: later revisions fold in).
    pub(crate) fn enqueue_review(&self, r: &RepoRow, c: &Change, mode: Option<Mode>, full: bool, by: Option<&str>) -> Result<store::Job> {
        if let Some(j) = self.db.queued_review_job(&c.id)?
            && mode.is_none()
            && !full
        {
            return Ok(j);
        }
        let id = new_id("aij");
        self.db.insert_ai_job(&id, &r.id, &c.id, "review", mode.map(|m| m.as_str()), full, None, by)?;
        self.ai.wake.notify_one();
        self.db.ai_job(&id)?.ok_or_else(|| Error::NotFound(format!("job {id}")))
    }

    /// `POST /changes/{id}/ai-review`.
    pub async fn request_ai_review(&self, caller: &Caller, r: &RepoRow, c: &Change, body: &Value) -> Result<store::Job> {
        self.check_write(caller, r)?;
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        let mode = match body.get("mode").and_then(Value::as_str) {
            None | Some("auto") => None,
            Some(m) => Some(Mode::parse(m).ok_or_else(|| Error::Invalid("mode is auto, standard, deep or max".into()))?),
        };
        let full = body.get("full").and_then(Value::as_bool).unwrap_or(false);
        let (s, ..) = self.reviewer_settings(r).await;
        if s.required {
            self.request_review(r, c, &Reviewer::roll(), true, None)?;
        }
        self.enqueue_review(r, c, mode, full, caller.identity().as_deref())
    }

    /// A comment was written in a thread: run its `@roll` command, if any. Only writers can
    /// command roll (replies cost the owner money).
    pub(crate) fn ai_on_comment(&self, caller: &Caller, r: &RepoRow, c: &Change, th: &Thread, comment_id: &str) {
        let Some(cm) = th.comments.iter().find(|x| x.id == comment_id) else { return };
        if cm.author.kind == ReviewerKind::Roll {
            return;
        }
        let Some(cmd) = commands::parse(&cm.body) else { return };
        if self.check_write(caller, r).is_err() {
            tracing::debug!(change = %c.id, "ignoring @roll from someone without write access");
            return;
        }
        if let Err(e) = self.command_in_thread(r, c, th, &cm.author, &crate::hosts::commands::Who::Roll(caller.clone()), cmd) {
            tracing::warn!(change = %c.id, error = %e, "@roll command");
        }
    }

    /// Run a command written in a thread and answer in it.
    pub(crate) fn command_in_thread(&self, r: &RepoRow, c: &Change, th: &Thread, by: &Reviewer, who: &crate::hosts::commands::Who, cmd: commands::Command) -> Result<()> {
        if let Some(reply) = self.run_command_now(r, c, Some(th), by, who, cmd)? {
            self.roll_reply(r, c, th, &reply)?;
        }
        Ok(())
    }

    fn roll_reply(&self, r: &RepoRow, c: &Change, th: &Thread, body: &str) -> Result<Thread> {
        self.reply(r, c, th, &Reviewer::roll(), body, &crate::review::Origin::ROLL)
    }

    /// Commands that need no model run right away and return roll's answer; the rest become
    /// jobs (which answer in their thread). `th` is `None` for a comment on a pull request's
    /// conversation (GitHub), where commands about particular lines can't run. `who` is whoever
    /// wrote it, for a command that reaches another repo.
    pub(crate) fn run_command_now(&self, r: &RepoRow, c: &Change, th: Option<&Thread>, by: &Reviewer, who: &crate::hosts::commands::Who, cmd: commands::Command) -> Result<Option<String>> {
        use commands::Command::*;
        let reply = match cmd {
            Review { mode, full } => {
                self.db.set_ai_paused(&c.id, None)?;
                self.enqueue_review(r, c, mode, full, Some(&by.display()))?;
                let what = match (full, mode) {
                    (true, Some(m)) => format!("a full {} review", m.as_str()),
                    (true, None) => "a full review".into(),
                    (false, Some(m)) => format!("a {} review of what changed", m.as_str()),
                    (false, None) => "a review of what changed".into(),
                };
                format!("On it: {what}.")
            }
            Pause => {
                self.db.set_ai_paused(&c.id, Some(&by.display()))?;
                "Paused: I won't review new revisions of this change until someone says `@roll resume`.".into()
            }
            Resume => {
                self.db.set_ai_paused(&c.id, None)?;
                "Resumed: I'll review new revisions again.".into()
            }
            Resolve => {
                let mut n = 0;
                for t in self.db.threads(&c.id)? {
                    if !t.resolved && t.comments.first().is_some_and(|x| x.author.kind == ReviewerKind::Roll) {
                        self.set_resolved(r, c, &t, by, true)?;
                        n += 1;
                    }
                }
                format!("Resolved {n} of my threads on this change.")
            }
            Learn(text) => {
                let id = new_id("lrn");
                self.db.insert_learning(&id, &r.id, None, &text, "command", &by.display(), th.map(|t| t.id.as_str()))?;
                format!("Got it — I'll remember for future reviews: _{}_", text.trim())
            }
            // A call to the preview backend (async): done in the background, answered in the
            // thread when it's done. A pull request's conversation runs it where it's read.
            Preview(action) => {
                let (Some(th), Some(me)) = (th, self.me.upgrade()) else { return Ok(Some("`@roll preview …` works in a thread or the pull request's conversation.".into())) };
                let (r, c, th, by, who) = (r.clone(), c.clone(), th.clone(), by.display(), who.clone());
                tokio::spawn(async move {
                    let reply = crate::hosts::commands::preview(&me, &c, action, &by, &who).await;
                    if let Err(e) = me.roll_reply(&r, &c, &th, &reply) {
                        tracing::warn!(change = %c.id, error = %e, "@roll preview's answer");
                    }
                });
                return Ok(None);
            }
            // A host's comment approves before it gets here (`hosts::commands`); in roll it's the
            // change's approve-run, which needs a manager of the repo.
            ApproveRun => "Approve running this head on the change in roll (approve-run), or with `@roll preview approve` on its pull request.".into(),
            Explain | Fix | Ask(_) => {
                let Some(th) = th else {
                    return Ok(Some("`@roll explain`, `@roll fix` and questions work in an inline comment on the lines you mean.".into()));
                };
                let (kind, extra) = match &cmd {
                    Explain => ("explain", Value::Null),
                    Fix => ("fix", Value::Null),
                    Ask(q) => ("ask", json!(q)),
                    _ => unreachable!(),
                };
                let id = new_id("aij");
                let command = json!({ "command": kind, "text": extra, "thread": th.id, "by": by });
                self.db.insert_ai_job(&id, &r.id, &c.id, "command", None, false, Some(&command), Some(&by.display()))?;
                self.ai.wake.notify_one();
                return Ok(None);
            }
        };
        Ok(Some(reply))
    }

    // ── learnings ──

    /// A thread roll opened was resolved: if the person explained why in a reply, remember it.
    pub(crate) fn ai_on_resolved(&self, r: &RepoRow, th: &Thread, by: &Reviewer) {
        if by.kind == ReviewerKind::Roll || !th.comments.first().is_some_and(|x| x.author.kind == ReviewerKind::Roll) {
            return;
        }
        if self.db.learning_for_thread(&th.id).unwrap_or(true) {
            return;
        }
        // The reason is someone's who may decide on the repo: a learning steers every later review,
        // and roll's approval can count toward landing, so a reply from outside (a fork's author, a
        // GitHub commenter who can't push, a signed-in reader) never becomes one.
        let Some(reason) = th.comments.iter().rev().find(|x| x.author.kind != ReviewerKind::Roll && !x.outside && commands::parse(&x.body).is_none()) else { return };
        let finding = th.comments[0].body.lines().next().unwrap_or_default().trim_start_matches("**").to_string();
        let text = format!("A finding like \"{}\" in {} was dismissed: {}", finding.replace("** ·", ":").trim(), th.path, reason.body.trim());
        let text: String = text.chars().take(1000).collect();
        if let Err(e) = self.db.insert_learning(&new_id("lrn"), &r.id, None, &text, "resolved", &by.display(), Some(&th.id)) {
            tracing::warn!(error = %e, "recording a learning");
        }
    }

    /// A repo's learnings, each with whether it may hold an outsider's words: until #639 a resolved
    /// thread's learning took the latest reply, whoever wrote it. Its thread still says whose that
    /// was (the stored reason is the start of that reply's text); a learning whose thread is gone
    /// can't be told, so it counts as outside. roll's reviewer leaves those out (a learning steers
    /// every later review), and the route marks them, which MCP's lockdown withholds.
    pub fn learnings_marked(&self, repo_id: &str) -> Result<Vec<(store::Learning, bool)>> {
        let mut out = Vec::new();
        for l in self.db.learnings(repo_id)? {
            let outside = l.source == "resolved"
                && match (l.thread.as_deref(), l.text.split_once(" was dismissed: ")) {
                    (Some(t), Some((_, reason))) => self.db.thread(t)?.is_none_or(|th| {
                        th.comments.iter().any(|c| c.outside && c.author.kind != ReviewerKind::Roll && !reason.is_empty() && c.body.trim().starts_with(reason))
                    }),
                    _ => true,
                };
            out.push((l, outside));
        }
        Ok(out)
    }

    /// The learnings roll's reviewer reads: none that may hold an outsider's words.
    pub(crate) fn trusted_learnings(&self, repo_id: &str) -> Result<Vec<store::Learning>> {
        Ok(self.learnings_marked(repo_id)?.into_iter().filter(|(_, outside)| !outside).map(|(l, _)| l).collect())
    }

    /// A roll review was dismissed with a reason: remember it.
    pub(crate) fn ai_on_dismissed(&self, r: &RepoRow, reviewer: &Reviewer, by: &str, reason: &str) {
        if reviewer.kind != ReviewerKind::Roll || reason.trim().is_empty() {
            return;
        }
        let text: String = format!("A review was dismissed: {}", reason.trim()).chars().take(1000).collect();
        if let Err(e) = self.db.insert_learning(&new_id("lrn"), &r.id, None, &text, "dismissed", by, None) {
            tracing::warn!(error = %e, "recording a learning");
        }
    }

    pub fn add_learning(&self, r: &RepoRow, caller: &Caller, body: &Value) -> Result<store::Learning> {
        self.check_write(caller, r)?;
        let text = body.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("text is required".into()))?;
        if text.len() > 2000 {
            return Err(Error::Invalid("text is longer than 2000 characters".into()));
        }
        let path = body.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty());
        let id = new_id("lrn");
        self.db.insert_learning(&id, &r.id, path, text, "api", &caller.identity().unwrap_or_default(), None)?;
        self.db.learnings(&r.id)?.into_iter().find(|l| l.id == id).ok_or_else(|| Error::NotFound(id))
    }

    pub fn delete_learning(&self, r: &RepoRow, caller: &Caller, id: &str) -> Result<()> {
        self.check_write(caller, r)?;
        if !self.db.delete_learning(&r.id, id)? {
            return Err(Error::NotFound(format!("learning {id}")));
        }
        Ok(())
    }

    pub(crate) fn is_public(r: &RepoRow) -> bool {
        r.visibility == Visibility::Public
    }

    /// Start the reviewer: the job runner and the index updater. Idempotent.
    pub fn start_reviewer(self: &Arc<Self>) {
        if self.ai.started.swap(true, Ordering::SeqCst) {
            return;
        }
        // In a cluster other nodes' jobs are running: each repo's jobs start over when a node
        // takes the repo over (`cluster::Code::acquired`).
        let requeued = if self.cluster().is_some() { Ok(0) } else { self.db.requeue_running_ai_jobs() };
        match requeued {
            Ok(n) if n > 0 => tracing::info!(jobs = n, "restarting reviews that were running"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "requeueing reviews"),
        }
        let me = self.clone();
        tokio::spawn(async move { me.run_jobs().await });
        if self.ai.index.is_some() {
            let me = self.clone();
            tokio::spawn(async move { me.run_indexer().await });
            if self.cluster().is_some() {
                let me = self.clone();
                tokio::spawn(async move { me.run_index_copies().await });
            }
        }
    }
}

pub(crate) fn hosted_provider(h: &Hosted, retry: &RetryPolicy) -> anyhow::Result<Chosen> {
    Ok(match h.provider.as_str() {
        "openai_compatible" => {
            let o = OpenAiCompatible::new(h.base_url.as_deref().unwrap_or_default(), &h.api_key, h.model.as_deref().unwrap_or_default())?.with_retry(retry.clone());
            Chosen { provider: Arc::new(o), key: KeySource::Hosted, name: "openai_compatible", secondary_model: h.secondary_model.clone() }
        }
        _ => {
            let mut a = Anthropic::new(&h.api_key, h.model.as_deref()).with_retry(retry.clone());
            if let Some(u) = &h.base_url {
                a = a.with_base_url(u);
            }
            Chosen {
                provider: Arc::new(a),
                key: KeySource::Hosted,
                name: "anthropic",
                secondary_model: h.secondary_model.clone().or_else(|| Some(code_review::provider::anthropic::DEFAULT_SECONDARY_MODEL.to_string())),
            }
        }
    })
}

pub(crate) fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_from_env() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string());
        let c = AiConfig::from_lookup(env(&[
            ("ANTHROPIC_API_KEY", "sk-1-hosted-key"),
            ("ROLL_REVIEW_MODEL", "claude-sonnet-5-5"),
            ("ROLL_REVIEW_CONCURRENCY", "4"),
        ]));
        let shown = format!("{c:?}");
        assert!(!shown.contains("hosted-key") && !shown.contains("server-secret") && shown.contains("claude-sonnet-5-5"), "{shown}");
        let h = c.hosted.unwrap();
        assert_eq!((h.provider.as_str(), h.api_key.as_str(), h.model.as_deref()), ("anthropic", "sk-1-hosted-key", Some("claude-sonnet-5-5")));
        assert_eq!(c.concurrency, 4);
        let o = AiConfig::from_lookup(env(&[
            ("ROLL_REVIEW_PROVIDER", "openai_compatible"),
            ("ROLL_REVIEW_OPENAI_BASE_URL", "https://openrouter.ai/api/v1"),
            ("ROLL_REVIEW_OPENAI_API_KEY", "sk-or"),
            ("ROLL_REVIEW_OPENAI_MODEL", "x/y"),
            ("ROLL_REVIEW_MODEL_RATES", "x/y=1/2/0.1"),
        ]));
        let h = o.hosted.unwrap();
        assert_eq!((h.provider.as_str(), h.model.as_deref()), ("openai_compatible", Some("x/y")));
        assert_eq!(o.model_rates[0].0, "x/y");
        assert!(AiConfig::from_lookup(|_| None).hosted.is_none());
        assert_eq!(month_of(0), "1970-01");
        assert_eq!(month_of(1_792_540_800), "2026-10");
    }

    /// control.db in `dir` (or its Postgres schema with `ROLL_CODE_TEST_DATABASE`); opening the
    /// same `dir` again is another node on the same database, with connections of its own.
    fn node(dir: &std::path::Path) -> crate::db::Db {
        let sql = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("control.db")), "control").unwrap();
        crate::db::Db::open(sql).unwrap()
    }

    /// A metered review: `price` charged, free or not.
    fn metered(db: &crate::db::Db, owner: &str, month: &str, price: f64, free: bool) {
        db.insert_usage(&usage(owner, month, price, free)).unwrap();
    }

    fn usage(owner: &str, month: &str, price: f64, free: bool) -> store::UsageRow {
        store::UsageRow {
            id: new_id("use"),
            owner_id: owner.into(),
            repo_id: "repo_1".into(),
            change_id: None,
            review_id: None,
            kind: "review".into(),
            mode: "standard".into(),
            chosen_by: "settings".into(),
            reasons: Vec::new(),
            speed: "balanced".into(),
            provider: "anthropic".into(),
            model: "m".into(),
            key_source: "hosted".into(),
            files_reviewed: 1,
            input_tokens: 0,
            output_tokens: 0,
            cache_write_tokens: 0,
            cache_read_tokens: 0,
            provider_cost_usd: None,
            list_usd: 0.25,
            price_usd: price,
            free,
            capped: false,
            human_author: false,
            author: "agent:x".into(),
            public: true,
            month: month.into(),
            created_at: crate::db::now(),
        }
    }

    fn review(rates: &Rates) -> impl Fn(u32) -> pricing::Price + '_ {
        use code_review::pricing::{Month, PriceInput, price};
        move |free_used: u32| {
            let input = PriceInput { kind: pricing::Kind::Review, mode: Mode::Standard, key: KeySource::Hosted, files: 1, public_repo: true, human_author: false };
            price(rates, &input, &Month { public_free_used: free_used, author_standard_charged: 0.0 })
        }
    }

    /// 32 jobs reserving at once, spread over `nodes` (handles on one database), never hold more
    /// than the cap, nor more free reviews than are left; dropping releases both.
    fn contend(nodes: &[crate::db::Db]) {
        use std::sync::Barrier;
        const MONTH: &str = "2026-10";
        let rates = Rates { public_free_reviews: 5, ..Rates::default() };
        // 2 of the month's 5 free reviews are used and $0.25 is spent; the cap is $2.
        metered(&nodes[0], "own_1", MONTH, 0.0, true);
        metered(&nodes[0], "own_1", MONTH, 0.0, true);
        metered(&nodes[0], "own_1", MONTH, 0.25, false);
        let barrier = Barrier::new(32);
        let granted: Vec<(bool, f64)> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..32)
                .map(|i| {
                    let (db, barrier, rates) = (&nodes[i % nodes.len()], &barrier, &rates);
                    s.spawn(move || {
                        barrier.wait();
                        let g = Reservation::take(db, "own_1", MONTH, Some(2.0), 60_000, review(rates)).unwrap();
                        let out = g.as_ref().map(|g| (g.free, g.usd));
                        // Hold every reservation until all 32 have tried.
                        barrier.wait();
                        out
                    })
                })
                .collect();
            hs.into_iter().filter_map(|h| h.join().unwrap()).collect()
        });
        let free = granted.iter().filter(|g| g.0).count();
        let paid: f64 = granted.iter().map(|g| g.1).sum();
        assert_eq!(free, 3, "the 3 free reviews left, no more");
        assert_eq!(granted.len() - free, 7, "$1.75 of room at $0.25 each");
        assert!(0.25 + paid <= 2.0 + 1e-9, "spent {paid}");
        for db in nodes {
            assert_eq!(db.reserved("own_1", i64::MIN).unwrap(), (0.0, 0), "released on drop, seen from every node");
        }
        // No cap: everything is granted, still counting free reviews.
        for _ in 0..4 {
            metered(&nodes[0], "own_2", MONTH, 0.0, true);
        }
        let a = Reservation::take(&nodes[0], "own_2", MONTH, None, 60_000, review(&rates)).unwrap().unwrap();
        let b = Reservation::take(nodes.last().unwrap(), "own_2", MONTH, None, 60_000, review(&rates)).unwrap().unwrap();
        assert!(a.free && !b.free, "the 5th free review is taken by a running job");
        drop((a, b));
        assert_eq!(nodes[0].reserved("own_2", i64::MIN).unwrap(), (0.0, 0));
    }

    /// The same race with the jobs on two nodes (two handles on one database, each with its own
    /// connections): what one node holds counts on the other.
    #[test]
    fn reservations_hold_the_cap_across_nodes() {
        let dir = tempfile::tempdir().unwrap();
        contend(&[node(dir.path()), node(dir.path())]);
    }

    /// A node that dies while its job runs leaves a reservation nobody releases or renews: it
    /// counts against the cap until it lapses, then not at all.
    #[test]
    fn reservations_of_a_dead_node_lapse() {
        const MONTH: &str = "2026-10";
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (node(dir.path()), node(dir.path()));
        let rates = Rates { public_free_reviews: 0, ..Rates::default() };
        // Long enough for the checks below on a busy database; then waited out.
        let held = Reservation::take(&a, "own_1", MONTH, Some(0.25), 3_000, review(&rates)).unwrap().unwrap();
        assert_eq!(held.usd, 0.25);
        // "Dies": never dropped, never renewed (no runtime here).
        std::mem::forget(held);
        assert!(Reservation::take(&b, "own_1", MONTH, Some(0.25), 3_000, review(&rates)).unwrap().is_none(), "held by the dead node");
        let now = b.sql().now_ms().unwrap();
        assert_eq!(b.reserved("own_1", now).unwrap().0, 0.25);
        let expires: i64 = b.sql().query_row("SELECT MAX(expires_at) FROM ai_reservations WHERE owner_id = 'own_1'", (), |r| r.get(0)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis((expires - now).max(0) as u64 + 100));
        let now = b.sql().now_ms().unwrap();
        assert_eq!(b.reserved("own_1", now).unwrap(), (0.0, 0), "lapsed");
        let mut g = Reservation::take(&b, "own_1", MONTH, Some(0.25), 60_000, review(&rates)).unwrap().expect("room again");
        // Metered: the usage and the release are one transaction, so the spend counts once.
        b.meter(&usage("own_1", MONTH, 0.25, false), Some(g.id())).unwrap();
        g.settled();
        drop(g);
        assert_eq!(b.reserved("own_1", i64::MIN).unwrap(), (0.0, 0));
        assert_eq!(a.usage_month("own_1", MONTH, "").unwrap().0, 0.25);
        assert!(Reservation::take(&a, "own_1", MONTH, Some(0.25), 60_000, review(&rates)).unwrap().is_none(), "the cap is spent");
    }
}

//! roll's reviewer reads a change's preview results (docs/code/reviews.md, "Preview results";
//! docs/previews.md, "The verdict"): the facts roll previews reported onto the change
//! (`Change.preview`), at the head being reviewed, go beside the diff. When they come after roll
//! reviewed that head (the usual case: pictures take longer than a diff), a small job of its own
//! reads them: the facts and the diff's file list and hunk headers on the secondary model, never
//! the review again. Its read goes onto that head's review; it adds no findings and leaves the
//! verdict alone.

use super::run::{provider_error, status_str};
use super::store::{Job, UsageRow};
use super::{human_author, month_of};
use crate::model::{Change, ChangeState, RepoRow, UNTAKEN_STORIES};
use crate::review::{Review, ReviewerKind};
use crate::{Code, Result, new_id};
use code_review::preview::{self, FileSummary, PageFact, PreviewFacts};
use code_review::pricing::{self, KeySource};
use code_review::settings::ReviewerSettings;
use code_review::{Engine, engine, glob};
use code_store::ChangesetId;
use serde_json::{Value, json};

/// Who asks for the read of results that came late (`ai_jobs.requested_by`).
pub(crate) const PREVIEW_TRIGGER: &str = "roll previews";
/// The job that reads them (`ai_jobs.kind`), and what it's metered as (`ai_usage.kind`).
pub(crate) const PREVIEW_READ: &str = "preview_read";

/// A head roll reviewed before its preview had results: what a late read needs.
struct Owed {
    r: RepoRow,
    c: Change,
    head: ChangesetId,
    facts: PreviewFacts,
    settings: ReviewerSettings,
    /// roll's review of that head, still without a read.
    review: Review,
}

fn unread(v: &Review) -> bool {
    v.ai.as_ref().is_some_and(|a| a.get("preview").is_none_or(Value::is_null))
}

/// The change's preview results at `head` (a changeset's hex), when its preview is at that head
/// and has any: as whoever reads the review may read them.
pub(crate) fn preview_facts(r: &RepoRow, c: &Change, head: &str) -> Option<PreviewFacts> {
    let c = crate::preview_readers::for_a_review(r, c);
    let e = c.preview.as_ref()?.environment.as_ref()?;
    if e.head.as_deref() != Some(head) {
        return None;
    }
    let base = e.base_change.as_ref();
    // Pictures taken at an earlier head say nothing about this one.
    let visual = e.visual_review.as_ref().filter(|v| v.head.as_deref().is_none_or(|h| h == head));
    let f = PreviewFacts {
        head: head.to_string(),
        against: visual.map(|v| v.branch.clone()).or_else(|| base.map(|b| b.branch.clone())).unwrap_or_default(),
        visual: visual.map(|v| v.state.clone()).unwrap_or_default(),
        pages: visual
            .map(|v| {
                v.pages
                    .iter()
                    .filter(|p| p.path != UNTAKEN_STORIES)
                    .map(|p| PageFact {
                        page: if p.path.is_empty() { "/".into() } else { p.path.clone() },
                        changed_percent: p.percent,
                        review: if p.by.is_some() { "accepted" } else { "waiting" }.into(),
                        moves_by_itself: p.unstable,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        words_added: base.and_then(|b| b.text.as_ref()).map(|t| t.added.clone()).unwrap_or_default(),
        words_removed: base.and_then(|b| b.text.as_ref()).map(|t| t.removed.clone()).unwrap_or_default(),
        words_added_n: base.and_then(|b| b.text.as_ref()).map(|t| t.added_n).unwrap_or_default(),
        words_removed_n: base.and_then(|b| b.text.as_ref()).map(|t| t.removed_n).unwrap_or_default(),
        api_breaking: base.map(|b| b.api_breaking.clone()).unwrap_or_default(),
        migration_risks: e.schema_risks.clone(),
    };
    (!f.is_empty()).then_some(f)
}

impl Code {
    /// roll previews reported the change's preview: if it brought changed pages at a head roll
    /// already reviewed without them, queue the job that reads them.
    pub(crate) fn ai_on_preview(&self, change_id: &str) {
        let Some(me) = self.me.upgrade() else { return };
        let id = change_id.to_string();
        tokio::spawn(async move {
            if let Err(e) = me.preview_read_owed(&id).await {
                tracing::warn!(change = %id, error = %e, "scheduling roll's read of the preview's results");
            }
        });
    }

    /// The change's open, trusted, automatically reviewed head has changed pages roll's review
    /// of it didn't read. `None` otherwise: nothing is owed.
    async fn preview_read_due(&self, change_id: &str) -> Result<Option<Owed>> {
        let c = self.change_or_404(change_id)?;
        if c.state != ChangeState::Open {
            return Ok(None);
        }
        let r = self.repo_by_id(&c.repo_id)?;
        let Some(head) = self.store.resolve(&r.id, &c.head)? else { return Ok(None) };
        let Some(facts) = preview_facts(&r, &c, &head.to_string()) else { return Ok(None) };
        if facts.pages.is_empty() {
            return Ok(None);
        }
        let (settings, ..) = self.reviewer_settings(&r).await;
        if !settings.enabled || !settings.auto_review || (c.draft && !settings.drafts) || !(c.trusted || c.run_approved) || self.db.ai_paused(&c.id)? {
            return Ok(None);
        }
        // Only a head roll reviewed already: a review still to come reads them itself.
        let reviews = self.reviews_view(&c)?;
        let Some(review) = reviews.into_iter().rev().find(|v| v.reviewer.kind == ReviewerKind::Roll && !v.dismissed && v.ai.is_some()) else { return Ok(None) };
        if review.head != crate::cs_id(&head) || !unread(&review) {
            return Ok(None);
        }
        Ok(Some(Owed { r, c, head, facts, settings, review }))
    }

    /// Queue the read of a preview's results that came after the head's review, once: not while
    /// one waits, nor while a review waits (it reads them itself).
    pub(crate) async fn preview_read_owed(&self, change_id: &str) -> Result<()> {
        let Some(o) = self.preview_read_due(change_id).await? else { return Ok(()) };
        if self.db.queue_preview_read(&new_id("aij"), &o.r.id, &o.c.id, PREVIEW_TRIGGER)? {
            self.ai.wake.notify_one();
        }
        Ok(())
    }

    /// The diff since the merge base as a late read gets it: every changed file, and the hunk
    /// headers of the ones a review would read (not ignored, not binary, within `max_files`).
    async fn diff_summary(&self, r: &RepoRow, head: &ChangesetId, settings: &ReviewerSettings) -> Result<Option<Vec<FileSummary>>> {
        let Some(mb) = self.merge_base(r, head)? else { return Ok(None) };
        let mut files = Vec::new();
        let mut read = 0;
        for d in &self.store.compare(&r.id, &mb, head)? {
            let (path, status) = (d.path.to_string(), status_str(d.status));
            if glob::any(&settings.ignore, &path) {
                files.push(FileSummary::unread(path, status, engine::IGNORED));
                continue;
            }
            if read >= settings.max_files as usize {
                files.push(FileSummary::unread(path, status, &format!("past the first {} files (max_files)", settings.max_files)));
                continue;
            }
            read += 1;
            let patch = self.store.unified_diff(&r.id, d).await?;
            files.push(match patch.starts_with("Binary files") {
                true => FileSummary::unread(path, status, "binary"),
                false => FileSummary::of(path, status, &patch),
            });
        }
        Ok(Some(files))
    }

    /// Read a preview's results that came after roll reviewed the head (`preview_read`): one small
    /// request, its read written onto that review (`ai.preview`, and its lines under the body's
    /// header), metered on its own tokens. The review's findings and verdict stay as they are.
    pub(crate) async fn run_preview_read_job(&self, j: &Job) -> Result<(&'static str, Option<String>)> {
        const SKIPPED: (&str, Option<String>) = ("skipped", None);
        let Some(Owed { r, c, head, facts, settings, review }) = self.preview_read_due(&j.change_id).await? else { return Ok(SKIPPED) };
        // A review still to come reads them itself.
        if self.db.queued_review_job(&c.id)?.is_some() {
            return Ok(SKIPPED);
        }
        let Some(files) = self.diff_summary(&r, &head, &settings).await? else { return Ok(SKIPPED) };
        let Some(mut chosen) = self.choose_provider(&r.owner_id, false).await? else { return Ok(SKIPPED) };
        // Hosted spend is held at the most a read costs before the model is called, like a reply's.
        let rates = &self.config.review.rates;
        let month = month_of(crate::db::now());
        let mut reservation = None;
        if chosen.key == KeySource::Hosted {
            let billing = self.db.billing(&r.owner_id)?;
            match self.reserve(&r.owner_id, &month, billing.monthly_cap_usd, |_| pricing::preview_read(rates, KeySource::Hosted, None))? {
                Some(g) => reservation = Some(g),
                // At the cap: on the owner's key when that's the rule, else not at all (advice
                // nobody asked for isn't worth a comment saying so).
                None => match (billing.on_cap.as_str(), self.choose_provider(&r.owner_id, true).await?) {
                    ("byok_fallback", Some(b)) => chosen = b,
                    _ => return Ok(SKIPPED),
                },
            }
        }
        let engine = Engine::new(chosen.provider.clone(), chosen.secondary_model.clone());
        let late = engine.read_preview(&c.title, &c.body, &facts, &files, &settings).await.map_err(provider_error)?;
        let cost = pricing::provider_cost(&late.model, &late.usage, &self.config.review.model_rates);
        let price = pricing::preview_read(rates, chosen.key, cost);

        // Onto the head's review, unless the change moved on or a review read them meanwhile.
        let still = self.preview_read_due(&c.id).await?.is_some_and(|o| o.review.id == review.id && o.head == head);
        if still {
            let mut ai = review.ai.clone().unwrap_or_else(|| json!({}));
            ai["preview"] = json!(late.read);
            ai["preview_read"] = json!({
                "provider": chosen.name,
                "model": late.model,
                "key": chosen.key.as_str(),
                "tokens": { "input": late.usage.input_tokens, "output": late.usage.output_tokens, "cache_write": late.usage.cache_write_tokens, "cache_read": late.usage.cache_read_tokens },
                "price_usd": price.charged_usd,
                "list_price_usd": price.list_usd,
                "unanswered": late.unanswered,
                "left_out": late.left_out,
            });
            self.db.set_review_read(&review.id, &ai, &preview::insert_lines(&review.body, &preview::render_late(&late)))?;
            if let Some(v) = self.db.review(&review.id)? {
                self.emit(&r.id, "review", serde_json::to_value(&v).unwrap_or_default());
            }
        }
        // The tokens were used either way.
        let usage = UsageRow {
            id: new_id("use"),
            owner_id: r.owner_id.clone(),
            repo_id: r.id.clone(),
            change_id: Some(c.id.clone()),
            review_id: Some(review.id.clone()),
            kind: PREVIEW_READ.into(),
            mode: "standard".into(),
            chosen_by: PREVIEW_READ.into(),
            reasons: Vec::new(),
            speed: settings.speed.as_str().into(),
            provider: chosen.name.into(),
            model: late.model.clone(),
            key_source: chosen.key.as_str().into(),
            files_reviewed: 0,
            input_tokens: late.usage.input_tokens,
            output_tokens: late.usage.output_tokens,
            cache_write_tokens: late.usage.cache_write_tokens,
            cache_read_tokens: late.usage.cache_read_tokens,
            provider_cost_usd: cost,
            list_usd: price.list_usd,
            price_usd: price.charged_usd,
            free: false,
            capped: false,
            human_author: human_author(self, &c),
            author: c.author.clone(),
            public: Self::is_public(&r),
            month,
            created_at: crate::db::now(),
        };
        self.meter(&usage, reservation.as_mut())?;
        Ok(if still { ("done", Some(review.id)) } else { SKIPPED })
    }
}

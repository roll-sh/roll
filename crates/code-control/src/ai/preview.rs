//! roll's reviewer reads a change's preview results (docs/code/reviews.md, "Preview results";
//! docs/previews.md, "The verdict"): the facts roll previews reported onto the change
//! (`Change.preview`), at the head being reviewed, go beside the diff. When they come after roll
//! reviewed that head, the change gets one more review there that reads them.

use crate::model::{Change, ChangeState, UNTAKEN_STORIES};
use crate::{Code, Result};
use code_review::preview::{PageFact, PreviewFacts};

/// Who asks for the review that reads results which came late (`ai_jobs.requested_by`).
pub(crate) const PREVIEW_TRIGGER: &str = "roll previews";

/// The change's preview results at `head` (a changeset's hex), when its preview is at that head
/// and has any.
pub(crate) fn preview_facts(c: &Change, head: &str) -> Option<PreviewFacts> {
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
    /// already reviewed without them, review that head once more so the review reads them.
    pub(crate) fn ai_on_preview(&self, change_id: &str) {
        let Some(me) = self.me.upgrade() else { return };
        let id = change_id.to_string();
        tokio::spawn(async move {
            if let Err(e) = me.preview_read_owed(&id).await {
                tracing::warn!(change = %id, error = %e, "scheduling roll's review of the preview's results");
            }
        });
    }

    pub(crate) async fn preview_read_owed(&self, change_id: &str) -> Result<()> {
        let c = self.change_or_404(change_id)?;
        if c.state != ChangeState::Open {
            return Ok(());
        }
        let r = self.repo_by_id(&c.repo_id)?;
        let Some(head) = self.store.resolve(&r.id, &c.head)? else { return Ok(()) };
        let Some(facts) = preview_facts(&c, &head.to_string()) else { return Ok(()) };
        if facts.pages.is_empty() {
            return Ok(());
        }
        let (s, ..) = self.reviewer_settings(&r).await;
        if !s.enabled || !s.auto_review || (c.draft && !s.drafts) || !(c.trusted || c.run_approved) || self.db.ai_paused(&c.id)? || self.db.queued_review_job(&c.id)?.is_some() {
            return Ok(());
        }
        // Only a head roll reviewed already: a review still to come reads them itself.
        let reviews = self.reviews_view(&c)?;
        let Some(last) = reviews.iter().rev().find(|v| v.reviewer.kind == crate::review::ReviewerKind::Roll && !v.dismissed && v.ai.is_some()) else { return Ok(()) };
        if last.head != crate::cs_id(&head) || last.ai.as_ref().is_some_and(|a| a.get("preview").is_some_and(|p| !p.is_null())) {
            return Ok(());
        }
        self.enqueue_review(&r, &c, None, true, Some(PREVIEW_TRIGGER))?;
        Ok(())
    }
}

//! What a preview's pull request comment leads with: one line saying what needs a person, most
//! serious first (Chromatic's and Argos's "N changes need review", Vercel's one status table).
//!
//! [`verdict`] is the preview sheet's strip, rule for rule and word for word:
//! `apps/dashboard/src/lib/preview-verdict.ts`. Change both together. Both read
//! `tests/fixtures/preview-verdict.json` in their tests, so a rule moved, reworded or added on one
//! side only fails the other's. The sheet's alone: roll's reviewer's read of the changed pages
//! (it's on the change, not the preview's record).

use super::notify::branch_name;
use crate::model::PreviewEnvironment;

/// `Danger`: breaks something; `Attention`: waits on someone; `Note`: worth a look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tone {
    Danger,
    Attention,
    Note,
}

pub(super) fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The sheet's items, in its order. Counts and branch names only (a branch's as the comment may
/// show it): nothing of the page's, the change's code's or a person's.
pub(super) fn verdict(e: &PreviewEnvironment) -> Vec<(Tone, String)> {
    let mut out = Vec::new();
    let b = e.base_change.as_ref();
    let main = b.map(|b| branch_name(&b.branch)).unwrap_or_else(|| "main".into());
    if !e.served_secrets.is_empty() {
        out.push((Tone::Danger, format!("{} in what it serves", plural(e.served_secrets.len(), "secret value"))));
    }
    let failed = e.services.iter().filter(|s| s.state == "failed").count();
    if failed > 0 {
        out.push((Tone::Danger, format!("{} failed", plural(failed, "service"))));
    }
    let checks = e.browser_checks.iter().filter(|c| c.state == "failed").count();
    if checks > 0 {
        out.push((Tone::Danger, format!("{} failed", plural(checks, "browser check"))));
    }
    // What breaks inside the operations it keeps, and the operations it removes.
    let breaking = b.map_or(0, |b| b.api_breaking.len() + b.api.as_ref().map_or(0, |a| a.removed_n));
    if breaking > 0 {
        out.push((Tone::Danger, plural(breaking, "breaking API change")));
    }
    let reshaped = b.map_or(0, |b| b.endpoints.iter().filter(|x| !x.shape_changes.is_empty()).count());
    if reshaped > 0 {
        out.push((Tone::Danger, if reshaped == 1 { "1 endpoint's answer changed shape".into() } else { format!("{reshaped} endpoints' answers changed shape") }));
    }
    if !e.schema_risks.is_empty() {
        out.push((Tone::Danger, plural(e.schema_risks.len(), "migration risk")));
    }
    // The page checks' problems the default branch's same pages don't have.
    let added: u32 = b.map_or(0, |b| [b.errors_added, b.links_added, b.a11y_added, b.seo_added].into_iter().flatten().sum());
    if added > 0 {
        out.push((Tone::Danger, format!("{} against {main}", plural(added as usize, "new problem"))));
    }
    if let Some(n) = e.new_errors.as_ref().filter(|n| n.total > 0) {
        out.push((Tone::Danger, format!("{} against {}", plural(n.total, "new error"), branch_name(&n.branch))));
    }
    let v = e.visual_review.as_ref();
    if v.is_some_and(|v| v.state == "refused") {
        out.push((Tone::Danger, "the visual review was refused".into()));
    }
    if let Some(v) = v.filter(|v| v.state == "changed") {
        // The pages nobody accepted yet (all of them when none says).
        let waiting = v.pages.iter().filter(|x| x.by.is_none()).count();
        let n = [waiting, v.pages.len(), 1].into_iter().find(|n| *n > 0).unwrap_or(1);
        out.push((Tone::Attention, format!("{} {} from {}{}", plural(n, "page"), if n == 1 { "differs" } else { "differ" }, branch_name(&v.branch), if v.required { ": review before it lands" } else { "" })));
    }
    let slower = b.map_or(0, |b| b.endpoints.iter().filter(|x| x.slower).count());
    if slower > 0 {
        out.push((Tone::Note, format!("{} slower than {main}", plural(slower, "endpoint"))));
    }
    if let Some(s) = e.slower_routes.as_ref().filter(|s| !s.routes.is_empty()) {
        let budgeted = s.routes.iter().any(|r| r.budget_ms.is_some());
        out.push((if budgeted { Tone::Danger } else { Tone::Note }, format!("{} slower than {}{}", plural(s.routes.len(), "route"), branch_name(&s.branch), if budgeted { " or over budget" } else { "" })));
    }
    let moving = v.map_or(0, |v| v.pages.iter().filter(|x| x.unstable).count());
    if moving > 0 {
        out.push((Tone::Note, format!("{} {} by itself", plural(moving, "page"), if moving == 1 { "moves" } else { "move" })));
    }
    out
}

/// The comment's line under its heading: "**2 things need you:** 1 browser check failed; 3 pages
/// differ from main." or "Ready: nothing needs you.", then what's only worth a look. The
/// sheet's items, with what only the comment's record carries and its line would otherwise deny:
/// a preview that failed or waits for a writer, main's code breaking on its migrated data, and
/// the open notes on its pages. Nothing while it starts with nothing to say.
pub(super) fn line(e: &PreviewEnvironment) -> Option<String> {
    let items = verdict(e);
    let mut needs: Vec<String> = Vec::new();
    match e.state.as_str() {
        // (A failed service is the sheet's item below.)
        "failed" if !e.services.iter().any(|s| s.state == "failed") => needs.push("the preview failed".into()),
        "awaiting_approval" => needs.push("a writer approves running this fork's code".into()),
        _ => {}
    }
    if e.main_on_change.as_ref().is_some_and(|m| !m.broke.is_empty()) {
        needs.push("main's code breaks on its migrated data".into());
    }
    needs.extend(items.iter().filter(|(tone, _)| *tone != Tone::Note).map(|(_, text)| text.clone()));
    if !e.notes.is_empty() {
        needs.push(format!("{} on its pages", plural(e.notes.len(), "open note")));
    }
    let look: Vec<&str> = items.iter().filter(|(tone, _)| *tone == Tone::Note).map(|(_, text)| text.as_str()).collect();
    let mut said = Vec::new();
    match needs.len() {
        // Asleep or awake, it's ready.
        0 if matches!(e.state.as_str(), "ready" | "sleeping") => said.push("Ready: nothing needs you.".to_string()),
        0 => {}
        1 => said.push(format!("**1 thing needs you:** {}.", needs[0])),
        n => said.push(format!("**{n} things need you:** {}.", needs.join("; "))),
    }
    if !look.is_empty() {
        said.push(format!("Worth a look: {}.", look.join("; ")));
    }
    (!said.is_empty()).then(|| format!("{}\n\n", said.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Preview, PreviewState};

    /// The comment leads with what needs a person, from the sheet's rules (the fixture the
    /// dashboard's `preview-verdict.test.ts` reads too), and what it names comes before the
    /// details, with every link it had.
    #[test]
    fn a_preview_comment_leads_with_what_needs_a_person() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!("../../tests/fixtures/preview-verdict.json")).unwrap();
        let comment = |case: &serde_json::Value| {
            let mut record = fixture["base"].as_object().unwrap().clone();
            record.extend(case["preview"].as_object().unwrap().clone());
            let e: PreviewEnvironment = serde_json::from_value(record.into()).unwrap();
            let said: Vec<serde_json::Value> = verdict(&e)
                .into_iter()
                .map(|(tone, text)| serde_json::json!({ "text": text, "tone": match tone { Tone::Danger => "danger", Tone::Attention => "attention", Tone::Note => "note" } }))
                .collect();
            let want: Vec<serde_json::Value> = case["verdict"].as_array().unwrap().iter().map(|v| serde_json::json!({ "text": v["text"], "tone": v["tone"] })).collect();
            assert_eq!(said, want, "{}", case["name"]);
            let p = Preview { state: PreviewState::Running, url: None, postgres: None, redis: None, error: None, created_at: 1, environment: Some(e) };
            super::super::notify::preview_comment_for(Some(&p), super::super::CommentReaders::TheRepos, None, "<!-- roll-preview:ch_1 -->", false)
        };
        let mut failed = String::new();
        for case in fixture["cases"].as_array().unwrap() {
            let out = comment(case);
            let state = case["preview"]["state"].as_str().unwrap_or("ready");
            let lead = format!("**roll preview** · {state} · [open in roll](https://roll.sh/dashboard/projects/prj_x/previews?preview=pv_1)\n\n{}\n\n", case["line"].as_str().unwrap());
            assert!(out.starts_with(&lead), "{}: {out}", case["name"]);
            if case["name"] == "a failed browser check and pages waiting for review" {
                failed = out;
            }
        }
        // What the line names is said next, above the services, the picture and the cost.
        let at = |what: &str| failed.find(what).unwrap_or_else(|| panic!("no {what:?} in: {failed}"));
        let checks = at("Production's browser checks on this head: **1 failed** (`web: checkout`), 1 passed.");
        assert_eq!(failed.matches("Production's browser checks").count(), 1, "said once: {failed}");
        let review = at("**Visual review:** its pages differ from `main` by 8.0%. [Review it in roll](https://roll.sh/dashboard/projects/prj_x/previews?preview=pv_1)");
        let services = at("| web | https://web-pr7-shop.preview.roll.site |");
        let picture = at("![The preview's first page](https://api.roll.sh/v1/previews/pv_1/screenshot.png?exp=1&sig=ab)");
        let cost = at("Costs about $0.01 a month asleep");
        assert!(checks < review && review < services && services < picture && picture < cost, "{failed}");
        assert!(failed.ends_with("\n<!-- roll-preview:ch_1 -->"), "{failed}");
    }
}

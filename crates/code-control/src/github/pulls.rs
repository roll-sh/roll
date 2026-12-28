//! A change made in roll, opened as a pull request on GitHub: its head pushed as a branch there, and
//! the change that pull request's from then on.

use super::{link_of, mirror};
use crate::Code;
use crate::model::{Change, RepoRow};

/// What was opened.
pub(crate) struct Opened {
    pub number: u64,
    pub url: String,
    pub branch: String,
}

/// Open change `c` on GitHub, or answer the pull request its branch has already (an attempt that
/// ran before). `Err((transient, why))`.
pub(crate) async fn open(code: &Code, r: &RepoRow, c: &Change, title: &str, body: &str, draft: bool) -> Result<Opened, (bool, String)> {
    let later = |e: String| (true, e);
    let gh = |e: code_github::Error| (e.status().is_none_or(|s| s >= 500 || s == 429), e.to_string());
    let hub = code.github_hub().ok_or((false, "the GitHub App isn't configured on this server".to_string()))?;
    let link = link_of(r).ok_or((false, "not connected".to_string()))?;
    let head = code.store.resolve(&r.id, &c.head).map_err(|e| later(e.to_string()))?.ok_or_else(|| (false, format!("change {}'s head isn't in the repo", c.number)))?;
    let (commit, _) = code.store.derive_git(&r.id, &head).map_err(|e| later(e.to_string()))?;
    let branch = c.branch.clone().filter(|b| !b.is_empty() && *b != r.default_branch).unwrap_or_else(|| format!("roll/change-{}", c.number));
    mirror::push_branch(code, &r.id, &branch, &commit.hex()).await?;
    let (inst, owner, name) = (link.installation_id, link.owner.as_str(), link.repo.as_str());
    let pr = match hub.client.open_pull_request_from(inst, owner, name, &branch).await.map_err(gh)? {
        Some(pr) => pr,
        None => hub.client.create_pull_request(inst, owner, name, title, &branch, &r.default_branch, body, draft).await.map_err(gh)?,
    };
    // The change is the pull request's from now on (its webhook finds it, not a new change).
    let url = pr.html_url.clone().unwrap_or_default();
    code.db.sql().execute("UPDATE changes SET github_pr = ?, github_url = ? WHERE id = ?", code_sql::params![pr.number as i64, url, c.id]).map_err(|e| later(e.to_string()))?;
    Ok(Opened { number: pr.number, url, branch })
}

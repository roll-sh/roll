//! A preview note as a Linear issue (docs/previews.md, "Feedback on the preview page";
//! Marker.io's and Jam's two-way sync with their trackers).
//!
//! - **Out.** A team's note on a preview of a repo a Linear team's issues are in (the
//!   connection's settings name the repo for the team) is made an issue in that team, as the
//!   owner's connection, and is the note's work item in roll: `work_items.source` is
//!   `linear#<the issue's id>`, and the issue is kept in `note_issues` ([`crate::trackers`]) by
//!   Linear's own id. The create carries an id made from the note's words ([`uuid_for`]), so
//!   asking again makes nothing twice.
//! - **Back.** Linear's webhook ([`super::webhook`], signed, inside its replay window) saying
//!   that issue is in a completed or cancelled state finishes the work item, in the delivery's
//!   own write; that is what resolves the note (`Code::works_closed_by_team`, read by roll
//!   previews). Only an issue kept here counts, matched by its id: never a title, an identifier
//!   or a comment. Moved back to an open state, the work item is open again; the note stays
//!   resolved (roll previews never un-resolves one).

use super::client::{already_made, uuid_for};
use super::store::{self, Connection};
use crate::db::NewWork;
use crate::model::{RepoRow, WorkState};
use crate::trackers::{self, LINEAR, NewIssue};
use crate::{Code, Result};
use code_sql::{Conn, params};
use serde_json::{Value, json};

const CREATE: &str = "mutation RollIssueCreate($input: IssueCreateInput!) { issueCreate(input: $input) { success issue { id identifier url } } }";
const ISSUE_BY_ID: &str = "query RollIssueById($id: String!) { issue(id: $id) { id identifier url } }";

/// A work item's `source` for a Linear issue.
pub(crate) fn source(issue_id: &str) -> String {
    format!("linear#{issue_id}")
}

/// The Linear team whose issues are in `r` (the connection's settings: a team → its repo).
fn team_for(conn: &Connection, r: &RepoRow) -> Option<String> {
    let full = r.full_name();
    conn.settings.repos.iter().find(|(_, repo)| repo.eq_ignore_ascii_case(&r.name) || repo.eq_ignore_ascii_case(&full)).map(|(team, _)| team.clone())
}

impl Code {
    /// A note of the team's as an issue in the Linear team whose issues are in `r`, made the
    /// repo's work item (`title`, `body`: the note with where it was left): its number in roll
    /// and where Linear shows it. `None` where the repo's owner has no Linear connected, or no
    /// team of theirs is set to this repo. Never for someone's words outside the team (the
    /// caller's to check, as for GitHub).
    pub async fn open_linear_issue(&self, r: &RepoRow, title: &str, body: &str, labels: &[String]) -> Result<Option<(u64, String)>> {
        let Some(conn) = store::connection(self.db.sql(), &r.owner_id)? else { return Ok(None) };
        let Some(team) = team_for(&conn, r) else { return Ok(None) };
        let owner = r.owner_id.as_str();
        // The same note asks for the same issue.
        let id = uuid_for(&format!("note:{}:{title}\n{body}", r.id));
        let source = source(&id);
        // Made before: what roll kept, without asking Linear again.
        let kept = self.db.sql().read(|c| trackers::find(c, owner, LINEAR, &conn.organization_id, &id))?;
        if let (Some(kept), Some(w)) = (kept, self.db.work_by_source(&r.id, &source)?) {
            return Ok(Some((w.number, kept.url)));
        }
        let team = super::steps::team_id(self, owner, &team).await?;
        let made = match self.linear_graphql(owner, CREATE, json!({ "input": { "id": id, "teamId": team, "title": title, "description": body } })).await {
            Ok(d) => d["issueCreate"]["issue"].clone(),
            Err(e) if already_made(&e) => self.linear_graphql(owner, ISSUE_BY_ID, json!({ "id": id })).await?["issue"].clone(),
            Err(e) => return Err(e.into()),
        };
        let key = made["identifier"].as_str().unwrap_or(&id).to_string();
        let url = made["url"].as_str().filter(|u| u.starts_with("https://")).unwrap_or_default().to_string();
        let work = match self.db.work_by_source(&r.id, &source)? {
            Some(w) => w,
            None => {
                let wid = crate::new_id("wi");
                let body = if url.is_empty() { format!("{body}\n\nIn Linear: {key}") } else { format!("{body}\n\nIn Linear: [{key}]({url})") };
                self.db.insert_work(&wid, &r.id, &NewWork { title: &title.chars().take(300).collect::<String>(), body: &body, labels, priority: 2, source: &source, github_url: None, state: WorkState::Open, outside: false })?;
                let w = self.work_or_404(&wid)?;
                self.emit(&r.id, "work", serde_json::to_value(&w).unwrap_or_default());
                w
            }
        };
        trackers::record(
            self.db.sql(),
            &NewIssue { owner_id: owner, tracker: LINEAR, site: &conn.organization_id, issue_id: &id, key: &key, url: &url, repo_id: &r.id, change_id: None, note: None, work_id: Some(&work.id) },
        )?;
        Ok(Some((work.number, url)))
    }
}

/// An `Issue` delivery's word on a note's issue, inside the delivery's write: an issue roll kept
/// for a note (by its id) in a completed or cancelled state finishes its work item; back in an
/// open state, the work item Linear finished is open again. The work item that moved, for its
/// `work` event after the write.
pub(super) fn issue_moved(c: &Conn<'_>, conn: &Connection, d: &Value) -> code_sql::Result<Option<String>> {
    let (Some(id), Some(state)) = (d["id"].as_str(), d["state"]["type"].as_str()) else { return Ok(None) };
    let Some(kept) = trackers::find(c, &conn.owner_id, LINEAR, &conn.organization_id, id)? else { return Ok(None) };
    let Some(work) = kept.work_id else { return Ok(None) };
    let now = crate::db::now();
    let moved = match state {
        "completed" | "canceled" => {
            let to = if state == "completed" { WorkState::Done } else { WorkState::Closed };
            trackers::close(c, &kept.id, state)?;
            c.execute("UPDATE work_items SET state = ?, lease_until = NULL, updated_at = ? WHERE id = ? AND state NOT IN ('done', 'closed')", params![to.as_str(), now, work])?
        }
        // Open again in Linear: only what Linear's word finished goes back in the queue.
        _ if trackers::reopen(c, &kept.id)? => {
            c.execute("UPDATE work_items SET state = 'open', claimed_by = NULL, lease_until = NULL, updated_at = ? WHERE id = ? AND state IN ('done', 'closed')", params![now, work])?
        }
        _ => 0,
    };
    Ok((moved > 0).then_some(work))
}

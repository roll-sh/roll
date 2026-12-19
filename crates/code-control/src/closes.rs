//! Closing keywords (GitHub's "Fixes #12"): a pull request whose description says it closes, fixes
//! or resolves an issue (`#12` in its repo, `owner/repo#12` in another) is linked to it as soon as
//! it says so (an issue of its own repo lists it), and landing it closes the issue as done. An
//! issue in another repo closes only while both the person who wrote those words and the person who
//! landed it (or opened it, when roll landed it) can write that repo, at their rights then. Words in
//! code (`fixes #9`, a fenced block) or in an HTML comment don't count.

use crate::model::{Change, WorkState};
use crate::{Code, Result};
use code_sql::{Conn, params};

pub(crate) const SCHEMA: &str = r#"
-- The issues a change's description says it closes, as it read at its last write; `by_id` wrote it.
CREATE TABLE IF NOT EXISTS change_closes (
    change_id TEXT NOT NULL,
    work_id TEXT NOT NULL,
    by_id TEXT,
    PRIMARY KEY (change_id, work_id)
);
CREATE INDEX IF NOT EXISTS change_closes_work ON change_closes (work_id);
"#;

/// The most issues one change closes.
const MAX: usize = 20;
const KEYWORDS: [&str; 9] = ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved"];

/// What a text says it closes: an issue's number, in another repo (`owner`, `name`) or its own.
pub fn references(text: &str) -> Vec<(Option<(String, String)>, u64)> {
    let mut out = Vec::new();
    for line in prose(text) {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() && out.len() < MAX {
            // A word starts here: not inside another one (`préfixes` isn't `fixes`).
            if !b[i].is_ascii_alphabetic() || line[..i].chars().next_back().is_some_and(|p| p.is_alphanumeric() || p == '_') {
                i += 1;
                continue;
            }
            let end = i + b[i..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
            let word = line[i..end].to_ascii_lowercase();
            i = end;
            if !KEYWORDS.contains(&word.as_str()) {
                continue;
            }
            let mut j = end;
            if b.get(j) == Some(&b':') {
                j += 1;
            }
            let space = b[j..].iter().take_while(|c| **c == b' ' || **c == b'\t').count();
            if space == 0 {
                continue;
            }
            j += space;
            // `owner/repo#12` or `#12`.
            let token_end = j + b[j..].iter().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/' | b'#')).count();
            // A sentence's full stop isn't the number's.
            if let Some(found) = reference(line[j..token_end].trim_end_matches('.')) {
                out.push(found);
            }
            i = token_end;
        }
    }
    out.dedup();
    out
}

/// `#12` or `owner/repo#12`, the whole token.
fn reference(token: &str) -> Option<(Option<(String, String)>, u64)> {
    let (repo, number) = token.split_once('#')?;
    let number: u64 = number.parse().ok().filter(|n| *n > 0)?;
    if repo.is_empty() {
        return Some((None, number));
    }
    let (owner, name) = repo.split_once('/')?;
    let ok = |s: &str| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (ok(owner) && ok(name)).then(|| (Some((owner.to_string(), name.to_string())), number))
}

/// The text's lines outside code and HTML comments: fenced blocks and comments dropped, inline code
/// blanked.
fn prose(text: &str) -> Vec<String> {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        shown.push_str(&rest[..start]);
        rest = rest[start..].find("-->").map_or("", |end| &rest[start + end + 3..]);
    }
    shown.push_str(rest);
    let mut out = Vec::new();
    let mut fenced = false;
    for line in shown.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut kept = String::with_capacity(line.len());
        let mut code = false;
        for ch in line.chars() {
            if ch == '`' {
                code = !code;
                kept.push(' ');
            } else {
                kept.push(if code { ' ' } else { ch });
            }
        }
        out.push(kept);
    }
    out
}

/// The issues change `change` in repo `repo` closes, written again from its description (in the
/// write that set it, by `by`: a person's owner id, none for an import or a push without one).
pub(crate) fn sync(c: &Conn<'_>, change: &str, repo: &str, body: &str, by: Option<&str>) -> code_sql::Result<()> {
    c.execute("DELETE FROM change_closes WHERE change_id = ?", [change])?;
    for (other, number) in references(body) {
        let repo_id: Option<String> = match other {
            None => Some(repo.to_string()),
            Some((owner, name)) => c
                .query(
                    "SELECT r.id FROM repos r JOIN owners o ON o.id = r.owner_id WHERE LOWER(o.name) = LOWER(?) AND r.name_lower = LOWER(?)",
                    params![owner, name],
                    |r| r.get(0),
                )?
                .into_iter()
                .next(),
        };
        let Some(repo_id) = repo_id else { continue };
        let work: Option<String> = c.query("SELECT id FROM work_items WHERE repo_id = ? AND number = ?", params![repo_id, number as i64], |r| r.get(0))?.into_iter().next();
        if let Some(work) = work {
            c.execute("INSERT INTO change_closes (change_id, work_id, by_id) VALUES (?, ?, ?) ON CONFLICT (change_id, work_id) DO NOTHING", params![change, work, by])?;
        }
    }
    Ok(())
}

impl Code {
    /// A landed change's issues that it says it closes, done (its own work item is
    /// `mark_landed_as`'s). Another repo's only while both whoever wrote the words and `by` (the
    /// person who landed it, else who opened it) can write that repo now: neither someone who can't
    /// nor words someone else slipped in close another repo's issue.
    pub(crate) fn close_referenced(&self, c: &Change, by: Option<&str>) -> Result<()> {
        let items: Vec<(String, String, Option<String>)> = self.db.sql().query(
            "SELECT w.id, w.repo_id, x.by_id FROM change_closes x JOIN work_items w ON w.id = x.work_id WHERE x.change_id = ? AND w.state NOT IN ('done', 'closed')",
            [c.id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if items.is_empty() {
            return Ok(());
        }
        let opener: Option<String> = self.db.sql().query("SELECT opened_by FROM changes WHERE id = ?", [c.id.as_str()], |r| r.get(0))?.into_iter().next().flatten();
        let person = match by.map(str::to_string).or(opener) {
            Some(p) => self.person_caller(&p)?,
            None => None,
        };
        for (wid, repo, wrote) in items {
            if repo != c.repo_id {
                let Some(p) = &person else { continue };
                let Some(r) = self.db.repo_by_id(&repo)? else { continue };
                let Some(writer) = wrote.as_deref().map(|w| self.person_caller(w)).transpose()?.flatten() else { continue };
                if !Code::writes(p, &r) || !Code::writes(&writer, &r) {
                    continue;
                }
            }
            let Some(mut wi) = self.db.work(&wid)? else { continue };
            if matches!(wi.state, WorkState::Done | WorkState::Closed) {
                continue;
            }
            wi.state = WorkState::Done;
            wi.lease_until = None;
            self.db.update_work(&wi)?;
            if let Some(wi) = self.db.work(&wid)? {
                self.emit_work(&self.work_view(wi)?);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::references;

    #[test]
    fn closing_keywords_are_read_as_github_reads_them() {
        let r = |t: &str| references(t);
        assert_eq!(r("Fixes #12"), vec![(None, 12)]);
        assert_eq!(r("closes: acme/web#3, resolved #4."), vec![(Some(("acme".into(), "web".into())), 3), (None, 4)]);
        // Not a keyword, a word inside another, code, a fence, or no number.
        assert!(r("prefixes #1 refixes #2 fixes#3 fix # 4 fixes #0").is_empty());
        assert!(r("`fixes #9` and\n```\ncloses #10\n```").is_empty());
        assert!(r("préfixes #2 <!-- closes #3\nfixes #4 --> fine").is_empty(), "inside a word, or a comment");
        assert_eq!(r("FIXED #7\n\n```\nnothing\n```\nresolves #8"), vec![(None, 7), (None, 8)]);
    }
}

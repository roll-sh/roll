//! What a change's view ([`Code::change_view`]) asks of the databases: for one change when it's
//! needed, for a list ([`Code::changes_view`]) for all of its changes together, so that a list
//! takes as many questions for two hundred changes as for one.

use crate::model::{Change, ChangeState, QueueInfo, RepoRow};
use crate::review::rules::Rules;
use crate::review::{Review, Reviewer};
use crate::{Code, Result};
use code_store::ChangesetId;
use std::collections::{BTreeSet, HashMap};

pub(crate) enum Reads {
    /// Asked as it's needed.
    Each,
    Listed(Box<Listed>),
}

/// Everything the views of some changes of one repo read.
#[derive(Default)]
pub(crate) struct Listed {
    /// The default branch's head.
    main: Option<ChangesetId>,
    rules: Rules,
    /// Changes' heads (and open ones' bases), by revision (one that can't be read isn't here).
    revisions: HashMap<String, Option<ChangesetId>>,
    // By change id.
    queue: HashMap<String, QueueInfo>,
    reviews: HashMap<String, Vec<Review>>,
    unresolved: HashMap<String, u64>,
    /// Required reviews that wait, each with the head it waits at.
    pending: HashMap<String, Vec<(String, Reviewer)>>,
    /// The bot that wrote something in an open change.
    bots: HashMap<String, String>,
    marks: HashMap<String, String>,
    /// Assignees, by id.
    people: HashMap<String, crate::model::WorkPerson>,
}

/// The lengths a list of arguments has in a statement: a shorter one repeats its last, so lists of
/// every length share a few prepared statements.
const LENGTHS: [usize; 3] = [10, 50, 200];

/// `ids` as `IN (…)` lists: each part's question marks and its arguments.
pub(crate) fn in_lists<T: Clone>(ids: &[T]) -> impl Iterator<Item = (String, Vec<T>)> + '_ {
    ids.chunks(LENGTHS[LENGTHS.len() - 1]).map(|part| {
        let len = LENGTHS.into_iter().find(|n| *n >= part.len()).unwrap_or(part.len());
        let mut args = part.to_vec();
        args.resize(len, part[part.len() - 1].clone());
        (vec!["?"; len].join(", "), args)
    })
}

impl Reads {
    pub(crate) fn main(&self, code: &Code, r: &RepoRow) -> Result<Option<ChangesetId>> {
        match self {
            Reads::Each => code.head(r),
            Reads::Listed(l) => Ok(l.main),
        }
    }

    /// The rules a repo's settings hold, without its file's.
    pub(crate) fn rules(&self, code: &Code, repo_id: &str) -> Result<Rules> {
        match self {
            Reads::Each => code.repo_review_rules(repo_id),
            Reads::Listed(l) => Ok(l.rules.clone()),
        }
    }

    pub(crate) fn head(&self, code: &Code, r: &RepoRow, c: &Change) -> Result<Option<ChangesetId>> {
        if let Reads::Listed(l) = self
            && let Some(head) = l.revisions.get(&c.head)
        {
            return Ok(*head);
        }
        Ok(code.store.resolve(&r.id, &c.head)?)
    }

    pub(crate) fn queue(&self, code: &Code, c: &Change) -> Result<Option<QueueInfo>> {
        match self {
            Reads::Each => code.db.entry_for_change(&c.id)?.map(|e| code.queue_info(&e)).transpose(),
            Reads::Listed(l) => Ok(l.queue.get(&c.id).cloned()),
        }
    }

    pub(crate) fn reviews(&self, code: &Code, c: &Change) -> Result<Vec<Review>> {
        match self {
            Reads::Each => Ok(code.db.reviews(&c.id)?),
            Reads::Listed(l) => Ok(l.reviews.get(&c.id).cloned().unwrap_or_default()),
        }
    }

    pub(crate) fn unresolved(&self, code: &Code, c: &Change) -> Result<u64> {
        match self {
            Reads::Each => Ok(code.db.count_unresolved(&c.id)?),
            Reads::Listed(l) => Ok(l.unresolved.get(&c.id).copied().unwrap_or(0)),
        }
    }

    pub(crate) fn pending(&self, code: &Code, c: &Change) -> Result<Vec<Reviewer>> {
        match self {
            Reads::Each => Ok(code.db.pending_reviews(&c.id, &c.head)?),
            Reads::Listed(l) => Ok(l.pending.get(&c.id).into_iter().flatten().filter(|(head, _)| *head == c.head).map(|(_, who)| who.clone()).collect()),
        }
    }

    pub(crate) fn mark(&self, code: &Code, key: &str) -> Result<Option<String>> {
        match self {
            Reads::Each => crate::github::mark(code, key),
            Reads::Listed(l) => Ok(l.marks.get(key).cloned()),
        }
    }

    pub(crate) fn bot_in(&self, code: &Code, r: &RepoRow, c: &Change) -> Result<Option<String>> {
        match self {
            Reads::Each => code.bot_in(r, c),
            Reads::Listed(l) => Ok(l.bots.get(&c.id).cloned()),
        }
    }

    pub(crate) fn assignee(&self, code: &Code, r: &RepoRow, id: &str) -> Result<Option<crate::model::WorkPerson>> {
        match self {
            Reads::Each => Ok(crate::bots::ways::work_person(code.db.sql(), id, Some(&r.owner_id))?),
            Reads::Listed(l) => Ok(l.people.get(id).cloned()),
        }
    }
}

impl Listed {
    /// What the views of `changes`, all of `r`, read.
    pub(crate) fn read(code: &Code, r: &RepoRow, changes: &[Change]) -> Result<Listed> {
        let ids: Vec<String> = changes.iter().map(|c| c.id.clone()).collect();
        let open: Vec<&Change> = changes.iter().filter(|c| !matches!(c.state, ChangeState::Landed | ChangeState::Closed)).collect();
        let revisions: BTreeSet<&str> = changes.iter().map(|c| c.head.as_str()).chain(open.iter().map(|c| c.base.as_str())).collect();
        let revisions = code.store.resolve_all(&r.id, &revisions.into_iter().collect::<Vec<_>>())?;
        let mut marks: Vec<String> = changes.iter().filter(|c| c.origin.is_some()).flat_map(|c| crate::hosts::reviews::NOTED.map(|k| format!("{k}:{}", c.id))).collect();
        marks.extend(changes.iter().filter(|c| c.preview.is_none()).map(|c| crate::github::teardown_key(&c.id)));
        let assignees: BTreeSet<&str> = changes.iter().filter_map(|c| c.assignee_id.as_deref()).collect();
        let main = code.head(r)?;
        Ok(Listed {
            main,
            rules: code.repo_review_rules(&r.id)?,
            queue: code.db.entries_of(&r.id, &ids)?.into_iter().map(|(id, (e, position))| (id, Code::queue_info_at(&e, position))).collect(),
            reviews: code.db.reviews_of(&ids)?,
            unresolved: code.db.unresolved_of(&ids)?,
            pending: code.db.pending_reviews_of(&ids)?,
            bots: code.bots_in(r, &open, &revisions, main)?,
            marks: crate::github::marks(code, &marks)?,
            people: crate::bots::ways::work_people(code.db.sql(), &assignees.into_iter().collect::<Vec<_>>(), Some(&r.owner_id))?,
            revisions,
        })
    }
}

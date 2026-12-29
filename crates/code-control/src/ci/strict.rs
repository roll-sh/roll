//! Protected paths (`[ci] strict`, docs/code/ci-decisions.md): a change that touches one lands
//! only once every check the default branch declares passed on the change's own head, whatever the
//! repo's landing policy is. `roll.toml` is always one of them where the list isn't empty, as it
//! holds the list.
//!
//! The paths are everything since the merge base, and a change whose paths can't be read in full
//! counts as touching one.

use crate::model::{Blocker, Change, RepoRow};
use crate::review::pattern::{Pattern, any_match};
use crate::settings::{FILE, Settings};
use crate::Code;
use code_store::ChangesetId;

pub const STRICT: &str = "strict";

/// The first of `paths` that's protected; an empty name when they aren't known.
pub(super) fn protected(settings: &Settings, paths: Option<&[String]>) -> Option<String> {
    if settings.ci.strict.is_empty() || settings.declared_checks.is_empty() {
        return None;
    }
    let Some(paths) = paths else { return Some(String::new()) };
    let patterns: Vec<Pattern> = settings.ci.strict.iter().filter_map(|p| Pattern::new(p)).collect();
    paths.iter().find(|p| *p == FILE || any_match(&patterns, p)).cloned()
}

fn touches(path: &str) -> String {
    if path.is_empty() { "its paths can't be read in full, so it counts as touching protected ones".into() } else { format!("it changes {path}, which is protected") }
}

impl Code {
    fn strict_path(&self, r: &RepoRow, head: &ChangesetId, settings: &Settings) -> Option<String> {
        if settings.ci.strict.is_empty() {
            return None;
        }
        let paths = self.change_paths(r, head).unwrap_or_default();
        protected(settings, paths.as_deref())
    }

    /// What `[ci] strict` holds `c` for. The revert roll opened for what broke main is let
    /// through: it puts back files that landed before.
    pub(crate) fn strict_blocker(&self, r: &RepoRow, c: &Change, settings: &Settings) -> Option<Blocker> {
        if settings.ci.strict.is_empty() || (c.is_rolls_revert() && c.revision == 1) {
            return None;
        }
        let pending: Vec<String> = settings
            .declared_checks
            .iter()
            .filter_map(|name| match c.check(name) {
                // Only roll's own run: a status anyone with a token posts says nothing here.
                Some(k) if k.source == "runner" && k.satisfied() => None,
                Some(k) => Some(format!("{name} ({})", k.status.as_str())),
                None => Some(format!("{name} (not run)")),
            })
            .collect();
        if pending.is_empty() {
            return None;
        }
        let head = match self.store.resolve(&r.id, &c.head) {
            Ok(head) => head?,
            Err(_) => return Some(crate::review::unread("its head")),
        };
        let path = self.strict_path(r, &head, settings)?;
        Some(Blocker::new(STRICT, format!("{}: every check must pass on it before it lands. Not passed: {}", touches(&path), pending.join(", "))))
    }

    /// The same for a landing that isn't a change: nothing has checked it.
    pub(crate) fn strict_direct_blocker(&self, r: &RepoRow, cs: &ChangesetId, settings: &Settings) -> Option<Blocker> {
        let path = self.strict_path(r, cs, settings)?;
        Some(Blocker::new(STRICT, format!("{}: every check must pass on it before it lands", touches(&path))))
    }
}

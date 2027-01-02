//! What a revision has that the default branch lacks, found by one walk down both histories for all that an answer shows of it, and kept.

use crate::model::RepoRow;
use crate::places::{Asker, WAITS};
use crate::reads::{LOOK_FREE, parse_cs_id};
use crate::review::MAX_MEET_VISITS;
use crate::{Code, Error, Result};
use code_store::{ChangesetId, Lru};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// A process keeps so much of it, in bytes.
const KEPT: usize = 8 << 20;

pub(crate) struct Aparts {
    /// By the default branch's head and the revision, which never change.
    kept: Lru<(Arc<str>, ChangesetId, ChangesetId), Arc<Apart>>,
    walks: AtomicUsize,
}

impl Aparts {
    pub(crate) fn new() -> Aparts {
        Aparts { kept: Lru::new(KEPT), walks: AtomicUsize::new(0) }
    }
}

/// `None`: too far to know.
#[derive(Debug)]
pub(crate) struct Apart(Option<HashSet<ChangesetId>>);

impl Apart {
    /// Whether the default branch lacks `cs`, which is the revision or in its history. (It does as far as anybody knows.)
    pub(crate) fn lacks(&self, cs: &ChangesetId) -> bool {
        self.0.as_ref().is_none_or(|own| own.contains(cs))
    }

    /// Whether `cs` is surely one of those, and so all before it is in the revision's history too.
    fn has(&self, cs: &ChangesetId) -> bool {
        self.0.as_ref().is_some_and(|own| own.contains(cs))
    }
}

impl Code {
    /// What `tip` has that the default branch lacks. With a place if that's a long way ([`Error::Busy`] without one).
    pub(crate) async fn apart(&self, asker: &Asker, r: &RepoRow, tip: &ChangesetId) -> Result<Arc<Apart>> {
        let Some(main) = self.head(r)? else { return Ok(Arc::new(Apart(None))) };
        if let Some(a) = self.aparts.kept.get(&(r.id.as_str().into(), main, *tip)) {
            return Ok(a);
        }
        let me = self.me.upgrade().ok_or_else(|| Error::Internal(anyhow::anyhow!("the server is stopping")))?;
        let (code, repo, tip) = (me.clone(), r.id.clone(), *tip);
        if let Some(a) = off(move || code.walk_apart(&repo, main, tip, LOOK_FREE)).await? {
            return Ok(a);
        }
        let place = self.looks.take(asker, WAITS).await?;
        let (code, repo) = (me, r.id.clone());
        off(move || {
            let _place = place;
            code.walk_apart(&repo, main, tip, MAX_MEET_VISITS)
        })
        .await
        .map(|a| a.unwrap_or_else(|| Arc::new(Apart(None))))
    }

    /// Whether `cs` is one of those that `tip` has and the default branch lacks.
    pub(crate) async fn is_of(&self, asker: &Asker, r: &RepoRow, tip: &str, cs: &str) -> Result<bool> {
        let (Some(tip), Some(cs)) = (parse_cs_id(tip), parse_cs_id(cs)) else { return Ok(false) };
        Ok(self.apart(asker, r, &tip).await?.has(&cs))
    }

    /// [`Self::apart`] for roll itself, here and now.
    pub(crate) fn apart_now(&self, r: &RepoRow, tip: &ChangesetId) -> Result<Arc<Apart>> {
        let Some(main) = self.head(r)? else { return Ok(Arc::new(Apart(None))) };
        let a = steps::aside(|| self.walk_apart(&r.id, main, *tip, MAX_MEET_VISITS))?;
        Ok(a.unwrap_or_else(|| Arc::new(Apart(None))))
    }

    /// Tests: how many walks there were.
    #[doc(hidden)]
    pub fn walks_apart(&self) -> usize {
        self.aparts.walks.load(Relaxed)
    }

    /// `None`: it's further than `most`, and that isn't all that may be looked at.
    fn walk_apart(&self, repo: &str, main: ChangesetId, tip: ChangesetId, most: usize) -> Result<Option<Arc<Apart>>> {
        let key = (Arc::from(repo), main, tip);
        if let Some(a) = self.aparts.kept.get(&key) {
            return Ok(Some(a));
        }
        let own = if self.store.is_fp_ancestor(repo, &tip, &main)? {
            Some(HashSet::new())
        } else {
            self.aparts.walks.fetch_add(1, Relaxed);
            let found = self.store.meet(repo, &main, &tip, self.config.merge_base_walk.min(most), most)?;
            if found.too_far && most < MAX_MEET_VISITS {
                return Ok(None);
            }
            (!found.too_far).then(|| found.of_b_alone().copied().collect())
        };
        let bytes = 128 + own.as_ref().map_or(0, |o: &HashSet<_>| o.len() * 2 * size_of::<ChangesetId>());
        let a = Arc::new(Apart(own));
        self.aparts.kept.insert(key, a.clone(), bytes);
        Ok(Some(a))
    }
}

pub(crate) async fn off<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Internal(e.into()))?
}

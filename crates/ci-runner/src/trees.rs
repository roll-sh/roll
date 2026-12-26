//! The trees this runner's jobs run on. The jobs of a push share one: the first to need it
//! fetches it, the others wait for that, and the next push fetches only what differs from the
//! newest tree held. A tree here is never written to once it's ready: a job gets a copy of its
//! own, or a layer over it.
//!
//! The newest [`KEEP`] of the trees no job uses stay, for [`IDLE`] at most; the rest go at once.

use anyhow::Context;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// Trees kept with no job using them: a base for the next push's difference, and whole for a
/// retry of the last.
const KEEP: usize = 2;
const IDLE: Duration = Duration::from_secs(600);

type Key = (String, String);

struct Slot {
    dir: OnceCell<PathBuf>,
    used: Mutex<Instant>,
}

/// Trees held, under one directory.
#[derive(Default)]
pub(crate) struct Trees {
    held: Mutex<HashMap<Key, Arc<Slot>>>,
    made: std::sync::atomic::AtomicU64,
}

/// A job's hold on its tree: it stays while this does.
pub(crate) struct Held {
    slot: Arc<Slot>,
}

impl Held {
    pub fn path(&self) -> &Path {
        self.slot.dir.get().expect("held once it's ready")
    }
}

impl Trees {
    /// `changeset` of `repo`, fetched by `fetch` (into the directory it's given, which doesn't
    /// exist yet; from the tree it's given, when one of the repo's is held) unless it's here. A
    /// failed fetch is the caller's alone: whoever waited for it tries its own.
    pub async fn get<F, Fut>(&self, under: &Path, repo: &str, changeset: &str, fetch: F) -> anyhow::Result<Held>
    where
        F: FnOnce(Option<(String, Held)>, PathBuf) -> Fut,
        Fut: Future<Output = anyhow::Result<()>>,
    {
        self.sweep();
        let key = (repo.to_string(), changeset.to_string());
        let (slot, base) = {
            let mut held = self.held.lock().unwrap();
            let slot = held.entry(key).or_insert_with(|| Arc::new(Slot { dir: OnceCell::new(), used: Mutex::new(Instant::now()) })).clone();
            let base = if slot.dir.initialized() { None } else { held.iter().filter(|((r, _), s)| r == repo && s.dir.initialized()).max_by_key(|(_, s)| *s.used.lock().unwrap()).map(|((_, c), s)| (c.clone(), Held { slot: s.clone() })) };
            (slot, base)
        };
        *slot.used.lock().unwrap() = Instant::now();
        slot.dir
            .get_or_try_init(|| async {
                // A name of its own each time: what a failed or abandoned try left isn't in the way.
                let n = self.made.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = under.join(format!("tree-{n}"));
                tokio::fs::create_dir_all(under).await.with_context(|| format!("making {}", under.display()))?;
                let r = fetch(base, dir.clone()).await;
                if r.is_err() {
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                }
                r.map(|()| dir)
            })
            .await?;
        Ok(Held { slot })
    }

    /// Let go of the trees nobody uses beyond the newest [`KEEP`], and of any unused for [`IDLE`].
    pub fn sweep(&self) {
        let mut gone = Vec::new();
        {
            let mut held = self.held.lock().unwrap();
            // Only the map holds it: no job, no fetch going on, no difference being made from it.
            let mut free: Vec<(Key, Instant)> = held.iter().filter(|(_, s)| Arc::strong_count(s) == 1).map(|(k, s)| (k.clone(), *s.used.lock().unwrap())).collect();
            free.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
            for (i, (key, used)) in free.into_iter().enumerate() {
                if i >= KEEP || used.elapsed() >= IDLE {
                    gone.extend(held.remove(&key).and_then(|s| s.dir.get().cloned()));
                }
            }
        }
        if !gone.is_empty() {
            tokio::task::spawn_blocking(move || {
                for dir in gone {
                    let _ = std::fs::remove_dir_all(dir);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_push_is_fetched_once_and_the_next_from_the_last() {
        let home = tempfile::tempdir().unwrap();
        let trees = Trees::default();
        let fetched = AtomicUsize::new(0);
        let get = |cs: &'static str, ok: bool| {
            let (trees, under, fetched) = (&trees, home.path(), &fetched);
            async move {
                let base = Arc::new(Mutex::new(None));
                let b = base.clone();
                let held = trees
                    .get(under, "acme/web", cs, move |from, dir| async move {
                        fetched.fetch_add(1, Ordering::SeqCst);
                        *b.lock().unwrap() = from.map(|(c, held)| (c, held.path().exists()));
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        anyhow::ensure!(ok, "roll went away");
                        std::fs::create_dir(&dir)?;
                        Ok(())
                    })
                    .await;
                let base = base.lock().unwrap().take();
                held.map(|h| (h, base))
            }
        };
        let all = futures_util::future::join_all((0..85).map(|_| get("cs_1", true))).await;
        assert_eq!(fetched.load(Ordering::SeqCst), 1, "85 jobs, one fetch");
        let first = all[0].as_ref().unwrap().0.path().to_path_buf();
        assert!(all.iter().all(|r| r.as_ref().unwrap().0.path() == first));
        // One that fails is tried again by the next, from the tree held.
        assert!(get("cs_2", false).await.is_err());
        let (second, base) = get("cs_2", true).await.unwrap();
        assert_eq!(base, Some(("cs_1".to_string(), true)));
        assert!(first.exists(), "a tree in use stays");
        drop(all);
        for cs in ["cs_3", "cs_4"] {
            drop(get(cs, true).await.unwrap());
        }
        trees.sweep();
        for _ in 0..100 {
            if !first.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!first.exists(), "past the newest, a tree nobody uses goes");
        assert!(second.path().exists());
    }
}

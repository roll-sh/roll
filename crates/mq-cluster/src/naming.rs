//! Which log a queue runs on: its row in the metadata names it, by the generation its declaration
//! drew. A declaration claims the row before it opens a log ([`mq_core::meta::MetaStore::cas`]).
//! Older versions write the row without asking, so whoever is to run a queue looks at every name the
//! row has had since the queue was last deleted, and goes on with the log it was served from last, by
//! the storage's own times. If that isn't clear it's the named one. The others are only told of: none
//! is deleted here.

use crate::{Cluster, queue_key};
use anyhow::Context;
use mq_core::cluster::QueueStart;
use mq_core::log::LastUse;
use mq_core::meta::{self, kind};
use std::time::Duration;
use tracing::{info, warn};

/// How long the metadata may take to say which log a queue has.
const ASKED: Duration = Duration::from_secs(5);
/// A log that never held anything, and was first opened this recently, doesn't count as served.
const JUST_MOVED: Duration = Duration::from_secs(3600);

/// The key of the queue's log (of this part of it) of this generation, as
/// [`QueueStart::log_key`] has it.
pub(crate) fn log_key(start: &QueueStart, generation: &str) -> String {
    let queue = format!("q/{}/{}/", start.meta.vhost, start.meta.name);
    let part = start.log_key.strip_prefix(&queue).and_then(|rest| rest.split_once('/')).map_or(String::new(), |(_, part)| format!("/{part}"));
    format!("{queue}{generation}{part}")
}

/// Which of these logs the queue goes on with: the one it was served from last, if no other was
/// opened or written since. Else the last of them, which is the one it's said to have.
fn served(logs: &[(String, Option<LastUse>)]) -> usize {
    let held = logs.iter().enumerate().filter_map(|(i, (_, u))| u.as_ref().filter(|u| u.held).map(|u| (u.at, i)));
    let Some((at, last)) = held.max() else { return logs.len() - 1 };
    let before = |u: &LastUse| u.at < at || !u.held && u.since.elapsed().unwrap_or_default() < JUST_MOVED;
    let clear = logs.iter().enumerate().all(|(i, (_, u))| i == last || u.as_ref().is_none_or(before));
    if clear { last } else { logs.len() - 1 }
}

impl Cluster {
    /// What a queue's row has said. A node that takes over many queues asks for one after the other, and
    /// the time counts for the one whose turn it is. If that one gets no answer, the next ones don't
    /// wait for theirs.
    async fn ask(&self, row: &str) -> anyhow::Result<Vec<Option<serde_json::Value>>> {
        let mut silent = self.asking.lock().await;
        anyhow::ensure!(silent.is_none_or(|t| t.elapsed() >= ASKED), "the metadata didn't answer just now");
        let answer = tokio::time::timeout(ASKED, self.meta.history(kind::QUEUE, row)).await;
        *silent = answer.is_err().then(tokio::time::Instant::now);
        answer?
    }

    /// Find out which log the queue has, before any is opened (that would look like a use of it).
    pub(crate) async fn find_log(&self, start: &mut QueueStart) -> anyhow::Result<()> {
        let logs = self.broker_logs();
        let row = meta::key(&[&start.meta.vhost, &start.meta.name]);
        let mut generations = match self.ask(&row).await {
            Ok(h) => meta::generations(&h),
            // A failover needn't wait for the metadata if the log this node knows is in use.
            Err(e) if logs.last_use(&start.log_key).await?.is_some() => {
                warn!(queue = %start.meta.name, error = %format!("{e:#}"), "can't ask which log a queue has; opening the one this node knows");
                return Ok(());
            }
            Err(e) => return Err(e).context("which log does the queue have?"),
        };
        if let [.., named] = &generations[..] {
            start.log_key = log_key(start, named);
        }
        if generations.len() < 2 {
            return Ok(());
        }
        let mut used = Vec::new();
        for g in generations.drain(..) {
            let mut last: Option<LastUse> = None;
            // The parts of a queue have one row, so they're looked at together.
            for part in 0..start.config.partitions.max(1) {
                let key = match start.config.partitions {
                    0 | 1 => log_key(start, &g),
                    _ => format!("q/{}/{}/{g}/p{part}", start.meta.vhost, start.meta.name),
                };
                let Some(u) = logs.last_use(&key).await? else { continue };
                last = Some(last.map_or(u.clone(), |l| LastUse { since: l.since.min(u.since), at: l.at.max(u.at), held: l.held || u.held, bytes: l.bytes + u.bytes }));
            }
            used.push((g, last));
        }
        let (named, served) = (used.len() - 1, served(&used));
        if served != named {
            anyhow::ensure!(self.name_log(&row, &used[named].0, &used[served].0).await?, "the queue was declared again meanwhile");
            start.log_key = log_key(start, &used[served].0);
        }
        for (i, (log, last)) in used.iter().enumerate() {
            if let Some(u) = last.as_ref().filter(|u| i != served && u.held) {
                warn!(queue = %start.meta.name, %log, served = %used[served].0, age_s = u.at.elapsed().unwrap_or_default().as_secs(), bytes = u.bytes, "a queue has another log, which isn't served; it's kept as it is");
            }
        }
        Ok(())
    }

    /// The queue's row names the log `to` from now on, if it still names `from`. Whether it does.
    async fn name_log(&self, row: &str, from: &str, to: &str) -> anyhow::Result<bool> {
        let Some((mut v, version)) = self.meta.get_versioned(kind::QUEUE, row).await? else { return Ok(false) };
        if meta::generation_of(&v) != from {
            return Ok(false);
        }
        v["generation"] = to.into();
        let named = self.meta.cas(kind::QUEUE, row, Some(version), &v).await?.is_some();
        if named {
            info!(%row, from, to, "a queue had two logs; its row names the one it's served from");
        }
        Ok(named)
    }

    /// A queue's row was changed: if the queue runs here, it goes on naming the log it runs on.
    pub(crate) async fn keep_log(&self, row: &str) {
        let parts = meta::split_key(row);
        let [vhost, name] = parts[..] else { return };
        // Of a queue in parts only the first one's node: two that disagree would write it over in turn.
        let Some(served) = self.owned.read().get(&queue_key(vhost, name, 0)).map(|o| o.generation.clone()) else { return };
        let kept = async {
            let history = self.meta.history(kind::QUEUE, row).await?;
            match meta::generations(&history).last() {
                // (Else it was deleted and declared again, and this node is about to hear of it.)
                Some(named) if *named != served && meta::same_queue(&history, &served) => self.name_log(row, named, &served).await,
                _ => Ok(true),
            }
        };
        if let Err(e) = kept.await {
            warn!(%row, error = %format!("{e:#}"), "can't look which log a queue's row names; it's looked at again when the queue moves");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn a_queue_goes_on_with_the_log_it_was_served_from_last() {
        let ago = |minutes: u64| SystemTime::now() - Duration::from_secs(60 * minutes);
        let held = |at: u64| Some(LastUse { since: ago(90_000), at: ago(at), held: true, bytes: 100 });
        let opened = |since: u64, at: u64| Some(LastUse { since: ago(since), at: ago(at), held: false, bytes: 100 });
        // The last one is named.
        let pick = |logs: &[Option<LastUse>]| served(&logs.iter().map(|u| (String::new(), u.clone())).collect::<Vec<_>>());
        assert_eq!(pick(&[held(5), None]), 0);
        assert_eq!(pick(&[held(50_000), None]), 0, "it waited there all the time");
        assert_eq!(pick(&[held(1_440), opened(10, 10)]), 0, "it has just moved, and was idle before");
        assert_eq!(pick(&[held(1_440), opened(10_000, 10)]), 1, "it moved some time or other");
        assert_eq!(pick(&[held(5), opened(10_000, 9_000)]), 0, "it moved there and back");
        assert_eq!(pick(&[held(50_000), opened(40_000, 10), None]), 2, "it moved on to a third one");
        assert_eq!(pick(&[held(20), opened(10, 10), None]), 0);
        assert_eq!(pick(&[held(20), held(10)]), 1);
        assert_eq!(pick(&[held(10), held(20)]), 0, "both were used, and this one last");
        let one = held(5);
        assert_eq!(pick(&[one.clone(), one, None]), 2, "which one?");
        assert_eq!(pick(&[held(20), held(10), None]), 1, "it was used there last");
        assert_eq!(pick(&[held(10), held(20), None]), 0);
        assert_eq!(pick(&[held(50_000), held(10), held(20)]), 1);
        assert_eq!(pick(&[held(50_000), opened(40_000, 10), held(20)]), 2, "it was served from an empty one last");
        assert_eq!(pick(&[opened(5, 5), None]), 1);
        assert_eq!(pick(&[None, None]), 1);
    }
}

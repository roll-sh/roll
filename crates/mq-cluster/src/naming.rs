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
use mq_core::meta::{self, MetaStore, kind};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::{info, warn};

/// How long the metadata may take to say which log a queue has.
const ASKED: Duration = Duration::from_secs(5);
/// How many queues are asked for in one question.
const TOGETHER: usize = 256;
/// A log that never held anything, and was first opened this recently, doesn't count as served.
const JUST_MOVED: Duration = Duration::from_secs(3600);

type History = Vec<Option<serde_json::Value>>;

/// The queues that wait to hear which log they have.
#[derive(Default)]
pub(crate) struct Asking {
    waiting: Mutex<VecDeque<(String, oneshot::Sender<History>)>>,
    /// Held by the one that asks.
    last: tokio::sync::Mutex<Last>,
}

/// How the last question went.
struct Last {
    /// When there was no answer.
    silent: Option<tokio::time::Instant>,
    /// How many queues the next one is for.
    together: usize,
}

impl Default for Last {
    fn default() -> Self {
        Last { silent: None, together: TOGETHER }
    }
}

impl Asking {
    /// What a queue's row has said. One question at a time, for all the queues that wait by then: a
    /// node that takes over many has them asked for together. The time counts from when it's sent. If
    /// there's no answer, those that waited meanwhile don't wait for another one, and the next question is
    /// for one queue, the one after it for two, and so on: a slow store may still answer a small one.
    async fn ask(&self, meta: &dyn MetaStore, row: &str) -> anyhow::Result<History> {
        let (tell, mut told) = oneshot::channel();
        self.waiting.lock().push_back((row.to_string(), tell));
        let mut last = self.last.lock().await;
        if let Ok(history) = told.try_recv() {
            return Ok(history);
        }
        // (From here on it's the one that asks: its own place in the line is void.)
        drop(told);
        anyhow::ensure!(last.silent.is_none_or(|t| t.elapsed() >= ASKED), "the metadata didn't answer just now");
        let others: Vec<(String, oneshot::Sender<History>)> = {
            let mut waiting = self.waiting.lock();
            waiting.retain(|(_, tell)| !tell.is_closed());
            let n = waiting.len().min(last.together - 1);
            waiting.drain(..n).collect()
        };
        let mut rows: Vec<String> = others.iter().map(|(row, _)| row.clone()).chain([row.to_string()]).collect();
        rows.sort();
        rows.dedup();
        let answer = tokio::time::timeout(ASKED, meta.histories(kind::QUEUE, &rows)).await;
        *last = match &answer {
            Ok(_) => Last { silent: None, together: (last.together * 2).min(TOGETHER) },
            Err(_) => Last { silent: Some(tokio::time::Instant::now()), together: 1 },
        };
        let all = match answer.map_err(anyhow::Error::from).and_then(|a| a) {
            Ok(all) => all,
            Err(e) => {
                // The others are asked for again.
                let mut waiting = self.waiting.lock();
                others.into_iter().rev().for_each(|o| waiting.push_front(o));
                return Err(e);
            }
        };
        let of = |row: &str| all.get(row).cloned().unwrap_or_default();
        for (row, tell) in others {
            let _ = tell.send(of(&row));
        }
        Ok(of(row))
    }
}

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
    /// Find out which log the queue has, before any is opened (that would look like a use of it).
    pub(crate) async fn find_log(&self, start: &mut QueueStart) -> anyhow::Result<()> {
        let logs = self.broker_logs();
        let row = meta::key(&[&start.meta.vhost, &start.meta.name]);
        let mut generations = match self.asking.ask(self.meta.as_ref(), &row).await {
            // Its owner has let go of it, and this node is about to hear of that.
            Ok(h) if h.last().is_some_and(Option::is_none) => anyhow::bail!("the queue is deleted"),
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
        let [vhost, name] = &parts[..] else { return };
        // Of a queue in parts only the first one's node: two that disagree would write it over in turn.
        let Some(served) = self.owned.read().get(&queue_key(vhost, name, 0)).map(|o| o.generation.clone()) else { return };
        let kept = async {
            let Some(broker) = self.broker() else { return Ok(true) };
            let history = broker.picture.asks(self.meta.history(kind::QUEUE, row)).await?;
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
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    const A_MOMENT: Duration = Duration::from_millis(10);

    /// Answers when it's let, a moment later, and never a question for more than `most` rows. The `fails`th
    /// one fails.
    struct Store {
        lets: tokio::sync::Semaphore,
        most: usize,
        fails: usize,
        questions: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl MetaStore for Store {
        async fn write_of(&self, _: &meta::Of, _: &str, _: &str, _: Option<&Value>, _: Option<Option<i64>>) -> anyhow::Result<meta::Wrote> {
            unimplemented!()
        }
        async fn histories(&self, _: &str, keys: &[String]) -> anyhow::Result<HashMap<String, History>> {
            let question = self.questions.fetch_add(1, Ordering::SeqCst) + 1;
            self.lets.acquire().await?.forget();
            tokio::time::sleep(A_MOMENT).await;
            if keys.len() > self.most {
                std::future::pending::<()>().await;
            }
            anyhow::ensure!(question != self.fails, "connection closed");
            Ok(keys.iter().map(|k| (k.clone(), vec![Some(k.as_str().into())])).collect())
        }
        async fn get(&self, _: &str, _: &str) -> anyhow::Result<Option<Value>> {
            unimplemented!()
        }
        async fn put(&self, _: &str, _: &str, _: &Value) -> anyhow::Result<i64> {
            unimplemented!()
        }
        async fn delete(&self, _: &str, _: &str) -> anyhow::Result<()> {
            unimplemented!()
        }
        async fn list(&self, _: &str) -> anyhow::Result<Vec<(String, Value)>> {
            unimplemented!()
        }
        async fn cas(&self, _: &str, _: &str, _: Option<i64>, _: &Value) -> anyhow::Result<Option<i64>> {
            unimplemented!()
        }
        async fn get_versioned(&self, _: &str, _: &str) -> anyhow::Result<Option<(Value, i64)>> {
            unimplemented!()
        }
        async fn changes_since(&self, _: i64) -> anyhow::Result<(Vec<meta::Change>, i64)> {
            unimplemented!()
        }
        fn describe(&self) -> String {
            "test".into()
        }
    }

    /// `n` queues ask, one after the other, and each until it has its answer if `until_told`.
    async fn asked(store: &Arc<Store>, n: usize, until_told: bool) -> Vec<tokio::task::JoinHandle<bool>> {
        let asking = Arc::new(Asking::default());
        let mut all = Vec::new();
        for i in 0..n {
            let (asking, store) = (asking.clone(), store.clone());
            all.push(tokio::spawn(async move {
                let row = format!("q{i}");
                loop {
                    match asking.ask(store.as_ref(), &row).await {
                        Ok(h) => return h == [Some(row.as_str().into())],
                        Err(_) if until_told => tokio::time::sleep(Duration::from_millis(100)).await,
                        Err(_) => return false,
                    }
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        all
    }

    /// A question for one row waits, and five more queues are in the line. The next question is for those.
    /// It fails, or whoever asked goes away: the others are told all the same.
    #[tokio::test(start_paused = true)]
    async fn the_others_are_told_when_the_one_that_asks_is_not() {
        for goes_away in [false, true] {
            let store = Arc::new(Store { lets: tokio::sync::Semaphore::new(0), most: 100, fails: if goes_away { 0 } else { 2 }, questions: AtomicUsize::new(0) });
            let mut all = asked(&store, 6, false).await;
            store.lets.add_permits(1);
            tokio::time::sleep(A_MOMENT * 2).await;
            assert_eq!(store.questions.load(Ordering::SeqCst), 2);
            if goes_away {
                all[1].abort();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            store.lets.add_permits(100);
            let second = all.remove(1).await;
            assert!(if goes_away { second.is_err() } else { !second.unwrap() });
            for a in all {
                assert!(a.await.unwrap(), "goes away: {goes_away}");
            }
        }
    }

    /// A store so slow that it answers in time only what's asked for a few rows: they're all told.
    #[tokio::test(start_paused = true)]
    async fn a_slow_store_is_asked_for_fewer() {
        let store = Arc::new(Store { lets: tokio::sync::Semaphore::new(100_000), most: 50, fails: 0, questions: AtomicUsize::new(0) });
        let began = tokio::time::Instant::now();
        for a in asked(&store, 300, true).await {
            assert!(a.await.unwrap());
        }
        assert!(began.elapsed() < Duration::from_secs(100), "{:?}", began.elapsed());
    }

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

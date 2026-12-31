//! One question to the catalog for all who wait. A node that takes over many databases loads them at once, and the catalog has few
//! connections: one question is asked at a time, and whoever comes meanwhile is in the next, with all the others who wait by then.
//!
//! - **An answer is never from before it was asked for:** who comes while one is being asked isn't told what that finds.
//! - **It runs by itself,** on a thread that may wait: whoever asks can do something else beside it, and who leaves takes nobody along.
//! - What goes wrong in it is everybody's who is in it.

use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::oneshot;

/// Answers all that it's given. One that it leaves out has no answer.
type Ask<A> = Box<dyn Fn(Vec<String>) -> HashMap<String, A> + Send + Sync>;

pub(crate) struct Together<A>(Arc<Line<A>>);

struct Line<A> {
    ask: Ask<A>,
    /// The most that one question is about. (All who are in it are told at its end.)
    most: usize,
    waiting: Mutex<Waiting<A>>,
}

struct Waiting<A> {
    who: Vec<(String, oneshot::Sender<Option<A>>)>,
    /// Somebody asks, until nobody waits.
    asking: bool,
    /// Questions so far.
    asked: u64,
}

impl<A> Clone for Together<A> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<A: Clone + Send + 'static> Together<A> {
    pub fn new(most: usize, ask: impl Fn(Vec<String>) -> HashMap<String, A> + Send + Sync + 'static) -> Self {
        Self(Arc::new(Line { ask: Box::new(ask), most, waiting: Mutex::new(Waiting { who: Vec::new(), asking: false, asked: 0 }) }))
    }

    /// The answer about `id`, of a question that begins from now on. `None`: that has none.
    pub async fn ask(&self, id: &str) -> Option<A> {
        let (tell, told) = oneshot::channel();
        let first = {
            let mut waiting = self.0.waiting.lock();
            waiting.who.push((id.to_string(), tell));
            !std::mem::replace(&mut waiting.asking, true)
        };
        if first {
            tokio::spawn(all(self.0.clone()));
        }
        told.await.ok().flatten()
    }

    pub fn asked(&self) -> u64 {
        self.0.waiting.lock().asked
    }
}

/// Ask for as long as somebody waits.
async fn all<A: Clone + Send + 'static>(line: Arc<Line<A>>) {
    loop {
        let (ids, who) = {
            let mut waiting = line.waiting.lock();
            waiting.who.retain(|w| !w.1.is_closed());
            if waiting.who.is_empty() {
                // (In the same look: whoever comes after it finds that nobody asks.)
                (waiting.asking, waiting.who) = (false, Vec::new());
                return;
            }
            waiting.asked += 1;
            // (Those who came first, and everybody who asks the same.)
            let mut ids = BTreeSet::new();
            let (who, later): (Vec<_>, Vec<_>) = std::mem::take(&mut waiting.who).into_iter().partition(|w| ids.contains(&w.0) || ids.len() < line.most && ids.insert(w.0.clone()));
            waiting.who = later;
            (ids.into_iter().collect::<Vec<_>>(), who)
        };
        let asks = line.clone();
        // (One that ended in a panic answered nobody.)
        let found = tokio::task::spawn_blocking(move || (asks.ask)(ids)).await.unwrap_or_default();
        for (id, tell) in who {
            let _ = tell.send(found.get(&id).cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Databases that are opened at the same time are in one question for the catalog's rows, and each hears its own: what is there by
    /// then, that it was deleted, or that there is none.
    #[tokio::test]
    async fn many_that_are_opened_ask_once() {
        use crate::{Catalog, Error, Product};
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_sqlite(&dir.path().join("c.db"), code_sql::SqliteOptions::default()).unwrap();
        let catalog = Catalog::open(db.clone(), Product { name: "mysql", id_prefix: "my-" }).unwrap();
        for i in 0..12i64 {
            let sql = "INSERT INTO databases (id, name, region, tenant, history_days, protected, size_bytes, created_ms, deleted_ms, account) VALUES (?1, ?1, 'r', ?2, 7, 0, ?3, 0, ?4, ?5)";
            db.execute(sql, code_sql::params![format!("my-{i}"), format!("mysql/{i}"), i, (i == 3).then_some(1), (i != 4).then_some("usr_a")]).unwrap();
        }
        let ask = |i: i64| {
            let c = catalog.clone();
            tokio::spawn(async move { c.entry(&format!("my-{i}")).await })
        };
        for (i, asked) in (0..13).zip((0..13).map(ask).collect::<Vec<_>>()) {
            match (i, asked.await.unwrap()) {
                (3, Err(Error::Conflict { code: "deleted", .. })) | (12, Err(Error::NotFound(_))) => {}
                (i, Ok(e)) if i != 3 && i != 12 => {
                    assert_eq!((e.database.tenant, e.database.size_bytes, e.account.is_some()), (format!("mysql/{i}"), i, i != 4));
                }
                (i, other) => panic!("{i}: {other:?}"),
            }
        }
        assert_eq!(catalog.entries_asked(), 1);
        // One that was restored is where it is by now.
        db.execute("UPDATE databases SET tenant = 'mysql/other' WHERE id = 'my-0'", ()).unwrap();
        assert_eq!(ask(0).await.unwrap().unwrap().database.tenant, "mysql/other");
        // And one that can't be read is nobody's end.
        db.execute("ALTER TABLE databases RENAME TO away", ()).unwrap();
        for asked in [ask(0), ask(1)] {
            assert!(matches!(asked.await.unwrap(), Err(Error::Internal(_) | Error::Busy(_))));
        }
    }

    /// Whoever comes while a question is on its way is in the next, all together; and nobody is told what was found before they asked.
    #[tokio::test]
    async fn all_who_wait_are_in_the_next_question() {
        let (goes, go) = mpsc::channel::<()>();
        let (tell, told) = mpsc::channel();
        let (go, nth) = (Mutex::new(go), Mutex::new(0));
        let t = Together::new(9, move |ids: Vec<String>| {
            let n = std::mem::replace(&mut *nth.lock(), 1);
            tell.send(ids.clone()).unwrap();
            go.lock().recv().unwrap();
            assert!(!ids.iter().any(|i| i == "bad"));
            ids.into_iter().filter(|i| i != "nobody").map(|i| (i, n)).collect()
        });
        let ask = |id: &'static str| {
            let t = t.clone();
            tokio::spawn(async move { t.ask(id).await })
        };
        let first = ask("a");
        let begun = tokio::task::spawn_blocking(move || (told.recv().unwrap(), told)).await.unwrap();
        assert_eq!(begun.0, ["a"]);
        let next: Vec<_> = ["b", "a", "nobody", "a"].map(ask).into();
        let left = ask("c");
        tokio::time::sleep(Duration::from_millis(20)).await;
        left.abort();
        let _ = left.await;
        goes.send(()).unwrap();
        goes.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Some(0));
        let mut answers = Vec::new();
        for n in next {
            answers.push(n.await.unwrap());
        }
        assert_eq!(answers, [Some(1), Some(1), None, Some(1)]);
        assert_eq!((begun.1.recv().unwrap(), t.asked()), (vec!["a".to_string(), "b".into(), "nobody".into()], 2));
        // One that goes wrong is over, and the next begins anew.
        goes.send(()).unwrap();
        assert_eq!(t.ask("bad").await, None);
        goes.send(()).unwrap();
        assert_eq!(t.ask("a").await, Some(1));
        while t.0.waiting.lock().asking {
            tokio::task::yield_now().await;
        }
    }

    /// Of very many some are told sooner: a question is about so many at most, however many ask the same.
    #[tokio::test]
    async fn a_question_is_about_so_many() {
        let t = Together::new(2, |ids: Vec<String>| {
            assert!(ids.len() <= 2);
            ids.into_iter().map(|i| (i.clone(), i)).collect()
        });
        let all: Vec<_> = ["a", "b", "a", "c", "b", "d", "e", "a"].map(|id| (id, t.clone())).map(|(id, t)| tokio::spawn(async move { (id, t.ask(id).await) })).into();
        for one in all {
            let (id, told) = one.await.unwrap();
            assert_eq!(told.as_deref(), Some(id));
        }
        assert_eq!(t.asked(), 3);
    }
}

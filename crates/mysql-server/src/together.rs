//! One question for all who wait. The catalog has few connections, and each question keeps a thread: so one is asked at a time, and
//! whoever comes meanwhile is in the next one, together with all the others who wait by then.
//!
//! - **An answer is never older than the question:** who comes while one is being asked isn't told what that finds.
//! - **Whoever comes when nobody asks begins it themselves,** and is answered then and there if the catalog answers at once. On a busy
//!   node another task has its turn late, and a network's clients are looked up a few at a time. What isn't done in that one step
//!   goes on in a task of its own, so nobody's question depends on who began it.
//! - **One that is asked goes on** whoever leaves: the others get their answer. Who has left before it was asked isn't in it. What
//!   somebody brought along (a stranger's place) is kept until their question is over, also if they left.
//! - **An error is everybody's** who is in that question.
//! - While nobody asks there is nothing here, no task either.

use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio::sync::oneshot;

/// The most that are in one question about users.
pub(crate) const MOST: usize = 256;
/// The most of one database that are in it: the others' come sooner then.
const OF_ONE: usize = 16;

type Answer<A> = Result<Arc<A>, Arc<anyhow::Error>>;
/// Answers each of what it's given, in that order.
type Ask<Q, A> = Box<dyn Fn(Vec<Q>) -> BoxFuture<'static, anyhow::Result<Vec<A>>> + Send + Sync>;

pub(crate) struct Together<Q, A, K = ()> {
    ask: Ask<Q, A>,
    /// Whose a question is: its database.
    of: fn(&Q) -> &str,
    /// The most that are in one question. (Those in it are all answered at its end.)
    most: usize,
    line: Mutex<Line<Q, A, K>>,
}

struct Line<Q, A, K> {
    /// In the order in which they came first.
    waits: VecDeque<Q>,
    who: HashMap<Q, Vec<Waits<A, K>>>,
    /// Somebody asks.
    asking: bool,
}

struct Waits<A, K> {
    tell: oneshot::Sender<Answer<A>>,
    _keeps: K,
}

impl<Q: Clone + Eq + Hash + Send + Sync + 'static, A: Send + Sync + 'static, K: Send + 'static> Together<Q, A, K> {
    pub fn new(most: usize, of: fn(&Q) -> &str, ask: impl Fn(Vec<Q>) -> BoxFuture<'static, anyhow::Result<Vec<A>>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Together { ask: Box::new(ask), of, most, line: Mutex::new(Line { waits: VecDeque::new(), who: HashMap::new(), asking: false }) })
    }

    /// The answer to `q`, of a question that begins from now on. It `keeps` that until then.
    pub async fn ask(self: &Arc<Self>, q: Q, keeps: K) -> Answer<A> {
        let (tell, told) = oneshot::channel();
        let asks = {
            let mut line = self.line.lock();
            let line = &mut *line;
            line.who.entry(q.clone()).or_insert_with(|| {
                line.waits.push_back(q);
                Vec::new()
            }).push(Waits { tell, _keeps: keeps });
            !std::mem::replace(&mut line.asking, true)
        };
        if asks {
            let mut all = self.clone().all().boxed();
            if futures::poll!(&mut all).is_pending() {
                tokio::spawn(all);
            }
        }
        told.await.unwrap_or_else(|_| Err(Arc::new(anyhow::anyhow!("the question was given up"))))
    }

    /// Those that are asked for next, and who waits for each. `None`: nobody waits, and whoever asked this no longer asks.
    #[allow(clippy::type_complexity)]
    fn next(&self) -> Option<(Vec<Q>, Vec<Vec<Waits<A, K>>>)> {
        let mut line = self.line.lock();
        let line = &mut *line;
        let (mut all, mut who, mut each, mut later) = (Vec::new(), Vec::new(), HashMap::<String, usize>::new(), VecDeque::new());
        while let Some(q) = line.waits.pop_front() {
            if line.who.get(&q).is_none_or(|w| w.iter().all(|w| w.tell.is_closed())) {
                line.who.remove(&q);
                continue;
            }
            let n = each.entry((self.of)(&q).to_string()).or_default();
            if all.len() == self.most || *n == OF_ONE {
                later.push_back(q);
                continue;
            }
            *n += 1;
            who.push(line.who.remove(&q).unwrap_or_default());
            all.push(q);
        }
        line.waits = later;
        if all.is_empty() {
            // (In the same look: whoever comes after it finds that nobody asks.)
            line.asking = false;
            return None;
        }
        Some((all, who))
    }

    /// Ask for as long as somebody waits.
    async fn all(self: Arc<Self>) {
        let mut next = self.next();
        while let Some((all, who)) = next {
            let n = all.len();
            // (What goes wrong in it, however badly, is an answer too.)
            let asked = AssertUnwindSafe(async { (self.ask)(all).await }).catch_unwind().await;
            let answers = match asked.unwrap_or_else(|_| Err(anyhow::anyhow!("the question ended in a panic"))) {
                Ok(answers) if answers.len() == n => answers.into_iter().map(|a| Ok(Arc::new(a))).collect(),
                Ok(_) => vec![Err(Arc::new(anyhow::anyhow!("not everybody was answered"))); n],
                Err(e) => vec![Err(Arc::new(e)); n],
            };
            // (Many may have asked the same: one application behind one address.)
            let told: usize = who.iter().map(Vec::len).sum();
            for (who, answer) in who.into_iter().zip(answers) {
                who.into_iter().for_each(|w| _ = w.tell.send(answer.clone()));
            }
            // Those whose place in the line hung on this question come first: a network's next ones, whose places are free now. Or each
            // second question would have but the one who came before them. (And whoever began this goes with their answer. One who was
            // alone, with nobody behind them, is answered at once.)
            if told > 1 || !self.line.lock().waits.is_empty() {
                tokio::task::yield_now().await;
            }
            next = self.next();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;
    use tokio::sync::{Semaphore, mpsc};

    type Of = (String, String);

    /// Each question is told what's in it, and waits until it's let go. (One about `bad` fails, one about `worse` panics.)
    #[allow(clippy::type_complexity)]
    fn line() -> (Arc<Together<Of, usize>>, mpsc::UnboundedReceiver<Vec<Of>>, Arc<Semaphore>) {
        let (tell, told) = mpsc::unbounded_channel();
        let (goes, n) = (Arc::new(Semaphore::new(0)), Arc::new(AtomicUsize::new(0)));
        let go = goes.clone();
        let t = Together::new(MOST, |q: &Of| &q.0, move |all: Vec<Of>| {
            let (tell, go, n) = (tell.clone(), go.clone(), n.clone());
            Box::pin(async move {
                let nth = n.fetch_add(1, SeqCst);
                tell.send(all.clone()).unwrap();
                go.acquire().await.unwrap().forget();
                assert!(!all.iter().any(|q| q.1 == "worse"), "as bad as can be");
                anyhow::ensure!(!all.iter().any(|q| q.1 == "bad"), "it can't be read");
                Ok(vec![nth; all.len()])
            })
        });
        (t, told, goes)
    }

    fn q(db: &str, user: &str) -> Of {
        (db.into(), user.into())
    }

    fn asks(t: &Arc<Together<Of, usize>>, q: Of) -> tokio::task::JoinHandle<Answer<usize>> {
        let t = t.clone();
        tokio::spawn(async move { t.ask(q, ()).await })
    }

    #[tokio::test]
    async fn all_who_wait_are_in_the_next_question() {
        let (t, mut told, goes) = line();
        let first = asks(&t, q("a", "x"));
        assert_eq!(told.recv().await.unwrap(), [q("a", "x")]);
        // Who asks the same meanwhile isn't told what that one finds.
        let more: Vec<_> = [("a", "x"), ("b", "x"), ("a", "x"), ("a", "y")].map(|(d, u)| asks(&t, q(d, u))).into();
        let left = asks(&t, q("c", "x"));
        tokio::time::sleep(Duration::from_millis(20)).await;
        left.abort();
        let _ = left.await;
        goes.add_permits(1);
        assert_eq!(*first.await.unwrap().unwrap(), 0);
        assert_eq!(told.recv().await.unwrap(), [q("a", "x"), q("b", "x"), q("a", "y")]);
        goes.add_permits(1);
        for m in more {
            assert_eq!(*m.await.unwrap().unwrap(), 1);
        }
        // Nobody asks for anything any more, and the next begins anew.
        while t.line.lock().asking {
            tokio::task::yield_now().await;
        }
        assert!(t.line.lock().who.is_empty());
        goes.add_permits(1);
        assert_eq!(*t.ask(q("a", "x"), ()).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn what_goes_wrong_is_everybodys_and_over_then() {
        for (wrong, says) in [("bad", "can't be read"), ("worse", "panic")] {
            let (t, mut told, goes) = line();
            let first = asks(&t, q("a", "x"));
            told.recv().await.unwrap();
            let (one, other) = (asks(&t, q("a", wrong)), asks(&t, q("b", "x")));
            tokio::time::sleep(Duration::from_millis(20)).await;
            goes.add_permits(3);
            assert!(first.await.unwrap().is_ok());
            for e in [one.await.unwrap(), other.await.unwrap()] {
                let e = e.unwrap_err().to_string();
                assert!(e.contains(says), "{e}");
            }
            assert!(t.ask(q("b", "x"), ()).await.is_ok());
        }
    }

    /// Whoever's question it was that began leaves: the others are answered all the same.
    #[tokio::test]
    async fn who_leaves_takes_nobody_along() {
        let (t, mut told, goes) = line();
        let first = asks(&t, q("a", "x"));
        told.recv().await.unwrap();
        let beside = asks(&t, q("b", "x"));
        tokio::time::sleep(Duration::from_millis(20)).await;
        first.abort();
        goes.add_permits(2);
        assert_eq!(*beside.await.unwrap().unwrap(), 1);
    }

    #[tokio::test]
    async fn one_database_doesnt_fill_a_question() {
        let (t, mut told, goes) = line();
        let done = Arc::new(AtomicBool::new(false));
        let first = asks(&t, q("a", "x"));
        told.recv().await.unwrap();
        let many: Vec<_> = (0..40).map(|n| asks(&t, q("a", &format!("u{n}")))).collect();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (other, d) = (asks(&t, q("b", "x")), done.clone());
        tokio::spawn(async move { other.await.unwrap().map(|_| d.store(true, SeqCst)) });
        tokio::time::sleep(Duration::from_millis(20)).await;
        goes.add_permits(1);
        first.await.unwrap().unwrap();
        let next = told.recv().await.unwrap();
        assert!(next.len() == OF_ONE + 1 && next.contains(&q("b", "x")), "{next:?}");
        goes.add_permits(9);
        for m in many {
            m.await.unwrap().unwrap();
        }
        assert!(done.load(SeqCst));
    }

    /// Whoever comes alone is answered at once, without any other task: in the first poll.
    #[tokio::test]
    async fn who_comes_alone_waits_for_nobody() {
        let t: Arc<Together<Of, usize>> = Together::new(MOST, |q| &q.0, |all| Box::pin(async move { Ok(vec![7; all.len()]) }));
        for _ in 0..3 {
            assert_eq!(*t.ask(q("a", "x"), ()).now_or_never().expect("at once").unwrap(), 7);
            assert!(!t.line.lock().asking);
        }
    }

    #[tokio::test]
    async fn many_need_one_more_question() {
        let (t, mut told, goes) = line();
        let first = asks(&t, q("a", "x"));
        told.recv().await.unwrap();
        let many: Vec<_> = (0..200).map(|n| asks(&t, q(&format!("d{}", n % 100), "x"))).collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        goes.add_permits(2);
        first.await.unwrap().unwrap();
        for m in many {
            assert_eq!(*m.await.unwrap().unwrap(), 1);
        }
    }

    /// Who leaves while they are asked for has what they brought along kept until that is over.
    #[tokio::test]
    async fn what_somebody_brought_is_kept_until_their_question_is_over() {
        let goes = Arc::new(Semaphore::new(0));
        let go = goes.clone();
        let t: Arc<Together<Of, (), Arc<()>>> = Together::new(MOST, |q| &q.0, move |all| {
            let go = go.clone();
            Box::pin(async move {
                go.acquire().await.unwrap().forget();
                Ok(vec![(); all.len()])
            })
        });
        let (brought, kept) = (Arc::new(()), t.clone());
        let mine = brought.clone();
        let asked = tokio::spawn(async move { kept.ask(q("a", "x"), mine).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        asked.abort();
        let _ = asked.await;
        assert_eq!(Arc::strong_count(&brought), 2);
        goes.add_permits(1);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(Arc::strong_count(&brought), 1);
    }
}

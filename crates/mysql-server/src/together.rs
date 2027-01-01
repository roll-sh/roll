//! One question for all who wait. The catalog has few connections, and each question keeps a thread: so one is asked at a time, and
//! whoever comes meanwhile is in the next one, together with all the others who wait by then.
//!
//! - **An answer is never older than the question:** who comes while one is being asked isn't told what that finds.
//! - **Whoever comes when nobody asks begins it themselves,** and is answered then and there if the catalog answers at once. On a busy
//!   node another task has its turn late: so nobody waits for a turn before they are in line, and the next question begins as soon
//!   as one is over. What isn't done in that first step goes on in a task of its own, and nobody's question depends on who began it.
//! - **One that is asked goes on** whoever leaves: the others get their answer. Who has left before it was asked isn't in it.
//! - **A network has a bounded part of each question** ([`OF_NETWORK`]), if nobody has checked its clients' passwords yet. As only one is
//!   asked at a time, who comes again and again from many connections has no more than that.
//! - **An error is everybody's** who is in that question.
//! - While nobody asks there is nothing here, no task either.

use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::task::Poll;
use tokio::sync::oneshot;

/// The most that are in one question about users.
pub(crate) const MOST: usize = 256;
/// The most of one database that are in it: the others' come sooner then.
const OF_ONE: usize = 16;
/// The most that are in it for strangers of one network. A customer's come from one address when they connect again all at once, and a
/// question takes as long for sixteen as for one.
const OF_NETWORK: usize = 16;
/// Those who have left are swept out of the line when so many more have come than were there after the last time.
const SWEEP: usize = 256;

type Answer<A> = Result<Arc<A>, Arc<anyhow::Error>>;
/// Answers each of what it's given, in that order.
type Ask<Q, A> = Box<dyn Fn(Vec<Q>) -> BoxFuture<'static, anyhow::Result<Vec<A>>> + Send + Sync>;

pub(crate) struct Together<Q, A> {
    ask: Ask<Q, A>,
    /// Whose a question is: its database.
    of: fn(&Q) -> &str,
    /// The most that are in one question. (Those in it are all answered at its end.)
    most: usize,
    line: Mutex<Line<Q, A>>,
}

struct Line<Q, A> {
    /// In the order in which they came first.
    waits: VecDeque<Q>,
    who: HashMap<Q, Vec<Waits<A>>>,
    /// Somebody asks.
    asking: bool,
    /// So many may still come before those who have left are swept out.
    sweep: usize,
}

struct Waits<A> {
    tell: oneshot::Sender<Answer<A>>,
    /// A stranger's network.
    from: Option<IpAddr>,
}

impl<Q: Eq + Hash, A> Line<Q, A> {
    /// Who has left takes no room: in a long question many may come and go.
    fn sweep(&mut self) {
        self.who.retain(|_, w| {
            w.retain(|w| !w.tell.is_closed());
            !w.is_empty()
        });
        self.waits.retain(|q| self.who.contains_key(q));
        self.sweep = SWEEP + self.who.values().map(Vec::len).sum::<usize>();
    }
}

impl<Q: Clone + Eq + Hash + Send + Sync + 'static, A: Send + Sync + 'static> Together<Q, A> {
    pub fn new(most: usize, of: fn(&Q) -> &str, ask: impl Fn(Vec<Q>) -> BoxFuture<'static, anyhow::Result<Vec<A>>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Together { ask: Box::new(ask), of, most, line: Mutex::new(Line { waits: VecDeque::new(), who: HashMap::new(), asking: false, sweep: SWEEP }) })
    }

    /// The answer to `q`, of a question that begins from now on. `from`: the network of somebody whom nobody knows yet.
    pub async fn ask(self: &Arc<Self>, q: Q, from: Option<IpAddr>) -> Answer<A> {
        let (tell, told) = oneshot::channel();
        let asks = {
            let mut line = self.line.lock();
            let line = &mut *line;
            line.who.entry(q.clone()).or_insert_with(|| {
                line.waits.push_back(q);
                Vec::new()
            }).push(Waits { tell, from });
            match line.sweep.checked_sub(1) {
                Some(left) => line.sweep = left,
                None => line.sweep(),
            }
            !std::mem::replace(&mut line.asking, true)
        };
        if asks {
            let this = self.clone();
            let mut first = async move { this.one().await }.boxed();
            // (Whoever began this goes with their answer, and doesn't ask for all who came meanwhile.)
            match futures::poll!(&mut first) {
                Poll::Ready(false) => {}
                Poll::Ready(true) => _ = tokio::spawn(self.clone().others()),
                Poll::Pending => {
                    let this = self.clone();
                    tokio::spawn(async move {
                        if first.await {
                            this.others().await;
                        }
                    });
                }
            }
        }
        told.await.unwrap_or_else(|_| Err(Arc::new(anyhow::anyhow!("the question was given up"))))
    }

    /// Those that are asked for next, and who waits for each. `None`: nobody waits, and whoever asked this no longer asks.
    #[allow(clippy::type_complexity)]
    fn next(&self) -> Option<(Vec<Q>, Vec<Vec<Waits<A>>>)> {
        let mut line = self.line.lock();
        let line = &mut *line;
        let (mut all, mut who, mut each, mut later) = (Vec::new(), Vec::new(), HashMap::<String, usize>::new(), VecDeque::new());
        let mut networks = HashMap::<IpAddr, usize>::new();
        while let Some(q) = line.waits.pop_front() {
            if line.who.get(&q).is_none_or(|w| w.iter().all(|w| w.tell.is_closed())) {
                line.who.remove(&q);
                continue;
            }
            let n = each.entry((self.of)(&q).to_string()).or_default();
            // It's in for any of those who ask it: for one whose network has room, if none of them is known.
            let mut froms = line.who[&q].iter().filter(|w| !w.tell.is_closed()).map(|w| w.from);
            let r#for = froms.find(|f| f.is_none_or(|f| networks.get(&f).is_none_or(|n| *n < OF_NETWORK)));
            let Some(from) = r#for.filter(|_| all.len() < self.most && *n < OF_ONE) else {
                later.push_back(q);
                continue;
            };
            *n += 1;
            from.into_iter().for_each(|f| *networks.entry(f).or_default() += 1);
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

    /// One question, if somebody waits. Whether there may be another: if not, whoever asked this no longer asks.
    async fn one(&self) -> bool {
        let Some((all, who)) = self.next() else { return false };
        let n = all.len();
        // (What goes wrong in it, however badly, is an answer too.)
        let asked = AssertUnwindSafe(async { (self.ask)(all).await }).catch_unwind().await;
        let answers = match asked.unwrap_or_else(|_| Err(anyhow::anyhow!("the question ended in a panic"))) {
            Ok(answers) if answers.len() == n => answers.into_iter().map(|a| Ok(Arc::new(a))).collect(),
            Ok(_) => vec![Err(Arc::new(anyhow::anyhow!("not everybody was answered"))); n],
            Err(e) => vec![Err(Arc::new(e)); n],
        };
        for (who, answer) in who.into_iter().zip(answers) {
            who.into_iter().for_each(|w| _ = w.tell.send(answer.clone()));
        }
        let mut line = self.line.lock();
        line.asking = !line.waits.is_empty();
        line.asking
    }

    /// Ask for as long as somebody waits.
    async fn others(self: Arc<Self>) {
        while self.one().await {}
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
        tokio::spawn(async move { t.ask(q, None).await })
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
        assert_eq!(*t.ask(q("a", "x"), None).await.unwrap(), 2);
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
            assert!(t.ask(q("b", "x"), None).await.is_ok());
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
            assert_eq!(*t.ask(q("a", "x"), None).now_or_never().expect("at once").unwrap(), 7);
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

    /// Strangers of one network have a part of each question, whoever comes from elsewhere is in the next, also with the same user.
    #[tokio::test]
    async fn a_network_doesnt_fill_a_question() {
        let (t, mut told, goes) = line();
        let ip = |n: u8| Some(IpAddr::from([198, 51, 100, n]));
        let from = |q: Of, from: Option<IpAddr>| {
            let t = t.clone();
            tokio::spawn(async move { t.ask(q, from).await })
        };
        let first = from(q("a", "x"), ip(1));
        told.recv().await.unwrap();
        let mut all: Vec<_> = (0..40).map(|n| from(q(&format!("d{n}"), "x"), ip(1))).collect();
        tokio::time::sleep(Duration::from_millis(20)).await;
        // The last that the network asks for is somebody's from elsewhere too; and one that is logged in is in no network's part.
        all.extend([from(q("d39", "x"), ip(2)), from(q("e", "x"), ip(2)), from(q("f", "x"), None)]);
        tokio::time::sleep(Duration::from_millis(20)).await;
        goes.add_permits(1);
        first.await.unwrap().unwrap();
        let next = told.recv().await.unwrap();
        assert!(next.len() == OF_NETWORK + 3 && ["d0", "d15", "d39", "e", "f"].iter().all(|d| next.contains(&q(d, "x"))), "{next:?}");
        goes.add_permits(9);
        for a in all {
            a.await.unwrap().unwrap();
        }
    }

    /// Hundreds of one network, each for another user of another database, while a look takes 200 ms: all are answered within a few
    /// looks, and somebody from elsewhere waits for the one that goes on and for their own. A pool with one user is in at the second.
    #[tokio::test(start_paused = true)]
    async fn many_of_one_network_are_in_soon_and_hold_nobody_up() {
        let long = Duration::from_millis(200);
        for (pairs, looks) in [(200, 15), (1, 2)] {
            let t: Arc<Together<Of, ()>> = Together::new(MOST, |q| &q.0, move |all: Vec<Of>| {
                Box::pin(async move {
                    tokio::time::sleep(long).await;
                    Ok(vec![(); all.len()])
                })
            });
            let began = tokio::time::Instant::now();
            let ask = |from: u8, n: usize| {
                let t = t.clone();
                tokio::spawn(async move {
                    t.ask(q(&format!("d{n}"), "app"), Some(IpAddr::from([198, 51, 100, from]))).await.unwrap();
                    began.elapsed()
                })
            };
            let many: Vec<_> = (0..200).map(|n| ask(1, n % pairs)).collect();
            tokio::time::sleep(long * 5 / 2).await;
            let other = ask(2, 1000).await.unwrap();
            assert!(other <= long * 4, "{other:?}");
            let last = futures::future::join_all(many).await.into_iter().map(|m| m.unwrap()).max().unwrap();
            assert!(last <= long * looks, "{last:?}");
        }
    }

    /// Who comes and goes while a question takes long leaves nothing behind.
    #[tokio::test]
    async fn who_has_left_takes_no_room_in_the_line() {
        let (t, mut told, goes) = line();
        let first = asks(&t, q("a", "x"));
        told.recv().await.unwrap();
        for n in 0..5000 {
            assert!(t.ask(q("b", &format!("u{n}")), None).now_or_never().is_none());
        }
        let line = |t: &Together<Of, usize>| { let l = t.line.lock(); (l.waits.len(), l.who.len()) };
        assert!(line(&t).0 <= 2 * SWEEP && line(&t).1 <= 2 * SWEEP, "{:?}", line(&t));
        goes.add_permits(2);
        first.await.unwrap().unwrap();
    }
}

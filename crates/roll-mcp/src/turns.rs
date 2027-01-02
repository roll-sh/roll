//! Turns for what goes through all tools (a search of them, their list). It takes a processor some ten milliseconds, and one request
//! may ask for a hundred. So a node does one at a time, on a thread that serves nobody else meanwhile, and in turn for all who ask:
//! each has one in the node's line at most, and the next gets in when that's done. Whoever asks for many waits for their own.

use budget::{Budget, Hold, Share, Who};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// So long one waits for a turn.
const WAITS: Duration = Duration::from_secs(30);
/// So many callers stand in the node's line.
const CALLERS: usize = 10_000;

pub(crate) struct Turns {
    /// One for each caller. (As many wait for theirs as a [`Budget`] lets wait.)
    own: Arc<Budget>,
    node: Arc<Budget>,
}

/// Why there's nothing to answer.
#[derive(Debug, PartialEq)]
pub(crate) enum Not {
    /// As many of this caller's wait as may, or it took too long.
    Busy,
    /// It broke off.
    Done,
}

impl Default for Turns {
    fn default() -> Self {
        Turns { own: Budget::of_parts(Share { node: 1 << 20, owner: 1, database: 1 }, 1), node: Budget::of_one(1, CALLERS) }
    }
}

impl Turns {
    /// `work`, once it's `who`'s turn. Somebody who doesn't wait for it any more ends their place in line, but not what has begun.
    pub(crate) async fn take<T: Send + 'static>(&self, who: &Who, work: impl FnOnce() -> T + Send + 'static) -> Result<T, Not> {
        let turn = self.turn(who).await.ok_or(Not::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            work()
        })
        .await
        .map_err(|_| Not::Done)
    }

    async fn turn(&self, who: &Who) -> Option<(Hold, Hold)> {
        let until = Instant::now() + WAITS;
        let own = self.own.wait(who, 1, until).await.ok()?;
        // (Their own place goes back first, then the node's: the order of the two here.)
        Some((own, self.node.wait(&Who::new("node", "node"), 1, until).await.ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// One caller has 200 waiting: another's only search is next, and a third's after it. Past that the first hears that it's busy.
    #[tokio::test]
    async fn who_asks_for_many_waits_for_their_own() {
        let (turns, done) = (Arc::new(Turns::default()), Arc::new(Mutex::new(Vec::new())));
        let (go, begins) = std::sync::mpsc::channel::<()>();
        let begins = Arc::new(Mutex::new(begins));
        let ask = |name: &'static str| {
            let (turns, done, begins) = (turns.clone(), done.clone(), begins.clone());
            tokio::spawn(async move {
                turns
                    .take(&Who::new(name, name), move || {
                        // (Each waits until it's told to go on.)
                        begins.lock().unwrap().recv().unwrap();
                        done.lock().unwrap().push(name);
                    })
                    .await
            })
        };
        let many: Vec<_> = (0..201).map(|_| ask("many")).collect();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(ask("many").await.unwrap(), Err(Not::Busy));
        let others = [ask("one"), ask("another")];
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        for _ in 0..203 {
            go.send(()).unwrap();
        }
        for one in others.into_iter().chain(many) {
            assert_eq!(one.await.unwrap(), Ok(()));
        }
        let done = std::mem::take(&mut *done.lock().unwrap());
        assert_eq!((done.len(), &done[..4]), (203, &["many", "one", "another", "many"][..]));
        assert_eq!((turns.own.held(), turns.node.held()), (0, 0));
        // One that panics gives its turn back.
        assert_eq!(turns.take(&Who::new("one", "one"), || panic!("on purpose")).await, Err::<(), _>(Not::Done));
        assert_eq!(turns.take(&Who::new("one", "one"), || 7).await, Ok(7));
    }
}

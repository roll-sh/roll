//! rv-wire: whoever uses a database since before its move began, when it is lost while the others go on.

mod common;

use common::*;
use futures::future::BoxFuture;
use mysql_server::{Config, Owner, Refused, Tenure};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// The global allocator that a node needs.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

#[derive(Clone, Default)]
struct Until {
    lost: Arc<AtomicBool>,
    ending: CancellationToken,
}

impl Tenure for Until {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.ending.clone().cancelled_owned())
    }
    fn holds(&self) -> bool {
        !self.lost.load(SeqCst)
    }
}

impl Owner for Until {
    fn claim<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Tenure>) })
    }
}

/// The console's query holds the database by a lease and hears of its end by that alone. `when` it is lost: before the move, in its first
/// moment, or while the others go on. And how: another node has it, or storage says so.
#[tokio::test]
async fn whoever_holds_a_database_that_is_lost_hears_of_it() {
    let ms = Duration::from_millis;
    let mut late = vec![];
    for by_storage in [false, true] {
        for (when, wait) in [("in the first moment", 100), ("while the others go on", 1000)] {
            let s = server(Config { grace: ms(5000), sleep_after: ms(60_000), ..quick() }, None).await;
            let owner = Until::default();
            s.node.set_owner(Arc::new(owner.clone()));
            let lease = s.node.open("my-1").await.unwrap();
            owner.ending.cancel();
            tokio::time::sleep(ms(wait)).await;
            // (Somebody else works meanwhile, if they may.)
            let other = tokio::time::timeout(ms(50), s.node.open("my-1")).await;
            let began = Instant::now();
            if by_storage { s.counts.lost.cancel() } else { owner.lost.store(true, SeqCst) }
            let heard = tokio::time::timeout(ms(8000), lease.over()).await.is_ok();
            println!("LOST {when}, by storage: {by_storage}, another one goes on: {}: it hears of it: {heard}, after {:.1?}", other.is_ok(), began.elapsed());
            if !heard {
                late.push((when, by_storage));
            }
        }
    }
    assert!(late.is_empty(), "not within 8 s: {late:?}");
}

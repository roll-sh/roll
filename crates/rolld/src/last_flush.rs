//! The end of a process: every product stores what it still holds, whatever ended the process and
//! whatever another product's storage does, and then the process ends, whatever still runs.

use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use std::time::Duration;

/// The most a drain takes behind the edge, whatever `ROLL_DRAIN_TIMEOUT` says: with more, the kill
/// ([`LEAST`]) could come while the products store their rest.
const MOST_DRAIN: Duration = Duration::from_secs(70);

/// How long this process's drain may take: `set`, and on the fleet (`edge`) never more than
/// leaves the products their time.
pub fn drain(set: Duration, edge: bool) -> Duration {
    if edge { set.min(MOST_DRAIN) } else { set }
}

/// What the products always get after a stop that was asked for. On the fleet 70 s of drain, some
/// 20 s for the last clients and requests, these, [`LAST_STEP`] and [`MARGIN`] end 10 s before the
/// kill 120 s after SIGTERM (`StopTimeout`, deploy/cloud/aws/roll-cloud.yaml): its clock starts first.
pub const LEAST: Duration = Duration::from_secs(12);

/// What they get when the process ends by itself: the next one should start soon.
pub const AFTER_ERROR: Duration = Duration::from_secs(5);

/// For what comes after the products: the audit rows, and what was written meanwhile.
pub const LAST_STEP: Duration = Duration::from_secs(5);

const MARGIN: Duration = Duration::from_secs(2);

/// How long the products may take when a stop was asked for `since` ago: what the drain left of
/// its own time (`drain`), [`LEAST`] at least.
pub fn limit(drain: Duration, since: Duration) -> Duration {
    (drain + Duration::from_secs(10) + LEAST).saturating_sub(since).max(LEAST)
}

/// Ends the process once the products' `limit` and the last step are over, whatever still runs. On
/// a thread of its own: a runtime that goes waits for its blocking work, for ever if need be.
pub fn end_process_after(limit: Duration) {
    let after = limit + LAST_STEP + MARGIN;
    let end = move || {
        std::thread::sleep(after);
        crate::logs::stop_ends();
        tracing::error!(after_s = after.as_secs(), "still not done; ending the process");
        std::process::exit(1);
    };
    if let Err(e) = std::thread::Builder::new().name("last-flush-end".into()).spawn(end) {
        tracing::error!(error = %e, "nothing ends this process if its shutdown hangs");
    }
}

/// Runs every product's last flush side by side, each on a thread of its own (some block it), and
/// waits `limit` for them at most. An error, a panic or a flush that's too slow is logged with the
/// product's name and ends only that one. The first of them, if any.
///
/// One that's too slow isn't dropped but runs on: cut off halfway it could let go of its lock with
/// a log piece's number taken and the piece never stored.
pub async fn all(products: Vec<(&'static str, BoxFuture<'static, anyhow::Result<()>>)>, limit: Duration) -> Option<anyhow::Error> {
    let mut running: FuturesUnordered<_> = products
        .into_iter()
        .map(|(product, flush)| {
            let runtime = tokio::runtime::Handle::current();
            let flush = tokio::task::spawn_blocking(move || runtime.block_on(flush));
            async move {
                let r = match tokio::time::timeout(limit, flush).await {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => Err(anyhow::Error::from(e)),
                    Err(_) => Err(anyhow::anyhow!("not done after {limit:?}")),
                };
                (product, r)
            }
        })
        .collect();
    let mut first = None;
    while let Some((product, r)) = running.next().await {
        if let Err(e) = r {
            tracing::error!(product, error = format!("{e:#}"), "storing what was left at shutdown failed");
            first.get_or_insert(e.context(format!("{product}'s shutdown")));
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use std::sync::{Arc, Mutex};

    /// One product's error, panic, hanging storage or blocked thread takes nothing from the others,
    /// the first one to fail is what the process ends with, and one that's too slow still ends.
    #[tokio::test]
    async fn every_product_gets_its_last_flush() {
        let stored = Arc::new(Mutex::new(Vec::new()));
        let takes = |product: &'static str, ms: u64| {
            let stored = stored.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                stored.lock().unwrap().push(product);
                Ok(())
            }
            .boxed()
        };
        let blocks = async {
            std::thread::sleep(Duration::from_millis(1500));
            Ok(())
        };
        let fails = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            anyhow::bail!("storage is down")
        };
        let (limit, started) = (Duration::from_millis(1000), std::time::Instant::now());
        let ended = all(
            vec![
                ("blocks", blocks.boxed()),
                ("too slow", takes("too slow", 1300)),
                ("panics", async { panic!("a bug") }.boxed()),
                ("fails", fails.boxed()),
                ("quick", takes("quick", 0)),
                ("slow", takes("slow", 700)),
            ],
            limit,
        )
        .await;
        assert!(started.elapsed() < Duration::from_millis(1250), "side by side: {:?}", started.elapsed());
        assert_eq!(*stored.lock().unwrap(), ["quick", "slow"]);
        assert!(format!("{:#}", ended.unwrap()).starts_with("panics's shutdown: "));
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(stored.lock().unwrap().last(), Some(&"too slow"), "it was dropped");
        assert!(all(vec![("quick", takes("quick", 0))], limit).await.is_none());
    }

    /// Whatever the drain and the last clients took, the process has ended before the fleet's kill.
    #[test]
    fn the_process_ends_before_the_fleet_kills_it() {
        let s = Duration::from_secs;
        // The setting is 90 there.
        let most = drain(s(90), true);
        for took in 0..=90 {
            assert!(s(took) + limit(most, s(took)) + LAST_STEP + MARGIN <= s(110), "{took} s");
        }
        assert_eq!((drain(s(30), true), drain(s(90), false)), (s(30), s(90)));
        assert_eq!(limit(s(70), s(90)), LEAST);
        assert_eq!(limit(s(70), s(20)), s(72));
    }
}

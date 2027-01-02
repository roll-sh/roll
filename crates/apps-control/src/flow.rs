//! A body handed on piece by piece: what's under way is a piece or two, however much it is and however
//! slowly its visitor takes it.

use axum::body::Body;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use std::time::{Duration, Instant};

/// How a body ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Whole,
    /// Its source broke off.
    Broke,
    /// Its source said nothing for the longest pause.
    Silent,
    /// More than it may be.
    TooMuch,
    /// The visitor left, or took nothing for the longest pause.
    Left,
}

/// How long a body may take.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    /// The longest pause, on either side.
    pub(crate) pause: Duration,
    /// The whole of it, if that has an end.
    pub(crate) until: Option<Instant>,
}

/// `from` as a body of at most `most` bytes, at `pace`. One that doesn't end as it should breaks off, so
/// nobody takes a part for the whole. `end` hears how many bytes went, and how it ended.
pub(crate) fn pass<E: Send>(from: impl Stream<Item = Result<Bytes, E>> + Send + 'static, most: u64, pace: Pace, end: impl FnOnce(u64, End) + Send + 'static) -> Body {
    // (None: the end, as it should be.)
    let (to, taken) = tokio::sync::mpsc::channel::<Option<Bytes>>(1);
    tokio::spawn(async move {
        let mut from = Box::pin(from);
        let mut sent = 0u64;
        let pause = || pace.until.map_or(pace.pause, |u| pace.pause.min(u.saturating_duration_since(Instant::now())));
        let how = loop {
            let next = tokio::select! {
                _ = to.closed() => break End::Left,
                n = tokio::time::timeout(pause(), from.next()) => n,
            };
            let piece = match next {
                Err(_) => break End::Silent,
                Ok(Some(Err(_))) => break End::Broke,
                Ok(Some(Ok(b))) => Some(b),
                Ok(None) => None,
            };
            let (n, last) = (piece.as_ref().map_or(0, |b| b.len() as u64), piece.is_none());
            if sent + n > most {
                break End::TooMuch;
            }
            if !matches!(tokio::time::timeout(pause(), to.send(piece)).await, Ok(Ok(()))) {
                break End::Left;
            }
            sent += n;
            if last {
                break End::Whole;
            }
        };
        drop(from);
        end(sent, how);
    });
    Body::from_stream(futures::stream::unfold(Some(taken), |taken| async move {
        let mut taken = taken?;
        match taken.recv().await {
            Some(Some(b)) => Some((Ok(b), Some(taken))),
            Some(None) => None,
            None => Some((Err(std::io::Error::other("the answer broke off")), None)),
        }
    }))
}

/// Bytes at hand, in pieces of their own: what the connection still holds of one keeps nothing of the whole.
pub(crate) fn pieces(b: Bytes) -> impl Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static {
    futures::stream::unfold(b, |mut b| async move {
        let piece = b.split_to(b.len().min(64 << 10));
        (!piece.is_empty()).then(|| (Ok(Bytes::copy_from_slice(&piece)), b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::sync::mpsc;

    fn pace(ms: u64) -> Pace {
        Pace { pause: Duration::from_millis(ms), until: None }
    }

    /// What arrives of a body (None: it broke off), and how it ended for its sender.
    async fn through<E: Send + 'static>(from: impl Stream<Item = Result<Bytes, E>> + Send + 'static, most: u64, ms: u64) -> (Option<Bytes>, u64, End) {
        let (said, heard) = mpsc::channel();
        let b = pass(from, most, pace(ms), move |n, how| said.send((n, how)).unwrap());
        let got = b.collect().await.ok().map(|c| c.to_bytes());
        let (n, how) = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        (got, n, how)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_body_arrives_whole_or_breaks_off() {
        let whole: Bytes = (0..300_000u32).map(|n| n as u8).collect::<Vec<_>>().into();
        assert_eq!(through(pieces(whole.clone()), 300_000, 5_000).await, (Some(whole.clone()), 300_000, End::Whole));
        assert_eq!(through(pieces(Bytes::new()), 0, 5_000).await, (Some(Bytes::new()), 0, End::Whole));
        let (got, n, how) = through(pieces(whole.clone()), 299_999, 5_000).await;
        assert!(got.is_none() && n < 300_000 && how == End::TooMuch, "{n} {how:?}");
        let broken = futures::stream::iter([Ok(Bytes::from_static(b"a")), Err("gone")]);
        assert_eq!(through(broken, 10, 5_000).await, (None, 1, End::Broke));
        let silent = futures::stream::iter([Ok::<_, ()>(Bytes::from_static(b"a"))]).chain(futures::stream::pending());
        assert_eq!(through(silent, 10, 50).await, (None, 1, End::Silent));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn who_takes_nothing_or_leaves_holds_nothing() {
        for leaves in [false, true] {
            let (held, free) = tokio::sync::oneshot::channel::<()>();
            let from = pieces(vec![0u8; 1 << 20].into()).map(move |b| {
                let _ = &held;
                b
            });
            let b = pass(from, 1 << 20, pace(50), |_, how| assert_eq!(how, End::Left));
            let kept = (!leaves).then_some(b);
            assert!(tokio::time::timeout(Duration::from_secs(5), free).await.unwrap().is_err(), "what it was sent from is let go");
            if let Some(b) = kept {
                assert!(b.collect().await.is_err(), "and what comes later isn't taken for the whole");
            }
        }
    }
}

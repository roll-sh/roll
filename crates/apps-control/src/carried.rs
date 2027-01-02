//! Connections that are passed on to an instance for as long as they're open: a WebSocket, a TCP service's. What goes through is metered as
//! it goes, once a minute, and the rest when it ends, however that comes: in order, broken off, or with its port. (Of one that's open when
//! the process ends, what went through since the last time isn't written: a minute's at most. Nor is what goes through once another node
//! has the service.)

use crate::live::EnvLive;
use roll_net::both_ways::{Passed, counted};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

const METERS: Duration = Duration::from_secs(60);

/// One of them: a request of its environment's, counted when this is dropped.
pub(crate) struct Carried {
    live: Arc<EnvLive>,
    status: u16,
    /// How long it took until it was there. (That's its latency: how long it's open says nothing about the app.)
    took: Duration,
    passed: Passed,
    /// What counts as going out, of what went to the instance and to the client.
    out: fn((u64, u64)) -> u64,
    /// So much of that is metered.
    metered: u64,
    /// Told how much went out.
    ended: Option<Box<dyn FnOnce(u64) + Send>>,
}

impl Carried {
    pub fn new(live: Arc<EnvLive>, status: u16, took: Duration, out: fn((u64, u64)) -> u64, ended: impl FnOnce(u64) + Send + 'static) -> Self {
        Self { live, status, took, passed: Passed::default(), out, metered: 0, ended: Some(Box::new(ended)) }
    }

    /// Until both sides have ended, or it breaks off.
    pub async fn between<C, I>(&mut self, client: &mut C, instance: &mut I)
    where
        C: AsyncRead + AsyncWrite + Unpin,
        I: AsyncRead + AsyncWrite + Unpin,
    {
        let Self { live, passed, out, metered, .. } = self;
        let mut passes = std::pin::pin!(counted(client, instance, passed));
        while tokio::time::timeout(METERS, &mut passes).await.is_err() {
            let all = out(passed.so_far());
            live.meter.lock().egress(code_sql::now_ms(), all - *metered);
            *metered = all;
        }
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        let all = (self.out)(self.passed.so_far());
        self.live.meter.lock().request(code_sql::now_ms(), self.took.as_secs_f64() * 1000.0, self.status, all - self.metered);
        if let Some(ended) = self.ended.take() {
            ended(all);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::{LogHub, Stream};
    use crate::runtime::fake::Fake;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    /// What is metered of it and since when: once a minute while it's open, and the rest if its task is just ended.
    #[tokio::test(start_paused = true)]
    async fn a_long_connection_is_metered_as_it_goes() {
        let live = EnvLive::new("svc_x", "production", Fake::new(), Default::default(), LogHub::new(None).sink("env:x", Stream::System));
        let of = || live.meter.lock().take(code_sql::now_ms(), true).iter().fold((0, 0), |n, m| (n.0 + m.requests, n.1 + m.egress_bytes));
        let ((mut client, mut near), (mut far, mut instance)) = (duplex(1000), duplex(1000));
        let all = Arc::new(parking_lot::Mutex::new(0));
        let mut carried = Carried::new(live.clone(), 101, Duration::ZERO, |(_, down)| down, {
            let all = all.clone();
            move |n| *all.lock() = n
        });
        let task = tokio::spawn(async move { carried.between(&mut near, &mut far).await });
        for n in 1..=3 {
            client.write_all(&[1; 50]).await.unwrap();
            instance.write_all(&[2; 100]).await.unwrap();
            client.read_exact(&mut [0; 100]).await.unwrap();
            assert_eq!(of(), (0, 0), "{n}");
            tokio::time::sleep(METERS + Duration::from_secs(1)).await;
            assert_eq!(of(), (0, 100), "{n}");
        }
        instance.write_all(&[2; 30]).await.unwrap();
        client.read_exact(&mut [0; 30]).await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!((of(), *all.lock()), ((1, 30), 330));
    }
}

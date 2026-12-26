//! The bucket runner registrations are taken from. GitHub refuses more than 1,500 per five minutes
//! for one repository or organisation
//! (<https://docs.github.com/en/actions/reference/limits>), and raises that for nobody.

use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep_until};

/// A bucket whose tokens each come back a set time after they were taken. A bucket that refills
/// steadily would allow a full burst plus a refill, twice the limit, within one window; this one
/// never gives out more than its limit in any window.
#[derive(Debug)]
pub struct RegistrationBucket {
    limit: usize,
    window: Duration,
    /// When each token still out was taken, oldest first: at most `limit`.
    taken: Mutex<VecDeque<Instant>>,
}

impl RegistrationBucket {
    pub fn new(limit: usize, window: Duration) -> Self {
        RegistrationBucket {
            limit: limit.max(1),
            window,
            taken: Mutex::new(VecDeque::new()),
        }
    }

    /// Take a token, waiting for one to come back when all are out. Callers are served in order;
    /// one that gives up waiting takes nothing.
    pub async fn take(&self) {
        // Held while waiting: tokio's lock is fair, so it's also the queue.
        let mut taken = self.taken.lock().await;
        if taken.len() >= self.limit
            && let Some(oldest) = taken.front()
        {
            sleep_until(*oldest + self.window).await;
            taken.pop_front();
        }
        taken.push_back(Instant::now());
    }
}

/// 1,400 per five minutes: GitHub's limit, less some room for runners registered by others.
impl Default for RegistrationBucket {
    fn default() -> Self {
        Self::new(1_400, Duration::from_secs(300))
    }
}

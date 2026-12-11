//! A key's tokens a day (docs/code/gateway.md, "Keys"), held while requests run: each request
//! reserves what it could use when it's admitted (its input, about four bytes a token, plus its
//! `max_tokens`, or [`DEFAULT_OUTPUT`] when it names none), so requests in parallel can't go past
//! the budget together. The reservation is let go once the request's real usage is in the store
//! ([`Reserved`] travels with its record to the recorder and drops after the write), so the
//! budget never counts less than was used.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The output a request that names no maximum is held to.
pub const DEFAULT_OUTPUT: u64 = 4096;

/// Tokens reserved by requests running now, per client.
#[derive(Default)]
pub struct Budgets {
    reserved: Mutex<HashMap<String, u64>>,
}

/// One request's reservation: let go when dropped.
pub struct Reserved {
    budgets: Arc<Budgets>,
    client: String,
    tokens: u64,
}

impl std::fmt::Debug for Reserved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reserved({})", self.tokens)
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut r = self.budgets.reserved.lock().unwrap();
        if let Some(n) = r.get_mut(&self.client) {
            *n = n.saturating_sub(self.tokens);
            if *n == 0 {
                r.remove(&self.client);
            }
        }
    }
}

/// Why a request wasn't admitted.
#[derive(Debug, PartialEq, Eq)]
pub struct Over {
    /// Tokens left today (used and reserved taken off).
    pub left: u64,
    /// What the request could use.
    pub wants: u64,
}

impl Budgets {
    /// Reserves `tokens` for `client` if what it used today (`used`, read while the reservations
    /// are held still, so a request that finishes meanwhile is counted once at least) plus what
    /// its running requests reserved leaves room for them under `budget`. Blocking: `used` reads
    /// the store.
    pub fn reserve(self: &Arc<Self>, client: &str, tokens: u64, budget: u64, used: impl FnOnce() -> anyhow::Result<u64>) -> anyhow::Result<Result<Reserved, Over>> {
        let mut r = self.reserved.lock().unwrap();
        let used = used()?;
        let held = r.get(client).copied().unwrap_or(0);
        let left = budget.saturating_sub(used.saturating_add(held));
        if tokens > left || left == 0 {
            return Ok(Err(Over { left, wants: tokens }));
        }
        *r.entry(client.to_string()).or_default() += tokens;
        Ok(Ok(Reserved { budgets: self.clone(), client: client.to_string(), tokens }))
    }

    /// Tokens reserved for `client` now (tests).
    pub fn held(&self, client: &str) -> u64 {
        self.reserved.lock().unwrap().get(client).copied().unwrap_or(0)
    }
}

/// What a request could use: its input (about four bytes a token) plus its output's maximum.
pub fn request_tokens(raw_len: usize, body: &Value) -> u64 {
    let max = ["max_tokens", "max_completion_tokens", "max_output_tokens"].iter().find_map(|k| body.get(*k).and_then(Value::as_u64)).unwrap_or(DEFAULT_OUTPUT);
    (raw_len as u64 / 4).saturating_add(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_in_parallel_share_one_budget() {
        let b = Arc::new(Budgets::default());
        let one = b.reserve("c", 400, 1000, || Ok(100)).unwrap().unwrap();
        let two = b.reserve("c", 400, 1000, || Ok(100)).unwrap().unwrap();
        assert_eq!(b.reserve("c", 400, 1000, || Ok(100)).unwrap().unwrap_err(), Over { left: 100, wants: 400 });
        assert!(b.reserve("other", 400, 1000, || Ok(0)).unwrap().is_ok(), "per client");
        drop(one);
        assert_eq!(b.held("c"), 400);
        drop(two);
        assert_eq!(b.held("c"), 0);
    }
}

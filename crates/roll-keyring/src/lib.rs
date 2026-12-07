//! The deployment key as every product holds it (docs/secrets.md, "Encryption" and "Key
//! rotation"): the current key, which seals, and while a rotation runs the previous key and the
//! next one, which only open. rolld makes one [`DeploymentKeys`] at startup, from
//! `ROLL_SECRET_KEY`, a key service's wrapped setting or a sealed start's shares, and hands it to
//! every product; none reads the environment itself.
//!
//! A product derives its own key from each with [`DeploymentKeys::ring`] (its derivation
//! unchanged, so what the current key sealed before still opens with it), seals with
//! [`Ring::sealing`] and opens with [`Ring::open`]:
//! - **previous** (`ROLL_SECRET_KEY_PREVIOUS`): the key this one replaced, so what it sealed still
//!   opens;
//! - **next** (`ROLL_SECRET_KEY_NEXT`): the key a fleet is about to move to. Every node opens what
//!   it seals before any node seals with it, so nodes on either side of a rolling restart read each
//!   other's writes.
//!
//! No I/O, and a key is never printed: `Debug` names nothing.

use std::sync::Arc;
use zeroize::Zeroizing;

/// The shortest deployment key, as every product asks (after trimming).
pub const MIN_LEN: usize = 32;

/// The deployment key: one that seals, and up to two that only open.
#[derive(Clone)]
pub struct DeploymentKeys(Arc<Keys>);

struct Keys {
    current: Zeroizing<String>,
    previous: Option<Zeroizing<String>>,
    next: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for DeploymentKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeploymentKeys(..)")
    }
}

impl DeploymentKeys {
    /// The keys as given (each product trims and derives as it always has). A blank previous or
    /// next key is none; a key shorter than [`MIN_LEN`] is refused, by its role only.
    pub fn new(current: Zeroizing<String>, previous: Option<Zeroizing<String>>, next: Option<Zeroizing<String>>) -> Result<DeploymentKeys, String> {
        let given = |k: Option<Zeroizing<String>>| k.filter(|k| !k.trim().is_empty());
        let (previous, next) = (given(previous), given(next));
        for (role, key) in [("deployment key", Some(&current)), ("previous deployment key", previous.as_ref()), ("next deployment key", next.as_ref())] {
            if let Some(k) = key
                && k.trim().len() < MIN_LEN
            {
                return Err(format!("the {role} must be at least {MIN_LEN} characters"));
            }
        }
        Ok(DeploymentKeys(Arc::new(Keys { current, previous, next })))
    }

    /// The key that seals.
    pub fn current(&self) -> &str {
        &self.0.current
    }

    /// The key the current one replaced, while a rotation finishes.
    pub fn previous(&self) -> Option<&str> {
        self.0.previous.as_deref().map(String::as_str)
    }

    /// The key a fleet is moving to: opened, never sealed with.
    pub fn next(&self) -> Option<&str> {
        self.0.next.as_deref().map(String::as_str)
    }

    /// `derive` of each key, the current one first: what a product seals with and opens with.
    pub fn ring<T, E>(&self, mut derive: impl FnMut(&str) -> Result<T, E>) -> Result<Ring<T>, E> {
        let mut keys = vec![derive(self.current())?];
        for k in [self.previous(), self.next()].into_iter().flatten() {
            keys.push(derive(k)?);
        }
        Ok(Ring(keys))
    }
}

/// One key as given, unchecked (each product refuses a key too short for it): a product's tests,
/// and a product configured with one secret.
impl From<&str> for DeploymentKeys {
    fn from(current: &str) -> DeploymentKeys {
        DeploymentKeys(Arc::new(Keys { current: Zeroizing::new(current.to_string()), previous: None, next: None }))
    }
}

impl From<String> for DeploymentKeys {
    fn from(current: String) -> DeploymentKeys {
        DeploymentKeys::from(current.as_str())
    }
}

/// A product's keys derived from [`DeploymentKeys`]: the first seals, every one opens.
#[derive(Clone)]
pub struct Ring<T>(Vec<T>);

impl<T> std::fmt::Debug for Ring<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ring(..)")
    }
}

impl<T> Ring<T> {
    /// One key alone (a product given a single secret, as in tests).
    pub fn of(key: T) -> Ring<T> {
        Ring(vec![key])
    }

    /// The key that seals (and signs or MACs).
    pub fn sealing(&self) -> &T {
        &self.0[0]
    }

    /// What the first key that opens it gives.
    pub fn open<R>(&self, mut open: impl FnMut(&T) -> Option<R>) -> Option<R> {
        self.0.iter().find_map(&mut open)
    }

    /// Whether any key checks (a MAC made with any of them).
    pub fn any(&self, check: impl FnMut(&T) -> bool) -> bool {
        self.0.iter().any(check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(s: &str) -> Zeroizing<String> {
        Zeroizing::new(s.to_string())
    }

    #[test]
    fn the_current_key_seals_and_every_key_opens() {
        let (cur, prev, next) = ("fake-current-key-0123456789abcdef", "fake-previous-key-0123456789abcde", "fake-next-key-0123456789abcdef012");
        let keys = DeploymentKeys::new(z(cur), Some(z(prev)), Some(z(next))).unwrap();
        let ring = keys.ring(|k| Ok::<_, ()>(k.to_string())).unwrap();
        assert_eq!(ring.sealing(), cur);
        for k in [cur, prev, next] {
            assert_eq!(ring.open(|r| (r == k).then_some(1)), Some(1));
        }
        assert_eq!(ring.open(|r| (r == "other").then_some(1)), None);
        assert_eq!(format!("{keys:?} {ring:?}"), "DeploymentKeys(..) Ring(..)");

        // Blank is none; short is refused by role, never echoed.
        let one = DeploymentKeys::new(z(cur), Some(z("  ")), None).unwrap();
        assert_eq!((one.previous(), one.next()), (None, None));
        let e = DeploymentKeys::new(z(cur), None, Some(z("fake-short"))).unwrap_err();
        assert_eq!(e, "the next deployment key must be at least 32 characters");
    }
}

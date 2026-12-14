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
//! After a rotation each product seals what it keeps again under the current key ([`Resealer`];
//! the sweep over its tables is [`reseal`], with the `reseal` feature), so the previous key can go.
//! Anything that writes back sealed bytes it read earlier does it in the same write as the read, or
//! passes them through [`Resealer::fresh`] (`reseal`'s "Writing back what was read").
//!
//! No I/O (the sweep's only through the connection it's handed), and a key is never printed:
//! `Debug` names nothing.

#[cfg(feature = "reseal")]
pub mod reseal;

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
        Ok(Ring { keys, previous: self.previous().is_some(), next: self.next().is_some() })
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
pub struct Ring<T> {
    keys: Vec<T>,
    previous: bool,
    next: bool,
}

impl<T> std::fmt::Debug for Ring<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ring(..)")
    }
}

impl<T> Ring<T> {
    /// One key alone (a product given a single secret, as in tests).
    pub fn of(key: T) -> Ring<T> {
        Ring { keys: vec![key], previous: false, next: false }
    }

    /// The key that seals (and signs or MACs).
    pub fn sealing(&self) -> &T {
        &self.keys[0]
    }

    /// What the first key that opens it gives.
    pub fn open<R>(&self, mut open: impl FnMut(&T) -> Option<R>) -> Option<R> {
        self.keys.iter().find_map(&mut open)
    }

    /// Whether any key checks (a MAC made with any of them).
    pub fn any(&self, check: impl FnMut(&T) -> bool) -> bool {
        self.keys.iter().any(check)
    }

    /// Every key, the sealing one first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.keys.iter()
    }

    /// Whether what a rotation's previous key sealed is to be sealed again with this one: a
    /// previous key opens here and no next key is set. A node given a next key hasn't moved yet:
    /// it reseals nothing, so it never seals a value back under the key about to be the previous.
    pub fn rotating(&self) -> bool {
        self.previous && !self.next
    }

    /// What `sealed` becomes under the sealing key: `open` tries one key, `seal` seals what it gave.
    pub fn reseal<P>(&self, mut open: impl FnMut(&T) -> Option<P>, seal: impl FnOnce(&T, P) -> String) -> Reseal {
        if open(self.sealing()).is_some() {
            return Reseal::Current;
        }
        match self.keys[1..].iter().find_map(open) {
            Some(plain) => Reseal::New(seal(self.sealing(), plain)),
            None => Reseal::Unopened,
        }
    }
}

/// What one sealed value becomes in a reseal.
#[derive(Debug, PartialEq, Eq)]
pub enum Reseal {
    /// It opens with the current key already.
    Current,
    /// No key opens it (one dropped too soon): it stays as it is.
    Unopened,
    /// Sealed again with the current key.
    New(String),
}

/// A product's sealer as a reseal sees it ([`reseal::Sweep`]).
pub trait Resealer {
    /// Which of the product's keys a column is sealed with (a product with one: `()`).
    type Which: Copy;
    /// The current key's id: a hash under the product's own label, never the key.
    fn key_id(&self) -> String;
    /// The ids of every key that opens here, the current one first.
    fn opening_ids(&self) -> Vec<String>;
    /// Whether this node moves older keys' values onto the current one ([`Ring::rotating`]).
    fn rotating(&self) -> bool;
    /// What `sealed`, sealed to `aad` with `which`, becomes.
    fn reseal(&self, which: Self::Which, aad: &str, sealed: &str) -> Reseal;

    /// Sealed bytes read earlier, as they're to be written back now: on a rotating node sealed with
    /// the current key (as they are if they already are), elsewhere as they are; an error, never
    /// bytes to store, when no key here opens them. For a holder that keeps sealed bytes past the
    /// write that read them (a cache, state written back whole): a reseal's pass may have moved
    /// the stored copy onto the current key meanwhile, and writing the old bytes back would put
    /// what only the previous key opens where no pass looks again.
    fn fresh(&self, which: Self::Which, aad: &str, sealed: &str) -> Result<String, Unopened> {
        match self.reseal(which, aad, sealed) {
            Reseal::New(new) if self.rotating() => Ok(new),
            Reseal::Current | Reseal::New(_) => Ok(sealed.to_string()),
            Reseal::Unopened => Err(Unopened),
        }
    }
}

/// A sealed value no key here opens ([`Resealer::fresh`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unopened;

impl std::fmt::Display for Unopened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no deployment key here opens the sealed value")
    }
}

impl std::error::Error for Unopened {}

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
        // A value only the previous key opens is sealed again with the current one; a node with a
        // next key reseals nothing.
        let rotated = DeploymentKeys::new(z(cur), Some(z(prev)), None).unwrap().ring(|k| Ok::<_, ()>(k.to_string())).unwrap();
        let seal = |k: &String, p: &str| format!("{k}:{p}");
        let opens = |v: &'static str| move |k: &String| v.strip_prefix(k.as_str()).and_then(|r| r.strip_prefix(':'));
        assert!(rotated.rotating() && !ring.rotating() && !Ring::of(1).rotating());
        assert_eq!(rotated.reseal(opens("fake-previous-key-0123456789abcde:v"), seal), Reseal::New(format!("{cur}:v")));
        assert_eq!(rotated.reseal(opens("fake-current-key-0123456789abcdef:v"), seal), Reseal::Current);
        assert_eq!(rotated.reseal(opens("other:v"), seal), Reseal::Unopened);
        assert_eq!(format!("{keys:?} {ring:?}"), "DeploymentKeys(..) Ring(..)");

        // Blank is none; short is refused by role, never echoed.
        let one = DeploymentKeys::new(z(cur), Some(z("  ")), None).unwrap();
        assert_eq!((one.previous(), one.next()), (None, None));
        let e = DeploymentKeys::new(z(cur), None, Some(z("fake-short"))).unwrap_err();
        assert_eq!(e, "the next deployment key must be at least 32 characters");
    }

    /// A sealer whose values are `<key>:<plain>`.
    struct Fake(Ring<String>);

    impl Resealer for Fake {
        type Which = ();
        fn key_id(&self) -> String {
            self.0.sealing().clone()
        }
        fn opening_ids(&self) -> Vec<String> {
            self.0.iter().cloned().collect()
        }
        fn rotating(&self) -> bool {
            self.0.rotating()
        }
        fn reseal(&self, _: (), _: &str, sealed: &str) -> Reseal {
            self.0.reseal(|k| sealed.strip_prefix(k.as_str()).and_then(|r| r.strip_prefix(':')).map(str::to_string), |k, p| format!("{k}:{p}"))
        }
    }

    #[test]
    fn bytes_written_back_are_sealed_with_the_current_key_or_refused() {
        let (cur, prev, next) = ("fake-current-key-0123456789abcdef", "fake-previous-key-0123456789abcde", "fake-next-key-0123456789abcdef012");
        let ring = |p: Option<&str>, n: Option<&str>| Fake(DeploymentKeys::new(z(cur), p.map(z), n.map(z)).unwrap().ring(|k| Ok::<_, ()>(k.to_string())).unwrap());
        let rotating = ring(Some(prev), None);
        assert_eq!(rotating.fresh((), "", &format!("{prev}:v")), Ok(format!("{cur}:v")));
        assert_eq!(rotating.fresh((), "", &format!("{cur}:v")), Ok(format!("{cur}:v")));
        assert_eq!(rotating.fresh((), "", "fake-other:v"), Err(Unopened));
        // A node that hasn't moved writes back as it read (what it seals is still opened by all).
        let waiting = ring(Some(prev), Some(next));
        assert_eq!(waiting.fresh((), "", &format!("{next}:v")), Ok(format!("{next}:v")));
        assert_eq!(ring(None, None).fresh((), "", &format!("{prev}:v")), Err(Unopened));
    }
}

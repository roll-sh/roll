//! Whose a request is that one node sends another: the node's own, or a client's that it only passes on. The signature says it
//! ([`crate::sign`]), and the receiver holds the request to it in one place, whatever route it is for: under `/internal`, where nodes
//! answer each other, a client's request gets in only by a door made for it.
//!
//! | Said | What it is | Where it gets in |
//! |---|---|---|
//! | own | the node made it itself ([`Own`]) | everywhere |
//! | door | a client's, under one address of ours ([`Door`]) | only there |
//! | passed | a client's, with the address it came with ([`FromOutside`]) | not under `/internal` |
//! | nothing | whoever sends it forgot | as passed on; for now under `/internal` too, counted ([`crate::Stats::unsaid`]) |
//!
//! Nothing of this is read from what a client sends: these are extensions of the request, which nothing off the network has.

use crate::forward::Forwarded;
use axum::http::{Extensions, HeaderValue};
pub use roll_auth::FromOutside;

/// Set by roll's own code on a request that it makes for itself, before it's sent to another node. It doesn't hold for one that came from
/// outside, whoever sets it.
#[derive(Clone, Copy, Debug)]
pub struct Own;

/// Set by roll's own code on a client's request that goes to another node under this address, which is for just that: the client's own
/// follows it, or travels in a header.
#[derive(Clone, Copy, Debug)]
pub struct Door(pub &'static str);

/// What a request from another node says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whose {
    Own,
    Door(String),
    Passed,
    Unsaid,
    /// The node that sent it is of a release that doesn't say it yet.
    Before,
}

/// What nodes answer each other.
pub(crate) fn is_internal(path: &str) -> bool {
    path.strip_prefix("/internal").is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_under(path: &str, door: &str) -> bool {
    path.strip_prefix(door).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// How a request gets in.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Open,
    /// For now: later it's refused.
    Unsaid,
    Refused,
}

impl Whose {
    /// Whose the request with these extensions is, which goes on to `path`.
    pub(crate) fn of(ext: &Extensions, path: &str) -> Whose {
        let hop = ext.get::<Forwarded>().map(|f| &f.whose);
        if let Some(Door(d)) = ext.get::<Door>().filter(|d| is_under(path, d.0)) {
            return Whose::Door((*d).into());
        }
        match hop {
            Some(Whose::Door(d)) if is_under(path, d) => Whose::Door(d.clone()),
            Some(Whose::Door(_) | Whose::Passed) => Whose::Passed,
            _ if ext.get::<FromOutside>().is_some() => Whose::Passed,
            // (What that node couldn't say this one doesn't know: the next is to take it as this one did.)
            Some(Whose::Before) => Whose::Before,
            Some(Whose::Own) => Whose::Own,
            _ if ext.get::<Own>().is_some() => Whose::Own,
            _ => Whose::Unsaid,
        }
    }

    /// As the header says it ([`crate::sign::FOR_HEADER`]); empty: nothing.
    pub(crate) fn said(&self) -> String {
        match self {
            Whose::Own => "own".into(),
            Whose::Door(d) => format!("door {d}"),
            Whose::Passed => "passed".into(),
            Whose::Unsaid | Whose::Before => String::new(),
        }
    }

    /// What the header says, whose signature is good. `None`: what this release doesn't know.
    pub(crate) fn read(said: &str) -> Option<Whose> {
        Some(match said {
            "" => Whose::Unsaid,
            "own" => Whose::Own,
            "passed" => Whose::Passed,
            _ => Whose::Door(said.strip_prefix("door ").filter(|d| is_internal(d) && HeaderValue::from_str(d).is_ok())?.into()),
        })
    }

    /// Whether such a request gets in at `path`, which the route `matched` answers (none: a service mounted whole, or nothing).
    pub(crate) fn enters(&self, path: &str, matched: Option<&str>) -> Entry {
        match self {
            _ if !is_internal(path) => Entry::Open,
            Whose::Own => Entry::Open,
            // Only by its own handler: no other route may lie behind it.
            Whose::Door(d) => {
                let its = |m: &str| m.strip_prefix(d.as_str()).is_some_and(|rest| matches!(rest, "" | "/") || rest.starts_with("/{*"));
                if is_under(path, d) && matched.is_none_or(its) { Entry::Open } else { Entry::Refused }
            }
            Whose::Passed => Entry::Refused,
            Whose::Unsaid | Whose::Before => Entry::Unsaid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hop(whose: Whose) -> Forwarded {
        Forwarded { node: "a".into(), hops: 1, client: None, decided: None, acting: None, mark: None, mcp: None, pin: None, whose }
    }

    /// A client's request stays one on every node it comes through, whatever is said of it later.
    #[test]
    fn a_clients_request_never_becomes_a_nodes_own() {
        const AT: &str = "/internal/a/door";
        let of = |set: &dyn Fn(&mut Extensions), path: &str| {
            let mut e = Extensions::new();
            set(&mut e);
            Whose::of(&e, path)
        };
        assert_eq!(of(&|_| {}, "/a"), Whose::Unsaid);
        assert_eq!(of(&|e| _ = e.insert(Own), "/internal/a"), Whose::Own);
        assert_eq!(of(&|e| _ = e.insert(FromOutside), "/a"), Whose::Passed);
        assert_eq!(of(&|e| _ = (e.insert(FromOutside), e.insert(Own)), "/internal/a"), Whose::Passed);
        for from in [Whose::Passed, Whose::Door(AT.into())] {
            assert_eq!(of(&|e| _ = (e.insert(hop(from.clone())), e.insert(Own)), "/internal/a"), Whose::Passed, "{from:?}");
        }
        // By a door it goes on by that door, and by another only if that's said.
        for set in [&(|e: &mut Extensions| _ = (e.insert(FromOutside), e.insert(Door(AT)))) as &dyn Fn(&mut Extensions), &|e| _ = e.insert(hop(Whose::Door(AT.into())))] {
            assert_eq!(of(set, "/internal/a/door/b"), Whose::Door(AT.into()));
            assert_eq!(of(set, "/internal/a/doors"), Whose::Passed);
        }
        // What a node began is its own on the next one too.
        assert_eq!(of(&|e| _ = e.insert(hop(Whose::Own)), "/internal/a"), Whose::Own);
        // And what didn't say it doesn't by being passed on.
        for from in [Whose::Unsaid, Whose::Before] {
            assert_eq!(of(&|e| _ = e.insert(hop(from.clone())), "/internal/a"), from);
        }
        assert_eq!(of(&|e| _ = (e.insert(hop(Whose::Before)), e.insert(Own)), "/internal/a"), Whose::Before);
    }

    #[test]
    fn a_door_opens_only_what_is_behind_it() {
        let door = Whose::read("door /internal/a/door").unwrap();
        let enters = |w: &Whose, path: &str, matched: Option<&str>| w.enters(path, matched) == Entry::Open;
        for (path, matched) in [("/internal/a/door", Some("/internal/a/door")), ("/internal/a/door/", Some("/internal/a/door/")), ("/internal/a/door/b", Some("/internal/a/door/{*path}")), ("/internal/a/door/b", None)] {
            assert!(enters(&door, path, matched), "{path}");
        }
        for (path, matched) in [("/internal/a/door/b", Some("/internal/a/door/b")), ("/internal/a/door/b", Some("/internal/a/door/{b}")), ("/internal/a/doors", None), ("/internal/a", None), ("/internal/b", Some("/internal/b"))] {
            assert!(!enters(&door, path, matched), "{path}");
        }
        // Storage's question whether a caller is known has a door of its own, which lies below another's address.
        let (all, known) = ("/internal/storage/s3", "/internal/storage/s3/known");
        for (door, path, gets) in [(all, all, true), (all, known, false), (known, known, true), (known, all, false)] {
            assert_eq!(enters(&Whose::Door(door.into()), path, Some(path)), gets, "{path} by {door}");
        }
        for path in ["/internal", "/internal/", "/internal/a"] {
            assert!(!enters(&Whose::Passed, path, None) && enters(&Whose::Own, path, None), "{path}");
            assert_eq!((Whose::Unsaid.enters(path, None), Whose::Before.enters(path, None)), (Entry::Unsaid, Entry::Unsaid));
        }
        for path in ["/", "/a", "/internals", "//internal/a"] {
            assert!(enters(&Whose::Passed, path, None) && enters(&Whose::Unsaid, path, None) && enters(&door, path, None), "{path}");
        }
        for (said, whose) in [("", Some(Whose::Unsaid)), ("own", Some(Whose::Own)), ("passed", Some(Whose::Passed)), ("door /a", None), ("door ", None), ("owner", None)] {
            assert_eq!(Whose::read(said), whose, "{said:?}");
        }
    }
}

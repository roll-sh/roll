//! Places for work that may take long and that anybody may ask for: looking through a repo's history or its files. A node has a few,
//! whoever asks has [`EACH`] of them at most (a person or an org by their account, and who comes without one by their address), and
//! those without an account leave one to the others. Whoever finds none waits, in order, for [`WAITS`], and hears then to try again.
//!
//! A place is free again when its [`Place`] is dropped. Work on a thread of its own keeps it to its end, so it looks now and then
//! whether anybody still waits for it.

use crate::{Caller, Code, Error, Result};
use budget::{Budget, Hold, Share, Who};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::time::Instant;

/// So many a node has of each kind.
const PLACES: usize = 4;
const EACH: usize = 2;
pub(crate) const WAITS: Duration = Duration::from_secs(5);
/// For what a page can do without.
pub(crate) const SHORTLY: Duration = Duration::from_secs(1);
/// So many wait at a time, and so many of one who asks. More hear at once to try again.
const WAITING: usize = 1000;
const WAITING_EACH: usize = 32;
/// Whom the dashboard's server asks for: it reads public pages for everybody, from the node's own address. Believed from there only, and
/// for nothing else than whose place it is.
const VISITOR: &str = "x-roll-visitor";

pub(crate) struct Places {
    all: Arc<Budget>,
    strangers: Arc<Budget>,
    busy: &'static str,
    /// How often somebody was told so.
    told: AtomicU64,
}

/// Until it's dropped.
pub(crate) struct Place {
    _part: Option<Hold>,
    _place: Hold,
}

/// Who asks.
#[derive(Clone, Debug)]
pub struct Asker {
    who: Who,
    known: bool,
}

impl Asker {
    pub(crate) fn of(caller: &Caller, parts: &axum::http::request::Parts) -> Asker {
        Asker::by(caller, &parts.extensions, &parts.headers)
    }

    pub(crate) fn by(caller: &Caller, ext: &axum::http::Extensions, headers: &axum::http::HeaderMap) -> Asker {
        let ip = roll_cluster::client_in(ext).and_then(|a| a.parse::<IpAddr>().ok());
        let visitor = || headers.get(VISITOR)?.to_str().ok()?.trim().parse::<IpAddr>().ok();
        Asker::at(caller, if ip.is_some_and(|ip| ip.to_canonical().is_loopback()) { visitor().or(ip) } else { ip })
    }

    fn at(caller: &Caller, ip: Option<IpAddr>) -> Asker {
        let from = Who::address(ip);
        match crate::mcp_room::who(caller) {
            // (The operator's are many, and on a server without accounts everybody is the operator.)
            Some(_) if matches!(caller, Caller::Admin) => Asker { who: Who::new(&format!("admin {}", from.owner), &format!("admin {}", from.database)), known: true },
            Some(who) => Asker { who, known: true },
            None => Asker { who: from, known: false },
        }
    }

    /// roll itself.
    pub fn roll() -> Asker {
        Asker { who: Who::new("roll", "roll"), known: true }
    }

    /// For the node that does a part of what they asked.
    pub(crate) fn json(&self) -> Value {
        json!({ "owner": &*self.who.owner, "within": &*self.who.database, "known": self.known })
    }

    pub(crate) fn from_json(v: &Value) -> Option<Asker> {
        Some(Asker { who: Who::new(v["owner"].as_str()?, v["within"].as_str()?), known: v["known"].as_bool()? })
    }
}

impl Places {
    /// `busy`: what they hear who found none.
    pub(crate) fn new(busy: &'static str) -> Places {
        let of = |node: usize| Budget::of_parts(Share { node, owner: EACH, database: EACH }, 1).with_waiting(WAITING, WAITING_EACH);
        Places { all: of(PLACES), strangers: of(PLACES - 1), busy, told: AtomicU64::new(0) }
    }

    pub(crate) async fn take(&self, asker: &Asker, waits: Duration) -> Result<Place> {
        let until = Instant::now() + waits;
        let busy = || {
            self.told.fetch_add(1, Relaxed);
            Error::Busy(self.busy)
        };
        let part = if asker.known { None } else { Some(self.strangers.wait(&asker.who, 1, until).await.map_err(|_| busy())?) };
        Ok(Place { _place: self.all.wait(&asker.who, 1, until).await.map_err(|_| busy())?, _part: part })
    }
}

/// How often nobody had a place in time, since the process began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    pub looks: u64,
    pub searches: u64,
}

impl Code {
    pub fn busy_so_far(&self) -> Busy {
        Busy { looks: self.looks.told.load(Relaxed), searches: self.ai.searches.told.load(Relaxed) }
    }

    /// Tests: a stranger's place to look through a repo.
    #[doc(hidden)]
    pub async fn look_place(&self, address: Option<IpAddr>) -> Result<impl Drop + use<>> {
        struct Held(#[allow(dead_code)] Place);
        impl Drop for Held {
            fn drop(&mut self) {}
        }
        self.looks.take(&Asker::at(&Caller::Anonymous, address), WAITS).await.map(Held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(n: u8) -> Asker {
        Asker::at(&Caller::Anonymous, Some(IpAddr::from([192, 0, 2, n])))
    }

    fn person(n: u8) -> Asker {
        Asker { who: Who::new(&format!("owner:{n}"), &format!("owner:{n}")), known: true }
    }

    /// Whoever asks for much has two places, in order; others don't stand behind them, and strangers leave one to who is signed in.
    #[tokio::test(start_paused = true)]
    async fn nobody_has_all_places() {
        let places = Arc::new(Places::new("busy"));
        let now = Duration::ZERO;
        let first = places.take(&at(1), now).await.unwrap();
        let _second = places.take(&at(1), now).await.unwrap();
        assert!(matches!(places.take(&at(1), now).await, Err(Error::Busy(_))));
        let _other = places.take(&at(2), now).await.unwrap();
        assert!(places.take(&at(3), now).await.is_err(), "the last one isn't for strangers");
        let mine = places.take(&person(1), now).await.unwrap();
        assert!(places.take(&person(2), now).await.is_err());
        assert_eq!(places.told.load(Relaxed), 3);
        // One that waits for a second place has the next but the last one, which is for who has none.
        let p = places.clone();
        let waits = tokio::spawn(async move { p.take(&at(1), WAITS).await.map(drop) });
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(first);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!waits.is_finished());
        assert!(places.take(&person(2), now).await.is_ok());
        drop(mine);
        assert!(waits.await.unwrap().is_ok());
    }

    /// An office behind one address: all of them get their turn, one after the other. Who gives up leaves the line.
    #[tokio::test(start_paused = true)]
    async fn many_at_one_address_take_turns() {
        let places = Arc::new(Places::new("busy"));
        let mut all = Vec::new();
        for _ in 0..12 {
            let p = places.clone();
            all.push(tokio::spawn(async move {
                let _place = p.take(&at(1), WAITS).await?;
                tokio::time::sleep(Duration::from_millis(800)).await;
                Ok::<_, Error>(())
            }));
        }
        let gone = all.pop().unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        gone.abort();
        for one in all {
            one.await.unwrap().unwrap();
        }
        assert_eq!((places.all.held(), places.strangers.held()), (0, 0));
        // And no more than so many stand there.
        let _both = (places.take(&at(1), WAITS).await.unwrap(), places.take(&at(1), WAITS).await.unwrap());
        let began = Instant::now();
        let one = at(1);
        let waiting: Vec<_> = (0..WAITING_EACH + 1).map(|_| places.take(&one, WAITS)).collect();
        let mut waiting: Vec<_> = waiting.into_iter().map(Box::pin).collect();
        for one in &mut waiting[..WAITING_EACH] {
            assert!(futures::poll!(one).is_pending());
        }
        assert!(waiting[WAITING_EACH].as_mut().await.is_err());
        assert_eq!(began.elapsed(), Duration::ZERO);
    }

    /// The dashboard's server says for whom it asks. Nobody else is believed.
    #[test]
    fn a_visitor_is_believed_from_the_node_itself() {
        let asks = |peer: &str, visitor: Option<&str>| {
            let mut req = axum::http::Request::new(());
            req.extensions_mut().insert(roll_cluster::ClientAddr(peer.into()));
            if let Some(v) = visitor {
                req.headers_mut().insert(VISITOR, v.parse().unwrap());
            }
            Asker::of(&Caller::Anonymous, &req.into_parts().0).who.owner.to_string()
        };
        assert_eq!(asks("127.0.0.1", Some("192.0.2.7")), "192.0.2.7");
        assert_eq!(asks("::1", Some("2001:db8:1:2::7")), "2001:db8:1::");
        assert_eq!(asks("127.0.0.1", Some("nonsense")), "127.0.0.1");
        assert_eq!(asks("198.51.100.3", Some("192.0.2.7")), "198.51.100.3");
    }
}

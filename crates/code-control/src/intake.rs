//! What git hosts deliver to roll (`/v1/code/github/webhook`, `/v1/code/hosts/hooks/{repo}`): bodies of up to [`MOST`] whose sender is
//! known by a signature over all of it, so only once it's here.
//!
//! So a delivery takes its room from the node's ([`budget::room`]) as it arrives, for the address it comes from, and as soon as its
//! signature is right for what reading it takes. One that finds no room waits, for as long as it has to arrive: the hosts give up
//! after about ten seconds. (What was refused comes again: roll asks GitHub for it, `github/catchup.rs`, and compares with the other
//! hosts, `hosts/sync.rs`.) An address' long deliveries count apart from its short ones, which don't wait for them.

use crate::{Error, Result};
use axum::extract::Request;
use budget::Who;
use budget::body::{Reads, Stopped};
use budget::room::{LARGEST, NoRoom, Place, Product, Room, SMALL};
use bytes::Bytes;
use http_body::Body as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The longest delivery: GitHub's are no longer.
const MOST: usize = 25 << 20;
/// So long one has to arrive, whatever it waits for.
const IN_TIME: Duration = Duration::from_secs(15);

pub(crate) struct Intake(Arc<Product>);

/// A delivery that is here, and nobody knows whose it is.
pub(crate) struct Arrived {
    pub(crate) bytes: Vec<u8>,
    place: Option<Place>,
    until: Instant,
}

/// Bytes that count until nobody has them any more.
struct Counted {
    bytes: Vec<u8>,
    _place: Place,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn no_room(no: NoRoom) -> Error {
    match no {
        NoRoom::TooLarge => too_large(),
        NoRoom::Full(_) => busy(),
    }
}

fn busy() -> Error {
    Error::Unavailable("roll is taking in as many deliveries as it can just now: try again".into())
}

fn too_large() -> Error {
    Error::Coded(413, "too_large", format!("a delivery is at most {} MiB", MOST >> 20))
}

impl Intake {
    /// In `room`, or in one of its own.
    pub(crate) fn new(room: Option<&Arc<Room>>) -> Intake {
        let own = || Room::new(0);
        Intake(room.cloned().unwrap_or_else(own).product("webhooks", LARGEST, MOST))
    }

    /// All of `req`'s body, as there is room for it.
    pub(crate) async fn read(&self, req: Request) -> Result<Arrived> {
        let until = Instant::now() + IN_TIME;
        let from = crate::git::address(&req);
        let mut body = req.into_body();
        let says = body.size_hint().exact();
        let long = says.is_none_or(|n| n > SMALL as u64);
        let who = format!("{from:?}{}", if long { " long" } else { "" });
        let reads = Reads { room: &self.0, who: &Who::new(&who, &who), part: None, most: says.map_or(MOST, |n| n.min(MOST as u64) as usize) };
        let got = reads.all(&mut body, |_| until).await.map_err(|why| match why {
            Stopped::TooLarge => too_large(),
            Stopped::Full => busy(),
            Stopped::Slow => Error::Unavailable("the delivery arrives too slowly while others wait: try again".into()),
            Stopped::Late => Error::Unavailable("the delivery didn't arrive in time: try again".into()),
            Stopped::Broken(why) => Error::Invalid(format!("reading the body: {why}")),
        })?;
        Ok(Arrived { bytes: got.bytes, place: got.place, until })
    }

    /// Its signature is right: what it's read into has room from here on, for as long as anybody has the bytes.
    pub(crate) async fn verified(&self, a: Arrived) -> Result<Bytes> {
        // (It's kept as a text too, for the database.)
        let takes = 2 * a.bytes.len() + budget::json::takes(&a.bytes);
        let Some(place) = a.place else { return Ok(Bytes::new()) };
        let _place = place.arrived(&self.0, takes.min(LARGEST), a.until).await.map_err(no_room)?;
        Ok(Bytes::from_owner(Counted { bytes: a.bytes, _place }))
    }
}

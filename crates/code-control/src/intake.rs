//! What git hosts deliver to roll (`/v1/code/github/webhook`, `/v1/code/hosts/hooks/{repo}`): bodies of up to [`MOST`] whose sender is
//! known by a signature over all of it, so only once it's here.
//!
//! So a delivery takes its room from the node's ([`budget::room`]) as it arrives, for the address it comes from, and as soon as its
//! signature is right for what reading it takes. One that finds no room waits, for as long as it has to arrive: the hosts give up
//! after about ten seconds. (What was refused comes again: roll asks GitHub for it, `github/catchup.rs`, and compares with the other
//! hosts, `hosts/sync.rs`.) An address' long deliveries count apart from its short ones, which don't wait for them.

use crate::{Error, Result};
use axum::body::Body;
use axum::extract::Request;
use budget::Who;
use budget::room::{LARGEST, NoRoom, Place, Product, Room, SMALL};
use bytes::Bytes;
use http_body::Body as _;
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The longest delivery: GitHub's are no longer.
const MOST: usize = 25 << 20;
/// So long one has to arrive, whatever it waits for.
const IN_TIME: Duration = Duration::from_secs(15);
/// The room that is taken first.
const FIRST: usize = 64 << 10;

pub(crate) struct Intake(Arc<Product>);

/// A delivery that is here, and nobody knows whose it is.
pub(crate) struct Arrived {
    pub(crate) bytes: Vec<u8>,
    place: Place,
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
        NoRoom::Full(_) => Error::Unavailable("roll is taking in as many deliveries as it can just now: try again".into()),
    }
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
        if says.is_some_and(|n| n > MOST as u64) {
            return Err(too_large());
        }
        let long = says.is_none_or(|n| n > SMALL as u64);
        let who = format!("{from:?}{}", if long { " long" } else { "" });
        let most = says.map_or(MOST, |n| n as usize);
        let mut place = self.0.arriving(&Who::new(&who, &who), FIRST.min(most), until).await.map_err(no_room)?;
        let mut bytes = Vec::with_capacity(place.size());
        while let Some(data) = next(&mut body, &place, until).await? {
            let all = bytes.len() + data.len();
            if all > most {
                return Err(too_large());
            }
            // (By what is here: who only says that much is coming takes nobody's room.)
            if all > place.size() {
                let (size, had) = (all.max(2 * place.size()).min(most), place.size());
                self.0.more(&mut place, size - had, until).await.map_err(no_room)?;
                bytes.reserve_exact(size - bytes.len());
            }
            bytes.extend_from_slice(&data);
            place.read(bytes.len());
        }
        Ok(Arrived { bytes, place, until })
    }

    /// Its signature is right: what it's read into has room from here on, for as long as anybody has the bytes.
    pub(crate) async fn verified(&self, a: Arrived) -> Result<Bytes> {
        // (It's kept as a text too, for the database.)
        let takes = 2 * a.bytes.len() + crate::api::takes_decoded(&a.bytes);
        let _place = a.place.arrived(&self.0, takes.min(LARGEST), a.until).await.map_err(no_room)?;
        Ok(Bytes::from_owner(Counted { bytes: a.bytes, _place }))
    }
}

/// The next piece of a body, unless it takes too long or has to give way.
async fn next(body: &mut Body, place: &Place, until: Instant) -> Result<Option<Bytes>> {
    loop {
        let frame = tokio::select! {
            () = place.told() => return Err(Error::Unavailable("the delivery arrives too slowly while others wait: try again".into())),
            frame = tokio::time::timeout_at(until, body.frame()) => frame.map_err(|_| Error::Unavailable("the delivery didn't arrive in time: try again".into()))?,
        };
        match frame {
            None => return Ok(None),
            Some(Err(e)) => return Err(Error::Invalid(format!("reading the body: {e}"))),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}

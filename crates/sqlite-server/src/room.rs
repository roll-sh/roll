//! What a request becomes in memory as it's read. A few bytes of JSON or protobuf can stand for something many times larger (a `0`
//! is a value of 24 bytes), so everything that a client can repeat is counted before it's made, and too much is an error.

use crate::Refused;
use axum::http::StatusCode;
use serde::{Deserialize, Deserializer, de::Error as _};
use sqlite_worker::{Full, Hold};
use std::cell::RefCell;

/// The most that the values and statements of one request take, texts not counted.
const MOST: usize = 24 << 20;

/// The room of the request that this thread reads.
struct Room {
    /// What it may still take, and of that what is held already.
    left: usize,
    paid: usize,
    /// What it took.
    took: usize,
    hold: Option<Hold>,
    full: Option<Full>,
}

thread_local! {
    static ROOM: RefCell<Option<Room>> = const { RefCell::new(None) };
}

/// Something of a list is about to be made. (Twice its size: a list that grows is copied to one of twice its length.)
pub fn take<T>() -> Result<(), String> {
    ROOM.with_borrow_mut(|r| {
        let r = r.as_mut().ok_or("nothing is read here")?;
        let n = 2 * size_of::<T>();
        if n > r.left {
            r.left = 0;
            return Err("the request holds too many values or statements: send it in parts".into());
        }
        if n > r.paid {
            // (A little more each time, so that the budget isn't asked for each value.)
            let more = n.max(r.took).max(1 << 10).min(r.left - r.paid);
            if let Some(Err(full)) = r.hold.as_mut().map(|h| h.grow(more)) {
                r.full = Some(full);
                return Err(full.to_string());
            }
            r.paid += more;
        }
        (r.left, r.paid, r.took) = (r.left - n, r.paid - n, r.took + n);
        Ok(())
    })
}

/// Read a request. What it becomes is held with `hold`, texts not (they take what they took on the way here).
pub fn within<T>(hold: Option<Hold>, read: impl FnOnce() -> Result<T, String>) -> Result<(T, Option<Hold>), Refused> {
    ROOM.set(Some(Room { left: MOST, paid: 0, took: 0, hold, full: None }));
    let r = read();
    let Some(Room { left, paid, hold, full, .. }) = ROOM.take() else { return Err(Refused::invalid("the request can't be read")) };
    match (r, full) {
        (_, Some(full)) => Err(full.into()),
        (Err(e), _) if left == 0 => Err(Refused::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", e)),
        // (What serde says may repeat all that was sent.)
        (Err(e), _) => Err(Refused::invalid(format!("the request can't be read: {e:.500}"))),
        (Ok(t), _) => Ok((
            t,
            hold.map(|mut h| {
                h.shrink_to(h.size() - paid);
                h
            }),
        )),
    }
}

/// Something of a list, counted.
pub struct Counted<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Counted<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        take::<T>().map_err(D::Error::custom)?;
        T::deserialize(d).map(Counted)
    }
}

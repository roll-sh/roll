//! What a request becomes in memory as it's read. A few bytes of JSON or protobuf can stand for something many times larger (a `0`
//! is a value of 32 bytes), so everything that a client can repeat is counted before it's made, and too much is an error.

use serde::{Deserialize, Deserializer, de::Error as _};
use std::cell::Cell;

thread_local! {
    /// How much the request that this thread reads may still take.
    static LEFT: Cell<usize> = const { Cell::new(0) };
}

const OVER: &str = "the request holds too many values or statements";

/// Something of a list is about to be made. (Twice its size: a list that grows is copied to one of twice its length.)
pub fn take<T>() -> Result<(), String> {
    let left = LEFT.get().checked_sub(2 * size_of::<T>());
    LEFT.set(left.unwrap_or(0));
    left.map(|_| ()).ok_or_else(|| OVER.into())
}

pub enum Bad {
    TooLarge,
    Invalid(String),
}

/// Read a request that may take `room` bytes, texts not counted (they take what they took on the way here); and what it took.
pub fn within<T>(room: usize, read: impl FnOnce() -> Result<T, String>) -> Result<(T, usize), Bad> {
    LEFT.set(room);
    let r = read();
    let left = LEFT.replace(0);
    r.map(|t| (t, room - left)).map_err(|e| if e.contains(OVER) { Bad::TooLarge } else { Bad::Invalid(e) })
}

/// Something of a list, counted.
pub struct Counted<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Counted<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        take::<T>().map_err(D::Error::custom)?;
        T::deserialize(d).map(Counted)
    }
}

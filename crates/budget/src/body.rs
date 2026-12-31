//! How a request's body takes its room from the node's ([`crate::room`]): as it arrives, by what is here. Who only says that much is
//! coming takes nobody's.

use crate::room::{NoRoom, Place, Product};
use crate::{Budget, Full, Hold, Who};
use bytes::Bytes;
use http_body::Body;
use http_body_util::BodyExt;
use std::fmt::Display;
use std::sync::Arc;
use tokio::time::Instant;

/// The room that is taken first.
const FIRST: usize = 16 << 10;

/// Why a body wasn't read to its end.
#[derive(Debug, PartialEq)]
pub enum Stopped {
    TooLarge,
    /// There was no room for it in time.
    Full,
    /// Others wait for its room, and it's too slow.
    Slow,
    Late,
    Broken(String),
}

impl From<NoRoom> for Stopped {
    fn from(no: NoRoom) -> Stopped {
        if no == NoRoom::TooLarge { Stopped::TooLarge } else { Stopped::Full }
    }
}

impl From<Full> for Stopped {
    fn from(_: Full) -> Stopped {
        Stopped::Full
    }
}

/// A body that is here, and its room.
#[derive(Default)]
pub struct Arrived {
    pub bytes: Vec<u8>,
    /// Of [`Reads::part`].
    pub part: Option<Hold>,
    /// `None`: it has none, as nothing came.
    pub place: Option<Place>,
}

pub struct Reads<'a> {
    pub room: &'a Arc<Product>,
    pub who: &'a Who,
    /// What it takes from beside the room, and always first.
    pub part: Option<&'a Arc<Budget>>,
    pub most: usize,
}

impl Reads<'_> {
    /// All of `body`. `until`: when the next piece has to be here, and have its room, once so much is.
    pub async fn all<B: Body<Data = Bytes, Error: Display> + Unpin>(&self, body: &mut B, until: impl Fn(usize) -> Instant) -> Result<Arrived, Stopped> {
        if body.size_hint().exact().is_some_and(|n| n > self.most as u64) {
            return Err(self.room.too_large().into());
        }
        let mut got = Arrived::default();
        loop {
            let by = until(got.bytes.len());
            let Some(data) = next(body, &got, by).await? else { return Ok(got) };
            let (had, all) = (got.bytes.capacity(), got.bytes.len() + data.len());
            if all > self.most {
                return Err(self.room.too_large().into());
            }
            if all > had {
                let size = all.max(2 * had).max(FIRST).min(self.most);
                self.more(&mut got, size, by).await?;
                got.bytes.reserve_exact(size - got.bytes.len());
            }
            got.bytes.extend_from_slice(&data);
            got.place.iter().for_each(|place| place.read(all));
        }
    }

    /// Room for `size` in all.
    async fn more(&self, got: &mut Arrived, size: usize, until: Instant) -> Result<(), Stopped> {
        if let Some(part) = self.part {
            let hold = got.part.get_or_insert_with(|| part.nothing(self.who));
            hold.join(hold.wait_more(size - hold.size(), until).await?);
        }
        match &mut got.place {
            Some(place) => self.room.more(place, size - place.size(), until).await?,
            none => *none = Some(self.room.arriving(self.who, size, until).await?),
        }
        Ok(())
    }
}

/// The next piece of a body, unless it takes too long or has to give way.
async fn next<B: Body<Data = Bytes, Error: Display> + Unpin>(body: &mut B, got: &Arrived, until: Instant) -> Result<Option<Bytes>, Stopped> {
    loop {
        let frame = tokio::select! {
            () = async { match &got.place { Some(place) => place.told().await, None => std::future::pending().await } } => return Err(Stopped::Slow),
            frame = tokio::time::timeout_at(until, body.frame()) => frame.map_err(|_| Stopped::Late)?,
        };
        match frame {
            None => return Ok(None),
            Some(Err(e)) => return Err(Stopped::Broken(e.to_string())),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}

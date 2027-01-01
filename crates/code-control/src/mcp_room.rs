//! What the requests to `/v1/code/mcp` take of the node's room ([`budget::room`]): each while its calls are made, for whom it's sent.
//! Whoever sends one without a valid token counts under their address, and all of those together have a small part.

use crate::Caller;
use axum::body::Body;
use budget::body::{Reads, Stopped};
use budget::room::{BODY, NoRoom, Place, Product, Room, SMALL, arrives_by};
use budget::{Budget, Hold, Share, Who};
use roll_auth::mcp::Answers;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The longest request, and the longest without a valid token.
const MOST: usize = 16 << 20;
const STRANGERS: usize = 64 << 10;
/// What one owner's take at a time.
const ACCOUNT: usize = 128 << 20;
/// A request's messages, the body of the call that one makes, and that as a text.
const TIMES: usize = 3;
/// So many of what one of a stranger's may take has an address, and an IPv6 /48.
const ADDRESS: usize = 8 * SMALL;
/// All strangers have this part of the room, but at least so much.
const PART: usize = 32;
const LEAST: usize = 16 << 20;
/// A stranger's request is a packet or a few.
const STRANGERS_BY: Duration = Duration::from_secs(20);
/// A batch goes on until its answers take so much together, and without a valid token so much.
const ANSWERS: usize = 64 << 20;
const STRANGERS_ANSWERS: usize = 8 << 20;
/// One call reads so much for its answer at most. (Without a valid token, what its request's answers may still take.)
pub(crate) const ANSWER: usize = 64 << 20;
/// A stranger's call takes so much of their part before it runs: one that reads a file little, for it takes more once the file's size
/// is known, and any other what most answers take while they're made.
const READS: usize = 256 << 10;
const CALL: usize = 3 << 20;
/// A file is there so often while it's made an answer. (A stranger takes [`LONGEST`] for it at most, so that others of the address go
/// on. Long ones are bounded besides by [`Budget`]: whoever has much gets more only until half of the part is taken.)
const COPIES: usize = 4;
const LONGEST: usize = 6 << 20;
/// So long one waits for room once it's here, and then so long for all its calls together.
const WAITS: Duration = Duration::from_secs(5);

pub(crate) struct Messages {
    room: Arc<Product>,
    /// Those without a valid token, counted by themselves.
    unknown: Arc<Product>,
    strangers: Arc<Budget>,
}

/// The room of a request's messages and of the answers to them, until all of those are there.
pub(crate) struct Kept {
    /// Of the strangers' part, for one of theirs. Its answers count there too, and not in what those have who have a token.
    part: Option<Hold>,
    place: Option<Place>,
    known: bool,
    /// What it had before the call that runs, if that took some.
    before: Option<usize>,
    /// So long its calls may wait yet.
    waits: Duration,
}

/// Why a call doesn't run.
#[derive(Debug, PartialEq)]
pub(crate) enum Busy {
    /// Strangers have too much going.
    Others,
    /// The answers that its own request has already leave too little.
    Own,
}

impl Busy {
    pub(crate) fn why(&self) -> &'static str {
        match self {
            Busy::Others => "this didn't run: roll answers as many calls without a token as it can just now. Try again in a moment, or send a valid token",
            Busy::Own => "this didn't run: the answers before it in this request take the room there is without a token. Send it by itself, or send a valid token",
        }
    }
}

impl Kept {
    /// Before `tool` runs.
    pub(crate) async fn call(&mut self, tool: &str) -> Result<(), Busy> {
        let Some(part) = self.part.as_ref().filter(|_| !self.known) else { return Ok(()) };
        // (Beside its request's own answers one has what they left: its answer is no longer than that either.)
        match ADDRESS.saturating_sub(part.size()) {
            0 => Err(Busy::Own),
            left => self.takes(if tool == "read_file" { READS } else { CALL }.min(left)).await,
        }
    }

    /// Before the call that runs makes an answer of a file of `n`.
    pub(crate) async fn file(&mut self, n: usize) -> Result<(), Busy> {
        let n = n.saturating_mul(COPIES);
        self.takes(if self.known { n } else { n.min(LONGEST) }).await
    }

    /// (Whoever has a token waits for nobody: the next request finds less.)
    async fn takes(&mut self, n: usize) -> Result<(), Busy> {
        let had = match (&mut self.part, &mut self.place) {
            (Some(part), _) => {
                let had = part.size();
                // (Beside what its own request holds already it never fits, however long it waits.)
                if had + n > ADDRESS {
                    return Err(Busy::Own);
                }
                let began = Instant::now();
                let more = part.wait_more(n, began + self.waits).await;
                self.waits = self.waits.saturating_sub(began.elapsed());
                part.join(more.map_err(|_| Busy::Others)?);
                had
            }
            (None, Some(place)) => {
                let had = place.size();
                place.within(n);
                had
            }
            (None, None) => return Ok(()),
        };
        self.before.get_or_insert(had);
        Ok(())
    }

    pub(crate) fn answers(&self) -> Answers {
        Answers::new(if self.known { ANSWERS } else { STRANGERS_ANSWERS })
    }

    /// The most that the next call reads for its answer.
    pub(crate) fn most(&self, answers: &Answers) -> usize {
        if self.known { ANSWER } else { answers.left().min(ANSWER) }
    }

    /// An answer that takes `n` is there, and what its call took goes back. (It has its memory already, so it waits for nobody: the next
    /// request finds less.)
    pub(crate) fn answer(&mut self, n: usize) {
        if let Some(before) = self.before.take() {
            self.part.iter_mut().for_each(|part| part.shrink_to(before));
            self.place.iter_mut().for_each(|place| place.shrink_to(before));
        }
        match (&mut self.part, &mut self.place) {
            (Some(part), _) => part.must_grow(n),
            (None, Some(place)) => place.within(n),
            (None, None) => {}
        }
    }
}

/// Why a request's messages weren't read.
#[derive(Debug, PartialEq)]
pub(crate) enum Unread {
    TooLong,
    TooManyValues,
    /// It's longer than one without a valid token may be.
    Unauthorized,
    Busy,
    Slow,
    Late,
    Broken(String),
    NotJson(String),
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unread::TooLong => write!(f, "a request here has at most {} MiB: push files this long with git push, or send them to the API itself, which takes {} MiB a request", MOST >> 20, BODY >> 20),
            Unread::TooManyValues => write!(f, "the request has too many values for one: send it in parts"),
            Unread::Unauthorized => write!(f, "a request of more than {} KiB needs a valid token", STRANGERS >> 10),
            Unread::Busy => write!(f, "roll is reading as many requests as it can just now: try again in a moment"),
            Unread::Slow => write!(f, "the request arrives too slowly while others wait: try again, or send less at a time"),
            Unread::Late => write!(f, "the request took too long to arrive"),
            Unread::Broken(why) => write!(f, "reading the request: {why}"),
            Unread::NotJson(why) => write!(f, "parse error: {why}"),
        }
    }
}

/// Whose requests count together; `None` for those of nobody roll code knows.
pub(crate) fn account(caller: &crate::Result<Caller>) -> Option<Who> {
    caller.as_ref().ok().and_then(who)
}

pub(crate) fn who(caller: &Caller) -> Option<Who> {
    let id = match caller {
        Caller::Admin => "admin".to_string(),
        Caller::Owner { id, .. } => format!("owner:{id}"),
        Caller::App { id, .. } => format!("app:{id}"),
        Caller::Anonymous => return None,
    };
    Some(Who::new(&id, &id))
}

impl Messages {
    /// In `room`, or in one of its own.
    pub(crate) fn new(room: Option<&Arc<Room>>) -> Messages {
        let room = room.cloned().unwrap_or_else(|| Room::new(0));
        let share = Share { node: (room.size() / PART).max(LEAST), owner: ADDRESS, database: ADDRESS };
        Messages { room: room.product("code-mcp", ACCOUNT, MOST), unknown: room.product("code-mcp-unknown", ADDRESS, ADDRESS), strangers: Budget::new(share) }
    }

    /// The JSON of `req`, sent by `account`, or else by whoever is at its address.
    pub(crate) async fn read(&self, account: Option<Who>, req: axum::extract::Request) -> Result<(Value, Kept), Unread> {
        let known = account.is_some();
        let who = account.unwrap_or_else(|| Who::address(roll_cluster::client_addr(&req).and_then(|a| a.parse().ok())));
        let mut body = req.into_body();
        let read = self.body(&who, known, &mut body).await;
        // (Whoever is still sending it is to hear why.)
        if read.is_err() {
            roll_cluster::read_off(body);
        }
        read
    }

    async fn body(&self, who: &Who, known: bool, body: &mut Body) -> Result<(Value, Kept), Unread> {
        let (most, too_long) = if known { (MOST, Unread::TooLong) } else { (STRANGERS, Unread::Unauthorized) };
        let (began, part) = (Instant::now(), (!known).then_some(&self.strangers));
        let room = if known { &self.room } else { &self.unknown };
        let reads = Reads { room, who, part, most };
        let mut got = reads.all(body, |read| if known { arrives_by(began, read) } else { began + STRANGERS_BY }).await.map_err(|why| match why {
            Stopped::TooLarge => too_long,
            Stopped::Full => Unread::Busy,
            Stopped::Slow => Unread::Slow,
            Stopped::Late => Unread::Late,
            Stopped::Broken(why) => Unread::Broken(why),
        })?;
        let (takes, until) = (TIMES * budget::json::takes(&got.bytes), Instant::now() + WAITS);
        if !known && takes > SMALL {
            return Err(Unread::TooManyValues);
        }
        if let Some(part) = &mut got.part {
            part.join(part.wait_more(takes.saturating_sub(part.size()), until).await.map_err(|_| Unread::Busy)?);
        }
        let place = match got.place {
            Some(place) => Some(place.arrived(room, takes, until).await.map_err(|no| if no == NoRoom::TooLarge { Unread::TooManyValues } else { Unread::Busy })?),
            None => None,
        };
        let json = serde_json::from_slice(&got.bytes).map_err(|e| Unread::NotJson(e.to_string()))?;
        Ok((json, Kept { part: got.part, place, known, before: None, waits: WAITS }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    const MB: usize = 1 << 20;

    fn from(ip: &str, body: Body) -> axum::extract::Request {
        let mut req = axum::extract::Request::new(body);
        req.extensions_mut().insert(roll_cluster::ClientAddr(ip.into()));
        req
    }

    /// `first` bytes of a text, and then nothing any more.
    fn stops(first: usize) -> Body {
        let some = bytes::Bytes::from(vec![b' '; first]);
        Body::from_stream(futures::stream::iter([Ok::<_, std::io::Error>(some)]).chain(futures::stream::pending()))
    }

    fn text(n: usize) -> Body {
        Body::from(format!("\"{}\"", "x".repeat(n - 2)))
    }

    /// A request has its room until its answer is there. How long one may be depends on who sends it.
    #[tokio::test(start_paused = true)]
    async fn a_request_has_its_room_while_it_is_answered() {
        let room = Room::new(0);
        let (of, ann) = (Messages::new(Some(&room)), || Some(Who::new("owner:ann", "owner:ann")));
        let (json, mut kept) = of.read(ann(), from("192.0.2.1", text(MOST))).await.unwrap();
        assert!(json.as_str().unwrap().len() == MOST - 2 && room.held() >= TIMES * MOST, "{}", room.held());
        // An answer counts beside it, however much there is, until all of them are there.
        let had = room.held();
        kept.answer(ACCOUNT);
        assert_eq!(room.held(), had + ACCOUNT);
        drop(kept);
        assert_eq!(room.held(), 0);
        let read = async |who, body| of.read(who, from("192.0.2.1", body)).await.map(|_| ()).unwrap_err();
        assert_eq!(read(ann(), text(MOST + 1)).await, Unread::TooLong);
        assert_eq!(read(ann(), Body::from_stream(text(MOST + 1).into_data_stream())).await, Unread::TooLong);
        assert_eq!(read(ann(), Body::from(format!("[{}0]", "0,".repeat(MB)))).await, Unread::TooManyValues);
        assert_eq!(read(None, text(STRANGERS + 1)).await, Unread::Unauthorized);
        assert_eq!(read(None, Body::from(format!("[{}0]", "0,".repeat(8 << 10)))).await, Unread::TooManyValues);
        assert_eq!((of.room.crowded().too_large, of.unknown.crowded().too_large), (3, 1));
        assert!(matches!(read(ann(), Body::from("{")).await, Unread::NotJson(_)));
        assert!(of.read(None, from("192.0.2.1", text(STRANGERS))).await.is_ok());
        let began = Instant::now();
        assert_eq!((read(None, stops(100)).await, began.elapsed()), (Unread::Late, STRANGERS_BY));
        // Many of one address who stop in the middle hold up nobody there.
        let (began, slow) = (Instant::now(), futures::future::join_all((0..50).map(|_| read(None, stops(100)))));
        tokio::select! {
            _ = slow => panic!("they never end"),
            r = async { tokio::time::sleep(Duration::from_millis(100)).await; of.read(None, from("192.0.2.1", text(100))).await.map(|_| began.elapsed()) } => assert!(r.unwrap() < Duration::from_secs(1)),
        }
        // A stranger's call takes some before it runs, and what's too much for the address waits, and is refused then. It goes back for
        // what the answer takes.
        let one = async || of.read(None, from("192.0.2.1", text(100))).await.unwrap().1;
        let (mut a, mut b, mut c) = (one().await, one().await, one().await);
        let had = of.strangers.held();
        assert!(a.call("compare").await.is_ok() && b.call("compare").await.is_ok());
        let began = Instant::now();
        // All its calls together wait no longer than one.
        for _ in 0..30 {
            assert_eq!(c.call("compare").await, Err(Busy::Others));
        }
        assert_eq!(began.elapsed(), WAITS);
        a.answer(100);
        assert!(c.call("read_file").await.is_ok() && c.file(MB).await.is_ok());
        b.answer(100);
        c.answer(100);
        assert!(a.call("read_file").await.is_ok() && a.file(STRANGERS_ANSWERS).await.is_ok(), "the longest that one may have");
        a.answer(100);
        assert_eq!(of.strangers.held(), had + 400);
        drop((a, b, c));
        // What doesn't fit beside the answers of its own request isn't waited for.
        let (mut own, began) = (one().await, Instant::now());
        own.answer(3 * MB);
        assert!(own.call("read_file").await.is_ok());
        assert_eq!((own.file(3 * MB).await, began.elapsed()), (Err(Busy::Own), Duration::ZERO));
        own.answer(3 * MB);
        assert!(own.call("compare").await.is_ok(), "in what is left");
        own.answer(2 * MB);
        assert_eq!(own.call("compare").await, Err(Busy::Own));
        drop(own);
        // Whoever has a token waits for nobody, and has it counted.
        let (_, mut kept) = of.read(ann(), from("192.0.2.1", text(100))).await.unwrap();
        let had = room.held();
        assert!(kept.call("read_file").await.is_ok() && room.held() == had && kept.file(ANSWER).await.is_ok());
        assert_eq!(room.held(), had + COPIES * ANSWER);
        kept.answer(100);
        assert_eq!(room.held(), had + 100);
        drop(kept);
        // A stranger's answers are of the strangers' part, and once that has no more, the next of them waits.
        let (_, mut kept) = of.read(None, from("192.0.2.1", text(100))).await.unwrap();
        let had = room.held();
        kept.answer(LEAST);
        assert_eq!((room.held(), of.strangers.held() >= LEAST), (had, true));
        assert_eq!(read(None, text(100)).await, Unread::Busy);
        assert!(of.read(ann(), from("192.0.2.1", text(100))).await.is_ok());
        drop(kept);
        assert_eq!((room.held(), of.strangers.held()), (0, 0));
    }

    /// However many send without a valid token, from however many addresses: they have a small part together, and none of it is
    /// anybody's who has one.
    #[tokio::test(start_paused = true)]
    async fn all_strangers_together_have_a_small_part() {
        let room = Room::of_memory(3800 * MB);
        let of = Arc::new(Messages::new(Some(&room)));
        let many: Vec<_> = (0..2000)
            .map(|n| {
                let of = of.clone();
                tokio::spawn(async move { of.read(None, from(&format!("192.0.{}.{}", n / 250, n % 250), stops(40 << 10))).await.map(|_| ()) })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(room.held() > 10 * MB && room.held() <= room.size() / PART, "{}", room.held());
        let ann = Who::new("owner:ann", "owner:ann");
        assert!(of.read(Some(ann), from("192.0.0.1", text(MB))).await.is_ok());
        for one in many {
            assert!(matches!(one.await.unwrap(), Err(Unread::Late | Unread::Busy)));
        }
        assert_eq!((room.held(), of.strangers.held()), (0, 0));
    }
}

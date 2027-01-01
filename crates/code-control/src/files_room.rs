//! What files and long lists of folders take of the node's room ([`budget::room`]) from before they're read until they're sent, so that
//! any number of them asked for at once takes no more than a node has. Each account has its share, and all who come without a sign-in
//! have one together.

use crate::{Caller, Error, Result};
use axum::body::Body;
use budget::room::{LARGEST, NoRoom, Place, Product, Room};
use budget::{Budget, Hold, Share, Who};
use bytes::Bytes;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// What's no longer is sent as any other answer is.
const LITTLE: usize = 64 << 10;
/// A file is there twice while it's read: as it's stored, and as it is.
const READ: usize = 2;
/// A folder's record takes so many times its length as a list of what's in it.
const LISTED: usize = 32;
/// The longest file that a push may bring, read: strangers always have room for one of those.
const STRANGERS: usize = READ * (100 << 20);
/// So long one waits for room.
const WAITS: Duration = Duration::from_secs(5);
/// It's sent in pieces of this size, copied: what has gone to the client but isn't there yet keeps no file.
const PIECE: usize = 256 << 10;
/// While others wait for room, a client that takes fewer bytes a second than this, for so long, or nothing at all for as long, gives its
/// place to them (as a clone does, `code_git::ServerConfig::slowest`): of a file longer than [`SHORT`] more, as it would keep it for
/// hours. One that takes nothing for [`NEVER`] does in any case.
const SLOWEST: usize = 8 << 10;
const SLOWEST_LONG: usize = 64 << 10;
const SHORT: usize = 4 << 20;
const LONG: Duration = Duration::from_secs(120);
const NEVER: Duration = Duration::from_secs(30 * 60);

pub(crate) struct Files {
    room: Arc<Product>,
    strangers: Arc<Budget>,
    waiting: AtomicUsize,
}

/// Room, until it's dropped.
pub(crate) struct Taken {
    part: Option<Hold>,
    place: Place,
}

impl Taken {
    pub(crate) fn shrink_to(&mut self, n: usize) {
        self.part.iter_mut().for_each(|part| part.shrink_to(n));
        self.place.shrink_to(n);
    }
}

/// Counted while it waits.
struct Waits<'a>(&'a AtomicUsize);

impl<'a> Waits<'a> {
    fn new(of: &'a AtomicUsize) -> Waits<'a> {
        of.fetch_add(1, SeqCst);
        Waits(of)
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// Bytes with the room they have.
struct Counted {
    bytes: Bytes,
    _room: Taken,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Files {
    /// In `room`, or in one of its own.
    pub(crate) fn new(room: Option<&Arc<Room>>) -> Arc<Files> {
        let room = room.cloned().unwrap_or_else(|| Room::new(0));
        // (Of theirs those who have much fill half: what's left is for whoever wants little.)
        let share = Share { node: (room.size() / 16 * 7).max(2 * STRANGERS), owner: STRANGERS, database: STRANGERS };
        Arc::new(Files { room: room.product("code-files", LARGEST, LARGEST), strangers: Budget::new(share), waiting: AtomicUsize::new(0) })
    }

    /// Room to read a file of `size`, for `caller` at `ip`. (`None`: it's so short that it needs none.)
    pub(crate) async fn file(&self, caller: &Caller, ip: Option<IpAddr>, size: u64) -> Result<Option<Taken>> {
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let long = || Error::Coded(413, "file_too_long", format!("this file has {} MiB, more than is sent this way: clone the repository with git", size >> 20));
        self.take(caller, ip, size, READ, long).await
    }

    /// Room for the list of a folder whose record has `size`.
    pub(crate) async fn folder(&self, caller: &Caller, ip: Option<IpAddr>, size: usize) -> Result<Option<Taken>> {
        self.take(caller, ip, size, LISTED, || Error::Coded(413, "folder_too_long", "this folder has too many entries for one list: clone the repository with git".into())).await
    }

    async fn take(&self, caller: &Caller, ip: Option<IpAddr>, size: usize, times: usize, long: impl Fn() -> Error) -> Result<Option<Taken>> {
        if size <= LITTLE {
            return Ok(None);
        }
        let (n, until) = (size.saturating_mul(times), Instant::now() + WAITS);
        let busy = || Error::Unavailable("roll is sending as many long files as it can just now: try again in a moment".into());
        let (who, known) = match crate::mcp_room::who(caller) {
            Some(who) => (who, true),
            None => (Who::address(ip), false),
        };
        if n > if known { LARGEST } else { STRANGERS } {
            return Err(long());
        }
        let _waits = Waits::new(&self.waiting);
        let part = if known { None } else { Some(self.strangers.wait(&who, n, until).await.map_err(|_| busy())?) };
        let place = self.room.wait(&who, n, until).await.map_err(|no| if no == NoRoom::TooLarge { long() } else { busy() })?;
        Ok(Some(Taken { part, place }))
    }

    /// `bytes` as an answer, which keep their room for as long as they're there. (`within`: for whoever asks within this process, and reads
    /// it at once.)
    pub(crate) fn send(self: &Arc<Self>, bytes: Bytes, room: Option<Taken>, within: bool) -> Body {
        let Some(mut room) = room else { return Body::from(bytes) };
        room.shrink_to(bytes.len());
        if within {
            return Body::from(Bytes::from_owner(Counted { bytes, _room: room }));
        }
        let (tx, rx) = mpsc::channel(1);
        let rx = Arc::new(Mutex::new(Some(rx)));
        let (files, client) = (self.clone(), Client(rx.clone()));
        tokio::spawn(async move {
            if files.sends(Counted { bytes, _room: room }, tx).await.is_err() {
                // (What waits for the client goes, and it hears that it hasn't all.)
                rx.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
        });
        Body::from_stream(futures::stream::poll_fn(move |cx| match client.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(rx) => rx.poll_recv(cx).map(|piece: Option<Bytes>| piece.map(Ok)),
            None => std::task::Poll::Ready(Some(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the client read too slowly")))),
        }))
    }

    /// `Err`: the client is gone, or given up.
    async fn sends(&self, file: Counted, tx: mpsc::Sender<Bytes>) -> std::result::Result<(), ()> {
        // What it took since it was last fast enough, and how long that was waited for.
        let (mut took, mut waited) = (0usize, Duration::ZERO);
        let least = if file.bytes.len() > SHORT { SLOWEST_LONG } else { SLOWEST } as f64;
        for piece in file.bytes.chunks(PIECE) {
            let began = Instant::now();
            let mut sending = std::pin::pin!(tx.send(Bytes::copy_from_slice(piece)));
            let slow = |waited: Duration| waited >= LONG && (took as f64) < least * waited.as_secs_f64();
            loop {
                if let Ok(sent) = tokio::time::timeout(Duration::from_secs(1), &mut sending).await {
                    sent.map_err(drop)?;
                    break;
                }
                let now = began.elapsed();
                if now >= NEVER || (now >= LONG || slow(waited + now)) && self.waiting.load(SeqCst) > 0 {
                    tracing::info!(took, waited_s = (waited + now).as_secs(), of = file.bytes.len(), "a client took next to nothing of its file: given up");
                    return Err(());
                }
            }
            waited += began.elapsed();
            if waited >= LONG && !slow(waited) {
                (took, waited) = (0, Duration::ZERO);
            }
            took += piece.len();
        }
        Ok(())
    }
}

/// Gone when dropped: whoever sends hears of it.
struct Client(Arc<Mutex<Option<mpsc::Receiver<Bytes>>>>);

impl Drop for Client {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

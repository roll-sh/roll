//! rolld's orders to the nursery and to a worker as a whole: fixed in size, and some bring a socket along.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// To the nursery: a new worker, whose orders come on the socket that comes along.
    Fork { id: u64 },
    /// To the nursery: that worker's end.
    End { id: u64 },
    /// To a worker, first: the database's newest version, and its size in pages.
    Start { version: u64, pages: u32 },
    /// A new connection, on the socket that comes along.
    Connect { id: u64 },
    /// Stop the connection's request of this number, if it still runs.
    Interrupt { id: u64, request: u64 },
    /// The answer to what it wanted last ([`wants`]): all that it may hold from now on.
    May { number: u64, bytes: u64 },
    /// The same when that was more than the database may ever have: `most`. What it may have stays as it is.
    Never { number: u64, most: u64 },
}

const SIZE: usize = 24;

/// What the nursery answers to [`Order::Fork`]: which process it is.
pub fn forked(id: u64, pid: u32) -> [u8; 16] {
    ((u128::from(pid) << 64) | u128::from(id)).to_le_bytes()
}

/// What the nursery says of a worker that had ended by itself when it was told to end it, and not as it should: how (`waitpid`'s status).
pub fn fell(id: u64, how: i32) -> [u8; 16] {
    ((u128::from(how as u32) << 96) | u128::from(id)).to_le_bytes()
}

/// What a worker says once it can obey, of which its start took `us` of processor time. (Why it can't begins with no zero.)
pub fn began(us: u64) -> [u8; 9] {
    let mut said = [0; 9];
    said[1..].copy_from_slice(&us.to_le_bytes());
    said
}

/// What [`began`] said, if it has arrived.
pub fn start(from: &UnixStream) -> Option<u64> {
    let mut said = [0; 9];
    // (Why it can't begin stays there for whoever reads that.)
    match rustix::net::recv(from, &mut said[..], RecvFlags::DONTWAIT | RecvFlags::PEEK) {
        Ok((9, _)) if said[0] == 0 => {
            let _ = rustix::net::recv(from, &mut said[..], RecvFlags::DONTWAIT);
            Some(u64::from_le_bytes(said[1..].try_into().unwrap()))
        }
        _ => None,
    }
}

/// What a worker says when it needs to hold so much, or no more than that from now on.
pub fn wants(number: u64, bytes: u64) -> [u8; 16] {
    ((u128::from(bytes) << 64) | u128::from(number)).to_le_bytes()
}

/// The last that [`wants`] said of what has arrived. `bytes` keeps the beginning of the next one. (One that says more than that at a time is heard
/// at the next looks.)
pub fn wanted(from: &UnixStream, bytes: &mut Vec<u8>) -> Option<(u64, u64)> {
    let mut piece = [0; 1024];
    let (n, _) = rustix::net::recv(from, &mut piece[..], RecvFlags::DONTWAIT).ok()?;
    bytes.extend(&piece[..n]);
    let whole = bytes.len() / 16 * 16;
    let last = bytes[..whole].last_chunk::<16>().map(|b| u128::from_le_bytes(*b));
    bytes.drain(..whole);
    last.map(|n| (n as u64, (n >> 64) as u64))
}

/// What [`forked`] (0 then) and [`fell`] say that has arrived, of `bytes`, which keeps the beginning of the next one; and whether the nursery has ended.
pub fn processes(from: &UnixStream, bytes: &mut Vec<u8>) -> (Vec<(u64, u32, i32)>, bool) {
    let mut piece = [0; 1024];
    let ended = loop {
        match rustix::net::recv(from, &mut piece[..], RecvFlags::DONTWAIT) {
            Ok((0, _)) => break true,
            Ok((n, _)) => {
                bytes.extend(&piece[..n]);
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => break e != rustix::io::Errno::AGAIN,
        }
    };
    let whole = bytes.len() / 16 * 16;
    (said(&bytes.drain(..whole).collect::<Vec<_>>()), ended)
}

/// The same of bytes that are there.
pub fn said(bytes: &[u8]) -> Vec<(u64, u32, i32)> {
    bytes.as_chunks::<16>().0.iter().map(|b| u128::from_le_bytes(*b)).map(|n| (n as u64, (n >> 64) as u32, (n >> 96) as i32)).collect()
}

/// Waits as long as the socket lets it: a process that doesn't take its orders is as good as gone.
pub fn send(to: &UnixStream, order: Order, socket: Option<BorrowedFd<'_>>) -> io::Result<()> {
    let (kind, a, b) = match order {
        Order::Start { version, pages } => (1, version, pages as u64),
        Order::Connect { id } => (2, id, 0),
        Order::Interrupt { id, request } => (3, id, request),
        Order::Fork { id } => (4, id, 0),
        Order::End { id } => (5, id, 0),
        Order::May { number, bytes } => (6, number, bytes),
        Order::Never { number, most } => (7, number, most),
    };
    let mut bytes = [0; SIZE];
    for (to, n) in bytes.as_chunks_mut::<8>().0.iter_mut().zip([kind, a, b]) {
        to.copy_from_slice(&n.to_le_bytes());
    }
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut along = SendAncillaryBuffer::new(&mut space);
    let sockets: Vec<_> = socket.into_iter().collect();
    if !sockets.is_empty() {
        along.push(SendAncillaryMessage::ScmRights(&sockets));
    }
    match sendmsg(to.as_fd(), &[IoSlice::new(&bytes)], &mut along, SendFlags::empty())? {
        SIZE => Ok(()),
        _ => Err(io::ErrorKind::WriteZero.into()),
    }
}

pub fn receive(from: &UnixStream) -> io::Result<(Order, Option<OwnedFd>)> {
    let (mut bytes, mut have, mut socket) = ([0; SIZE], 0, None);
    while have < SIZE {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut along = RecvAncillaryBuffer::new(&mut space);
        let n = match recvmsg(from.as_fd(), &mut [IoSliceMut::new(&mut bytes[have..])], &mut along, RecvFlags::empty()) {
            Ok(m) => m.bytes,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        };
        for m in along.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = m {
                socket = fds.last().or(socket);
            }
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        have += n;
    }
    let mut numbers = bytes.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b));
    let mut next = || numbers.next().unwrap();
    let order = match (next(), next(), next()) {
        (1, version, pages) => Order::Start { version, pages: pages as u32 },
        (2, id, _) => Order::Connect { id },
        (3, id, request) => Order::Interrupt { id, request },
        (4, id, _) => Order::Fork { id },
        (5, id, _) => Order::End { id },
        (6, number, bytes) => Order::May { number, bytes },
        (7, number, most) => Order::Never { number, most },
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    Ok((order, socket))
}

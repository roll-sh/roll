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
}

const SIZE: usize = 24;

/// Waits as long as the socket lets it: a process that doesn't take its orders is as good as gone.
pub fn send(to: &UnixStream, order: Order, socket: Option<BorrowedFd<'_>>) -> io::Result<()> {
    let (kind, a, b) = match order {
        Order::Start { version, pages } => (1, version, pages as u64),
        Order::Connect { id } => (2, id, 0),
        Order::Interrupt { id, request } => (3, id, request),
        Order::Fork { id } => (4, id, 0),
        Order::End { id } => (5, id, 0),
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
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    Ok((order, socket))
}

//! A start that one node passed on to another: what the owner says before its answer, so that whoever has the client knows whether it may
//! still ask elsewhere.
//!
//! - [`Said::Here`]: the endpoint is this node's, and its compute may have to start first. That takes as long as it takes.
//! - [`Said::Goes`]: what follows is for the client. Said before anything of it goes to a compute.
//! - [`Said::NotHere`]: it's another node's, or on its way there, and nothing of the client's went to a compute.
//!
//! An end before `Goes` is the same as `NotHere`. A compute that fails comes after `Goes`, and is the client's to hear of. Only for a hop whose
//! two ends know this (`roll_edge::splice`): on another nothing is said.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

const HERE: u8 = b'H';
const GOES: u8 = b'G';
const NOT_HERE: u8 = b'N';

/// See the module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Here,
    Goes,
    NotHere,
}

/// What the owner says next at the other end of `io`.
pub async fn said(io: &mut (impl AsyncRead + Unpin)) -> io::Result<Said> {
    Ok(match io.read_u8().await? {
        HERE => Said::Here,
        GOES => Said::Goes,
        NOT_HERE => Said::NotHere,
        b => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a node says {b} of a connection passed on to it"))),
    })
}

/// A client's connection at the node that serves it. If another node passed it on and waits for that, the first thing written says
/// [`Said::Goes`] before.
pub(crate) struct Passed<S> {
    io: S,
    /// It hasn't been said yet.
    owes: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Passed<S> {
    pub(crate) fn new(io: S, asks: bool) -> Self {
        Self { io, owes: asks }
    }

    pub(crate) async fn here(&mut self) -> io::Result<()> {
        if self.owes { crate::protocol::write_all(&mut self.io, &[HERE]).await } else { Ok(()) }
    }

    /// Nothing may go to a compute before this has returned.
    pub(crate) async fn goes(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.owes) { crate::protocol::write_all(&mut self.io, &[GOES]).await } else { Ok(()) }
    }

    /// Whether somebody heard that it isn't here. If not, the client has to be told.
    pub(crate) async fn not_here(&mut self) -> io::Result<bool> {
        if !self.owes {
            return Ok(false);
        }
        crate::protocol::write_all(&mut self.io, &[NOT_HERE]).await?;
        self.io.shutdown().await?;
        Ok(true)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Passed<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, out)
    }
}

impl<S: AsyncWrite + Unpin> Passed<S> {
    fn poll_goes(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.owes {
            if ready!(Pin::new(&mut self.io).poll_write(cx, &[GOES]))? == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.owes = false;
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Passed<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.poll_goes(cx))?;
        Pin::new(&mut self.io).poll_write(cx, b)
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        ready!(self.poll_goes(cx))?;
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

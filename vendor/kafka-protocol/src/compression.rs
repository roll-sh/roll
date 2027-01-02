//! Provides compression utilities for encoding records.
//!
//! This module has implementations of gzip, Snappy, as well as a noop compression format that
//! allows encoding and decoding records into a [`Record`](crate::records::Record).

use crate::protocol::buf::{ByteBuf, ByteBufMut};
use anyhow::Result;

#[cfg(feature = "gzip")]
mod gzip;
#[cfg(feature = "lz4")]
mod lz4;
mod none;
#[cfg(feature = "snappy")]
mod snappy;
#[cfg(feature = "zstd")]
mod zstd;

#[cfg(feature = "gzip")]
pub use gzip::Gzip;
#[cfg(feature = "lz4")]
pub use lz4::Lz4;
pub use none::None;
#[cfg(feature = "snappy")]
pub use snappy::Snappy;
#[cfg(feature = "zstd")]
pub use zstd::Zstd;

/// roll: the most bytes that the records of one batch may take once they're unpacked.
pub const MAX_UNPACKED: usize = 64 << 20;

/// roll: a batch is over [`MAX_UNPACKED`], or over [`MAX_ENTRIES`](crate::records::MAX_ENTRIES).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the batch is too large to unpack: at most {} MiB and {} records and headers",
            MAX_UNPACKED >> 20,
            crate::records::MAX_ENTRIES
        )
    }
}

impl std::error::Error for TooLarge {}

/// roll: where a batch is unpacked to. It takes [`MAX_UNPACKED`] bytes and no more.
#[derive(Default)]
struct Unpacked {
    buf: bytes::BytesMut,
    over: bool,
}

impl Unpacked {
    /// What `unpack` writes, or [`TooLarge`] if that was too much.
    fn by(unpack: impl FnOnce(&mut Self) -> Result<()>) -> Result<bytes::Bytes> {
        let mut to = Self::default();
        let done = unpack(&mut to);
        if to.over {
            return Err(TooLarge.into());
        }
        done.map(|()| to.buf.freeze())
    }
}

impl std::io::Write for Unpacked {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_UNPACKED - self.buf.len() {
            self.over = true;
            return Err(std::io::Error::other(TooLarge));
        }
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A trait for record compression algorithms.
pub trait Compressor<B: ByteBufMut> {
    /// Target buffer type for compression.
    type BufMut: ByteBufMut;
    /// Compresses into provided [`ByteBufMut`], with records encoded by `F` into `R`.
    fn compress<R, F>(buf: &mut B, f: F) -> Result<R>
    where
        F: FnOnce(&mut Self::BufMut) -> Result<R>;
}

/// A trait for record decompression algorithms.
pub trait Decompressor<B: ByteBuf> {
    /// Target buffer type for decompression.
    type Buf: ByteBuf;
    /// Decompress records from `B` mapped using `F` into `R`.
    fn decompress<R, F>(buf: &mut B, f: F) -> Result<R>
    where
        F: FnOnce(&mut Self::Buf) -> Result<R>;
}

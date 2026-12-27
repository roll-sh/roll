//! Packets: a 3-byte length, a sequence number, a payload. A payload of [`MAX_PAYLOAD`] bytes goes
//! on in the next packet.

use crate::Error;
use bytes::{Buf, Bytes, BytesMut};

/// The most one packet carries; a longer payload is split.
pub const MAX_PAYLOAD: usize = 0xff_ffff;
const HEADER: usize = 4;

/// Takes payloads out of the bytes a client sends.
#[derive(Debug, Default)]
pub struct Packets {
    /// The sequence number the next packet must have. The next answer's too, once a payload is in.
    pub seq: u8,
    /// The first parts of a payload over 16 MB.
    partial: BytesMut,
}

impl Packets {
    /// In the middle of an exchange: the next packet has the number `seq`.
    pub fn at(seq: u8) -> Packets {
        Packets { seq, ..Packets::default() }
    }

    /// Bytes of a payload that isn't whole, beside those still in the buffer.
    pub fn held(&self) -> usize {
        self.partial.capacity()
    }

    /// The size of the buffer that [`Packets::next`] is about to make for the parts of a payload over 16 MB,
    /// while it still has those before: 0 if it makes none. (Only for the first packet of `buf`: where two whole ones
    /// are in it, the second growth of that call isn't in this.)
    pub fn larger(&self, buf: &[u8]) -> usize {
        let Some(header) = buf.get(..HEADER) else { return 0 };
        let len = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
        let grows = buf.len() >= HEADER + len && (len == MAX_PAYLOAD || !self.partial.is_empty()) && self.partial.capacity() - self.partial.len() < len;
        if grows { self.partial.len() + len } else { 0 }
    }

    /// The next whole payload in `buf`, of at most `max` bytes (`max_allowed_packet`); `None`
    /// when more bytes are needed. A packet that is too large is refused by its header, before
    /// its bytes come.
    pub fn next(&mut self, buf: &mut BytesMut, max: usize) -> Result<Option<Bytes>, Error> {
        loop {
            let Some(header) = buf.get(..HEADER) else { return Ok(None) };
            let len = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
            if header[3] != self.seq {
                return Err(Error::OutOfOrder);
            }
            if self.partial.len() + len > max {
                return Err(Error::TooLarge);
            }
            if buf.len() < HEADER + len {
                return Ok(None);
            }
            buf.advance(HEADER);
            let part = buf.split_to(len);
            self.seq = self.seq.wrapping_add(1);
            if self.partial.is_empty() && len < MAX_PAYLOAD {
                return Ok(Some(part.freeze()));
            }
            // As large as it has to be: whoever has it may have it for long.
            if self.partial.capacity() - self.partial.len() < len {
                let mut larger = BytesMut::with_capacity(self.partial.len() + len);
                larger.extend_from_slice(&self.partial);
                self.partial = larger;
            }
            self.partial.extend_from_slice(&part);
            if len < MAX_PAYLOAD {
                return Ok(Some(std::mem::take(&mut self.partial).freeze()));
            }
        }
    }
}

/// Collects packets to send.
#[derive(Debug, Default)]
pub struct Writer {
    pub out: Vec<u8>,
    /// The next packet's sequence number.
    pub seq: u8,
}

impl Writer {
    /// Append one payload, which `fill` writes at the end of the buffer it is given.
    pub fn packet(&mut self, fill: impl FnOnce(&mut Vec<u8>)) {
        let start = self.out.len();
        self.out.extend_from_slice(&[0; HEADER]);
        fill(&mut self.out);
        let len = self.out.len() - start - HEADER;
        if len < MAX_PAYLOAD {
            self.header(start, len);
            return;
        }
        // Rare: the parts after the first move back to make room for their headers.
        let rest = self.out.split_off(start + HEADER + MAX_PAYLOAD);
        self.header(start, MAX_PAYLOAD);
        let mut parts = rest.chunks(MAX_PAYLOAD).peekable();
        loop {
            // A payload whose last part is full ends with an empty one.
            let part = parts.next().unwrap_or_default();
            let at = self.out.len();
            self.out.extend_from_slice(&[0; HEADER]);
            self.out.extend_from_slice(part);
            self.header(at, part.len());
            if part.len() < MAX_PAYLOAD {
                return;
            }
        }
    }

    fn header(&mut self, at: usize, len: usize) {
        self.out[at..at + 3].copy_from_slice(&(len as u32).to_le_bytes()[..3]);
        self.out[at + 3] = self.seq;
        self.seq = self.seq.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_come_back_whole_however_their_bytes_arrive() {
        let mut w = Writer::default();
        for p in [&b"\x03select 1"[..], b"", b"x"] {
            w.packet(|out| out.extend_from_slice(p));
        }
        assert_eq!(w.out[..4], [9, 0, 0, 0]);
        for cut in 0..=w.out.len() {
            let (mut packets, mut buf, mut got) = (Packets::default(), BytesMut::new(), Vec::new());
            for piece in [&w.out[..cut], &w.out[cut..]] {
                buf.extend_from_slice(piece);
                while let Some(p) = packets.next(&mut buf, 100).unwrap() {
                    got.push(p);
                }
            }
            assert_eq!(got, [&b"\x03select 1"[..], b"", b"x"], "cut at {cut}");
        }
    }

    #[test]
    fn a_payload_of_16_mb_is_split_and_joined() {
        for len in [MAX_PAYLOAD - 1, MAX_PAYLOAD, MAX_PAYLOAD + 1, 2 * MAX_PAYLOAD, 2 * MAX_PAYLOAD + 7] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut w = Writer::default();
            w.packet(|out| out.extend_from_slice(&payload));
            assert_eq!(w.seq as usize, len / MAX_PAYLOAD + 1);
            assert_eq!(w.out.len(), len + HEADER * w.seq as usize);
            let mut buf = BytesMut::from(&w.out[..]);
            let mut p = Packets::default();
            assert!(p.next(&mut buf, 64 << 20).unwrap().unwrap() == payload);
            assert!(buf.is_empty());
            if len > MAX_PAYLOAD {
                assert_eq!(Packets::default().next(&mut BytesMut::from(&w.out[..]), MAX_PAYLOAD), Err(Error::TooLarge));
            }
        }
    }

    #[test]
    fn a_packet_too_large_or_out_of_order_is_refused_by_its_header() {
        assert_eq!(Packets::default().next(&mut BytesMut::from(&[101, 0, 0, 0][..]), 100), Err(Error::TooLarge));
        assert_eq!(Packets::default().next(&mut BytesMut::from(&[1, 0, 0, 5][..]), 100), Err(Error::OutOfOrder));
    }
}

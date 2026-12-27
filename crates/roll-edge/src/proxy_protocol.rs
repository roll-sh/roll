//! PROXY protocol v1 and v2 (haproxy.org/download/2.9/doc/proxy-protocol.txt): the AWS NLB puts a
//! header in front of every connection so the node sees the client's address.
//!
//! The header is read exactly (nothing after it is consumed), into fixed buffers: a v2 header
//! whose length passes [`MAX_V2_BODY`] is refused rather than allocated.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

/// The v2 signature.
pub const V2_SIGNATURE: &[u8; 12] = b"\r\n\r\n\0\r\nQUIT\n";
/// The most a v2 header may carry after its 16 fixed bytes. The NLB sends the addresses (36
/// bytes for IPv6) and a VPC endpoint TLV; anything near this is not from the NLB.
pub const MAX_V2_BODY: usize = 512;
/// A v1 line's limit, CRLF included (the spec's).
pub const MAX_V1_LINE: usize = 107;

/// What the header said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The client; `None` for `LOCAL` (the load balancer's own health checks) and `UNKNOWN`.
    pub source: Option<SocketAddr>,
    /// The address the client connected to.
    pub destination: Option<SocketAddr>,
}

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Read one header, v1 or v2.
pub async fn read<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Header> {
    let mut head = [0u8; 16];
    r.read_exact(&mut head[..5]).await?;
    if &head[..5] == b"PROXY" {
        return read_v1(r).await;
    }
    r.read_exact(&mut head[5..]).await?;
    if &head[..12] != V2_SIGNATURE {
        return Err(invalid("expected a PROXY protocol header"));
    }
    let (ver_cmd, family) = (head[12], head[13]);
    let len = u16::from_be_bytes([head[14], head[15]]) as usize;
    if ver_cmd >> 4 != 2 {
        return Err(invalid("unsupported PROXY protocol version"));
    }
    if len > MAX_V2_BODY {
        return Err(invalid("PROXY v2 header too long"));
    }
    let mut buf = [0u8; MAX_V2_BODY];
    let body = &mut buf[..len];
    r.read_exact(body).await?;
    match ver_cmd & 0xf {
        0 => return Ok(Header { source: None, destination: None }),
        1 => {}
        _ => return Err(invalid("unknown PROXY v2 command")),
    }
    let port = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]);
    Ok(match family >> 4 {
        // TCP or UDP over IPv4: src, dst, sport, dport.
        1 => {
            let a = body.get(..12).ok_or_else(|| invalid("short PROXY v2 IPv4 addresses"))?;
            let ip = |b: &[u8]| IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]));
            Header { source: Some(SocketAddr::new(ip(&a[0..4]), port(&a[8..10]))), destination: Some(SocketAddr::new(ip(&a[4..8]), port(&a[10..12]))) }
        }
        2 => {
            let a = body.get(..36).ok_or_else(|| invalid("short PROXY v2 IPv6 addresses"))?;
            let ip = |b: &[u8]| IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(b).expect("16 bytes")));
            Header { source: Some(SocketAddr::new(ip(&a[0..16]), port(&a[32..34]))), destination: Some(SocketAddr::new(ip(&a[16..32]), port(&a[34..36]))) }
        }
        // UNSPEC or a Unix socket: no address worth reporting.
        _ => Header { source: None, destination: None },
    })
}

async fn read_v1<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Header> {
    let mut line = [0u8; MAX_V1_LINE];
    line[..5].copy_from_slice(b"PROXY");
    let mut n = 5;
    loop {
        if n == MAX_V1_LINE {
            return Err(invalid("PROXY v1 header too long"));
        }
        line[n] = r.read_u8().await?;
        n += 1;
        if line[..n].ends_with(b"\r\n") {
            break;
        }
    }
    let text = std::str::from_utf8(&line[..n - 2]).map_err(|_| invalid("PROXY v1 header isn't text"))?;
    let parts: Vec<&str> = text.split(' ').collect();
    let addr = |ip: &str, port: &str| -> io::Result<SocketAddr> {
        Ok(SocketAddr::new(ip.parse().map_err(|_| invalid("bad PROXY v1 address"))?, port.parse().map_err(|_| invalid("bad PROXY v1 port"))?))
    };
    match parts.as_slice() {
        ["PROXY", "TCP4" | "TCP6", src, dst, sport, dport] => Ok(Header { source: Some(addr(src, sport)?), destination: Some(addr(dst, dport)?) }),
        ["PROXY", "UNKNOWN", ..] => Ok(Header { source: None, destination: None }),
        _ => Err(invalid("bad PROXY v1 header")),
    }
}

/// A stream that may start with a v2 header, read as if it had none: a listener that serves plain
/// clients and the NLB's health checks alike. The NLB puts the header in front of its health
/// checks too when the target group has PROXY protocol on, whichever port they go to.
///
/// What the header says is dropped: anyone who reaches the port could have written it, so the
/// peer stays the connection's.
pub struct SkipHeader<S> {
    inner: S,
    state: Skip,
    _open: Option<crate::drain::Open>,
}

enum Skip {
    /// The first bytes, while they could still be a header's 16 fixed ones.
    Head { buf: [u8; 16], len: usize },
    /// The rest of a header.
    Body { left: usize },
    /// No header: the bytes read to find out, handed on from `at`.
    Replay { buf: [u8; 16], at: usize, len: usize },
    Through,
}

impl<S> SkipHeader<S> {
    pub fn new(inner: S) -> Self {
        Self { inner, state: Skip::Head { buf: [0; 16], len: 0 }, _open: None }
    }

    /// One a drain counts for as long as it lives ([`crate::Drain::opened`]).
    pub fn counted(self, open: crate::drain::Open) -> Self {
        Self { _open: Some(open), ..self }
    }

    pub fn get_ref(&self) -> &S {
        &self.inner
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for SkipHeader<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                Skip::Head { buf, len } => {
                    let mut into = ReadBuf::new(&mut buf[*len..]);
                    ready!(Pin::new(&mut this.inner).poll_read(cx, &mut into))?;
                    let got = into.filled().len();
                    *len += got;
                    let sig = (*len).min(V2_SIGNATURE.len());
                    if got == 0 || buf[..sig] != V2_SIGNATURE[..sig] {
                        this.state = Skip::Replay { buf: *buf, at: 0, len: *len };
                    } else if *len == buf.len() {
                        let left = u16::from_be_bytes([buf[14], buf[15]]) as usize;
                        if buf[12] >> 4 != 2 || left > MAX_V2_BODY {
                            return Poll::Ready(Err(invalid("bad PROXY v2 header")));
                        }
                        this.state = Skip::Body { left };
                    }
                }
                Skip::Body { left: 0 } => this.state = Skip::Through,
                Skip::Body { left } => {
                    let mut dropped = [0u8; MAX_V2_BODY];
                    let mut into = ReadBuf::new(&mut dropped[..*left]);
                    ready!(Pin::new(&mut this.inner).poll_read(cx, &mut into))?;
                    match into.filled().len() {
                        0 => return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into())),
                        n => *left -= n,
                    }
                }
                Skip::Replay { buf, at, len } if *at < *len => {
                    let n = (*len - *at).min(out.remaining());
                    out.put_slice(&buf[*at..*at + n]);
                    *at += n;
                    return Poll::Ready(Ok(()));
                }
                Skip::Replay { .. } => this.state = Skip::Through,
                Skip::Through => return Pin::new(&mut this.inner).poll_read(cx, out),
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for SkipHeader<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// A v2 `PROXY` header for a TCP connection from `source` to `destination` (tests, and hops
/// that pass a client's address on).
pub fn encode_v2(source: SocketAddr, destination: SocketAddr) -> Vec<u8> {
    let mut out = V2_SIGNATURE.to_vec();
    out.push(0x21);
    match (source, destination) {
        (SocketAddr::V4(s), SocketAddr::V4(d)) => {
            out.extend_from_slice(&[0x11, 0, 12]);
            out.extend_from_slice(&s.ip().octets());
            out.extend_from_slice(&d.ip().octets());
            out.extend_from_slice(&s.port().to_be_bytes());
            out.extend_from_slice(&d.port().to_be_bytes());
        }
        (s, d) => {
            let v6 = |a: SocketAddr| match a.ip() {
                IpAddr::V4(v4) => v4.to_ipv6_mapped(),
                IpAddr::V6(v6) => v6,
            };
            out.extend_from_slice(&[0x21, 0, 36]);
            out.extend_from_slice(&v6(s).octets());
            out.extend_from_slice(&v6(d).octets());
            out.extend_from_slice(&s.port().to_be_bytes());
            out.extend_from_slice(&d.port().to_be_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn v1_v2_local_and_bounds() {
        let mut r: &[u8] = b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 6379\r\nPING\r\n";
        let h = read(&mut r).await.unwrap();
        assert_eq!(h.source, Some("203.0.113.7:51234".parse().unwrap()));
        assert_eq!(h.destination, Some("10.0.0.1:6379".parse().unwrap()));
        assert_eq!(r, b"PING\r\n", "nothing after the header is consumed");
        let mut r: &[u8] = b"PROXY UNKNOWN\r\n";
        assert_eq!(read(&mut r).await.unwrap().source, None);

        for (src, dst) in [("198.51.100.9:8080", "10.0.0.1:443"), ("[2001:db8::1]:5555", "[2001:db8::2]:5432")] {
            let mut h = encode_v2(src.parse().unwrap(), dst.parse().unwrap());
            h.extend_from_slice(b"rest");
            let mut r: &[u8] = &h;
            let got = read(&mut r).await.unwrap();
            assert_eq!((got.source, got.destination), (Some(src.parse().unwrap()), Some(dst.parse().unwrap())));
            assert_eq!(r, b"rest");
        }
        // LOCAL: the NLB's health check.
        let mut h = V2_SIGNATURE.to_vec();
        h.extend_from_slice(&[0x20, 0x00, 0, 0]);
        assert_eq!(read(&mut &h[..]).await.unwrap().source, None);

        // A length past the cap is refused without reading (or allocating) it.
        let mut h = V2_SIGNATURE.to_vec();
        h.extend_from_slice(&[0x21, 0x11, 0xff, 0xff]);
        assert!(read(&mut &h[..]).await.is_err());
        // Addresses shorter than the family needs, an over-long v1 line, no header at all.
        let mut h = V2_SIGNATURE.to_vec();
        h.extend_from_slice(&[0x21, 0x11, 0, 4, 1, 2, 3, 4]);
        assert!(read(&mut &h[..]).await.is_err());
        let long = format!("PROXY TCP4 {}\r\n", "1".repeat(200));
        assert!(read(&mut long.as_bytes()).await.is_err());
        assert!(read(&mut &b"GET / HTTP/1.1\r\n\r\n"[..]).await.is_err());
    }
    #[tokio::test]
    async fn a_header_is_skipped_only_where_there_is_one() {
        // However the bytes are cut up on the way.
        async fn through(bytes: &[u8], cut: usize) -> io::Result<Vec<u8>> {
            let (mut tx, rx) = tokio::io::duplex(cut);
            let bytes = bytes.to_vec();
            tokio::spawn(async move { tx.write_all(&bytes).await });
            let mut out = Vec::new();
            SkipHeader::new(rx).read_to_end(&mut out).await?;
            Ok(out)
        }
        let get = b"GET /healthz HTTP/1.1\r\n\r\n";
        let mut local = V2_SIGNATURE.to_vec();
        local.extend_from_slice(&[0x20, 0x00, 0, 0]);
        let proxied = encode_v2("[2001:db8::1]:5555".parse().unwrap(), "[2001:db8::2]:7070".parse().unwrap());
        for cut in [1, 7, 16, 4096] {
            for header in [&b""[..], &local, &proxied] {
                assert_eq!(through(&[header, get].concat(), cut).await.unwrap(), get);
            }
            // Nothing, less than a header, and what only starts like one.
            for plain in [&b""[..], b"GET", b"\r\n\r\nGET / HTTP/1.1\r\n\r\n"] {
                assert_eq!(through(plain, cut).await.unwrap(), plain);
            }
            let mut long = V2_SIGNATURE.to_vec();
            long.extend_from_slice(&[0x21, 0x11, 0xff, 0xff]);
            assert!(through(&long, cut).await.is_err());
            assert!(through(&proxied[..30], cut).await.is_err(), "cut off inside the header");
        }
    }
}

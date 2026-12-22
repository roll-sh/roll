//! RESP2 / RESP3, the Redis wire protocol.
//!
//! - [`parse_request`] reads client commands (multibulk or inline) out of a read buffer without
//!   copying the arguments.
//! - [`Reply`] is everything a server can answer; [`Reply::encode`] writes it for either protocol
//!   version, applying the RESP2 fallbacks (maps become flat arrays, doubles become bulk strings…).
//! - [`decode`] parses replies, for clients, replication and tests.

mod decode;
mod double;
mod request;
mod text;

pub use decode::{DecodeError, decode};
pub use double::{fmt_double, fmt_long_double, fpconv_dtoa, parse_double};
pub use text::{escape, escape_prefix, unescape};
pub use request::{BIG_ARG, Limits, ProtoError, Partial, parse_request, parse_request_into, partial, split_args};

use bytes::{BufMut, Bytes, BytesMut};

/// A reply. Errors carry their full text including the code (`"ERR …"`, `"WRONGTYPE …"`).
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// `+OK`
    Ok,
    /// A status line, e.g. `+PONG` or `+QUEUED`.
    Status(String),
    Error(String),
    Int(i64),
    Bulk(Bytes),
    /// Null bulk string (`$-1` in RESP2, `_` in RESP3).
    Nil,
    /// Null array (`*-1` in RESP2, `_` in RESP3).
    NilArray,
    Array(Vec<Reply>),
    /// Encoded as a flat array in RESP2.
    Map(Vec<(Reply, Reply)>),
    /// Encoded as an array in RESP2.
    Set(Vec<Reply>),
    /// A bulk string in RESP2.
    Double(f64),
    /// `:1` / `:0` in RESP2.
    Bool(bool),
    /// A bulk string in RESP2.
    BigNum(String),
    /// Verbatim string with a three-letter format (`txt`, `mkd`); a bulk string in RESP2.
    Verbatim(&'static str, Bytes),
    /// Out-of-band push (RESP3); an array in RESP2 (pub/sub messages).
    Push(Vec<Reply>),
    /// Already-encoded bytes, written as is.
    Raw(Bytes),
    /// Several replies written back to back (SUBSCRIBE a b answers once per channel).
    Seq(Vec<Reply>),
}

impl Reply {
    pub fn error(msg: impl Into<String>) -> Self {
        Reply::Error(msg.into())
    }
    pub fn status(s: impl Into<String>) -> Self {
        Reply::Status(s.into())
    }
    pub fn bulk(b: impl AsRef<[u8]>) -> Self {
        Reply::Bulk(Bytes::copy_from_slice(b.as_ref()))
    }
    pub fn bulk_str(s: impl Into<String>) -> Self {
        Reply::Bulk(Bytes::from(s.into()))
    }
    /// An array of bulk strings whose bytes share one buffer (one allocation for the reply's
    /// strings, not one each).
    pub fn bulk_array<T: AsRef<[u8]>>(items: impl IntoIterator<Item = T>) -> Self {
        let mut buf = BytesMut::new();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for b in items {
            let b = b.as_ref();
            spans.push((buf.len(), b.len()));
            buf.extend_from_slice(b);
        }
        let all = buf.freeze();
        Reply::Array(spans.into_iter().map(|(at, n)| Reply::Bulk(all.slice(at..at + n))).collect())
    }
    pub fn opt_bulk(b: Option<impl AsRef<[u8]>>) -> Self {
        b.map_or(Reply::Nil, Reply::bulk)
    }
    pub fn bulks<I: IntoIterator<Item = T>, T: AsRef<[u8]>>(items: I) -> Self {
        Self::bulk_array(items)
    }
    pub fn is_error(&self) -> bool {
        matches!(self, Reply::Error(_))
    }

    /// Encode for a client speaking `resp` (2 or 3).
    pub fn encode(&self, resp: u8, out: &mut BytesMut) {
        let v3 = resp >= 3;
        match self {
            Reply::Ok => out.put_slice(b"+OK\r\n"),
            Reply::Status(s) => line(out, b'+', &unescape(s)),
            Reply::Error(e) => line(out, b'-', &unescape(e)),
            Reply::Int(i) => int(out, b':', *i),
            Reply::Bulk(b) => bulk(out, b),
            Reply::Nil if v3 => out.put_slice(b"_\r\n"),
            Reply::Nil => out.put_slice(b"$-1\r\n"),
            Reply::NilArray if v3 => out.put_slice(b"_\r\n"),
            Reply::NilArray => out.put_slice(b"*-1\r\n"),
            Reply::Array(items) => {
                int(out, b'*', items.len() as i64);
                for r in items {
                    r.encode(resp, out);
                }
            }
            Reply::Map(pairs) => {
                if v3 {
                    int(out, b'%', pairs.len() as i64);
                } else {
                    int(out, b'*', 2 * pairs.len() as i64);
                }
                for (k, v) in pairs {
                    k.encode(resp, out);
                    v.encode(resp, out);
                }
            }
            Reply::Set(items) => {
                int(out, if v3 { b'~' } else { b'*' }, items.len() as i64);
                for r in items {
                    r.encode(resp, out);
                }
            }
            Reply::Push(items) => {
                int(out, if v3 { b'>' } else { b'*' }, items.len() as i64);
                for r in items {
                    r.encode(resp, out);
                }
            }
            Reply::Double(d) => {
                let s = fmt_double(*d);
                if v3 {
                    // RESP3 spells infinities `inf` / `-inf` like RESP2 does.
                    line(out, b',', s.as_bytes());
                } else {
                    bulk(out, s.as_bytes());
                }
            }
            Reply::Bool(b) if v3 => out.put_slice(if *b { b"#t\r\n" } else { b"#f\r\n" }),
            Reply::Bool(b) => out.put_slice(if *b { b":1\r\n" } else { b":0\r\n" }),
            Reply::BigNum(n) if v3 => line(out, b'(', n.as_bytes()),
            Reply::BigNum(n) => bulk(out, n.as_bytes()),
            Reply::Verbatim(fmt, b) if v3 => {
                int(out, b'=', b.len() as i64 + 4);
                out.put_slice(fmt.as_bytes());
                out.put_u8(b':');
                out.put_slice(b);
                out.put_slice(b"\r\n");
            }
            Reply::Verbatim(_, b) => bulk(out, b),
            Reply::Raw(b) => out.put_slice(b),
            Reply::Seq(items) => {
                for r in items {
                    r.encode(resp, out);
                }
            }
        }
    }

    /// The length of what [`Reply::encode`] writes.
    pub fn encoded_len(&self, resp: u8) -> usize {
        let items = |n: usize, items: &[Reply]| header_len(n) + items.iter().map(|r| r.encoded_len(resp)).sum::<usize>();
        match self {
            Reply::Bulk(b) => bulk_len(b.len()),
            Reply::Status(s) | Reply::Error(s) => unescape(s).len() + 3,
            Reply::Array(v) | Reply::Set(v) | Reply::Push(v) => items(v.len(), v),
            Reply::Map(v) => {
                header_len(if resp >= 3 { v.len() } else { 2 * v.len() }) + v.iter().map(|(k, v)| k.encoded_len(resp) + v.encoded_len(resp)).sum::<usize>()
            }
            Reply::Seq(v) => v.iter().map(|r| r.encoded_len(resp)).sum(),
            Reply::Raw(b) => b.len(),
            Reply::Verbatim(_, b) => bulk_len(b.len() + if resp >= 3 { 4 } else { 0 }),
            // A handful of bytes.
            Reply::Ok | Reply::Int(_) | Reply::Nil | Reply::NilArray | Reply::Double(_) | Reply::Bool(_) | Reply::BigNum(_) => self.to_bytes(resp).len(),
        }
    }

    pub fn to_bytes(&self, resp: u8) -> Bytes {
        let mut out = BytesMut::new();
        self.encode(resp, &mut out);
        out.freeze()
    }
}

impl From<i64> for Reply {
    fn from(i: i64) -> Self {
        Reply::Int(i)
    }
}
impl From<usize> for Reply {
    fn from(i: usize) -> Self {
        Reply::Int(i as i64)
    }
}
impl From<bool> for Reply {
    fn from(b: bool) -> Self {
        Reply::Int(b as i64)
    }
}

fn line(out: &mut BytesMut, prefix: u8, s: &[u8]) {
    out.reserve(s.len() + 3);
    out.put_u8(prefix);
    // Status and error lines can't contain CR/LF; replace them like Redis does.
    if memchr::memchr2(b'\r', b'\n', s).is_some() {
        out.extend(s.iter().map(|&c| if c == b'\r' || c == b'\n' { b' ' } else { c }));
    } else {
        out.put_slice(s);
    }
    out.put_slice(b"\r\n");
}

fn int(out: &mut BytesMut, prefix: u8, i: i64) {
    // Formatted on the stack and appended once: every reply and bulk header goes through here.
    let mut buf = itoa::Buffer::new();
    let s = buf.format(i).as_bytes();
    let mut line = [0u8; 24];
    line[0] = prefix;
    line[1..1 + s.len()].copy_from_slice(s);
    line[1 + s.len()..3 + s.len()].copy_from_slice(b"\r\n");
    out.extend_from_slice(&line[..s.len() + 3]);
}

/// Write a bulk string.
pub fn bulk(out: &mut BytesMut, b: &[u8]) {
    // A short string is assembled on the stack and appended once (most replies are many of these).
    if b.len() <= 48 {
        let mut line = [0u8; 64];
        let mut lb = itoa::Buffer::new();
        let h = lb.format(b.len()).as_bytes();
        line[0] = b'$';
        line[1..1 + h.len()].copy_from_slice(h);
        let mut at = 1 + h.len();
        line[at..at + 2].copy_from_slice(b"\r\n");
        at += 2;
        line[at..at + b.len()].copy_from_slice(b);
        at += b.len();
        line[at..at + 2].copy_from_slice(b"\r\n");
        out.extend_from_slice(&line[..at + 2]);
        return;
    }
    int(out, b'$', b.len() as i64);
    out.reserve(b.len() + 2);
    out.put_slice(b);
    out.put_slice(b"\r\n");
}

/// Encode a command as a multibulk request (`*N` of bulk strings).
/// Length of `args` encoded as a RESP command (what [`encode_command`] writes).
pub fn command_len<T: AsRef<[u8]>>(args: &[T]) -> usize {
    header_len(args.len()) + args.iter().map(|a| bulk_len(a.as_ref().len())).sum::<usize>()
}

/// `*N\r\n` and the like.
fn header_len(n: usize) -> usize {
    n.checked_ilog10().unwrap_or(0) as usize + 4
}

fn bulk_len(n: usize) -> usize {
    header_len(n) + n + 2
}

pub fn encode_command<I, T>(args: I, out: &mut BytesMut)
where
    I: IntoIterator<Item = T>,
    I::IntoIter: ExactSizeIterator,
    T: AsRef<[u8]>,
{
    let it = args.into_iter();
    int(out, b'*', it.len() as i64);
    for a in it {
        bulk(out, a.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(r: &Reply, resp: u8) -> String {
        String::from_utf8(r.to_bytes(resp).to_vec()).unwrap()
    }

    #[test]
    fn resp2_fallbacks() {
        assert_eq!(enc(&Reply::Nil, 2), "$-1\r\n");
        assert_eq!(enc(&Reply::NilArray, 2), "*-1\r\n");
        assert_eq!(enc(&Reply::Nil, 3), "_\r\n");
        assert_eq!(enc(&Reply::Bool(true), 2), ":1\r\n");
        assert_eq!(enc(&Reply::Bool(false), 3), "#f\r\n");
        assert_eq!(enc(&Reply::Double(1.5), 2), "$3\r\n1.5\r\n");
        assert_eq!(enc(&Reply::Double(1.5), 3), ",1.5\r\n");
        let m = Reply::Map(vec![(Reply::bulk("a"), Reply::Int(1))]);
        assert_eq!(enc(&m, 2), "*2\r\n$1\r\na\r\n:1\r\n");
        assert_eq!(enc(&m, 3), "%1\r\n$1\r\na\r\n:1\r\n");
        assert_eq!(enc(&Reply::Verbatim("txt", Bytes::from_static(b"hi")), 3), "=6\r\ntxt:hi\r\n");
        assert_eq!(enc(&Reply::Error("ERR a\r\nb".into()), 2), "-ERR a  b\r\n");
    }

    #[test]
    fn roundtrip_through_decoder() {
        let r = Reply::Array(vec![
            Reply::Ok,
            Reply::Int(-7),
            Reply::bulk("x"),
            Reply::Nil,
            Reply::Map(vec![(Reply::bulk("k"), Reply::Double(0.25))]),
            Reply::Set(vec![Reply::Bool(true)]),
            Reply::BigNum("123456789012345678901234567890".into()),
            Reply::Push(vec![Reply::bulk("message")]),
        ]);
        let bytes = r.to_bytes(3);
        let (back, n) = decode(&bytes).unwrap().unwrap();
        assert_eq!(n, bytes.len());
        assert_eq!(back, r);
    }
}

#[cfg(test)]
mod command_len_tests {
    #[test]
    fn matches_encoding() {
        for args in [vec![], vec!["get"], vec!["set", "k", "0123456789x"], vec!["a"; 12]] {
            let mut b = bytes::BytesMut::new();
            super::encode_command(&args, &mut b);
            assert_eq!(super::command_len(&args), b.len());
        }
    }
}

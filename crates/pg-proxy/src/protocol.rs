//! Just enough of the Postgres frontend/backend protocol to route a connection:
//! startup packets, cancel requests, error responses and message framing.

use bytes::{BufMut, BytesMut};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const SSL_REQUEST: i32 = 80877103;
pub const GSSENC_REQUEST: i32 = 80877104;
pub const CANCEL_REQUEST: i32 = 80877102;
/// Startup packets are tiny; anything bigger is hostile or broken.
const MAX_STARTUP_LEN: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    Ssl,
    GssEnc,
    Cancel { pid: i32, key: Vec<u8> },
    /// Protocol 3.x startup. `version` is the raw protocol number (3.0 = 196608, 3.2 = 196610).
    Params { version: i32, params: Vec<(String, String)> },
}

pub async fn read_startup<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Startup> {
    let len = r.read_i32().await?;
    let len = usize::try_from(len).map_err(|_| invalid("negative startup length"))?;
    if !(8..=MAX_STARTUP_LEN).contains(&len) {
        return Err(invalid("startup packet length out of range"));
    }
    let mut body = vec![0u8; len - 4];
    r.read_exact(&mut body).await?;
    let code = i32::from_be_bytes(body[..4].try_into().unwrap());
    let rest = &body[4..];
    match code {
        SSL_REQUEST => Ok(Startup::Ssl),
        GSSENC_REQUEST => Ok(Startup::GssEnc),
        CANCEL_REQUEST => {
            if rest.len() < 8 {
                return Err(invalid("short cancel request"));
            }
            let pid = i32::from_be_bytes(rest[..4].try_into().unwrap());
            Ok(Startup::Cancel { pid, key: rest[4..].to_vec() })
        }
        v if v >> 16 == 3 => Ok(Startup::Params { version: v, params: parse_params(rest)? }),
        v => Err(invalid(&format!("unsupported protocol version {v}"))),
    }
}

fn parse_params(mut buf: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    loop {
        let key = take_cstr(&mut buf)?;
        if key.is_empty() {
            return Ok(out);
        }
        let value = take_cstr(&mut buf)?;
        out.push((key, value));
    }
}

fn take_cstr(buf: &mut &[u8]) -> io::Result<String> {
    let end = buf.iter().position(|&b| b == 0).ok_or_else(|| invalid("unterminated string"))?;
    let s = String::from_utf8(buf[..end].to_vec()).map_err(|_| invalid("non-utf8 startup parameter"))?;
    *buf = &buf[end + 1..];
    Ok(s)
}

pub fn encode_startup(version: i32, params: &[(String, String)]) -> BytesMut {
    let mut body = BytesMut::new();
    body.put_i32(version);
    for (k, v) in params {
        body.put_slice(k.as_bytes());
        body.put_u8(0);
        body.put_slice(v.as_bytes());
        body.put_u8(0);
    }
    body.put_u8(0);
    let mut out = BytesMut::with_capacity(body.len() + 4);
    out.put_i32(body.len() as i32 + 4);
    out.extend_from_slice(&body);
    out
}

pub fn encode_cancel(pid: i32, key: &[u8]) -> BytesMut {
    let mut out = BytesMut::new();
    out.put_i32(12 + key.len() as i32);
    out.put_i32(CANCEL_REQUEST);
    out.put_i32(pid);
    out.put_slice(key);
    out
}

/// A FATAL ErrorResponse, sent before closing a connection we can't route.
pub fn error_response(code: &str, message: &str) -> BytesMut {
    error_with("FATAL", code, message)
}

/// An ErrorResponse of `severity` (`ERROR`: the session goes on; `FATAL`: it ends).
pub fn error_with(severity: &str, code: &str, text: &str) -> BytesMut {
    let mut fields = BytesMut::new();
    for (tag, value) in [(b'S', severity), (b'V', severity), (b'C', code), (b'M', text)] {
        fields.put_u8(tag);
        fields.put_slice(value.as_bytes());
        fields.put_u8(0);
    }
    fields.put_u8(0);
    message(b'E', &fields)
}

/// A message: its type, its length and `body`.
pub fn message(tag: u8, body: &[u8]) -> BytesMut {
    let mut out = BytesMut::with_capacity(body.len() + 5);
    out.put_u8(tag);
    out.put_i32(body.len() as i32 + 4);
    out.put_slice(body);
    out
}

/// What the suffix on an endpoint id asks for: the pooled URL (docs/postgres/pooled-url.md).
pub const POOLER_SUFFIX: &str = "-pooler";

/// The endpoint an id names, and whether it asks for the pooled URL (`<id>-pooler`). Endpoint ids
/// never hold `-` (`ids::new_id`), so the suffix is never part of one. rolld's `roll_database`
/// asks the same, so both read a URL alike.
pub fn pooled(endpoint: &str) -> (&str, bool) {
    match endpoint.strip_suffix(POOLER_SUFFIX) {
        Some(id) if !id.is_empty() => (id, true),
        _ => (endpoint, false),
    }
}

/// A message's type and body length (without its own four), once its header has arrived.
/// A length under 4 (or `i32::MIN`) comes back negative: never a panic, the caller refuses it.
pub fn header(buf: &[u8]) -> Option<(u8, i32)> {
    let h = buf.get(..5)?;
    Some((h[0], i32::from_be_bytes([h[1], h[2], h[3], h[4]]).checked_sub(4).unwrap_or(-1)))
}

/// Read whole messages off a peer: each at most `max` bytes, and nothing kept that hasn't
/// arrived (a length is never trusted for an allocation).
#[derive(Default)]
pub struct Inbox {
    pub buf: BytesMut,
}

/// How much one read asks for: never what a peer's length says.
const READ_CHUNK: usize = 16 * 1024;

impl Inbox {
    /// The next whole message (type, then body without its header).
    pub async fn next<R: AsyncRead + Unpin>(&mut self, r: &mut R, max: usize) -> io::Result<(u8, BytesMut)> {
        loop {
            if let Some((tag, len)) = header(&self.buf) {
                let len = usize::try_from(len).map_err(|_| invalid("message length too small"))?;
                if len > max {
                    return Err(invalid("message too long"));
                }
                if self.buf.len() >= 5 + len {
                    let mut m = self.buf.split_to(5 + len);
                    return Ok((tag, m.split_off(5)));
                }
            }
            self.buf.reserve(READ_CHUNK);
            if r.read_buf(&mut self.buf).await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

/// `ReadyForQuery` with `status` (`I` idle, `T` in a transaction, `E` in a failed one).
pub fn ready(status: u8) -> BytesMut {
    message(b'Z', &[status])
}

/// `ParameterStatus`.
pub fn parameter_status(name: &str, value: &str) -> BytesMut {
    let mut body = BytesMut::with_capacity(name.len() + value.len() + 2);
    body.put_slice(name.as_bytes());
    body.put_u8(0);
    body.put_slice(value.as_bytes());
    body.put_u8(0);
    message(b'S', &body)
}

/// A simple `Query`.
pub fn query(sql: &str) -> BytesMut {
    let mut body = BytesMut::with_capacity(sql.len() + 1);
    body.put_slice(sql.as_bytes());
    body.put_u8(0);
    message(b'Q', &body)
}

/// A `ParameterStatus` body's name and value.
pub fn parameter(body: &[u8]) -> (String, String) {
    let mut parts = body.split(|&b| b == 0);
    let mut next = || String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    (next(), next())
}

/// The code and message of an ErrorResponse's fields.
pub fn error_fields(body: &[u8]) -> (String, String) {
    let (mut code, mut text) = (String::new(), String::new());
    let mut at = 0;
    while let Some(&tag) = body.get(at) {
        if tag == 0 {
            break;
        }
        let Some(end) = body[at + 1..].iter().position(|&b| b == 0).map(|n| at + 1 + n) else { break };
        let value = String::from_utf8_lossy(&body[at + 1..end]).into_owned();
        match tag {
            b'C' => code = value,
            b'M' => text = value,
            _ => {}
        }
        at = end + 1;
    }
    (code, text)
}

/// Pull `endpoint=<id>` out of the libpq `options` parameter (Neon-compatible convention:
/// `?options=endpoint%3D<id>`). Returns the endpoint and the options string to forward.
pub fn take_endpoint_option(options: &str) -> (Option<String>, String) {
    let mut endpoint = None;
    let mut rest = Vec::new();
    let mut tokens = options.split_whitespace().peekable();
    while let Some(tok) = tokens.next() {
        if let Some(id) = tok.trim_start_matches("--").strip_prefix("endpoint=") {
            endpoint = Some(id.to_string());
        } else if tok == "-c" && tokens.peek().is_some_and(|t| t.starts_with("endpoint=")) {
            endpoint = tokens.next().and_then(|t| t.strip_prefix("endpoint=")).map(str::to_string);
        } else {
            rest.push(tok.to_string());
        }
    }
    (endpoint, rest.join(" "))
}

/// Read one backend message (type byte + length-prefixed body) and append it raw to `out`.
pub async fn read_message<R: AsyncRead + Unpin>(r: &mut R, out: &mut BytesMut) -> io::Result<u8> {
    let tag = r.read_u8().await?;
    let len = r.read_i32().await?;
    let len = usize::try_from(len).map_err(|_| invalid("negative message length"))?;
    if len < 4 {
        return Err(invalid("message length too small"));
    }
    out.put_u8(tag);
    out.put_i32(len as i32);
    let start = out.len();
    out.resize(start + len - 4, 0);
    r.read_exact(&mut out[start..]).await?;
    Ok(tag)
}

pub async fn write_all<W: AsyncWrite + Unpin>(w: &mut W, buf: &[u8]) -> io::Result<()> {
    w.write_all(buf).await?;
    w.flush().await
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn startup_roundtrip() {
        let params = vec![
            ("user".to_string(), "roll".to_string()),
            ("database".to_string(), "main".to_string()),
        ];
        let bytes = encode_startup(196608, &params);
        let parsed = read_startup(&mut &bytes[..]).await.unwrap();
        assert_eq!(parsed, Startup::Params { version: 196608, params });
    }

    #[tokio::test]
    async fn cancel_roundtrip() {
        let bytes = encode_cancel(42, &[1, 2, 3, 4]);
        let parsed = read_startup(&mut &bytes[..]).await.unwrap();
        assert_eq!(parsed, Startup::Cancel { pid: 42, key: vec![1, 2, 3, 4] });
    }

    #[test]
    fn endpoint_option_forms() {
        assert_eq!(take_endpoint_option("endpoint=ep_1"), (Some("ep_1".into()), String::new()));
        assert_eq!(
            take_endpoint_option("-c statement_timeout=5s endpoint=ep_2"),
            (Some("ep_2".into()), "-c statement_timeout=5s".into())
        );
        assert_eq!(take_endpoint_option("-c endpoint=ep_3"), (Some("ep_3".into()), String::new()));
        assert_eq!(take_endpoint_option("-c search_path=app"), (None, "-c search_path=app".into()));
    }

    #[test]
    fn the_pooler_suffix_splits_off() {
        assert_eq!(pooled("ep_a-pooler"), ("ep_a", true));
        assert_eq!(pooled("ep_a"), ("ep_a", false));
        assert_eq!(pooled("-pooler"), ("-pooler", false));
        assert_eq!(pooled("ep_a-pooler-pooler"), ("ep_a-pooler", true));
    }

    #[tokio::test]
    async fn an_inbox_reads_only_what_arrived() {
        // A header that claims a gigabyte, with three bytes behind it: refused, nothing sized from it.
        let mut bytes = vec![b'Q'];
        bytes.extend_from_slice(&(1i32 << 30).to_be_bytes());
        bytes.extend_from_slice(b"abc");
        let mut inbox = Inbox::default();
        assert!(inbox.next(&mut &bytes[..], 1024).await.is_err());
        assert!(inbox.buf.capacity() < 1 << 20);
        // The most negative length is an error, not an overflow.
        let mut low = Inbox::default();
        assert!(low.next(&mut &[b'R', 0x80, 0, 0, 0][..], 1024).await.is_err());
        let mut two = query("SELECT 1");
        two.extend_from_slice(&ready(b'I'));
        let mut inbox = Inbox::default();
        let mut r = &two[..];
        assert_eq!(inbox.next(&mut r, 1024).await.unwrap(), (b'Q', BytesMut::from(&b"SELECT 1\0"[..])));
        assert_eq!(inbox.next(&mut r, 1024).await.unwrap(), (b'Z', BytesMut::from(&b"I"[..])));
    }
}

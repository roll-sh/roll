//! A trust-authenticated connection speaking the wire protocol by hand, for what driver
//! libraries don't send (cursors as portals, Describe of a portal, odd counts). `read`
//! returns the messages up to ReadyForQuery as short strings: "T a:23/-1", "D 1|x",
//! "C SELECT 1", "E 42P18", "s" (PortalSuspended).

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;

pub struct Raw {
    s: TcpStream,
    /// The last ReadyForQuery's transaction status.
    pub status: u8,
    /// BackendKeyData: the process id and the cancel key.
    pub key: (i32, i32),
}

impl Raw {
    pub fn connect(addr: &str, user: &str) -> Raw {
        let s = TcpStream::connect(addr).unwrap();
        let mut body = 196608i32.to_be_bytes().to_vec();
        body.extend_from_slice(format!("user\0{user}\0database\0postgres\0\0").as_bytes());
        let mut m = ((body.len() + 4) as i32).to_be_bytes().to_vec();
        m.extend_from_slice(&body);
        let mut r = Raw { s, status: b'I', key: (0, 0) };
        r.s.write_all(&m).unwrap();
        r.read();
        r
    }

    pub fn send(&mut self, t: u8, body: &[u8]) {
        let mut m = vec![t];
        m.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
        m.extend_from_slice(body);
        self.s.write_all(&m).unwrap();
    }

    /// Whole messages in one write.
    pub fn send_raw(&mut self, messages: &[u8]) {
        self.s.write_all(messages).unwrap();
    }

    /// A read that gets nothing for so long fails the test, instead of waiting for ever.
    pub fn patience(&self, limit: std::time::Duration) {
        self.s.set_read_timeout(Some(limit)).unwrap();
    }

    /// Messages in one write, so that the server has them all when it reads the first.
    pub fn send_together(&mut self, messages: &[(u8, &[u8])]) {
        let all: Vec<u8> = messages.iter().flat_map(|(t, b)| [&[*t][..], &(b.len() as i32 + 4).to_be_bytes(), b].concat()).collect();
        self.s.write_all(&all).unwrap();
    }

    pub fn query(&mut self, sql: &str) -> Vec<String> {
        self.send(b'Q', format!("{sql}\0").as_bytes());
        self.read()
    }

    pub fn parse(&mut self, name: &str, sql: &str) {
        self.send(b'P', format!("{name}\0{sql}\0\0\0").as_bytes());
    }

    /// Bind with no parameters and text results.
    pub fn bind(&mut self, portal: &str, stmt: &str) {
        self.send(b'B', format!("{portal}\0{stmt}\0\0\0\0\0\0\0").as_bytes());
    }

    /// Bind with text parameters `params` and the result formats `formats`.
    pub fn bind_with(&mut self, portal: &str, stmt: &str, params: &[&str], formats: &[i16]) {
        let mut b = format!("{portal}\0{stmt}\0").into_bytes();
        b.extend_from_slice(&0i16.to_be_bytes());
        b.extend_from_slice(&(params.len() as i16).to_be_bytes());
        for v in params {
            b.extend_from_slice(&(v.len() as i32).to_be_bytes());
            b.extend_from_slice(v.as_bytes());
        }
        b.extend_from_slice(&(formats.len() as i16).to_be_bytes());
        for f in formats {
            b.extend_from_slice(&f.to_be_bytes());
        }
        self.send(b'B', &b);
    }

    /// Sync, and the messages up to ReadyForQuery as they came (type and body).
    pub fn sync_messages(&mut self) -> Vec<(u8, Vec<u8>)> {
        self.send(b'S', b"");
        let mut out = Vec::new();
        loop {
            let (t, b) = self.message();
            if t == b'Z' {
                self.status = b[0];
                return out;
            }
            out.push((t, b));
        }
    }

    pub fn describe(&mut self, kind: u8, name: &str) {
        let mut b = vec![kind];
        b.extend_from_slice(format!("{name}\0").as_bytes());
        self.send(b'D', &b);
    }

    pub fn execute(&mut self, portal: &str, max_rows: i32) {
        let mut b = format!("{portal}\0").into_bytes();
        b.extend_from_slice(&max_rows.to_be_bytes());
        self.send(b'E', &b);
    }

    pub fn close(&mut self, kind: u8, name: &str) {
        let mut b = vec![kind];
        b.extend_from_slice(format!("{name}\0").as_bytes());
        self.send(b'C', &b);
    }

    pub fn sync(&mut self) -> Vec<String> {
        self.send(b'S', b"");
        self.read()
    }

    fn message(&mut self) -> (u8, Vec<u8>) {
        let mut h = [0u8; 5];
        self.s.read_exact(&mut h).unwrap();
        let n = i32::from_be_bytes(h[1..].try_into().unwrap()) as usize - 4;
        let mut b = vec![0u8; n];
        self.s.read_exact(&mut b).unwrap();
        (h[0], b)
    }

    /// Send a CancelRequest for this session on a connection of its own, and wait for the
    /// server to close that connection.
    pub fn cancel(&self, addr: &str) {
        let mut c = TcpStream::connect(addr).unwrap();
        let mut m = 16i32.to_be_bytes().to_vec();
        for v in [80877102, self.key.0, self.key.1] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        c.write_all(&m).unwrap();
        let _ = c.read(&mut [0u8; 1]);
    }

    /// Whether a message has arrived and waits to be read (without blocking).
    pub fn has_input(&self) -> bool {
        self.s.set_nonblocking(true).unwrap();
        let got = self.s.peek(&mut [0u8; 1]);
        self.s.set_nonblocking(false).unwrap();
        matches!(got, Ok(n) if n > 0)
    }

    /// The next message, if one comes within `wait` (its type and body).
    pub fn next_within(&mut self, wait: std::time::Duration) -> Option<(u8, Vec<u8>)> {
        let patience = self.s.read_timeout().unwrap();
        self.s.set_read_timeout(Some(wait)).unwrap();
        let mut t = [0u8; 1];
        let got = self.s.read(&mut t);
        self.s.set_read_timeout(patience).unwrap();
        match got {
            Ok(1) => {}
            _ => return None,
        }
        let mut n = [0u8; 4];
        self.s.read_exact(&mut n).unwrap();
        let mut b = vec![0u8; i32::from_be_bytes(n) as usize - 4];
        self.s.read_exact(&mut b).unwrap();
        Some((t[0], b))
    }

    /// A connection the server ended, as a client that hasn't read the end yet ends it: its
    /// next query and then a Terminate written (tokio-postgres's query, then its drop), then
    /// what the server sent up to the end of the connection ("E FATAL 25P04"), or the error a
    /// step failed with.
    /// (The writes' outcome apart from what was read: when a write fails, what the server had
    /// sent is still read, up to the end of the connection or its reset.)
    pub fn finish(mut self) -> (std::io::Result<()>, Vec<String>) {
        let wrote = self.s.write_all(b"Q\0\0\0\x0dSELECT 3\0").and_then(|()| self.s.write_all(&[b'X', 0, 0, 0, 4]));
        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match self.s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => all.extend_from_slice(&buf[..n]),
            }
        }
        let (mut out, mut at) = (Vec::new(), 0);
        while at + 5 <= all.len() {
            let n = i32::from_be_bytes(all[at + 1..at + 5].try_into().unwrap()) as usize;
            let b = &all[at + 5..(at + 1 + n).min(all.len())];
            let field = |t: u8| {
                b.split(|c| *c == 0)
                    .find(|f| f.first() == Some(&t))
                    .map(|f| String::from_utf8_lossy(&f[1..]).into_owned())
                    .unwrap_or_default()
            };
            out.push(match all[at] {
                b'E' => format!("E {} {}", field(b'S'), field(b'C')),
                t => (t as char).to_string(),
            });
            at += 1 + n;
        }
        (wrote, out)
    }

    /// Wait until the server has ended its side of the connection (its FIN is here: POLLRDHUP,
    /// whatever is still unread), `within` at most. The earliest the FIN can have come: the
    /// start of the last look that didn't find it, or `since`, when it wasn't sent yet; not the
    /// end of the wait, which this thread, starved, may see long after. None: no end came.
    /// (A look every 5 ms, each its own poll: gVisor doesn't wake one that waits already.)
    pub fn end_sent(&self, since: std::time::Instant, within: std::time::Duration) -> Option<std::time::Instant> {
        use std::os::fd::AsRawFd;
        let (start, mut earliest) = (std::time::Instant::now(), since);
        while start.elapsed() < within {
            let look = std::time::Instant::now();
            let mut p = libc::pollfd { fd: self.s.as_raw_fd(), events: libc::POLLRDHUP, revents: 0 };
            // SAFETY: one pollfd, live for the call.
            let n = unsafe { libc::poll(&mut p, 1, 0) };
            if n > 0 && p.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
                return Some(earliest);
            }
            earliest = look;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }

    pub fn read(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let (t, b) = self.message();
            match t {
                b'Z' => {
                    self.status = b[0];
                    return out;
                }
                b'E' => {
                    let code = b
                        .split(|c| *c == 0)
                        .find(|f| f.first() == Some(&b'C'))
                        .map(|f| String::from_utf8_lossy(&f[1..]).into_owned())
                        .unwrap_or_default();
                    out.push(format!("E {code}"));
                }
                b'T' => out.push(format!("T {}", row_description(&b).join(" "))),
                b'D' => out.push(format!("D {}", data_row(&b).join("|"))),
                b'C' => out.push(format!("C {}", String::from_utf8_lossy(&b[..b.len() - 1]))),
                b's' => out.push("s".into()),
                b'n' => out.push("n".into()),
                b'K' => self.key = (i32::from_be_bytes(b[..4].try_into().unwrap()), i32::from_be_bytes(b[4..8].try_into().unwrap())),
                b'N' | b'S' | b'1' | b'2' | b'3' | b't' | b'R' => {}
                t => out.push((t as char).to_string()),
            }
        }
    }
}

/// "name:typeoid/typmod" per column.
fn row_description(b: &[u8]) -> Vec<String> {
    let (mut cols, mut at) = (Vec::new(), 2);
    for _ in 0..u16::from_be_bytes([b[0], b[1]]) {
        let e = at + b[at..].iter().position(|c| *c == 0).unwrap();
        let oid = u32::from_be_bytes(b[e + 7..e + 11].try_into().unwrap());
        let typmod = i32::from_be_bytes(b[e + 13..e + 17].try_into().unwrap());
        cols.push(format!("{}:{oid}/{typmod}", String::from_utf8_lossy(&b[at..e])));
        at = e + 19;
    }
    cols
}

fn data_row(b: &[u8]) -> Vec<String> {
    let (mut vals, mut at) = (Vec::new(), 2);
    for _ in 0..u16::from_be_bytes([b[0], b[1]]) {
        let n = i32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        at += 4;
        if n < 0 {
            vals.push("NULL".to_string());
        } else {
            vals.push(String::from_utf8_lossy(&b[at..at + n as usize]).into_owned());
            at += n as usize;
        }
    }
    vals
}

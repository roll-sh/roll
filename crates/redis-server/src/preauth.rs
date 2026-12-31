//! A connection's first words: which database it is for, read before anything serves it, so a
//! node can hand the connection to the database's owner (roll cloud's edge). Without a TLS server
//! name, the database is named by the connection's first AUTH (or HELLO … AUTH); commands before
//! it are answered as this server answers a connection that hasn't authenticated (nothing a client
//! can do there changes the connection's state), so the owner gets the stream from the AUTH on.

use crate::directory::AuthRequest;
use bytes::BytesMut;
use redis_engine::commands::eq;
use redis_proto::Limits;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// What [`read_auth`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum FirstAuth {
    /// The database the connection's AUTH names, and the bytes read from that command on (they
    /// go first to whoever serves it).
    Names { db: String, read: BytesMut },
    /// Nothing named a database (another kind of AUTH, a stream that went quiet): serve it here
    /// with what was read, and let the server answer it.
    Unknown { read: BytesMut },
    /// The client left (or said QUIT or what isn't Redis' protocol, answered), or takes no answers.
    Closed,
}

const NOAUTH: &[u8] = b"-NOAUTH Authentication required.\r\n";
const NOAUTH_HELLO: &[u8] = b"-NOAUTH HELLO must be called with the client already authenticated, otherwise the HELLO <proto> AUTH <user> <pass> option can be used to authenticate the client and select the RESP protocol version at the same time\r\n";

/// The credentials an AUTH or HELLO … AUTH command carries.
fn credentials(args: &[bytes::Bytes]) -> Option<(Option<&[u8]>, &[u8])> {
    if eq(&args[0], "auth") {
        return match args.len() {
            2 => Some((None, &args[1])),
            3 => Some((Some(&args[1]), &args[2])),
            _ => None,
        };
    }
    if eq(&args[0], "hello") {
        let i = args.iter().skip(2).position(|a| eq(a, "auth"))? + 2;
        if args.len() > i + 2 {
            return Some((Some(&args[i + 1]), &args[i + 2]));
        }
    }
    None
}

/// Read commands until the first AUTH (or HELLO … AUTH) and tell which database it names (as
/// [`crate::node::route`] reads it, with `domain` the hostnames' suffix). Gives up after
/// `timeout` without one, whatever the client sends or doesn't take meanwhile.
pub async fn read_auth<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, domain: Option<&str>, timeout: Duration) -> FirstAuth {
    let mut buf = BytesMut::with_capacity(4096);
    let mut answering = false;
    match tokio::time::timeout(timeout, read_until_auth(stream, domain, &mut buf, &mut answering)).await {
        Ok(found) => found,
        // Part of an answer may be out: nobody can go on from there.
        Err(_) if answering => FirstAuth::Closed,
        Err(_) => FirstAuth::Unknown { read: buf },
    }
}

/// `answering`: an answer is being written.
async fn read_until_auth<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, domain: Option<&str>, buf: &mut BytesMut, answering: &mut bool) -> FirstAuth {
    let limits = Limits { authenticated: false, ..Limits::default() };
    loop {
        match redis_proto::parse_request(buf, limits) {
            Ok(Some(args)) if args.is_empty() => continue,
            Ok(Some(args)) => {
                if let Some((user, password)) = credentials(&args) {
                    let req = AuthRequest { user, password, sni: None, client: None, command: &args[0], place: None };
                    let db = crate::node::route(&req, domain).map(|(db, _, _)| db);
                    // Written anew for whoever serves it, with what came behind it.
                    let mut read = BytesMut::new();
                    redis_proto::encode_command(&args, &mut read);
                    read.extend_from_slice(buf);
                    return match db {
                        Some(db) => FirstAuth::Names { db, read },
                        None => FirstAuth::Unknown { read },
                    };
                }
                *answering = true;
                let reply: &[u8] = if eq(&args[0], "quit") {
                    let _ = stream.write_all(b"+OK\r\n").await;
                    let _ = stream.flush().await;
                    return FirstAuth::Closed;
                } else if eq(&args[0], "hello") {
                    NOAUTH_HELLO
                } else {
                    NOAUTH
                };
                if stream.write_all(reply).await.is_err() || stream.flush().await.is_err() {
                    return FirstAuth::Closed;
                }
                *answering = false;
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                *answering = true;
                let mut reply = BytesMut::new();
                redis_engine::Reply::Error(format!("ERR {e}")).encode(2, &mut reply);
                let _ = stream.write_all(&reply).await;
                let _ = stream.flush().await;
                return FirstAuth::Closed;
            }
        }
        match stream.read_buf(buf).await {
            Ok(0) | Err(_) => return FirstAuth::Closed,
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn first(input: &[u8]) -> (FirstAuth, Vec<u8>) {
        let (mut client, mut server) = tokio::io::duplex(1 << 16);
        client.write_all(input).await.unwrap();
        let got = read_auth(&mut server, Some("redis.example.com"), Duration::from_millis(200)).await;
        drop(server);
        let mut answered = Vec::new();
        client.read_to_end(&mut answered).await.unwrap();
        (got, answered)
    }

    #[tokio::test]
    async fn the_first_auth_names_the_database_and_what_came_before_is_answered() {
        let (got, answered) = first(b"*1\r\n$4\r\nPING\r\n*2\r\n$4\r\nAUTH\r\n$9\r\ndb1_s3cr3\r\n*1\r\n$4\r\nPING\r\n").await;
        assert_eq!(got, FirstAuth::Names { db: "db1".into(), read: BytesMut::from(&b"*2\r\n$4\r\nAUTH\r\n$9\r\ndb1_s3cr3\r\n*1\r\n$4\r\nPING\r\n"[..]) });
        assert_eq!(answered, NOAUTH);
        let (got, _) = first(b"HELLO 3 AUTH app@db2 pw\r\n").await;
        assert!(matches!(got, FirstAuth::Names { db, .. } if db == "db2"));
        let (got, answered) = first(b"HELLO 3\r\nQUIT\r\n").await;
        assert_eq!((got, answered), (FirstAuth::Closed, [NOAUTH_HELLO, b"+OK\r\n"].concat()));
        let (got, answered) = first(b"PING\r\nSET \"a\r\nPING\r\n").await;
        assert_eq!((got, answered), (FirstAuth::Closed, [NOAUTH, b"-ERR Protocol error: unbalanced quotes in request\r\n"].concat()));
        let (got, _) = first(b"PING\r\n").await;
        assert!(matches!(got, FirstAuth::Unknown { .. }));
    }
}

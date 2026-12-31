//! A connection between two nodes: what the node that accepted it (or served it until its
//! database moved) tells the owner, so that the client notices nothing.
//!
//! It travels in front of the connection's bytes, on a stream only nodes of the cluster can open
//! (`roll_edge::splice`): it says who is logged in, so it must never be read from anywhere else.

use crate::engine::Settings;
use budget::Who;
use bytes::{Bytes, BytesMut};
use mysql_proto::value::ParamType;
use mysql_proto::wire::{put_lenenc, put_lenenc_bytes};
use mysql_proto::{Cursor, Malformed};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(crate) const VERSION: u8 = 5;
/// A command of the largest `max_allowed_packet` (1 GB) isn't worth moving: such a connection
/// closes instead.
const MAX: usize = 96 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Resume {
    pub(crate) id: u32,
    pub(crate) db: String,
    /// Who pays for it, as the account said.
    pub(crate) who: Option<Who>,
    pub(crate) user: String,
    pub(crate) peer: SocketAddr,
    /// The version and the cipher suite.
    pub(crate) tls: Option<(String, String)>,
    /// Of the password that was checked: it may be another by the time the session starts.
    pub(crate) stamp: [u8; 16],
    /// The account of the database's that the user is: its host and id, and how many connections it may
    /// have (0: no limit of its own).
    pub(crate) host: String,
    pub(crate) account: u64,
    pub(crate) most: u32,
    pub(crate) max_connections: u32,
    /// Agreed with the client.
    pub(crate) capabilities: u32,
    pub(crate) zstd_level: u8,
    pub(crate) session: Rest,
    /// A command that was read and not run; at login nothing, but the numbers count.
    pub(crate) command: Bytes,
    pub(crate) seq: u8,
    pub(crate) frames: u8,
    /// What else was read.
    pub(crate) plain: BytesMut,
    pub(crate) raw: BytesMut,
}

/// Where the session stands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Rest {
    /// Logged in; nobody told the client yet.
    New { charset: u16, schema: Option<String>, attributes: Vec<(String, String)> },
    Asleep { state: Vec<u8>, settings: Settings, statements: Vec<(u32, u16, Vec<ParamType>)>, forgotten: Vec<u32> },
}

impl Resume {
    /// The database it is for.
    pub fn database(&self) -> &str {
        &self.db
    }

    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// Whether its client has asked for something that hasn't run. (One that has only logged in hasn't, as a rule.)
    pub fn asks(&self) -> bool {
        !(self.command.is_empty() && self.plain.is_empty() && self.raw.is_empty())
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut o = vec![VERSION];
        o.extend_from_slice(&self.id.to_le_bytes());
        for s in [&self.db, &self.user, &self.peer.to_string(), &self.host] {
            put_lenenc_bytes(&mut o, s.as_bytes());
        }
        o.extend_from_slice(&self.account.to_le_bytes());
        o.extend_from_slice(&self.most.to_le_bytes());
        o.push(self.tls.is_some() as u8 | (self.who.is_some() as u8) << 1);
        if let Some(who) = &self.who {
            put_lenenc_bytes(&mut o, who.owner.as_bytes());
            o.push(who.percent);
        }
        for s in self.tls.iter().flat_map(|(version, cipher)| [version, cipher]) {
            put_lenenc_bytes(&mut o, s.as_bytes());
        }
        o.extend_from_slice(&self.stamp);
        o.extend_from_slice(&self.max_connections.to_le_bytes());
        o.extend_from_slice(&self.capabilities.to_le_bytes());
        o.extend_from_slice(&[self.zstd_level, self.seq, self.frames]);
        match &self.session {
            Rest::New { charset, schema, attributes } => {
                o.push(0);
                o.extend_from_slice(&charset.to_le_bytes());
                put_lenenc_bytes(&mut o, schema.as_deref().unwrap_or_default().as_bytes());
                put_lenenc(&mut o, attributes.len() as u64);
                for s in attributes.iter().flat_map(|(name, value)| [name, value]) {
                    put_lenenc_bytes(&mut o, s.as_bytes());
                }
            }
            Rest::Asleep { state, settings, statements, forgotten } => {
                o.push(1);
                put_lenenc_bytes(&mut o, state);
                put_lenenc(&mut o, settings.wait_timeout.as_secs());
                put_lenenc(&mut o, settings.net_read_timeout.as_secs());
                put_lenenc(&mut o, settings.net_write_timeout.as_secs());
                put_lenenc(&mut o, settings.max_allowed_packet as u64);
                o.extend_from_slice(&settings.status.to_le_bytes());
                put_lenenc(&mut o, statements.len() as u64);
                for (id, params, types) in statements {
                    o.extend_from_slice(&id.to_le_bytes());
                    o.extend_from_slice(&params.to_le_bytes());
                    put_lenenc(&mut o, types.len() as u64);
                    types.iter().for_each(|t| o.extend_from_slice(&[t.kind, t.unsigned as u8]));
                }
                put_lenenc(&mut o, forgotten.len() as u64);
                forgotten.iter().for_each(|id| o.extend_from_slice(&id.to_le_bytes()));
            }
        }
        for b in [&self.command[..], &self.plain, &self.raw] {
            put_lenenc_bytes(&mut o, b);
        }
        o
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Resume, Malformed> {
        let mut c = Cursor(bytes);
        if c.u8()? != VERSION {
            return Err(Malformed);
        }
        let text = |c: &mut Cursor<'_>| Ok::<_, Malformed>(std::str::from_utf8(c.lenenc_bytes()?).map_err(|_| Malformed)?.to_string());
        let id = c.u32()?;
        let (db, user) = (text(&mut c)?, text(&mut c)?);
        let peer = text(&mut c)?.parse().map_err(|_| Malformed)?;
        let host = text(&mut c)?;
        let (account, most) = (u64::from_le_bytes(c.array()?), c.u32()?);
        let flags = c.u8()?;
        let who = if flags & 2 != 0 { Some(Who::new(&text(&mut c)?, &db).with_percent(c.u8()?)) } else { None };
        let tls = if flags & 1 != 0 { Some((text(&mut c)?, text(&mut c)?)) } else { None };
        let stamp = c.array()?;
        let (max_connections, capabilities) = (c.u32()?, c.u32()?);
        let [zstd_level, seq, frames] = c.array()?;
        let session = if c.u8()? == 0 {
            let (charset, schema) = (c.u16()?, Some(text(&mut c)?).filter(|s| !s.is_empty()));
            let mut attributes = Vec::new();
            for _ in 0..c.lenenc()? {
                attributes.push((text(&mut c)?, text(&mut c)?));
            }
            Rest::New { charset, schema, attributes }
        } else {
            let state = c.lenenc_bytes()?.to_vec();
            let settings = Settings {
                wait_timeout: Duration::from_secs(c.lenenc()?),
                net_read_timeout: Duration::from_secs(c.lenenc()?),
                net_write_timeout: Duration::from_secs(c.lenenc()?),
                max_allowed_packet: c.lenenc()? as usize,
                status: c.u16()?,
            };
            let mut statements = Vec::new();
            for _ in 0..c.lenenc()? {
                let (id, params) = (c.u32()?, c.u16()?);
                let n = usize::try_from(c.lenenc()?).ok().and_then(|n| n.checked_mul(2)).ok_or(Malformed)?;
                let types = c.take(n)?.chunks(2).map(|t| ParamType { kind: t[0], unsigned: t[1] != 0 }).collect();
                statements.push((id, params, types));
            }
            let mut forgotten = Vec::new();
            for _ in 0..c.lenenc()? {
                forgotten.push(c.u32()?);
            }
            Rest::Asleep { state, settings, statements, forgotten }
        };
        let command = Bytes::copy_from_slice(c.lenenc_bytes()?);
        let (plain, raw) = (BytesMut::from(c.lenenc_bytes()?), BytesMut::from(c.lenenc_bytes()?));
        // (Something that a newer release says, and that would be lost here.)
        if !c.0.is_empty() {
            return Err(Malformed);
        }
        Ok(Resume { id, db, who, user, peer, tls, stamp, host, account, most, max_connections, capabilities, zstd_level, session, command, seq, frames, plain, raw })
    }

    /// The first thing on a stream to the owner; the client's bytes follow.
    pub async fn send(&self, io: &mut (impl AsyncWrite + Unpin)) -> std::io::Result<()> {
        let bytes = self.encode();
        if bytes.len() > MAX {
            return Err(std::io::Error::other("the connection holds too much to move"));
        }
        io.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
        io.write_all(&bytes).await?;
        io.flush().await
    }

    /// Read what [`Resume::send`] wrote. Only from a node of the cluster.
    pub async fn receive(io: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Resume> {
        let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
        let len = io.read_u32_le().await? as usize;
        if len > MAX {
            return Err(bad());
        }
        let mut bytes = Vec::new();
        io.take(len as u64).read_to_end(&mut bytes).await?;
        if bytes.len() < len {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Resume::decode(&bytes).map_err(|_| bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_arrives_as_it_left() {
        let new = Resume {
            id: 7,
            db: "my-1".into(),
            who: Some(Who::new("org", "my-1").with_percent(25)),
            user: "app".into(),
            peer: "[::1]:5000".parse().unwrap(),
            tls: Some(("TLSv1.3".into(), "TLS_AES_128_GCM_SHA256".into())),
            stamp: [7; 16],
            host: "10.%".into(),
            account: 1 << 40,
            most: 5,
            max_connections: 100,
            capabilities: 0x1234_5678,
            zstd_level: 3,
            session: Rest::New { charset: 255, schema: Some("shop".into()), attributes: vec![("_os".into(), "Linux".into())] },
            command: Bytes::new(),
            seq: 3,
            frames: 1,
            plain: BytesMut::from(&b"xy"[..]),
            raw: BytesMut::new(),
        };
        let settings = Settings { wait_timeout: Duration::from_secs(28800), net_read_timeout: Duration::from_secs(30), net_write_timeout: Duration::from_secs(60), max_allowed_packet: 64 << 20, status: 2 };
        let types = vec![ParamType { kind: 8, unsigned: true }, ParamType { kind: 253, unsigned: false }];
        let asleep = Resume { who: None, tls: None, session: Rest::Asleep { state: vec![9; 300], settings, statements: vec![(1, 2, types), (5, 0, vec![])], forgotten: vec![3, 4] }, command: Bytes::from_static(b"\x03select 1"), ..new.clone() };
        for r in [new, asleep] {
            let mut wire = Vec::new();
            r.send(&mut wire).await.unwrap();
            wire.extend_from_slice(b"rest");
            let mut from = &wire[..];
            assert_eq!(Resume::receive(&mut from).await.unwrap(), r);
            assert_eq!(from, b"rest");
            let bytes = r.encode();
            assert!((0..bytes.len()).all(|cut| Resume::decode(&bytes[..cut]).is_err()));
            assert!(Resume::decode(&[&bytes[..], &[0]].concat()).is_err(), "more than it knows");
        }
    }
}

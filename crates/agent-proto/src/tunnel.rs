//! Relay-forwarded streams (docs/code/bots.md §6.3, "the relay-forwarded port"; docs/code/gateway.md,
//! "Reachability"): a byte stream from a local listener on one machine to the org's pool, or to
//! the owner's model gateway, on another, carried over both daemons' links as binary WebSocket
//! frames beside the JSON ones. The relay opens streams of its own too: to the gateway for its
//! public address, and to a port of a sandbox for its preview (docs/code/agents.md, "Previews").
//!
//! A frame is a kind byte, a stream id (4 bytes, big-endian) and a payload. Streams have credit:
//! each side starts with [`tunnel_limits::WINDOW`] bytes per stream, sends `data` only within it,
//! and gives credit back (`window`) as it writes to its socket. The relay reads the kind and the
//! id, never a payload (an `open`'s small JSON aside).

use crate::MachineId;
use serde::{Deserialize, Serialize};

pub mod tunnel_limits {
    /// Credit each side starts with, per stream and direction.
    pub const WINDOW: u32 = 256 * 1024;
    /// The largest `data` payload.
    pub const DATA: usize = 16 * 1024;
    /// Streams one machine may have open (as the side that opened them).
    pub const PER_MACHINE: usize = 32;
    /// Streams to one host, from every machine.
    pub const TO_HOST: usize = 128;
    /// The largest `open` payload and `close` reason.
    pub const OPEN: usize = 1024;
    pub const REASON: usize = 256;
    /// How long an `open` waits for an asleep host to come up.
    pub const OPEN_WAIT_S: u64 = 120;
    /// The pool's forward and endpoint on a member's machine.
    pub const POOL_FORWARD: &str = "roll-pool";
    /// The gateway's forward on a member's machine (its endpoint is `gateway_limits::ENDPOINT_ID`).
    pub const GATEWAY_FORWARD: &str = "roll-gateway";
}

/// Why a side closes a stream whose target it's too old to know. One from before 27 December 2026
/// says nothing instead (docs/code/agents.md, "Running commands").
pub const UNKNOWN_TARGET: &str = "this stream's target isn't one this side knows";

/// Where a stream goes: the opener's org's pool, or its owner's model gateway (on the gateway's
/// host, the gateway's loopback listener). A machine's `open` names no host and no port, so
/// nothing else can be reached through it: a port is the relay's own to open, on a sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelTarget {
    Pool,
    Gateway,
    /// What listens on this port of the sandbox (`{"port": 3000}`). Only the relay opens it.
    Port(u16),
    /// The daemon's own service that runs commands on a sandbox ([`crate::RunAsk`]). Only the
    /// relay opens it.
    Runs,
}

impl TunnelTarget {
    /// What it reaches, for messages ("the org's pool").
    pub fn label(self) -> &'static str {
        match self {
            TunnelTarget::Pool => "the org's pool",
            TunnelTarget::Gateway => "the gateway",
            TunnelTarget::Port(_) => "the app",
            TunnelTarget::Runs => "the sandbox",
        }
    }
}

/// An `open`'s payload: from the opener, its target; from the relay to the host, also who opened it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelOpen {
    pub target: TunnelTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<MachineId>,
}

/// A local listener a daemon carries over its link (`forward.listen`'s answer).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardInfo {
    pub forward: String,
    pub target: TunnelTarget,
    /// On 127.0.0.1.
    pub port: u16,
    /// The endpoint whose base URL follows the port, when one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl ForwardInfo {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// A forward's id: `[a-z0-9_-]`, 1 to 64.
pub fn check_forward(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
        return Err("a forward's id is 1 to 64 of a-z, 0-9, - and _".into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelFrame {
    Open { stream: u32, open: TunnelOpen },
    Opened { stream: u32 },
    Data { stream: u32, bytes: Vec<u8> },
    Window { stream: u32, bytes: u32 },
    /// This direction is done (the socket read its end); the other may go on.
    End { stream: u32 },
    Close { stream: u32, reason: String },
}

const OPEN: u8 = 1;
const OPENED: u8 = 2;
const DATA: u8 = 3;
const WINDOW: u8 = 4;
const END: u8 = 5;
const CLOSE: u8 = 6;

/// A frame that doesn't decode: its stream when the header could be read (that stream closes), and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadFrame {
    pub stream: Option<u32>,
    pub why: String,
}

impl TunnelFrame {
    pub fn stream(&self) -> u32 {
        match self {
            TunnelFrame::Open { stream, .. }
            | TunnelFrame::Opened { stream }
            | TunnelFrame::Data { stream, .. }
            | TunnelFrame::Window { stream, .. }
            | TunnelFrame::End { stream }
            | TunnelFrame::Close { stream, .. } => *stream,
        }
    }

    pub fn close(stream: u32, reason: &str) -> TunnelFrame {
        let mut reason = reason.to_string();
        if reason.len() > tunnel_limits::REASON {
            let mut end = tunnel_limits::REASON;
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            reason.truncate(end);
        }
        TunnelFrame::Close { stream, reason }
    }

    pub fn encode(&self) -> Vec<u8> {
        let (kind, payload): (u8, std::borrow::Cow<'_, [u8]>) = match self {
            TunnelFrame::Open { open, .. } => (OPEN, serde_json::to_vec(open).unwrap_or_default().into()),
            TunnelFrame::Opened { .. } => (OPENED, (&[][..]).into()),
            TunnelFrame::Data { bytes, .. } => (DATA, bytes.as_slice().into()),
            TunnelFrame::Window { bytes, .. } => (WINDOW, bytes.to_be_bytes().to_vec().into()),
            TunnelFrame::End { .. } => (END, (&[][..]).into()),
            TunnelFrame::Close { reason, .. } => (CLOSE, reason.as_bytes().into()),
        };
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&self.stream().to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Reads a frame; sizes come only from the bytes present.
    pub fn decode(b: &[u8]) -> Result<TunnelFrame, BadFrame> {
        if b.len() < 5 {
            return Err(BadFrame { stream: None, why: "a stream frame is at least 5 bytes".into() });
        }
        let stream = u32::from_be_bytes([b[1], b[2], b[3], b[4]]);
        let p = &b[5..];
        let bad = |why: &str| Err(BadFrame { stream: Some(stream), why: why.into() });
        Ok(match b[0] {
            OPEN if p.len() <= tunnel_limits::OPEN => match serde_json::from_slice(p) {
                Ok(open) => TunnelFrame::Open { stream, open },
                Err(_) => return bad(UNKNOWN_TARGET),
            },
            OPEN => return bad("an open is at most 1 KiB"),
            OPENED if p.is_empty() => TunnelFrame::Opened { stream },
            DATA if !p.is_empty() && p.len() <= tunnel_limits::DATA => TunnelFrame::Data { stream, bytes: p.to_vec() },
            DATA => return bad("data is 1 byte to 16 KiB"),
            WINDOW if p.len() == 4 => TunnelFrame::Window { stream, bytes: u32::from_be_bytes([p[0], p[1], p[2], p[3]]) },
            END if p.is_empty() => TunnelFrame::End { stream },
            CLOSE if p.len() <= tunnel_limits::REASON => TunnelFrame::Close { stream, reason: String::from_utf8_lossy(p).into_owned() },
            _ => return bad("not a stream frame this side reads"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_bad_ones_name_their_stream() {
        let all = [
            TunnelFrame::Open { stream: 7, open: TunnelOpen { target: TunnelTarget::Pool, from: Some(MachineId("mch_a".into())) } },
            TunnelFrame::Open { stream: 8, open: TunnelOpen { target: TunnelTarget::Gateway, from: None } },
            TunnelFrame::Open { stream: 9, open: TunnelOpen { target: TunnelTarget::Port(3000), from: None } },
            TunnelFrame::Opened { stream: 7 },
            TunnelFrame::Data { stream: u32::MAX, bytes: b"GET / HTTP/1.1\r\n".to_vec() },
            TunnelFrame::Window { stream: 1, bytes: 4096 },
            TunnelFrame::End { stream: 1 },
            TunnelFrame::close(1, "gone"),
        ];
        for f in all {
            assert_eq!(TunnelFrame::decode(&f.encode()).unwrap(), f);
        }
        assert_eq!(TunnelFrame::decode(&[3, 0, 0]).unwrap_err().stream, None);
        // A target that isn't one of these, a host, and a port that isn't one don't make an open.
        for payload in [
            &br#"{"target":"tcp","host":"10.0.0.1","port":22}"#[..],
            br#"{"target":"pool","port":22}"#,
            br#"{"target":"gateway","port":8790}"#,
            br#"{"target":{"port":65536}}"#,
            br#"{"target":{"port":3000,"host":"10.0.0.1"}}"#,
        ] {
            let mut open = vec![OPEN, 0, 0, 0, 9];
            open.extend_from_slice(payload);
            assert_eq!(TunnelFrame::decode(&open).unwrap_err().stream, Some(9));
        }
        let mut big = vec![DATA, 0, 0, 0, 2];
        big.resize(5 + tunnel_limits::DATA + 1, 0);
        assert_eq!(TunnelFrame::decode(&big).unwrap_err().stream, Some(2));
        assert_eq!(TunnelFrame::close(3, &"é".repeat(300)).encode().len(), 5 + 256);
    }
}

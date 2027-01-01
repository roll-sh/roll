//! What goes from node to node with a connection is written as it was, and what was written can be read (docs/databases/README.md,
//! "What a release may write").

use crate::engine::Settings;
use crate::resume::{Rest, Resume};
use budget::Who;
use bytes::{Bytes, BytesMut};
use kept_formats::{Kept, kept};
use mysql_proto::value::ParamType;
use std::time::Duration;

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

/// As a session's state is written ([`crate::mysql`]): what the process list shows with its length in front, and the session.
fn state(engines: &str) -> Vec<u8> {
    let session: serde_json::Value = serde_json::from_str(engines).unwrap();
    crate::mysql::state(&serde_json::from_value(session).unwrap()).unwrap()
}

#[test]
fn a_connection_that_moves() {
    let engines = kept(concat!(env!("CARGO_MANIFEST_DIR"), "/../mysql-engine"), "asleep");
    // (The version that is written: the second one is only read so far.)
    let state = state(String::from_utf8(engines.read(1)).unwrap().lines().nth(1).unwrap());
    of("session").same(1, &state);
    let new = Resume {
        id: 7, db: "my-1".into(), who: Some(Who::new("org", "my-1").with_percent(25)), user: "app".into(), peer: "[::1]:5000".parse().unwrap(),
        tls: Some(("TLSv1.3".into(), "TLS_AES_128_GCM_SHA256".into())), stamp: [7; 16], host: "10.%".into(), account: 1 << 40, most: 5, max_connections: 100, capabilities: 0x1234_5678, zstd_level: 3,
        session: Rest::New { charset: 255, schema: Some("shop".into()), attributes: vec![("_os".into(), "Linux".into())] }, command: Bytes::new(), seq: 3, frames: 1, plain: BytesMut::from(&b"xy"[..]), raw: BytesMut::new(),
    };
    let settings = Settings { wait_timeout: Duration::from_secs(28800), net_read_timeout: Duration::from_secs(30), net_write_timeout: Duration::from_secs(60), max_allowed_packet: 64 << 20, status: 2 };
    let types = vec![ParamType { kind: 8, unsigned: true }, ParamType { kind: 253, unsigned: false }];
    let session = Rest::Asleep { state, settings, statements: vec![(1, 2, types), (5, 0, vec![])], forgotten: vec![3, 4] };
    let asleep = Resume { who: None, tls: None, session, command: Bytes::from_static(b"\x03select 1"), raw: BytesMut::from(&b"z"[..]), ..new.clone() };
    // (The number is written out for scripts/kept-formats.mjs.)
    assert_eq!(crate::resume::VERSION, 5);
    of("resume-login").same(5, &new.encode());
    of("resume-asleep").same(5, &asleep.encode());
    for (name, resume) in [("resume-login", new), ("resume-asleep", asleep)] {
        for version in 5..=u32::from(crate::resume::VERSION) {
            assert_eq!(Resume::decode(&of(name).read(version)).unwrap(), resume, "{name}, version {version}");
        }
    }
}

/// What a login is known by on another node.
#[test]
fn a_password_that_was_checked() {
    of("stamp").same(1, &mysql_proto::auth::stamp(&[7; 32]));
}

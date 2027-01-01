//! What the log stores is written as it was, and what was written can be read (docs/databases/README.md, "What a release may write").
//! Every field is named here: a new one has to say what it is in a version of its own.

use crate::gc::{Book, LogBook, Side};
use crate::manifest::*;
use crate::ranges::Ranges;
use crate::segment::*;
use crate::{Lsn, State};
use bytes::Bytes;
use kept_formats::{Kept, kept};
use std::collections::{BTreeMap, BTreeSet};

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

const TENANT: &str = "mysql/my-1";

fn state(covered: Lsn) -> State {
    State { state: serde_json::json!({ "format": 1, "level0": [] }), covered, refs: vec![format!("dblog/t/{TENANT}/o/table-1-2-3"), "dblog/t/mysql/my-0/o/large-1-2-3".into()] }
}

fn span() -> Span {
    Span { offset: 11, packed: 22, raw: 33, start: 4, len: 5 }
}

fn piece(first: Lsn, place: Place) -> Piece {
    Piece { first, last: first + 1, ms: 1_798_000_000_000, bytes: 77, place, kept: None }
}

fn pieces() -> Vec<Piece> {
    vec![
        piece(8, Place::Index { key: format!("dblog/t/{TENANT}/h/1-2.index"), level: 1, weight: Weight(100, 200) }),
        piece(10, Place::Object { key: format!("dblog/t/{TENANT}/h/1-2.frames"), raw: 500, size: 300 }),
        piece(12, Place::Inline { data: "KLUv/QQAAQAA".into(), raw: 60 }),
        piece(14, Place::Segment { log: "node.0123456789abcdef".into(), seq: 7, at: span() }),
    ]
}

/// One that has everything there is.
fn manifest() -> Manifest {
    let base = |covered, state| Base { covered, ms: 1_797_000_000_000, state, number: 3, only: Weight(1000, 1200), named: None };
    Manifest {
        v: None,
        made: 1 << 63,
        wrote: 12345,
        past: vec![1, 2],
        created_ms: 1_796_000_000_000,
        epoch: 1_796_000_000_002,
        deleted_ms: Some(1_799_000_000_000),
        retention_ms: 86_400_000,
        parent: Some("mysql/my-0".into()),
        branched: true,
        run: Some(Run { log: "node.0123456789abcdef".into(), after: 6, epoch: 1_796_000_000_002 }),
        state: state(9),
        sizes: vec![(4096, 0), (8192, 4)],
        number: 5,
        state_ms: 1_797_500_000_000,
        keep: true,
        pieces: pieces(),
        bases: vec![base(5, Stored::Inline(Known { state: state(5), sizes: vec![(4096, 0), (100, 1)] })), base(7, Stored::Key(format!("dblog/t/{TENANT}/h/1-2.base")))],
        dropped: Vec::new(),
        stored: Default::default(),
        fresh: Default::default(),
    }
}

/// One of a database that sleeps and was never branched.
fn asleep() -> Manifest {
    Manifest {
        past: Vec::new(), deleted_ms: None, parent: None, branched: false, run: None, state: State { state: serde_json::Value::Null, covered: 0, refs: Vec::new() },
        sizes: Vec::new(), number: 0, keep: false, pieces: Vec::new(), bases: Vec::new(), ..manifest()
    }
}

#[test]
fn a_manifest() {
    of("manifest").same(1, &manifest().json().unwrap());
    of("manifest-asleep").same(1, &asleep().json().unwrap());
    for (name, m) in [("manifest", manifest()), ("manifest-asleep", asleep())] {
        for (_, raw) in of(name).all() {
            let read: Manifest = serde_json::from_slice(&raw).unwrap();
            assert_eq!(read.json().unwrap(), m.json().unwrap(), "{name}");
        }
    }
}

/// A list of pieces, and a state of the history: objects that a manifest names.
#[test]
fn what_a_manifest_leads_to() {
    of("pieces").same(1, &serde_json::to_vec(&pieces()).unwrap());
    of("base").same(1, &serde_json::to_vec(&Known { state: state(5), sizes: vec![(4096, 0), (100, 1)] }).unwrap());
    let (pieces, base) = (|raw: &[u8]| pack(raw).unwrap(), "dblog/t/mysql/my-1/h/1-2.base");
    for (_, raw) in of("pieces").all() {
        assert_eq!(keys_in("dblog/t/mysql/my-1/h/1-3.index", &pieces(&raw)).unwrap(), [format!("dblog/t/{TENANT}/h/1-2.index"), format!("dblog/t/{TENANT}/h/1-2.frames")]);
    }
    for (_, raw) in of("base").all() {
        assert_eq!(keys_in(base, &pieces(&raw)).unwrap(), state(5).refs);
    }
}

fn header() -> Header {
    let entry = |tenant: &str, first| Entry { tenant: tenant.into(), epoch: 1_796_000_000_002, first, last: first + 1, ms: 1_798_000_000_000, at: span() };
    Header {
        entries: vec![entry(TENANT, 14), entry("sqlite/sq-1", 1)],
        fences: vec![Fence { tenant: "sqlite/sq-2".into(), epoch: 3 }],
        notes: vec![
            Note { tenant: TENANT.into(), ms: 1_798_000_000_000, keys: vec!["dblog/t/mysql/my-1/o/table-1-2-3".into()], search: true },
            Note { tenant: "sqlite/sq-1".into(), ms: 1_798_000_000_001, keys: Vec::new(), search: false },
        ],
    }
}

/// What a segment's header says, an index of 256 segments, and how far one reaches.
#[test]
fn what_is_in_a_log() {
    let h = header();
    of("header").same(1, &serde_json::to_vec(&h).unwrap());
    let index = Index { v: None, entries: h.entries.iter().map(|e| (7, e.clone())).collect(), fences: h.fences.iter().map(|f| (8, f.clone())).collect(), notes: h.notes.clone() };
    of("index").same(1, &serde_json::to_vec(&index).unwrap());
    for (_, raw) in of("header").all() {
        assert_eq!(serde_json::from_slice::<Header>(&raw).unwrap(), h);
    }
    for (_, raw) in of("index").all() {
        let read: Index = serde_json::from_slice(&raw).unwrap();
        assert_eq!((read.entries, read.fences, read.notes), (index.entries.clone(), index.fences.clone(), index.notes.clone()));
    }
    assert_eq!(crate::Tuning::DEFAULT.block, 256, "every node has to look for an index at the same numbers");
}

fn batches() -> Vec<Batch> {
    let batch = |id: &str, first: Lsn, frames: &[(i64, &[u8])]| {
        let mut raw = Vec::new();
        frames.iter().for_each(|(ms, payload)| put_frame(&mut raw, *ms, payload.len(), &[payload]));
        Batch { id: id.into(), handle: 1, epoch: 9, first, last: first + frames.len() as u64 - 1, ms: frames.last().unwrap().0, raw: Bytes::from(raw) }
    };
    vec![batch(TENANT, 14, &[(1_798_000_000_000, b"a commit"), (1_798_000_000_001, b"")]), batch("sqlite/sq-1", 1, &[(1_798_000_000_002, &[0, 1, 255])])]
}

/// A whole segment. How zstd packs it may differ from release to release, so of what is written now the parts are compared.
#[test]
fn a_segment() {
    let mut raw = Vec::new();
    batches().iter().for_each(|b| raw.extend_from_slice(&b.raw));
    of("frames").same(1, &raw);
    let (now, _) = encode(&batches(), &header().notes).unwrap();
    of("segment").once(1, || now.to_vec());
    for data in of("segment").all().into_iter().map(|(_, d)| Bytes::from(d)).chain([now]) {
        assert_eq!(&data[..4], b"TLS1");
        let header_ends = 8 + u32::from_be_bytes(data[4..8].try_into().unwrap()) as u64;
        let h = decode_header(&data).unwrap().unwrap();
        assert_eq!(h.notes, header().notes);
        for (e, b) in h.entries.iter().zip(batches()) {
            assert_eq!((&*e.tenant, e.epoch, e.first, e.last, e.ms, e.at.offset), (&*b.id, b.epoch, b.first, b.last, b.ms, header_ends));
            let frames = frames(e.at.cut(&data[e.at.offset as usize..(e.at.offset + e.at.packed) as usize]).unwrap(), e.first, e.last).unwrap();
            assert_eq!(frames.len() as u64, b.last - b.first + 1);
        }
        assert_eq!(h.entries.len(), 2);
    }
}

/// Of a fence every owner has to understand whom it is for, however old its release is: else it gives up the whole log. So there is no
/// other version of one, ever: `TLS1`, the header's length, and in it `fences` with these two fields.
#[test]
fn a_fence_stays_as_it_is() {
    let fences = vec![Fence { tenant: TENANT.into(), epoch: 10 }, Fence { tenant: "sqlite/sq-1".into(), epoch: 2 }];
    let now = encode_fence(fences.clone()).unwrap();
    let len = u32::from_be_bytes(now[4..8].try_into().unwrap()) as usize;
    assert_eq!((&now[..4], now.len()), (&b"TLS1"[..], 8 + len));
    of("fence").same(1, &unpack(&now[8..], MAX_JSON).unwrap());
    of("fence-whole").once(1, || now.to_vec());
    assert_eq!((of("fence").all().len(), of("fence-whole").all().len()), (1, 1));
    let read = decode_header(&of("fence-whole").read(1)).unwrap().unwrap();
    assert_eq!(read, Header { entries: Vec::new(), fences, notes: Vec::new() });
}

#[test]
fn the_collections_book() {
    let ranges = |a, b| {
        let mut r = Ranges::default();
        r.add(a, b);
        r.add(b + 5, b + 6);
        r
    };
    let side = |n| Side { read: ranges(n, n + 3), unneeded: BTreeMap::from([(1_798_000_000_000, ranges(n, n))]), settled: BTreeMap::from([(1_797_000_000_000, ranges(n + 1, n + 1))]) };
    let book = Book {
        v: None,
        logs: BTreeMap::from([("node.0123456789abcdef".into(), LogBook { segments: side(1), indexes: side(100), gone: ranges(200, 201), fences: BTreeMap::from([(9, 1_798_000_000_000)]) })]),
        dropped: BTreeMap::from([(TENANT.into(), BTreeMap::from([("o/table-1-2-3".into(), 1_798_000_000_000)]))]),
        look: BTreeMap::from([("sqlite/sq-1".into(), (1_798_000_000_000, true))]),
        doomed: BTreeSet::from(["dblog/t/mysql/my-1/o/table-1-2-4".into()]),
        told: BTreeSet::from([TENANT.into()]),
        shorter: BTreeSet::from(["sqlite/sq-2".into()]),
    };
    of("book").same(1, &serde_json::to_vec(&book).unwrap());
    for (_, raw) in of("book").all() {
        assert!(serde_json::from_slice::<Book>(&raw).unwrap() == book);
    }
}

/// Where things are: whoever looks elsewhere finds nothing there, and takes that for the truth.
#[test]
fn names_of_objects() {
    let keys = [segment_key("node.0123456789abcdef", 7), index_key("node.0123456789abcdef", 256), manifest_key(TENANT), child_key("mysql/my-0", TENANT), crate::gc::BOOK.into()];
    of("names").same(1, keys.join("\n").as_bytes());
    assert_eq!((seq_of(&keys[0]), seq_of(&keys[1])), (Some(7), Some(256)));
    let own = own_key(TENANT, "base");
    assert!(own.starts_with("dblog/t/mysql/my-1/h/") && lists(&own) && lists("dblog/t/mysql/my-1/h/1-2.index") && !lists("dblog/t/mysql/my-1/h/1-2.frames"));
    assert_eq!((made_ms("dblog/t/mysql/my-1/h/1a-0000000000000002.frames"), made_ms("dblog/t/mysql/my-1/o/large-row-1a-00000002-3")), (Some(26), Some(26)));
}

//! What a database is stored as is written as it was, and what was written can be read (docs/databases/README.md, "What a release may
//! write"). Every field is named here: a new one has to say what it is in a version of its own.

use crate::cache::Cache;
use crate::codec::*;
use crate::db::counter_key;
use crate::merge::Dropped;
use crate::table::*;
use crate::tree::{Commit, Levels, Manifest};
use crate::{Store, StoreOptions};
use bytes::Bytes;
use kept_formats::{Kept, kept};
use object_store::memory::InMemory;
use std::collections::BTreeMap;
use std::sync::Arc;

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

fn cache() -> Arc<Cache> {
    Cache::new(pg_storage::Objects::over(Arc::new(InMemory::new()), "test"), 1 << 20, None, None).unwrap()
}

fn large() -> Large {
    Large { local: None, object: "dblog/t/mysql/my-1/o/large-1-2-3".into(), offset: 300, stored: 70_000, raw: 200_000 }
}

/// One table that has everything there is, and one that has nothing it needn't have.
fn tables() -> [TableRef; 2] {
    let full = TableRef {
        object: "dblog/t/mysql/my-1/o/table-1-2-3".into(), size: 5000, index_at: 4000, index_raw: 900, rows: 12, first: "a\0".into(), last: vec![1, 255].into(),
        versions: (3, 9), version: Some(9), dropped: 2, large: BTreeMap::from([("dblog/t/mysql/my-1/o/large-1-2-3".into(), LargeUse { used: 10, size: 20 })]),
        inline: vec![7, 8, 9].into(), index: vec![1, 2].into(),
    };
    let least = TableRef { object: String::new(), version: None, dropped: 0, large: BTreeMap::new(), inline: Bytes::new(), index: Bytes::new(), ..full.clone() };
    [full, least]
}

fn dropped() -> Vec<Dropped> {
    vec![Dropped { from: vec![16, 0].into(), to: vec![16, 1].into(), version: 8 }]
}

#[test]
fn the_state() {
    let [full, least] = tables();
    let m = Manifest { format: 1, level0: vec![vec![full.clone()], vec![least.clone()]], levels: vec![vec![least.clone(), full.clone()]], drops: dropped() };
    of("state").same(1, &serde_json::to_vec(&m).unwrap());
    let empty = Levels { covered: 5, ..Default::default() }.state().unwrap();
    of("state-empty").same(1, &serde_json::to_vec(&empty.state).unwrap());
    let metas = |l: &Levels| l.tables().map(|t| t.meta.clone()).collect::<Vec<_>>();
    for (_, raw) in of("state").all() {
        let l = Levels::load(&serde_json::from_slice(&raw).unwrap(), 9, &cache()).unwrap();
        assert_eq!((metas(&l), l.level0.len(), l.deep.len(), &l.drops), (vec![full.clone(), least.clone(), least.clone(), full.clone()], 2, 1, &dropped()));
        // (Written again it says the same, but for the order of a JSON object's fields.)
        let again = l.state().unwrap();
        let again = Levels::load(&again.state, 9, &cache()).unwrap();
        assert_eq!(metas(&again).len(), 4);
    }
    for (_, raw) in of("state-empty").all() {
        assert_eq!(Levels::load(&serde_json::from_slice(&raw).unwrap(), 5, &cache()).unwrap().tables().count(), 0);
    }
}

/// Which objects a state needs: garbage collection goes by that, and an object that isn't named there is deleted.
#[test]
fn what_a_state_needs() {
    let [full, _] = tables();
    let stored = TableRef { inline: Bytes::new(), ..full.clone() };
    let other = TableRef { object: "dblog/t/mysql/my-1/o/table-4-5-6".into(), large: BTreeMap::new(), ..stored.clone() };
    // (One that is in the state itself has no object, but its large values have.)
    let inline = TableRef { object: String::new(), large: BTreeMap::from([("dblog/t/mysql/my-1/o/large-4-5-6".into(), LargeUse { used: 1, size: 2 })]), ..full };
    let m = Manifest { format: 1, level0: vec![vec![stored.clone()], vec![inline]], levels: vec![vec![stored, other]], drops: Vec::new() };
    let refs = Levels::load(&serde_json::to_value(&m).unwrap(), 9, &cache()).unwrap().state().unwrap().refs;
    assert_eq!(refs, ["large-1-2-3", "large-4-5-6", "table-1-2-3", "table-4-5-6"].map(|o| format!("dblog/t/mysql/my-1/o/{o}")));
}

/// A commit, as the log has it: behind its rows, dropped ranges and tables come the counters that it changed.
#[test]
fn a_commit() {
    let rows = || vec![(Bytes::from("a"), Value::Put("one".into())), ("b".into(), Value::Large(large())), ("c".into(), Value::Delete), ("d".into(), Value::Put(vec![5; 300].into()))];
    let drops = vec![(Bytes::from("e"), Bytes::from("f"))];
    let c = Commit { rows: rows(), drops: drops.clone(), tables: tables().to_vec() };
    let counter = (Bytes::from(counter_key(7)), Value::Put(9u64.to_be_bytes().to_vec().into()));
    let mut last = vec![counter.1.kind()];
    put_bytes(&mut last, &counter.0);
    put_bytes(&mut last, &counter.1.payload());
    of("commit").same(1, &[c.pieces().unwrap().concat(), last].concat());
    for (_, raw) in of("commit").all() {
        let read = Commit::decode(&raw.into()).unwrap();
        assert_eq!((read.rows, read.drops, read.tables), ([rows(), vec![counter.clone()]].concat(), drops.clone(), tables().to_vec()));
    }
}

const ROWS: u32 = 700;

fn row(n: u32) -> (Vec<u8>, Vec<(u64, Value)>) {
    let key = [&[16, 0, 0, 0, 1][..], &n.to_be_bytes()].concat();
    // Some with an older version, some deleted, one large. (What doesn't repeat isn't packed: those are the bytes as they are.)
    let text = |salt: u32| Value::Put((0..n % 40).map(|i| (n.wrapping_mul(2_654_435_761).wrapping_add(i * salt) >> 13) as u8).collect::<Vec<_>>().into());
    (key, match n {
        5 => vec![(9, Value::Large(large()))],
        n if n % 7 == 0 => vec![(9, Value::Delete), (4, text(3))],
        n if n % 5 == 0 => vec![(8, text(5)), (3, text(7))],
        _ => vec![(3, text(11))],
    })
}

/// A table's parts. How zstd packs them may differ from release to release, so of what is written now the parts are compared unpacked;
/// and a whole one is read.
#[tokio::test]
async fn a_table() {
    let mut w = TableWriter::new(2048, 0);
    for (key, versions) in (0..ROWS).map(row) {
        versions.iter().for_each(|(v, value)| w.add(&key, *v, value).unwrap());
    }
    let (bytes, meta) = w.finish().unwrap();
    let index = unseal(&bytes.slice(meta.index_at as usize..), meta.index_raw as usize).unwrap();
    let blocks = Index::decode(&index).unwrap();
    // (The index says how long the packed parts are: those differ too.)
    let shape: String = blocks.blocks.iter().enumerate().map(|(i, b)| format!("{} {} {:?}\n", b.raw, b.rows, blocks.last_key(i))).collect();
    of("table-blocks").same(1, shape.as_bytes());
    let first = &blocks.blocks[0];
    of("table-block").same(1, &unseal(&bytes.slice(..first.stored as usize), first.raw as usize).unwrap());
    let filter = &blocks.filters[0];
    of("table-filter").same(1, &unseal(&bytes.slice(filter.at as usize..filter.at as usize + filter.stored as usize), filter.raw as usize).unwrap());
    // With lengths that are the same everywhere.
    let span = |at, stored, raw, rows, key_end| Span { at, stored, raw, rows, key_end };
    let small = Index { keys: b"abcd".to_vec(), blocks: vec![span(0, 300, 2000, 12, 1), span(300, 200, 1000, 5, 4)], filters: vec![span(500, 90, 80, 0, 0)] };
    of("table-index").same(1, &small.encode());
    for (_, raw) in of("table-index").all() {
        assert_eq!(Index::decode(&raw.into()).unwrap(), small);
    }

    of("table").once(1, || bytes.to_vec());
    of("table-meta").once(1, || serde_json::to_vec(&meta).unwrap());
    let metas = of("table-meta").all();
    for ((version, bytes), (_, meta)) in of("table").all().into_iter().zip(metas) {
        let meta: TableRef = serde_json::from_slice(&meta).unwrap();
        assert_eq!((meta.rows, meta.versions, meta.large.len()), (blocks.blocks.iter().map(|b| u64::from(b.rows)).sum::<u64>(), (3, 9), 1), "version {version}");
        let all: Vec<_> = (0..ROWS).map(row).flat_map(|(k, v)| v.into_iter().map(move |(v, value)| (k.clone(), v, value))).collect();
        // The index is beside the table's description while there is room, and always in the table itself.
        assert!(!meta.index.is_empty());
        let mut index = None;
        for beside in [meta.index.clone(), Bytes::new()] {
            let t = Table::new(&cache(), TableRef { inline: bytes.clone().into(), index: beside, ..meta.clone() }, None);
            let its = t.index().await.unwrap();
            let mut read = Vec::new();
            for i in 0..its.blocks.len() {
                let b = t.block(&its, i).await.unwrap();
                read.extend((0..b.len()).map(|e| (b.key(e).to_vec(), b.entries[e].version, b.value(e).unwrap())));
            }
            assert!(read == all, "version {version}");
            index = Some(its);
        }
        let index = index.unwrap();
        // A filter that says no to a key that is there hides its row, and nobody hears of it.
        let f = &index.filters[0];
        let f = Filter { words: unseal(&Bytes::from(bytes).slice(f.at as usize..f.at as usize + f.stored as usize), f.raw as usize).unwrap() };
        assert!((0..ROWS).map(row).filter(|(k, _)| index.block_of(k).is_some_and(|b| b < 64)).all(|(k, _)| f.may_have(&k)), "version {version}");
    }
}

/// A packed piece, read whole and as it comes in: a large one is never in memory twice.
fn unpacked(stored: Vec<u8>, raw: usize) -> Bytes {
    let mut parts = Unpack::new(stored.len(), raw).unwrap();
    // (The last part begins within the checksum.)
    let (a, b) = (stored.len() / 3, stored.len() - 2);
    [&stored[..a], &stored[a..b], &stored[b..]].iter().for_each(|p| parts.add(p).unwrap());
    let whole = unseal(&stored.into(), raw).unwrap();
    assert!(parts.finish().unwrap() == whole);
    whole
}

/// A large value of a large transaction is packed on its way to a file, and those bytes go into its object as they are.
#[tokio::test]
async fn a_large_value() {
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::over(Arc::new(InMemory::new()), "test");
    let log = tenant_log::Log::start("one", objects, tenant_log::LogConfig::default()).await.unwrap();
    let store = Store::new(log, StoreOptions { spill_dir: Some(dir.path().into()), ..StoreOptions::default() }).unwrap();
    let parts = [Bytes::from("one part, ".repeat(30_000)), Bytes::from("and another ".repeat(30_000))];
    let raw = parts.concat();
    let value = crate::writes::spill_value(store, Pieces(parts.to_vec())).await.unwrap();
    let Value::Large(at) = &value else { panic!("a large value") };
    let file = std::fs::read_dir(dir.path()).unwrap().map(|f| f.unwrap().path()).find(|p| p.is_file()).unwrap();
    let stored = std::fs::read(file).unwrap()[at.offset as usize..][..at.stored as usize].to_vec();
    assert!(stored.len() < 2000 && unpacked(stored.clone(), raw.len()) == raw);
    of("large-value").once(1, || stored);
    for (version, stored) in of("large-value").all() {
        assert!(unpacked(stored, raw.len()) == raw, "version {version}");
    }
}

/// How a piece is sealed: as it is if packing doesn't make it smaller, and its checksum behind it.
#[test]
fn a_sealed_piece() {
    let (plain, packs) = (&b"not worth packing"[..], vec![b'x'; 1000]);
    of("sealed-plain").same(1, &seal(plain).unwrap());
    of("sealed-packed").once(1, || seal(&packs).unwrap());
    of("sealed-plain").all().into_iter().for_each(|(_, b)| assert_eq!(unseal(&b.into(), plain.len()).unwrap(), plain));
    of("sealed-packed").all().into_iter().for_each(|(_, b)| assert_eq!(unpacked(b, 1000), packs));
}

/// An AUTO_INCREMENT counter's key. Its value has eight bytes, the highest first.
#[test]
fn a_counter() {
    of("counter-key").same(1, &counter_key(0x0102_0304));
}

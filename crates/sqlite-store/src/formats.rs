//! What a database is stored as is written as it was, and what was written can be read (docs/databases/README.md, "What a release may
//! write"). Every field is named here: a new one has to say what it is in a version of its own.

use crate::PAGE;
use crate::frame::{self, Change, Encoder, Frame, Spilled};
use crate::layer::{Builder, Index, Meta, Section, unpack};
use crate::stack::State;
use bytes::Bytes;
use kept_formats::{Kept, kept};

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

/// A layer with everything there is, and one that has nothing it needn't have.
fn metas() -> Vec<Meta> {
    let full = Meta {
        key: "dblog/t/sqlite/sq-1/o/layer-1-2-3".into(), size: 5000, inner: 4000, index: 4800, pages: 12, lo: 1, hi: 40, to: 9, ceil: 40, floor: 30,
        data: Some("AAEC/w==".into()),
    };
    let least = Meta { to: 0, ceil: u32::MAX, floor: u32::MAX, data: None, ..full.clone() };
    vec![full, least]
}

fn text(metas: &[Meta]) -> String {
    format!("{metas:?}")
}

#[test]
fn the_state() {
    let full = State { v: 1, base: 7, count: 40, runs: metas(), parts: metas(), warm: vec![(0, 1, 2, 3)] };
    of("state").same(1, &serde_json::to_vec(&full).unwrap());
    let new = State { v: crate::stack::FORMAT, ..Default::default() };
    of("state-new").same(1, &serde_json::to_vec(&new).unwrap());
    for (name, wrote) in [("state", full), ("state-new", new)] {
        for (_, raw) in of(name).all() {
            let s = State::read(&serde_json::from_slice(&raw).unwrap()).unwrap();
            assert_eq!((s.base, s.count, text(&s.runs), text(&s.parts), s.warm), (wrote.base, wrote.count, text(&wrote.runs), text(&wrote.parts), wrote.warm.clone()), "{name}");
        }
    }
}

fn image(page: u32) -> Bytes {
    let mut b: Vec<u8> = (0..PAGE as u32).map(|i| (i.wrapping_add(page).wrapping_mul(2_654_435_761) >> 20) as u8 & 3).collect();
    // Some are a b-tree's inner pages.
    b[if page == 1 { 100 } else { 0 }] = if page.is_multiple_of(10) { 5 } else { 13 };
    b.into()
}

/// Commits, as the log has them: pages, whole or as what changed in them, and one that names layers of its own.
#[test]
fn a_commit() {
    let (old, mut new) = (image(3), image(3).to_vec());
    new[7] = 200;
    new[4000..4010].fill(201);
    let mut e = Encoder::new(300);
    e.page(3, Some(&old), &new);
    e.page(290, None, &image(290));
    of("commit-pages").same(1, &e.finish());
    for (_, raw) in of("commit-pages").all() {
        let Frame::Pages { count: 300, pages } = frame::decode(&raw.into()).unwrap() else { panic!("pages") };
        let [(3, Change::Delta(d)), (290, Change::Full(whole))] = &pages[..] else { panic!("{pages:?}") };
        let mut b = old.to_vec();
        frame::apply(&mut b, d).unwrap();
        assert!(b == new && *whole == image(290));
    }
    of("commit-layers").same(1, &frame::encode_layers(&Spilled { count: 40, layers: metas() }));
    for (_, raw) in of("commit-layers").all() {
        let Frame::Layers(s) = frame::decode(&raw.into()).unwrap() else { panic!("layers") };
        assert_eq!((s.count, text(&s.layers)), (40, text(&metas())));
    }
}

/// A layer. How zstd packs it may differ from release to release, so of what is written now the index is compared unpacked, without the
/// packed blocks' lengths; and a whole one is read.
#[test]
fn a_layer() {
    let pages = || (1..=20).chain([30, 31, 45]);
    let mut b = Builder::new();
    pages().for_each(|p| b.add(p, &image(p)));
    let built = b.finish();
    let object = &built.rest.bytes;
    let shape: String = (0..built.index.blocks()).map(|b| format!("{:?}\n", built.index.pages_of(b).collect::<Vec<_>>())).collect();
    of("layer-blocks").same(1, shape.as_bytes());
    // With lengths that are the same everywhere.
    let leaf = Section { runs: vec![(2, 0), (30, 19), (400, 21)], pages: 22, ends: vec![9000, 12_000], start: 0 };
    let inner = Section { runs: vec![(1, 0), (21, 1)], pages: 2, ends: vec![12_300], start: 12_000 };
    let small = Index { leaf, inner };
    let packed = small.encode();
    let (len, body) = packed[..packed.len() - 4].split_at(4);
    of("layer-index").same(1, &zstd::bulk::decompress(body, u32::from_le_bytes(len.try_into().unwrap()) as usize).unwrap());

    of("layer").once(1, || object.clone());
    of("layer-meta").once(1, || serde_json::to_vec(&built.meta).unwrap());
    let metas = of("layer-meta").all();
    for ((version, object), (_, meta)) in of("layer").all().into_iter().zip(metas) {
        let meta: Meta = serde_json::from_slice(&meta).unwrap();
        let index = Index::decode(&object[meta.index as usize..], &meta).unwrap();
        for p in 1..=50 {
            let found = index.find(p);
            assert_eq!(found.is_some(), pages().any(|x| x == p), "page {p} of version {version}");
            let Some((block, slot)) = found else { continue };
            let e = index.extent(block);
            let raw = unpack(&object[e.start as usize..e.end as usize], index.pages_of(block).count(), &meta).unwrap();
            assert!(raw[slot * PAGE..][..PAGE] == image(p)[..], "page {p} of version {version}");
        }
    }
}

/// A newer release's state or commit is refused, whatever is in it, and isn't called damage.
#[test]
fn what_a_newer_release_wrote_is_refused() {
    let newer = |e: crate::Error| {
        let crate::Error::Storage(e) = e else { panic!("{e}") };
        assert!(tenant_log::is_newer(&e) && !tenant_log::is_damage(&e), "{e:#}");
    };
    for state in [serde_json::json!({ "v": 2 }), serde_json::json!({ "v": 1u64 << 40, "layers": "elsewhere" })] {
        newer(State::read(&state).map(|_| ()).unwrap_err());
    }
    newer(frame::decode(&Bytes::from_static(&[3, 0, 1])).map(|_| ()).unwrap_err());
    // Damage is still that.
    let zero = State { v: 0, ..Default::default() };
    for state in [serde_json::json!({ "v": 1, "base": "x" }), serde_json::json!({}), serde_json::to_value(&zero).unwrap()] {
        assert!(matches!(State::read(&state), Err(crate::Error::Corrupt(_))), "{state}");
    }
    assert!(matches!(frame::decode(&Bytes::from_static(&[0, 0, 1])), Err(crate::Error::Corrupt(_))));
}

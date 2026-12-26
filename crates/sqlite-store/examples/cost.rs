//! What roll sqlite's store costs: a first read of a sleeping database, small commits, and the
//! storage kept. Object storage is a model in memory (25 ms to the first byte, 90 MB/s a
//! connection) and time is virtual, so the round trips are exact; our own time isn't in them.
//!
//! `cargo run --release -p sqlite-store --example cost [wake|commit|store]` (all: about a minute)

#[path = "../tests/common/mod.rs"]
mod common;

use bytes::Bytes;
use common::{S3, node};
use sqlite_store::{At, Db, PAGE, Snapshot, StoreConfig};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const DAY: Duration = Duration::from_secs(86_400);
const TRIP: Duration = Duration::from_millis(25);
const WAIT: Duration = Duration::from_secs(3600);

/// Dollars for so many requests to S3 Standard in us-east-1.
fn dollars(gets: u64, puts: u64) -> f64 {
    gets as f64 * 0.0004 / 1000.0 + puts as f64 * 0.005 / 1000.0
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// A table as SQLite writes one in rowid order, made without SQLite: `leaves` leaf pages of ten
/// rows of about 400 bytes, which compress to a third, each inner page after its children.
struct Table {
    leaves: u32,
}

const ROWS: u64 = 10;
const FAN_OUT: u32 = 300;

impl Table {
    /// Its pages in order: `(number, image)`, and the root's number last.
    fn write(&self, mut page: impl FnMut(u32, Vec<u8>)) -> u32 {
        let mut next = 2;
        let mut levels: Vec<Vec<(u32, u64)>> = vec![Vec::new()];
        for leaf in 0..self.leaves {
            page(next, leaf_page(u64::from(leaf)));
            levels[0].push((next, (u64::from(leaf) + 1) * ROWS));
            next += 1;
            for l in 0.. {
                if levels[l].len() < FAN_OUT as usize {
                    break;
                }
                let children = std::mem::take(&mut levels[l]);
                page(next, inner_page(&children));
                if levels.len() == l + 1 {
                    levels.push(Vec::new());
                }
                levels[l + 1].push((next, children.last().unwrap().1));
                next += 1;
            }
        }
        for l in 0.. {
            let children = std::mem::take(&mut levels[l]);
            if l + 1 == levels.len() && children.len() == 1 {
                return children[0].0;
            }
            if !children.is_empty() {
                page(next, inner_page(&children));
                if levels.len() == l + 1 {
                    levels.push(Vec::new());
                }
                levels[l + 1].push((next, children.last().unwrap().1));
                next += 1;
            }
        }
        unreachable!()
    }
}

fn leaf_page(leaf: u64) -> Vec<u8> {
    const WORDS: &[u8] = b"the quick brown fox jumps over a lazy dog and then some more of them came along to see it ";
    let mut p = vec![0; PAGE];
    p[0] = 13;
    p[3..5].copy_from_slice(&(ROWS as u16).to_be_bytes());
    let mut x = leaf.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    for (i, b) in p[40..].chunks_mut(8).enumerate() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if i % 4 == 0 {
            b.copy_from_slice(&x.to_le_bytes()[..b.len()]);
        } else {
            let at = (x as usize >> 8) % (WORDS.len() - 8);
            b.copy_from_slice(&WORDS[at..at + b.len()]);
        }
    }
    p[8..16].copy_from_slice(&leaf.to_be_bytes());
    p
}

fn inner_page(children: &[(u32, u64)]) -> Vec<u8> {
    let mut p = vec![0; PAGE];
    p[0] = 5;
    let (last, cells) = children.split_last().unwrap();
    p[3..5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    p[8..12].copy_from_slice(&last.0.to_be_bytes());
    let mut at = PAGE;
    for (i, (child, key)) in cells.iter().enumerate() {
        // The child, then the last key under it as SQLite's varint.
        let mut varint = vec![(key & 0x7f) as u8];
        let mut k = key >> 7;
        while k > 0 {
            varint.insert(0, (k & 0x7f) as u8 | 0x80);
            k >>= 7;
        }
        at -= 4 + varint.len();
        p[at..at + 4].copy_from_slice(&child.to_be_bytes());
        p[at + 4..at + 4 + varint.len()].copy_from_slice(&varint);
        p[12 + 2 * i..14 + 2 * i].copy_from_slice(&(at as u16).to_be_bytes());
    }
    p
}

/// What SQLite reads for `SELECT … WHERE rowid = key`: page 1, then from the root to the leaf.
async fn point_read(snap: &Snapshot, root: u32, key: u64) -> u32 {
    snap.read(&[1]).await.unwrap();
    let (mut page, mut depth) = (root, 1);
    loop {
        let image = snap.read(&[page]).await.unwrap().remove(0);
        if image[0] == 13 {
            assert_eq!(image[8..16], ((key - 1) / ROWS).to_be_bytes());
            return depth;
        }
        let cells = u16::from_be_bytes([image[3], image[4]]) as usize;
        let cell = (0..cells).map(|i| u16::from_be_bytes([image[12 + 2 * i], image[13 + 2 * i]]) as usize).find(|c| {
            let mut k = 0u64;
            for b in &image[c + 4..] {
                k = k << 7 | u64::from(b & 0x7f);
                if *b < 0x80 {
                    break;
                }
            }
            key <= k
        });
        page = cell.map_or_else(|| be32(&image, 8), |c| be32(&image, c));
        depth += 1;
    }
}

async fn import(db: &Db, leaves: u32) -> u32 {
    let mut w = db.write(None, WAIT).await.unwrap();
    // Made on a thread of its own, a few at a time. Not one of tokio's: virtual time waits for those.
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let made = std::thread::spawn(move || {
        let mut some = Vec::new();
        let root = Table { leaves }.write(|n, image| {
            some.push((n, Bytes::from(image)));
            if some.len() == 512 {
                tx.blocking_send(std::mem::take(&mut some)).unwrap();
            }
        });
        tx.blocking_send(some).unwrap();
        root
    });
    let mut count = 1;
    let mut first = vec![0; PAGE];
    first[100] = 13;
    w.put(vec![(1, first.into())]).await.unwrap();
    while let Some(pages) = rx.recv().await {
        count += pages.len() as u32;
        w.put(pages).await.unwrap();
    }
    let v = w.commit(vec![], count).await.unwrap().version;
    db.durable(v).await.unwrap();
    made.join().unwrap()
}

/// The first point read of databases that sleep.
async fn wake() {
    println!("\nThe first point read of a sleeping database (model of S3: 25 ms and 90 MB/s a request)");
    println!("| database | stored | first ever: round trips | ms | requests | KB read | our own time, ms | the next wake-up, another row: ms | requests |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for (name, leaves) in [("40 KB", 9), ("1 MB", 250), ("100 MB", 25_000), ("1 GB", 260_000), ("5 GB", 1_300_000)] {
        let s3 = S3::new(TRIP);
        let store = node(&s3, name, StoreConfig::default()).await;
        store.create("sqlite/a", DAY).await.unwrap();
        let db = store.open("sqlite/a").await.unwrap();
        let root = import(&db, leaves).await;
        db.settled().await;
        db.close().await.unwrap();
        drop((db, store));
        let keys = u64::from(leaves) * ROWS;
        let mut row = format!("| {name} | {:.1} MB ", s3.stored("dblog/t/").await as f64 / 1e6);
        for (n, key) in [keys / 3 + 1, keys / 7 * 5 + 1].into_iter().enumerate() {
            let store = node(&s3, name, StoreConfig::default()).await;
            s3.take();
            // Waiting takes no real time here: what does is ours.
            let (start, ours) = (tokio::time::Instant::now(), std::time::Instant::now());
            let db = store.open("sqlite/a").await.unwrap();
            point_read(&db.snapshot().unwrap(), root, key).await;
            let ours = ours.elapsed().as_secs_f64() * 1e3;
            let ms = start.elapsed().as_secs_f64() * 1e3;
            let [gets, got, puts, _] = s3.take();
            row += &match n {
                0 => format!("| {} | {ms:.0} | {gets} GET, {puts} PUT | {} | {ours:.1} ", (ms / 25.0) as u32, got / 1000),
                _ => format!("| {ms:.0} | {gets} GET, {puts} PUT |"),
            };
            db.close().await.unwrap();
        }
        println!("{row}");
    }
}

fn pages_of(file: &std::path::Path) -> Vec<Bytes> {
    let b = Bytes::from(std::fs::read(file).unwrap());
    (0..b.len() / PAGE).map(|i| b.slice(i * PAGE..(i + 1) * PAGE)).collect()
}

/// The pages real SQLite changes in small transactions, stored here and as others do it.
async fn commits() {
    println!("\nWhat a small commit uploads (real SQLite 100,000 rows with an index, 400 commits of each kind)");
    println!("| commit | pages changed | whole pages | LZ4 pages (as LiteFS) | our frame | in the log, compressed |");
    println!("| --- | --- | --- | --- | --- | --- |");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.db");
    let sql = rusqlite::Connection::open(&file).unwrap();
    sql.execute_batch(
        "PRAGMA page_size = 4096; PRAGMA synchronous = OFF;
         CREATE TABLE notes (id INTEGER PRIMARY KEY, owner INTEGER, body TEXT, seen INTEGER);
         CREATE INDEX notes_owner ON notes (owner);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000)
         INSERT INTO notes SELECT i, (i * 7919) % 5000, 'note ' || i || ' ' || hex(randomblob(60)), 0 FROM n;",
    )
    .unwrap();
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, "commits", StoreConfig::default()).await;
    store.create("sqlite/a", DAY).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    let mut now = pages_of(&file);
    let mut w = db.write(None, WAIT).await.unwrap();
    w.put(now.iter().enumerate().map(|(i, p)| (i as u32 + 1, p.clone())).collect()).await.unwrap();
    let v = w.commit(vec![], now.len() as u32).await.unwrap().version;
    db.durable(v).await.unwrap();
    for (name, statement) in [
        ("update one row's counter", "UPDATE notes SET seen = seen + 1 WHERE id = (?1 * 7907) % 100000 + 1"),
        ("insert a row (table and index)", "INSERT INTO notes (owner, body, seen) VALUES ((?1 * 7907) % 5000, 'new ' || hex(randomblob(60)), 0)"),
        ("delete a row", "DELETE FROM notes WHERE id = (?1 * 7907) % 100000 + 1"),
        ("change a row's text", "UPDATE notes SET body = hex(randomblob(60)) WHERE id = (?1 * 104729) % 100000 + 1"),
    ] {
        let (mut pages, mut lz4, mut ours) = (0, 0, 0);
        let logged = s3.logged.load(Relaxed);
        const N: usize = 400;
        // SQLite's own file is compared after each commit: it's read in 4 KiB pages from memory.
        for i in 0..N {
            sql.execute(statement, [i as i64 + 1]).unwrap();
            let next = pages_of(&file);
            let changed: Vec<u32> = (0..next.len()).filter(|p| now.get(*p) != Some(&next[*p])).map(|p| p as u32 + 1).collect();
            let w = db.write(None, WAIT).await.unwrap();
            // SQLite has read what it changes.
            let known: Vec<u32> = changed.iter().copied().filter(|p| *p <= now.len() as u32).collect();
            w.read(&known).await.unwrap();
            let new: Vec<_> = changed.iter().map(|p| (*p, next[*p as usize - 1].clone())).collect();
            pages += new.len();
            lz4 += new.iter().map(|(_, p)| lz4_flex::compress(p).len()).sum::<usize>();
            let c = w.commit(new, next.len() as u32).await.unwrap();
            ours += c.bytes;
            db.durable(c.version).await.unwrap();
            now = next;
        }
        println!(
            "| {name} | {:.1} | {} | {} | {} | {} |",
            pages as f64 / N as f64,
            pages * PAGE / N,
            lz4 / N,
            ours / N,
            (s3.logged.load(Relaxed) - logged) as usize / N
        );
    }
    let snap = db.snapshot().unwrap();
    let all: Vec<u32> = (1..=snap.pages()).collect();
    assert!(snap.read(&all).await.unwrap() == now, "the same file");
}

/// Many updates of one database: what is stored after them, and what the requests cost.
async fn storage() {
    println!("\nA 40 MB database under 60,000 commits of two pages each");
    println!("| history kept | stored before | stored after | requests for layers and manifests per 1,000 commits | $ per million commits | $ with an upload of the log for every 100 |");
    println!("| --- | --- | --- | --- | --- | --- |");
    for (name, retention) in [("none", Duration::ZERO), ("a day", DAY)] {
        let s3 = S3::new(Duration::ZERO);
        let store = node(&s3, name, StoreConfig::default()).await;
        store.create("sqlite/a", retention).await.unwrap();
        let db = store.open("sqlite/a").await.unwrap();
        import(&db, 10_000).await;
        db.settled().await;
        db.close().await.unwrap();
        for _ in 0..3 {
            store.log().collect_garbage().await.unwrap();
        }
        let one = s3.stored("dblog/").await as f64;
        let db = store.open("sqlite/a").await.unwrap();
        s3.take();
        s3.segments.store(0, Relaxed);
        const N: u64 = 60_000;
        let mut images: HashMap<u32, Vec<u8>> = HashMap::new();
        let count = db.snapshot().unwrap().pages();
        for i in 0..N {
            let w = db.write(None, WAIT).await.unwrap();
            // Four fifths of the writes go to a fifth of the pages.
            let r = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20;
            let p = (r % u64::from(if i % 5 < 4 { count / 5 } else { count })) as u32 + 1;
            let mut pages = Vec::new();
            for p in [1, p.max(2)] {
                let old = w.read(&[p]).await.unwrap().remove(0);
                let image = images.entry(p).or_insert_with(|| old.to_vec());
                let at = 200 + (r as usize >> 5) % 3000;
                image[at..at + 40].copy_from_slice(&[i as u8; 40]);
                pages.push((p, Bytes::copy_from_slice(image)));
            }
            let c = w.commit(pages, count).await.unwrap();
            // A hundred commits share an upload, as they do when the node is busy.
            if i % 100 == 99 {
                db.durable(c.version).await.unwrap();
            }
        }
        db.close().await.unwrap();
        let [gets, _, puts, _] = s3.take();
        // How many uploads commits share is the log's matter (tenant-log's own measurements).
        let puts = puts - s3.segments.load(Relaxed);
        for _ in 0..3 {
            store.log().collect_garbage().await.unwrap();
        }
        let all = s3.stored("dblog/").await as f64;
        println!(
            "| {name} | {:.1} MB | {:.1} MB | {:.1} PUT, {:.1} GET | {:.3} | {:.3} |",
            one / 1e6,
            all / 1e6,
            puts as f64 * 1000.0 / N as f64,
            gets as f64 * 1000.0 / N as f64,
            dollars(gets, puts) * 1e6 / N as f64,
            dollars(gets, puts + N / 100) * 1e6 / N as f64
        );
        store.branch("sqlite/a", "sqlite/b", At::Now, DAY).await.unwrap();
        println!("a branch of it adds {} bytes", s3.stored("dblog/").await as f64 - all);
    }
}

fn main() {
    let what = std::env::args().nth(1).unwrap_or_default();
    let run = |name: &str, paused: bool, f: std::pin::Pin<Box<dyn Future<Output = ()>>>| {
        if what.is_empty() || what == name {
            let mut b = if paused { tokio::runtime::Builder::new_current_thread() } else { tokio::runtime::Builder::new_multi_thread() };
            b.enable_all().start_paused(paused);
            let begun = std::time::Instant::now();
            b.build().unwrap().block_on(f);
            eprintln!("{name}: {:.0} s", begun.elapsed().as_secs_f64());
        }
    };
    run("wake", true, Box::pin(wake()));
    run("commit", false, Box::pin(commits()));
    run("store", false, Box::pin(storage()));
}

//! How long commits, wakes and first reads take, and what they ask of storage: to hold beside "What a
//! write costs" (docs/databases/README.md), which is a model of 25 ms a request.

use crate::books::{Book, Node, Product, WAIT, key, value};
use crate::run::Run;
use crate::wire::{Kind, Tally};
use anyhow::{Result, ensure};
use futures::future::try_join_all;
use rand::Rng;
use std::time::{Duration, Instant};
use tenant_log::LogConfig;

fn ms(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1e3;
    if ms < 10.0 { format!("{ms:.1}") } else { format!("{ms:.0}") }
}

/// p50 and p99.
pub fn two(times: &mut [Duration]) -> (String, String) {
    times.sort();
    let at = |p: usize| times.get(times.len() * p / 100).or(times.last()).map_or("-".into(), |d| ms(*d));
    (at(50), at(99))
}

/// A row: requests and dollars, of each of `n`.
fn costs(t: Tally, n: usize) -> String {
    format!("{} | ${:.2}", t.per(n as f64), t.dollars() / n as f64 * 1e6)
}

/// Commits from as many clients as there are databases, each waiting for one before the next.
pub async fn commits(run: &Run) -> Result<()> {
    let long = Duration::from_secs(8);
    println!("  | store | databases, each with one writer | commits/s | p50 ms | p99 ms | requests a commit | a million | then closing: s for all | requests each | a million |");
    println!("  | --- | ---: | ---: | ---: | ---: | --- | ---: | ---: | --- | ---: |");
    for p in Product::ALL {
        for n in [1, 64] {
            let node = Node::start(run, &format!("commits-{p:?}-{n}"), "a", LogConfig::default(), false).await?;
            let books = try_join_all((0..n).map(|i| {
                let (node, id) = (&node, p.id(i));
                async move {
                    node.create(&id).await?;
                    let (book, _) = node.open(&id).await?;
                    // The first of a wake go into the manifest.
                    for i in 1..=3 {
                        book.write(i).await?;
                    }
                    Ok::<_, anyhow::Error>(book)
                }
            }))
            .await?;
            let (before, end, began) = (run.meter.tally(), Instant::now() + long, Instant::now());
            let mut times = try_join_all(books.iter().map(|b| async move {
                let (mut times, mut n) = (Vec::new(), 3);
                while Instant::now() < end {
                    let t = Instant::now();
                    n += 1;
                    b.write(n).await?;
                    times.push(t.elapsed());
                }
                Ok::<_, anyhow::Error>(times)
            }))
            .await?
            .concat();
            let (took, used) = (began.elapsed().as_secs_f64(), run.meter.tally().since(before));
            let (p50, p99) = two(&mut times);
            let (before, began) = (run.meter.tally(), Instant::now());
            try_join_all(books.into_iter().map(Book::close)).await?;
            let closing = costs(run.meter.tally().since(before), n);
            println!("  | {p:?} | {n} | {:.0} | {p50} | {p99} | {} | {:.1} | {closing} |", times.len() as f64 / took, costs(used, times.len()), began.elapsed().as_secs_f64());
        }
    }
    // Many clients of one database, whose commits go together.
    let node = Node::start(run, "commits-one", "a", LogConfig::default(), false).await?;
    node.kv.create("mysql/x", Duration::ZERO).await?;
    let db = node.kv.open("mysql/x").await?;
    let (before, end, began) = (run.meter.tally(), Instant::now() + long, Instant::now());
    let mut times = try_join_all((0..64u64).map(|i| {
        let db = &db;
        async move {
            let mut times = Vec::new();
            while Instant::now() < end {
                let t = Instant::now();
                let tx = db.begin(kv_store::TxOptions::default())?;
                tx.load(key(i << 32 | times.len() as u64), Some(value(i, 200))).await?;
                tx.commit().await?;
                times.push(t.elapsed());
            }
            Ok::<_, anyhow::Error>(times)
        }
    }))
    .await?
    .concat();
    let (took, used) = (began.elapsed().as_secs_f64(), run.meter.tally().since(before));
    let (p50, p99) = two(&mut times);
    println!("  | Kv | 1 with 64 writers | {:.0} | {p50} | {p99} | {} | | | |", times.len() as f64 / took, costs(used, times.len()));
    db.close().await?;
    println!("  The model (25 ms a request): 1 database p50 24 ms alone and 50 ms at once after another, p99 63 ms, 1 Create a commit, $5.00;");
    println!("  100 at once p50 50 ms, p99 63 ms, $0.05. What is over it is storage's own time, or this machine's way to it.");
    Ok(())
}

/// A sleeping database is asked for one row by a node that has never seen it.
pub async fn wakes(run: &Run) -> Result<()> {
    println!("  | store | stored | wakes | open p50, p99 ms | and first read p50, p99 ms | requests a wake | a million | then one commit p50, p99 ms | requests | a million |");
    println!("  | --- | ---: | ---: | ---: | ---: | --- | ---: | ---: | --- | ---: |");
    for (mb, wakes) in [(1u64, 60), (64, 15)] {
        for p in [Product::Sqlite, Product::Kv] {
            let part = format!("wakes-{p:?}-{mb}");
            let id = p.id("x");
            let rows = mb << 8;
            {
                let node = Node::start(run, &part, "maker", LogConfig::default(), false).await?;
                node.create(&id).await?;
                match p {
                    Product::Sqlite => {
                        let db = node.lite.open(&id).await?;
                        let mut w = db.write(None, WAIT).await?;
                        for some in (0..rows as u32).step_by(256) {
                            w.put((0..256).map(|i| (some + i + 1, value(u64::from(some + i), sqlite_store::PAGE))).collect()).await?;
                        }
                        let v = w.commit(vec![], rows as u32).await?.version;
                        db.durable(v).await?;
                        db.settled().await;
                        db.close().await?;
                    }
                    _ => {
                        let db = node.kv.open(&id).await?;
                        for some in (0..rows).step_by(1024) {
                            let tx = db.begin(kv_store::TxOptions::default())?;
                            for i in some..(some + 1024).min(rows) {
                                tx.load(key(i), Some(value(i, 4000))).await?;
                            }
                            tx.commit().await?;
                        }
                        db.flush().await?;
                        db.close().await?;
                    }
                }
            }
            let stored: u64 = run.objects(&part)?.list("dblog/t/").await?.iter().map(|k| k.1).sum();
            let (mut opens, mut reads, mut writes, mut read, mut wrote) = (Vec::new(), Vec::new(), Vec::new(), Tally::default(), Tally::default());
            for i in 0..wakes {
                // New caches, and a connection that is open, as on a node that runs.
                let node = Node::start(run, &part, &format!("w{i}"), LogConfig::default(), false).await?;
                run.objects(&part)?.exists("warm").await?;
                let row = rand::thread_rng().gen_range(1..rows);
                let (before, began) = (run.meter.tally(), Instant::now());
                let (page, book) = match p {
                    Product::Sqlite => {
                        let db = node.lite.open(&id).await?;
                        opens.push(began.elapsed());
                        let s = db.snapshot()?;
                        s.read(&[1]).await?;
                        (s.read(&[row as u32 + 1]).await?.remove(0), Book::Sqlite(db))
                    }
                    _ => {
                        let db = node.kv.open(&id).await?;
                        opens.push(began.elapsed());
                        let tx = db.begin(kv_store::TxOptions::default())?;
                        let v = tx.get(&key(row)).await?.unwrap_or_default();
                        tx.rollback().await?;
                        (v, Book::Kv(db))
                    }
                };
                reads.push(began.elapsed());
                ensure!(page.get(..8) == Some(&row.to_be_bytes()[..]), "{id}: row {row} isn't what was written");
                let between = run.meter.tally();
                add(&mut read, between.since(before));
                let began = Instant::now();
                match &book {
                    Book::Sqlite(db) => {
                        let v = db.write(None, WAIT).await?.commit(vec![(row as u32 + 1, page)], rows as u32).await?.version;
                        db.durable(v).await?;
                    }
                    Book::Kv(db) => {
                        let tx = db.begin(kv_store::TxOptions::default())?;
                        tx.load(key(row), Some(page)).await?;
                        tx.commit().await?;
                    }
                    Book::Log(_) => {}
                }
                writes.push(began.elapsed());
                book.close().await?;
                add(&mut wrote, run.meter.tally().since(between));
            }
            let ((o50, o99), (r50, r99), (w50, w99)) = (two(&mut opens), two(&mut reads), two(&mut writes));
            println!("  | {p:?} | {:.0} MB | {wakes} | {o50}, {o99} | {r50}, {r99} | {} | {w50}, {w99} | {} |", stored as f64 / 1e6, costs(read, wakes), costs(wrote, wakes));
        }
    }
    println!("  The model: a wake that reads is $0.40 a million and 2 or 3 requests one after the other (52 to 82 ms); its first commit 1 Swap, $5.00 more.");
    Ok(())
}

fn add(to: &mut Tally, t: Tally) {
    to.n.iter_mut().zip(t.n).for_each(|(a, b)| *a += b);
    to.up += t.up;
    to.down += t.down;
}

/// What single requests took, from the run's start.
pub fn requests(times: std::collections::BTreeMap<Kind, Vec<Duration>>) {
    println!("\nRequests, to the first byte of the answer (all of the run, large ones too)\n  | kind | sent well | p50 ms | p99 ms |\n  | --- | ---: | ---: | ---: |");
    for (kind, mut t) in times {
        let (p50, p99) = two(&mut t);
        println!("  | {kind:?} | {} | {p50} | {p99} |", t.len());
    }
}

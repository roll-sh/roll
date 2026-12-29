//! A server that stops answering, is slow, or refuses. On a real Postgres (`ROLL_CODE_TEST_DATABASE`), behind something that can do all
//! of that; without one there is nothing to test.

use code_sql::{Db, Error, Isolation, Patience, PgOptions, params};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Is {
    There,
    /// It says nothing, on any connection, and takes new ones.
    Silent,
    /// It takes new connections and says nothing on them; those it had go on.
    SilentToNew,
    /// It ends every connection, new ones too.
    Gone,
    /// It ends every connection, and nobody is there to take a new one.
    Closed,
    /// Each answer comes so late.
    Slow(Duration),
}

struct Between {
    port: u16,
    is: watch::Sender<Is>,
    _runtime: tokio::runtime::Runtime,
}

impl Between {
    fn new(to: String) -> Between {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (is, now) = watch::channel(Is::There);
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        runtime.spawn(async move {
            let (mut listener, mut closed) = (Some(listener), now.clone());
            loop {
                let client = tokio::select! {
                    Ok((client, _)) = async { listener.as_ref().unwrap().accept().await } => client,
                    _ = async { closed.wait_for(|i| *i == Is::Closed).await.is_ok() } => {
                        drop(listener.take());
                        if closed.wait_for(|i| *i != Is::Closed).await.is_err() {
                            return;
                        }
                        listener = Some(TcpListener::bind(("127.0.0.1", port)).await.unwrap());
                        continue;
                    }
                };
                let (to, mut now) = (to.clone(), now.clone());
                tokio::spawn(async move {
                    let gone = *now.borrow() == Is::Gone;
                    if gone || now.wait_for(|i| !matches!(i, Is::Silent | Is::SilentToNew)).await.is_err() {
                        return;
                    }
                    let Ok(server) = TcpStream::connect(to).await else { return };
                    let ((cr, cw), (sr, sw)) = (client.into_split(), server.into_split());
                    tokio::select! {
                        _ = pass(cr, sw, now.clone(), false) => {}
                        _ = pass(sr, cw, now.clone(), true) => {}
                        _ = now.wait_for(|i| matches!(i, Is::Gone | Is::Closed)) => {}
                    }
                });
            }
        });
        Between { port, is, _runtime: runtime }
    }
}

async fn pass(mut from: impl AsyncReadExt + Unpin, mut to: impl AsyncWriteExt + Unpin, mut now: watch::Receiver<Is>, answers: bool) {
    let mut some = vec![0; 32 << 10];
    while let Ok(n @ 1..) = from.read(&mut some).await {
        let is = *now.borrow();
        if let Is::Slow(late) = is && answers {
            tokio::time::sleep(late).await;
        }
        if now.wait_for(|i| *i != Is::Silent).await.is_err() || to.write_all(&some[..n]).await.is_err() {
            return;
        }
    }
}

const PATIENCE: Patience = Patience { suspect: Duration::from_millis(300), check: Duration::from_millis(500), again: Duration::from_millis(200), waiting: 16, beyond: Duration::from_secs(2) };

/// A database of its own behind something, and `None` without a Postgres.
fn database(schema: &str, patience: Patience) -> Option<(Arc<Db>, Between)> {
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).ok()?;
    let (_, rest) = url.split_once('@').expect("a URL with a login");
    let (host, path) = rest.split_once('/').unwrap();
    let between = Between::new(host.to_string());
    let login = url.split_once('@').unwrap().0;
    let url = format!("{login}@127.0.0.1:{}/{path}", between.port);
    let options = PgOptions { max_connections: 4, patience, ..Default::default() };
    let db = Db::connect(&url, &format!("away_{schema}_{}", std::process::id()), options).unwrap();
    db.write(|c| c.execute_batch("CREATE TABLE IF NOT EXISTS t (a BIGINT)")).unwrap();
    Some((Arc::new(db), between))
}

fn one(db: &Db) -> Result<i64, Error> {
    db.query_row("SELECT 1", (), |r| r.get(0))
}

/// How long until it is so.
fn until(what: &str, is: impl Fn() -> bool) -> Duration {
    let began = Instant::now();
    while !is() {
        assert!(began.elapsed() < Duration::from_secs(10), "not {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
    began.elapsed()
}

/// Whoever waits is let go once it's clear that nobody is answered, and then nobody waits any more, until it's there again.
#[test]
fn a_server_that_says_nothing_or_ends_everything_is_waited_for_by_nobody() {
    for is in [Is::Silent, Is::Gone, Is::Closed] {
        let Some((db, between)) = database(&format!("{is:?}").to_lowercase(), PATIENCE) else { return };
        assert_eq!(one(&db).unwrap(), 1);
        between.is.send(is).unwrap();
        let began = Instant::now();
        let waiting: Vec<_> = (0..8).map(|_| std::thread::spawn({ let db = db.clone(); move || one(&db) })).collect();
        for w in waiting {
            let e = w.join().unwrap().unwrap_err();
            assert!(e.is_unavailable(), "{is:?}: {e}");
        }
        // Suspected after 0.3 s, and asked twice for 0.5 s each. (Not sooner either: a server that starts again is waited for.)
        let took = began.elapsed();
        assert!((Duration::from_millis(900)..Duration::from_secs(4)).contains(&took), "{is:?}: {took:?}");
        let began = Instant::now();
        for _ in 0..100 {
            assert!(one(&db).unwrap_err().is_unavailable());
            assert!(db.write(|c| c.execute("INSERT INTO t VALUES (1)", ())).unwrap_err().is_unavailable());
        }
        assert!(began.elapsed() < Duration::from_millis(500), "{is:?}: {:?}", began.elapsed());
        between.is.send(Is::There).unwrap();
        let back = until("there again", || one(&db).is_ok());
        assert!(back < Duration::from_secs(2), "{is:?}: {back:?}");
        assert_eq!(db.query_row("SELECT count(*) FROM t", (), |r| r.get::<_, i64>(0)).unwrap(), 0, "a refused write was written");
    }
}

/// One that is slow is waited for, whatever it takes: with answers that take longer than any check may, and while nobody can log in.
#[test]
fn a_server_that_answers_is_never_away() {
    let Some((db, between)) = database("slow", PATIENCE) else { return };
    // Connections for all who ask below.
    let held: Vec<_> = (0..4).map(|_| std::thread::spawn({ let db = db.clone(); move || db.query_row("SELECT 1 FROM pg_sleep(0.3)", (), |r| r.get::<_, i64>(0)) })).collect();
    held.into_iter().for_each(|h| _ = h.join().unwrap().unwrap());

    // Each answer takes 0.6 s, a check 0.5 at most, and four ask one after the other.
    between.is.send(Is::Slow(Duration::from_millis(600))).unwrap();
    let asking: Vec<_> = (0..4)
        .map(|n| {
            std::thread::spawn({
                let db = db.clone();
                move || {
                    std::thread::sleep(Duration::from_millis(150 * n));
                    (0..4).map(|_| one(&db)).collect::<Vec<_>>()
                }
            })
        })
        .collect();
    for a in asking {
        for r in a.join().unwrap() {
            assert_eq!(r.unwrap(), 1);
        }
    }

    // Nobody can log in, and those who are in are answered: a long statement goes on beside them.
    between.is.send(Is::SilentToNew).unwrap();
    let (long, stop) = (std::thread::spawn({ let db = db.clone(); move || db.query_row("SELECT 1 FROM pg_sleep(4)", (), |r| r.get::<_, i64>(0)) }), Arc::new(AtomicBool::new(false)));
    let others = std::thread::spawn({
        let (db, stop) = (db.clone(), stop.clone());
        move || {
            while !stop.load(SeqCst) {
                one(&db).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    assert_eq!(long.join().unwrap().unwrap(), 1);
    stop.store(true, SeqCst);
    others.join().unwrap();
    between.is.send(Is::There).unwrap();

    // Alone, with nobody else to be answered: the check says that the server is there.
    assert_eq!(db.query_row("SELECT 1 FROM pg_sleep(3)", (), |r| r.get::<_, i64>(0)).unwrap(), 1);
}

/// A write whose COMMIT is on its way when the server goes silent: whoever asked hears that it was written if it was, or that nobody
/// knows; never that it wasn't.
#[test]
fn a_commit_under_way_is_never_said_to_have_failed() {
    let Some((db, between)) = database("commit", PATIENCE) else { return };
    db.write(|c| c.execute_batch("CREATE TABLE late (a BIGINT PRIMARY KEY)")).unwrap();
    for comes_back in [true, false] {
        let key = i64::from(comes_back);
        let (asked, was_asked) = std::sync::mpsc::channel();
        let write = std::thread::spawn({
            let db = db.clone();
            move || {
                db.write_with(Isolation::ReadCommitted, |c| {
                    c.execute("INSERT INTO late VALUES (?)", params![key])?;
                    let _ = asked.send(());
                    Ok::<_, Error>(())
                })
            }
        });
        was_asked.recv().unwrap();
        between.is.send(Is::Silent).unwrap();
        if comes_back {
            std::thread::sleep(Duration::from_secs(3));
            between.is.send(Is::There).unwrap();
        }
        let said = write.join().unwrap();
        between.is.send(Is::There).unwrap();
        until("there again", || one(&db).is_ok());
        let there = db.query_row("SELECT count(*) FROM late WHERE a = ?", params![key], |r| r.get::<_, i64>(0)).unwrap() == 1;
        match said {
            Ok(()) => assert!(there, "it was confirmed, and isn't there"),
            Err(Error::CommitUnknown(_)) => {}
            // Refused before anything was committed.
            Err(e) => assert!(e.is_unavailable() && !there, "{e}, and there: {there}"),
        }
    }
}

/// So many wait, and one more is refused at once, by this process alone. Those who wait have their answers.
#[test]
fn only_so_many_wait() {
    let Some((db, _between)) = database("many", PATIENCE) else { return };
    let all: Vec<_> = (0..24).map(|_| std::thread::spawn({ let db = db.clone(); move || db.query_row("SELECT 1 FROM pg_sleep(0.5)", (), |r| r.get::<_, i64>(0)) })).collect();
    let (ok, refused): (Vec<_>, Vec<_>) = all.into_iter().map(|a| a.join().unwrap()).partition(Result::is_ok);
    assert_eq!((ok.len(), refused.len()), (16, 8));
    assert!(refused.into_iter().all(|r| r.unwrap_err().is_unavailable()));
}

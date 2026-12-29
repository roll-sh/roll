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
    let between = Between::new(rest.split_once('/').unwrap().0.to_string());
    Some((pool(&between, schema, patience), between))
}

/// One pool more to what is behind `between`.
fn pool(between: &Between, schema: &str, patience: Patience) -> Arc<Db> {
    pool_of(4, between, schema, patience)
}

fn pool_of(max_connections: usize, between: &Between, schema: &str, patience: Patience) -> Arc<Db> {
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).unwrap();
    let (login, rest) = url.split_once('@').unwrap();
    let url = format!("{login}@127.0.0.1:{}/{}", between.port, rest.split_once('/').unwrap().1);
    let options = PgOptions { max_connections, patience, ..Default::default() };
    let db = Db::connect(&url, &format!("away_{schema}_{}", std::process::id()), options).unwrap();
    db.write(|c| c.execute_batch("CREATE TABLE IF NOT EXISTS t (a BIGINT)")).unwrap();
    Arc::new(db)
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

/// Away is only for as long as nobody is answered: a server that lets nobody in as quickly as a check asks for is there again all the
/// same, and so is one that answers those who are in while it lets nobody in.
#[test]
fn a_server_that_is_back_and_slow_is_there() {
    let Some((db, between)) = database("back", PATIENCE) else { return };
    let away = || until("away", || one(&db).is_err_and(|e| e.is_unavailable()));
    between.is.send(Is::Silent).unwrap();
    away();
    // (A login takes several answers.)
    between.is.send(Is::Slow(Duration::from_millis(600))).unwrap();
    until("there again", || one(&db).is_ok());
    // And it stays so.
    for _ in 0..3 {
        one(&db).unwrap();
    }
    between.is.send(Is::There).unwrap();
    one(&db).unwrap();

    // Another pool to the same server, whose connection is there from before.
    let other = pool(&between, "back_too", PATIENCE);
    one(&other).unwrap();
    between.is.send(Is::Silent).unwrap();
    away();
    between.is.send(Is::SilentToNew).unwrap();
    until("answered", || one(&other).is_ok());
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

/// While there are answers nobody is refused, however many they are. Once somebody has to ask whether the server is there, so many go on
/// waiting, and one more is refused at once.
#[test]
fn only_so_many_wait() {
    let Some((db, between)) = database("many", PATIENCE) else { return };
    let ask = |n: usize| -> Vec<_> { (0..n).map(|_| std::thread::spawn({ let db = db.clone(); move || db.query_row("SELECT 1 FROM pg_sleep(0.05)", (), |r| r.get::<_, i64>(0)) })).collect() };
    assert!(ask(48).into_iter().all(|a| a.join().unwrap().is_ok()));
    between.is.send(Is::Silent).unwrap();
    let waiting = ask(16);
    // Suspected after 0.3 s and a moment, and away after another second.
    std::thread::sleep(Duration::from_millis(800));
    let began = Instant::now();
    assert!(one(&db).unwrap_err().to_string().contains("too many wait") && began.elapsed() < Duration::from_millis(200), "{:?}", began.elapsed());
    assert!(waiting.into_iter().all(|w| w.join().unwrap().unwrap_err().is_unavailable()));
}

/// Whoever waits for a connection keeps their place, however long it takes: the one who waited longest is next.
#[test]
fn a_connection_goes_to_who_waited_longest() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let db = Db::connect(&url, "away_line", PgOptions { max_connections: 1, ..Default::default() }).unwrap();
    let order = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        s.spawn(|| db.query_row("SELECT 1 FROM pg_sleep(1.5)", (), |r| r.get::<_, i64>(0)).unwrap());
        for n in 0..12 {
            std::thread::sleep(Duration::from_millis(40));
            let (db, order) = (&db, &order);
            s.spawn(move || {
                db.read(|c| {
                    order.lock().unwrap().push(n);
                    c.query_row("SELECT 1 FROM pg_sleep(0.02)", (), |r| r.get::<_, i64>(0))
                })
                .unwrap()
            });
        }
    });
    assert_eq!(order.into_inner().unwrap(), (0..12).collect::<Vec<_>>());
}

/// Whoever is in line for a connection hears that the server is away, also who gets in line at that very moment: nobody sleeps on until
/// there is a connection.
#[test]
fn nobody_in_line_misses_that_the_server_is_away() {
    let patience = Patience { suspect: Duration::from_millis(100), check: Duration::from_millis(200), again: Duration::from_millis(100), waiting: 2000, beyond: Duration::from_secs(2) };
    let Some((other, between)) = database("line", patience) else { return };
    let db = pool_of(1, &between, "line_of_one", patience);
    for _ in 0..3 {
        until("there", || one(&db).is_ok() && one(&other).is_ok());
        // Its only connection is held by somebody who asks the server nothing, so nothing but the news itself can wake those in line.
        let (held, holds) = std::sync::mpsc::channel();
        let (done, ends) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn({
            let db = db.clone();
            move || {
                db.read(|_| {
                    held.send(()).unwrap();
                    let _ = ends.recv();
                    Ok::<_, Error>(())
                })
            }
        });
        holds.recv().unwrap();
        between.is.send(Is::Silent).unwrap();
        let notices = std::thread::spawn({ let other = other.clone(); move || one(&other) });
        // They get in line one after another until it's known, and some more then.
        let (mut line, mut more) = (Vec::new(), 30);
        while more > 0 {
            line.push(std::thread::spawn({ let db = db.clone(); move || one(&db) }));
            std::thread::sleep(Duration::from_millis(10));
            more -= usize::from(notices.is_finished());
            assert!(line.len() < 1500, "it's never away");
        }
        std::thread::sleep(Duration::from_millis(500));
        // (Now and then one is let through although it's away: that one waits for its turn.)
        let (all, asleep) = (line.len(), line.iter().filter(|l| !l.is_finished()).count());
        assert!(notices.join().unwrap().unwrap_err().is_unavailable());
        between.is.send(Is::There).unwrap();
        done.send(()).unwrap();
        holder.join().unwrap().unwrap();
        let heard = line.into_iter().map(|l| l.join().unwrap()).filter(|r| r.as_ref().is_err_and(|e| e.is_unavailable())).count();
        assert!(asleep <= 2 && heard + 2 >= all, "{asleep} of {all} slept on, {heard} heard of it");
    }
}

/// What a write holds is free again soon after nobody is behind it any more: gone without a word in the middle of it, or cut off
/// while it waits for a lock.
#[test]
fn a_write_that_nobody_is_behind_any_more_ends() {
    let Some((others, _between)) = database("alone", Patience::DEFAULT) else { return };
    others.write(|c| c.execute_batch("INSERT INTO t VALUES (1), (2)")).unwrap();
    // Its node is there no more, or says no more, once it holds row 1; the second one waits for row 2 then.
    for (is, within) in [(Is::Silent, 1..5), (Is::Gone, 0..9)] {
        let url = std::env::var(code_sql::TEST_DATABASE_ENV).unwrap();
        let (login, rest) = url.split_once('@').unwrap();
        let (host, name) = rest.split_once('/').unwrap();
        let theirs = Between::new(host.to_string());
        let options = PgOptions { max_connections: 1, silent_within: Duration::from_secs(2), ..Default::default() };
        let gone = Db::connect(&format!("{login}@127.0.0.1:{}/{name}", theirs.port), &format!("away_alone_{}", std::process::id()), options).unwrap();
        let (holds, held) = std::sync::mpsc::channel();
        let (lets_go, free) = std::sync::mpsc::channel::<()>();
        let two = (is == Is::Gone).then(|| {
            let (others, (has, had)) = (others.clone(), std::sync::mpsc::channel());
            let two = std::thread::spawn(move || {
                others.write(|c| {
                    c.execute("UPDATE t SET a = 2 WHERE a = 2", ())?;
                    has.send(()).ok();
                    _ = free.recv_timeout(Duration::from_secs(25));
                    Ok::<_, Error>(())
                })
            });
            had.recv().unwrap();
            two
        });
        std::thread::spawn(move || {
            gone.write_with(code_sql::Isolation::ReadCommitted, |c| {
                c.execute("UPDATE t SET a = 1 WHERE a = 1", ())?;
                holds.send(()).ok();
                if is == Is::Gone {
                    c.execute("UPDATE t SET a = 2 WHERE a = 2", ())?;
                }
                std::thread::sleep(Duration::from_secs(60));
                Ok::<_, Error>(())
            })
        });
        held.recv().unwrap();
        // (It's on its way to wait for row 2.)
        std::thread::sleep(Duration::from_millis(500));
        theirs.is.send(is).unwrap();
        let began = Instant::now();
        others.write_with(code_sql::Isolation::ReadCommitted, |c| c.execute("UPDATE t SET a = 1 WHERE a = 1", ())).unwrap();
        let took = began.elapsed();
        assert!(within.contains(&took.as_secs()), "{is:?}: {took:?}");
        lets_go.send(()).ok();
        two.into_iter().for_each(|t| t.join().unwrap().unwrap());
    }
}

/// A write that is silent for too long itself is tried once more, whether it has another statement to send or only its commit.
#[test]
fn a_write_that_is_silent_for_too_long_is_tried_once_more() {
    let Ok(url) = std::env::var(code_sql::TEST_DATABASE_ENV) else { return };
    let options = PgOptions { max_connections: 2, silent_within: Duration::from_millis(500), ..Default::default() };
    let db = Db::connect(&url, &format!("away_silent_{}", std::process::id()), options).unwrap();
    db.write(|c| c.execute_batch("CREATE TABLE IF NOT EXISTS t (a BIGINT)")).unwrap();
    for (more, slow) in [(true, 9), (false, 9), (true, 1), (false, 1)] {
        let mut tried = 0;
        let done = db.write(|c| {
            tried += 1;
            c.execute("INSERT INTO t VALUES (1)", ())?;
            if tried <= slow {
                std::thread::sleep(Duration::from_secs(1));
            }
            if more {
                c.execute("INSERT INTO t VALUES (2)", ())?;
            }
            Ok::<_, Error>(())
        });
        assert_eq!((done.is_ok(), tried), (slow == 1, 2), "{more} {slow}: {done:?}");
    }
    assert_eq!(db.query_row("SELECT count(*) FROM t", (), |r| r.get::<_, i64>(0)).unwrap(), 3, "a write that failed was written");
}

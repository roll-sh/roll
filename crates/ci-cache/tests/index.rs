//! The index alone, with sizes and times no test could upload or wait for.

mod common;

use ci_cache::{EntryKey, Finalized, Index, Lookup, OWNER_BYTES, SqlIndex};
use std::time::{Duration, Instant};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn entry(owner: &str, key: &str) -> EntryKey {
    EntryKey { owner: owner.into(), repo: "r".into(), scope: "main".into(), version: "v".into(), key: key.into() }
}

fn save(i: &SqlIndex, owner: &str, key: &str, size: u64, now: i64) {
    let token = format!("{owner}/{key}");
    assert!(i.reserve(&entry(owner, key), &token, now).unwrap());
    assert!(i.uploaded(&token, "blob", size).unwrap());
    assert!(matches!(i.finalize(&entry(owner, key), size, now).unwrap(), Finalized::Done(_)));
}

fn find(i: &SqlIndex, owner: &str, key: &str, now: i64) -> bool {
    let l = Lookup { owner: owner.into(), repo: "r".into(), scopes: vec!["main".into()], version: "v".into(), keys: vec![key.into()] };
    i.lookup(&l, now).unwrap().is_some()
}

fn tokens(i: &SqlIndex, now: i64) -> Vec<String> {
    i.retired(now, 0).unwrap().into_iter().map(|r| r.token).collect()
}

#[test]
fn the_least_recently_used_go_when_an_owner_is_over_its_limit() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db).unwrap();
    let tenth = OWNER_BYTES / 10;
    for n in 0..10 {
        save(&i, "acme", &format!("k{n}"), tenth, n * HOUR);
        save(&i, "other", &format!("k{n}"), tenth, n * HOUR);
    }
    let now = 10 * HOUR;
    i.retire(now).unwrap();
    assert_eq!(i.usage("acme").unwrap(), OWNER_BYTES, "at the limit is fine");
    // k0 was used since, so k1 and k2 are the oldest.
    assert!(find(&i, "acme", "k0", now));
    save(&i, "acme", "new", tenth + 1, now);
    i.retire(now).unwrap();
    assert_eq!(i.usage("acme").unwrap(), 9 * tenth + 1);
    let left: Vec<&str> = ["k0", "k1", "k2", "k3", "new"].into_iter().filter(|k| find(&i, "acme", k, now)).collect();
    assert_eq!(left, ["k0", "k3", "new"]);
    assert_eq!(i.usage("other").unwrap(), OWNER_BYTES, "another owner's stay");
    // Somebody may be downloading: the bytes go when the last URL has expired.
    assert_eq!(tokens(&i, now), Vec::<String>::new());
    let later = now + HOUR;
    let dropped = i.retired(later, 0).unwrap();
    assert_eq!(dropped.iter().map(|d| d.token.as_str()).collect::<Vec<_>>(), ["acme/k1", "acme/k2"]);
    i.forget(&dropped.iter().map(|d| d.id).collect::<Vec<_>>()).unwrap();
    assert_eq!(tokens(&i, later), Vec::<String>::new());
}

#[test]
fn what_nobody_uses_goes_after_two_weeks() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db).unwrap();
    save(&i, "acme", "used", 1, 0);
    save(&i, "acme", "unused", 1, 0);
    assert!(find(&i, "acme", "used", 7 * DAY));
    i.retire(14 * DAY - 1).unwrap();
    assert_eq!(i.usage("acme").unwrap(), 2);
    i.retire(14 * DAY).unwrap();
    assert_eq!(tokens(&i, 15 * DAY), ["acme/unused"]);
    assert!(find(&i, "acme", "used", 14 * DAY));
}

#[test]
fn an_abandoned_reservation_holds_its_key_for_an_hour() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db).unwrap();
    assert!(i.reserve(&entry("acme", "k"), "first", 0).unwrap());
    assert!(!i.reserve(&entry("acme", "k"), "second", HOUR - 1).unwrap());
    assert!(i.reserve(&entry("acme", "k"), "second", HOUR).unwrap(), "without waiting for a sweep");
    assert!(!i.admit("first", 1).unwrap() && !i.uploaded("first", "blob", 1).unwrap());
    assert_eq!(tokens(&i, HOUR), ["first"]);
}

#[test]
fn an_upload_is_bounded() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db).unwrap();
    assert!(i.reserve(&entry("acme", "k"), "t", 0).unwrap());
    assert!(i.admit("t", ci_cache::MAX_BLOCKS).unwrap() && i.admit("t", ci_cache::MAX_BLOCKS).unwrap());
    assert!(!i.admit("t", 1).unwrap());
}

#[test]
fn a_hot_entry_is_written_once_an_hour() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db.clone()).unwrap();
    save(&i, "acme", "hot", 1, 0);
    let last_used = || db.query_row("SELECT last_used FROM ci_cache_entries", (), |r| r.get::<_, i64>(0)).unwrap();
    for now in 1..200 {
        assert!(find(&i, "acme", "hot", now));
    }
    assert_eq!(last_used(), 0);
    assert!(find(&i, "acme", "hot", HOUR + 5) && find(&i, "acme", "hot", HOUR + 50));
    assert_eq!(last_used(), HOUR + 5);
}

/// Prints how long lookups take with 100,000 entries, 10,000 of them in the busiest scope.
#[test]
fn lookups_stay_quick_with_100_000_entries() {
    let (db, _dir) = common::db();
    let i = SqlIndex::open(db.clone()).unwrap();
    let rows = (0..100_000i64).map(|n| {
        // Repository 0 is one of BuildKit's or sccache's: a version for everything, and many keys.
        let (repo, key) = if n < 10_000 { (0, format!("linux-{n:08x}")) } else { (1 + n % 300, format!("linux-build-{n:08x}")) };
        let token = format!("t{n}");
        [format!("repo{repo}"), key, token]
    });
    let rows: Vec<_> = rows.collect();
    for rows in rows.chunks(5000) {
        db.write_unsynced(|c| {
            c.execute_many(
                "INSERT INTO ci_cache_entries (owner, repo, scope, version, key, token, state, object, size, created_at, last_used) VALUES ('acme', ?, 'main', 'v', ?, ?, 1, 'blob', 1000, 0, 0)",
                rows,
            )
        })
        .unwrap();
    }
    let lookup = |repo: &str, keys: &[&str]| Lookup {
        owner: "acme".into(),
        repo: repo.into(),
        scopes: vec!["feature".into(), "base".into(), "main".into()],
        version: "v".into(),
        keys: keys.iter().map(|k| k.to_string()).collect(),
    };
    let cases = [
        ("the exact key", lookup("repo0", &["linux-00000010"]), Some("linux-00000010")),
        ("a miss, two restore keys", lookup("repo7", &["mac-build-x", "mac-build-", "mac-"]), None),
        ("a restore key 300 entries match", lookup("repo7", &["linux-build-x", "linux-build-"]), Some("linux-build-00018642")),
        ("a restore key 10,000 entries match", lookup("repo0", &["linux-x", "linux-"]), Some("linux-0000270f")),
    ];
    for (what, l, want) in cases {
        let mut took: Vec<Duration> = (0..200)
            .map(|_| {
                let started = Instant::now();
                assert_eq!(i.lookup(&l, 1).unwrap().map(|h| h.key).as_deref(), want, "{what}");
                started.elapsed()
            })
            .collect();
        took.sort();
        println!("{:?}, 100,000 entries, {what}: median {:?}, p99 {:?}", db.backend(), took[100], took[198]);
        assert!(took[100] < Duration::from_millis(100), "{what}: {:?}", took[100]);
    }
    let started = Instant::now();
    assert_eq!(i.usage("acme").unwrap(), 100_000_000);
    println!("{:?}, 100,000 entries, usage of their one owner: {:?}", db.backend(), started.elapsed());
}

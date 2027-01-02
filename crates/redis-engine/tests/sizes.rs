//! How much a command takes at once.

use bytes::Bytes;
use redis_engine::config::Policy;
use redis_engine::{Client, Engine, Reply};

const MB: u64 = 1 << 20;

fn call(e: &mut Engine, args: &[&[u8]]) -> Reply {
    let args: Vec<Bytes> = args.iter().map(|a| Bytes::copy_from_slice(a)).collect();
    e.call(&mut Client::new(1), &args).unwrap_reply()
}

fn run(e: &mut Engine, line: &str) -> Reply {
    call(e, &line.split(' ').map(str::as_bytes).collect::<Vec<_>>())
}

fn engine(mb: u64, policy: Policy) -> Engine {
    let mut e = Engine::standalone();
    (e.cfg.maxmemory, e.cfg.maxmemory_cap, e.cfg.maxmemory_policy) = (mb * MB, mb * MB, policy);
    e
}

fn says(r: Reply, what: &str) {
    assert!(matches!(&r, Reply::Error(e) if e.contains(what)), "{what}: {r:?}");
}

/// Whatever the setting says, a string is no longer than the database.
#[test]
fn no_string_is_longer_than_the_database() {
    let mut e = engine(64, Policy::NoEviction);
    for set in ["1mb", "512mb", "9223372036854775807"] {
        assert_eq!(run(&mut e, &format!("CONFIG SET proto-max-bulk-len {set}")), Reply::Ok);
        for bit in [65 * MB * 8, 1 << 36, i64::MAX as u64] {
            says(run(&mut e, &format!("SETBIT k {bit} 1")), "bit offset");
            says(run(&mut e, &format!("BITFIELD k SET u8 {bit} 1")), "bit offset");
            says(run(&mut e, &format!("BITFIELD k GET u8 0 INCRBY i8 #{} 1", bit / 8)), "bit offset");
        }
        for at in [65 * MB, 1 << 40, i64::MAX as u64] {
            says(run(&mut e, &format!("SETRANGE k {at} x")), "maximum allowed size");
        }
        assert_eq!(run(&mut e, "EXISTS k"), Reply::Int(0));
    }
    let script = "return redis.call('SETBIT', 'k', 68719476736, 1)";
    says(call(&mut e, &[b"EVAL", script.as_bytes(), b"0"]), "bit offset");
}

/// What a long step takes is there before it's taken.
#[test]
fn a_long_step_has_its_memory_first() {
    let mut e = engine(64, Policy::NoEviction);
    assert_eq!(run(&mut e, &format!("SETRANGE a {} x", 40 * MB)), Reply::Int((40 * MB + 1) as i64));
    for line in [format!("SETRANGE b {} x", 30 * MB), format!("SETBIT b {} 1", 30 * MB * 8), format!("BITFIELD b SET u8 {} 1", 30 * MB * 8)] {
        says(run(&mut e, &line), "OOM");
        assert!(e.used_memory() as u64 <= 42 * MB, "{line}: {}", e.used_memory());
    }
    // (A long string's buffer is no more than 1 MB longer than it is.)
    for (line, len) in [("APPEND a x".to_string(), 40 * MB + 2), (format!("SETRANGE a {} x", 50 * MB), 50 * MB + 1), (format!("SETBIT a {} 1", 60 * MB * 8), 60 * MB + 1)] {
        run(&mut e, &line);
        assert_eq!(run(&mut e, "STRLEN a"), Reply::Int(len as i64));
        assert!((e.used_memory() as u64) < len + 3 * MB / 2, "{line}: {}", e.used_memory());
    }
    assert_eq!(run(&mut e, "EXISTS b"), Reply::Int(0));
    // With a policy, others go.
    let mut e = engine(64, Policy::AllKeysLru);
    for i in 0..60 {
        run(&mut e, &format!("SETRANGE k{i} {} x", MB - 1));
    }
    assert_eq!(run(&mut e, &format!("SETRANGE b {} x", 30 * MB)), Reply::Int((30 * MB + 1) as i64));
    assert!(e.used_memory() as u64 <= 64 * MB, "{}", e.used_memory());
    assert_eq!(run(&mut e, "EXISTS b"), Reply::Int(1));
}

/// One that's longer already is read, changed in place, copied, saved and deleted. It doesn't get longer.
#[test]
fn what_is_longer_already_stays() {
    let mut e = engine(64, Policy::NoEviction);
    (e.cfg.maxmemory, e.cfg.maxmemory_cap) = (0, 0);
    run(&mut e, &format!("SETRANGE k {} x", 20 * MB - 1));
    (e.cfg.maxmemory, e.cfg.maxmemory_cap) = (200 * MB, 10 * MB);
    let last = 20 * MB * 8 - 1;
    assert_eq!(run(&mut e, &format!("GETBIT k {last}")), Reply::Int(0));
    assert_eq!(run(&mut e, &format!("SETBIT k {last} 1")), Reply::Int(0));
    assert_eq!(run(&mut e, &format!("SETRANGE k {} yy", 20 * MB - 2)), Reply::Int(20 * MB as i64));
    assert_eq!(run(&mut e, "COPY k l"), Reply::Int(1));
    assert_eq!(run(&mut e, "STRLEN l"), Reply::Int(20 * MB as i64));
    assert!(matches!(run(&mut e, "DUMP k"), Reply::Bulk(_)));
    says(run(&mut e, &format!("SETBIT k {} 1", last + 1)), "bit offset");
    says(run(&mut e, "APPEND k x"), "maximum allowed size");
    says(run(&mut e, &format!("SETRANGE k {} yy", 20 * MB - 1)), "maximum allowed size");
    assert_eq!(run(&mut e, "DEL k l"), Reply::Int(2));
}

/// LCS as its definition has it, with its matches.
#[test]
fn lcs_is_the_longest() {
    let mut e = Engine::standalone();
    let mut seed = 7u64;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for round in 0..400 {
        let letters = 2 + next(3);
        let mut text = |n: u64| (0..next(n)).map(|_| b'a' + next(letters) as u8).collect::<Vec<u8>>();
        // (The first is the longer one, then the second, then either.)
        let (a, b) = match round % 4 {
            0 => (text(40), text(6)),
            1 => (text(6), text(40)),
            _ => (text(40), text(40)),
        };
        let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                dp[i][j] = if a[i - 1] == b[j - 1] { dp[i - 1][j - 1] + 1 } else { dp[i - 1][j].max(dp[i][j - 1]) };
            }
        }
        // (The way back, as Valkey goes it.)
        let (mut i, mut j, mut want) = (a.len(), b.len(), Vec::new());
        let mut at: Vec<[usize; 4]> = Vec::new();
        while i > 0 && j > 0 {
            if a[i - 1] == b[j - 1] {
                want.push(a[i - 1]);
                match at.last_mut() {
                    Some([from, _, other, _]) if *from == i && *other == j => (*from, *other) = (i - 1, j - 1),
                    _ => at.push([i - 1, i - 1, j - 1, j - 1]),
                }
                (i, j) = (i - 1, j - 1);
            } else if dp[i - 1][j] > dp[i][j - 1] {
                i -= 1;
            } else {
                j -= 1;
            }
        }
        want.reverse();
        call(&mut e, &[b"SET", b"a", &a]);
        call(&mut e, &[b"SET", b"b", &b]);
        assert_eq!(run(&mut e, "LCS a b"), Reply::bulk(&want[..]));
        assert_eq!(run(&mut e, "LCS a b LEN"), Reply::Int(want.len() as i64));
        let pair = |x: usize, y: usize| Reply::Array(vec![Reply::Int(x as i64), Reply::Int(y as i64)]);
        let matches = at.iter().map(|m| Reply::Array(vec![pair(m[0], m[1]), pair(m[2], m[3])])).collect();
        assert_eq!(run(&mut e, "LCS a b IDX"), Reply::Map(vec![(Reply::bulk("matches"), Reply::Array(matches)), (Reply::bulk("len"), Reply::Int(want.len() as i64))]));
    }
    // One is a byte, and the other is as long as the table lets it be.
    run(&mut e, "SET a x");
    run(&mut e, &format!("SETRANGE b {} x", 63 << 20));
    for line in ["LCS a b LEN", "LCS b a LEN"] {
        assert_eq!(run(&mut e, line), Reply::Int(1));
    }
}

/// A number in the command says how long the reply is.
#[test]
fn picks_are_no_more_than_fit() {
    let mut e = Engine::standalone();
    run(&mut e, "SADD s m");
    run(&mut e, "HSET h f v");
    run(&mut e, "ZADD z 1 m");
    for line in ["SRANDMEMBER s", "HRANDFIELD h", "ZRANDMEMBER z"] {
        for n in ["-4000000", "-9223372036854775807"] {
            says(run(&mut e, &format!("{line} {n}")), "OOM the reply");
            let script = format!("return redis.call('{}', '{}', '{n}')", line.split(' ').next().unwrap(), line.split(' ').nth(1).unwrap());
            says(call(&mut e, &[b"EVAL", script.as_bytes(), b"0"]), "OOM the reply");
        }
        assert!(matches!(run(&mut e, &format!("{line} -100000")), Reply::Array(a) if a.len() == 100_000));
    }
    says(run(&mut e, "HRANDFIELD h -4000000 WITHVALUES"), "OOM the reply");
    says(run(&mut e, "ZRANDMEMBER z -4000000 WITHSCORES"), "OOM the reply");
}

/// A single pick is as long as it is.
#[test]
fn one_pick_is_never_too_long() {
    let mut e = Engine::standalone();
    let value = vec![b'v'; 300 << 20];
    call(&mut e, &[b"HSET", b"h", b"f", &value]);
    drop(value);
    for n in ["1", "-1"] {
        assert!(matches!(run(&mut e, &format!("HRANDFIELD h {n} WITHVALUES")), Reply::Array(a) if a.len() == 2));
    }
    says(run(&mut e, "HRANDFIELD h -2 WITHVALUES"), "OOM the reply");
}

/// A client with a limit of its own gets a reply past it, which ends its connection, and no error.
#[test]
fn a_clients_own_limit_comes_first() {
    let mut e = Engine::standalone();
    for line in ["SADD s m", "HSET h f v", "ZADD z 1 m"] {
        run(&mut e, line);
    }
    let mut c = Client::new(7);
    c.reply_budget = 1_000_000;
    for line in ["SRANDMEMBER s", "HRANDFIELD h", "ZRANDMEMBER z"] {
        let args: Vec<Bytes> = format!("{line} -9223372036854775807").split(' ').map(|a| Bytes::copy_from_slice(a.as_bytes())).collect();
        let Reply::Array(a) = e.call(&mut c, &args).unwrap_reply() else { panic!("{line}") };
        assert_eq!(a.len(), 1_000_000 / 6 + 1);
    }
}

/// What's only read takes nothing: past the end it's 0, as far as strings go anywhere.
#[test]
fn bits_past_the_end_are_read_as_zero() {
    let mut e = engine(25, Policy::NoEviction);
    run(&mut e, "SETBIT seen 7 1");
    for key in ["seen", "none"] {
        for at in [300_000_000u64, 4_294_967_295] {
            assert_eq!(run(&mut e, &format!("GETBIT {key} {at}")), Reply::Int(0));
            for cmd in ["BITFIELD", "BITFIELD_RO"] {
                assert_eq!(run(&mut e, &format!("{cmd} {key} GET u1 {at}")), Reply::Array(vec![Reply::Int(0)]));
            }
            says(run(&mut e, &format!("SETBIT {key} {at} 1")), "bit offset");
            says(run(&mut e, &format!("BITFIELD {key} GET u1 {at} SET u1 {at} 1")), "bit offset");
        }
        says(run(&mut e, &format!("GETBIT {key} 4294967296")), "bit offset");
    }
}

/// Copies add up, also where nobody looks between them.
#[test]
fn copies_fit_in_a_transaction_and_a_script() {
    for len in [10 * MB, MB / 2] {
        for policy in [Policy::NoEviction, Policy::AllKeysLru] {
            let mut e = engine(50, policy);
            run(&mut e, &format!("SETRANGE k {} x", len - 1));
            run(&mut e, "RPUSH l a b");
            let mut c = Client::new(7);
            let mut send = |e: &mut Engine, line: String| {
                let args: Vec<Bytes> = line.split(' ').map(|a| Bytes::copy_from_slice(a.as_bytes())).collect();
                e.call(&mut c, &args).unwrap_reply()
            };
            send(&mut e, "MULTI".into());
            for i in 0..200 {
                send(&mut e, format!("COPY k c{i}"));
                send(&mut e, format!("BITOP NOT b{i} k"));
            }
            let Reply::Array(r) = send(&mut e, "EXEC".into()) else { panic!() };
            assert_eq!(r.iter().any(|r| matches!(r, Reply::Error(e) if e.starts_with("OOM"))), policy == Policy::NoEviction);
            assert!(e.used_memory() as u64 <= 58 * MB, "{len}: {} MB", e.used_memory() as u64 / MB);
            for name in ["COPY", "BITOP"] {
                let what = if name == "COPY" { "'COPY', 'k', 's' .. i" } else { "'BITOP', 'NOT', 't' .. i, 'k'" };
                let script = format!("for i = 1, 200 do redis.pcall({what}) end");
                call(&mut e, &[b"EVAL", script.as_bytes(), b"0"]);
                assert!(e.used_memory() as u64 <= 58 * MB, "{len}, {name}: {} MB", e.used_memory() as u64 / MB);
            }
            assert_eq!(run(&mut e, "EXISTS nothing"), Reply::Int(0));
        }
    }
}

/// A script or a transaction that began within the limit goes on a little past it, and not for ever.
#[test]
fn a_script_past_the_limit_goes_on_for_a_while() {
    for begins in [0, 1] {
        let mut e = engine(40, Policy::NoEviction);
        run(&mut e, &format!("SETRANGE k {} x", 38 * MB));
        let (a, script) = ("x".repeat(2 << 20), "redis.call('SET', 'a', ARGV[1]) redis.call('APPEND', 'log', 'x') redis.call('SETBIT', 'bits', 9, 1) return 'done'");
        if begins == 0 {
            assert_eq!(call(&mut e, &[b"EVAL", script.as_bytes(), b"0", a.as_bytes()]), Reply::bulk("done"));
        } else {
            let mut c = Client::new(7);
            for args in [vec!["MULTI"], vec!["SET", "a", &a], vec!["APPEND", "log", "x"], vec!["SETBIT", "bits", "9", "1"]] {
                e.call(&mut c, &args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect::<Vec<_>>());
            }
            assert_eq!(e.call(&mut c, &[Bytes::from_static(b"EXEC")]).unwrap_reply(), Reply::Array(vec![Reply::Ok, Reply::Int(1), Reply::Int(0)]));
        }
        assert!(e.used_memory() as u64 > 40 * MB);
        says(run(&mut e, "APPEND log x"), "OOM");
        run(&mut e, "DEL a");
        let script = "for i = 1, 200 do redis.call('SETRANGE', 'n' .. i, 1000000, 'x') end";
        says(call(&mut e, &[b"EVAL", script.as_bytes(), b"0"]), "OOM");
        assert!((e.used_memory() as u64) < 47 * MB, "{}", e.used_memory());
    }
}

/// What replaces something as long takes no more.
#[test]
fn replacing_takes_only_what_it_adds() {
    let mut e = engine(40, Policy::NoEviction);
    for key in ["a", "day", "copy"] {
        run(&mut e, &format!("SETRANGE {key} {} x", 11 * MB));
    }
    assert!(e.used_memory() as u64 > 33 * MB);
    for _ in 0..3 {
        assert_eq!(run(&mut e, "BITOP OR day a a"), Reply::Int((11 * MB + 1) as i64));
        assert_eq!(run(&mut e, "COPY a copy REPLACE"), Reply::Int(1));
    }
    says(run(&mut e, "BITOP OR other a a"), "OOM");
    says(run(&mut e, "COPY a other"), "OOM");
}

/// The wrong type is an error before anything makes room.
#[test]
fn the_type_comes_before_the_room() {
    let mut e = engine(20, Policy::AllKeysLru);
    run(&mut e, &format!("SETRANGE k {} x", 15 * MB));
    run(&mut e, "RPUSH l x");
    for line in [format!("SETBIT l {} 1", 10 * MB * 8), format!("SETRANGE l {} x", 10 * MB), format!("BITFIELD l SET u8 {} 1", 10 * MB * 8)] {
        says(run(&mut e, &line), "WRONGTYPE");
        assert_eq!(run(&mut e, "EXISTS k l"), Reply::Int(2));
    }
}

/// SORT's output is as long as its elements times its GETs.
#[test]
fn sort_returns_no_more_than_fits() {
    let mut e = Engine::standalone();
    for i in 0..100 {
        let all: Vec<String> = (0..1000).map(|j| (i * 1000 + j).to_string()).collect();
        run(&mut e, &format!("RPUSH l {}", all.join(" ")));
    }
    let gets = |n: usize| " GET none_*".repeat(n);
    says(run(&mut e, &format!("SORT l{}", gets(5_000))), "OOM the reply");
    says(run(&mut e, &format!("SORT l{} STORE d", gets(5_000))), "OOM the reply");
    assert!(matches!(run(&mut e, &format!("SORT l LIMIT 0 10{}", gets(5_000))), Reply::Array(a) if a.len() == 50_000));
}

/// A payload that's small and holds much.
#[test]
fn a_payload_fits_as_what_it_holds() {
    let mut from = Engine::standalone();
    run(&mut from, &format!("SETRANGE k {} x", 40 * MB));
    let Reply::Bulk(dump) = run(&mut from, "DUMP k") else { panic!("no payload") };
    assert!(dump.len() < 2 << 20);
    let mut e = engine(10, Policy::NoEviction);
    says(call(&mut e, &[b"RESTORE", b"k", b"0", &dump]), "OOM");
    let mut e = engine(64, Policy::NoEviction);
    assert_eq!(call(&mut e, &[b"RESTORE", b"k", b"0", &dump]), Reply::Ok);
}

/// From a primary elsewhere.
#[test]
fn a_primary_has_no_longer_strings_either() {
    let beyond = |line: &str| redis_engine::commands::bitmaps::beyond_any(&line.split(' ').map(|a| Bytes::copy_from_slice(a.as_bytes())).collect::<Vec<_>>());
    for line in ["SETBIT k 1099511627776 1", "SETRANGE k 1099511627776 x", "BITFIELD k SET u8 1099511627776 1", "bitfield k OVERFLOW SAT INCRBY u8 0 1 SET u8 #1073741824 1"] {
        assert!(beyond(line), "{line}");
    }
    for line in ["SETBIT k 4294967295 1", "SETRANGE k 536870000 x", "BITFIELD k SET u8 0 1099511627776", "SET k 1099511627776", "SETBIT k", "BITFIELD k"] {
        assert!(!beyond(line), "{line}");
    }
}

//! What a primary says was done is done here too, however much it writes at once, and nothing of it is kept for others.

use bytes::Bytes;
use redis_engine::{Client, Config, Effect, Engine, Reply, hub::Hub};

fn effect(args: &[&str]) -> Effect {
    Effect { db: 0, args: args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect() }
}

fn ask(e: &mut Engine, args: &[&str]) -> Reply {
    e.call(&mut Client::new(1), &effect(args).args).unwrap_reply()
}

/// More than a script or a transaction of a client's may write on the smallest plans.
#[test]
fn what_a_primary_did_has_no_end() {
    let mut e = Engine::new(Config { maxmemory: 25 << 20, maxmemory_cap: 25 << 20, ..Config::default() }, Hub::new());
    e.replica = true;
    let numbers: Vec<String> = (0..700_000).map(|i| i.to_string()).collect();
    let push: Vec<&str> = ["RPUSH", "l"].into_iter().chain(numbers.iter().map(String::as_str)).collect();
    e.apply_all(&[effect(&push), effect(&["SORT", "l", "BY", "nosort", "STORE", "d"])]);
    assert_eq!(ask(&mut e, &["LLEN", "d"]), Reply::Int(700_000));
    e.apply_all(&[effect(&["SORT", "none", "STORE", "d"])]);
    assert_eq!(ask(&mut e, &["EXISTS", "d"]), Reply::Int(0));
    // One that sends its scripts, and not what they did.
    let script = "local x = ('x'):rep(2000000) for i = 1, 40 do redis.call('set', 'k' .. i, x) end for i = 1, 3 do redis.call('sadd', 's', i) end redis.call('spop', 's', 2) redis.call('sort', 'l', 'by', 'nosort', 'store', 'again')";
    assert_eq!(e.apply(&effect(&["EVAL", script, "0"])), Reply::Nil);
    assert_eq!((ask(&mut e, &["EXISTS", "k1", "k40", "again"]), ask(&mut e, &["SCARD", "s"])), (Reply::Int(3), Reply::Int(1)));
    e.apply(&effect(&["XGROUP", "CREATE", "q", "g", "0", "MKSTREAM"]));
    e.apply(&effect(&["XADD", "q", "1-1", "f", "v"]));
    let claim: Vec<&str> = ["XCLAIM", "q", "g", "me", "0"].into_iter().chain(std::iter::repeat_n("1-1", 50_000)).chain(["FORCE", "JUSTID"]).collect();
    assert!(!matches!(e.apply(&effect(&claim)), Reply::Error(_)));
    assert!(e.effects.is_empty() && !e.keeps_much(), "{}", e.effects.len());
}

//! What a script holds for itself isn't the keys'.

use bytes::Bytes;
use redis_engine::config::Policy;
use redis_engine::{Client, Engine, Reply};

const MB: u64 = 1 << 20;

fn call(e: &mut Engine, args: &[&str]) -> Reply {
    let args: Vec<Bytes> = args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect();
    e.call(&mut Client::new(1), &args).unwrap_reply()
}

/// Nearly full, and a script that holds far more than an eighth: short and long steps are done, and nothing goes for it. What really
/// doesn't fit still doesn't.
#[test]
fn what_a_script_holds_isnt_the_keys() {
    for policy in [Policy::NoEviction, Policy::AllKeysLru] {
        let mut e = Engine::standalone();
        (e.cfg.maxmemory, e.cfg.maxmemory_cap, e.cfg.maxmemory_policy) = (64 * MB, 64 * MB, policy);
        let value = "x".repeat(MB as usize);
        for i in 0..55 {
            assert_eq!(call(&mut e, &["SET", &format!("k{i}"), &value]), Reply::Ok);
        }
        let script = "local held = {} for i = 1, 30 do held[i] = string.rep('x', 1048576) .. i end
            redis.call('APPEND', 'log', 'x') redis.call('SETBIT', 'bits', 9, 1) redis.call('SETRANGE', 'long', 3000000, 'x') redis.call('COPY', 'log', 'log2')
            return redis.call('DBSIZE') + #held";
        assert_eq!(call(&mut e, &["EVAL", script, "0"]), Reply::Int(55 + 4 + 30), "{policy:?}: all is done, and nothing went for it");
        // After it, in the same transaction.
        let mut c = Client::new(2);
        let mut send = |e: &mut Engine, args: &[&str]| e.call(&mut c, &args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect::<Vec<_>>()).unwrap_reply();
        let holds = "local held = {} for i = 1, 30 do held[i] = string.rep('x', 1048576) .. i end return #held";
        // (What the first has left behind goes, or queueing is refused for it.)
        for args in [vec!["EVAL", "collectgarbage() return 1", "0"], vec!["DEL", "long"], vec!["MULTI"], vec!["EVAL", holds, "0"], vec!["SETRANGE", "long", "3000000", "x"]] {
            send(&mut e, &args);
        }
        assert_eq!(send(&mut e, &["EXEC"]), Reply::Array(vec![Reply::Int(30), Reply::Int(3_000_001)]), "{policy:?}");
        // (Twice 20 MB more don't fit, whoever asks.)
        let script = "redis.call('SETRANGE', 'a', 20000000, 'x') redis.call('SETRANGE', 'b', 20000000, 'x')";
        let r = call(&mut e, &["EVAL", script, "0"]);
        assert_eq!(matches!(&r, Reply::Error(e) if e.contains("OOM")), policy == Policy::NoEviction, "{r:?}");
    }
}

fn full(policy: Policy, values: usize) -> Engine {
    let mut e = Engine::standalone();
    (e.cfg.maxmemory, e.cfg.maxmemory_cap, e.cfg.maxmemory_policy) = (64 * MB, 64 * MB, policy);
    for i in 0..values {
        assert_eq!(call(&mut e, &["SET", &format!("k{i}"), &"x".repeat(MB as usize)]), Reply::Ok);
    }
    e
}

/// What a script left behind, or a library keeps, costs no key: only keys that don't fit do.
#[test]
fn keys_go_only_for_keys() {
    let leaves = "local held = {} for i = 1, 30 do held[i] = string.rep('x', 1048576) .. i end return #held";
    for policy in [Policy::AllKeysLru, Policy::AllKeysLfu, Policy::AllKeysRandom] {
        let mut e = full(policy, 55);
        for i in 0..3 {
            assert_eq!(call(&mut e, &["EVAL", leaves, "0"]), Reply::Int(30));
            assert_eq!(call(&mut e, &["SET", "small", "x"]), Reply::Ok);
            assert_eq!((call(&mut e, &["DBSIZE"]), e.stats.evicted_keys), (Reply::Int(56), 0), "{policy:?}, {i}");
        }
        assert!(e.scripting.memory() < 5 << 20, "{} is still held", e.scripting.memory());

        // (Twenty MB that a library keeps.)
        let library = "#!lua name=lib\nlocal kept = {} redis.register_function('keep', function() for i = 1, 20 do kept[i] = string.rep('x', 1048576) .. i end return #kept end)";
        call(&mut e, &["FUNCTION", "LOAD", library]);
        assert_eq!(call(&mut e, &["FCALL", "keep", "0"]), Reply::Int(20));
        for i in 0..100 {
            assert_eq!(call(&mut e, &["SET", &format!("s{i}"), "x"]), Reply::Ok);
        }
        assert_eq!((call(&mut e, &["DBSIZE"]), e.stats.evicted_keys), (Reply::Int(156), 0), "{policy:?}");
        assert!(e.scripting.functions_memory() > 20 << 20 && e.used_memory() > 75 << 20, "it's kept, and shown");

        // (And 30 MB more of keys don't fit.)
        for i in 0..30 {
            assert_eq!(call(&mut e, &["SET", &format!("more{i}"), &"x".repeat(MB as usize)]), Reply::Ok);
        }
        let keys = e.used_memory() - e.scripting.memory() - e.scripting.functions_memory();
        assert!(e.stats.evicted_keys >= 20 && keys < 66 << 20, "{policy:?}: {} went, {keys} bytes stay", e.stats.evicted_keys);
    }
}

/// Where no key may go, a write after such a script isn't refused for what it left.
#[test]
fn a_write_after_a_script_has_room() {
    let mut e = full(Policy::NoEviction, 50);
    let leaves = "local held = {} for i = 1, 30 do held[i] = string.rep('x', 1048576) .. i end return #held";
    assert_eq!(call(&mut e, &["EVAL", leaves, "0"]), Reply::Int(30));
    assert_eq!(call(&mut e, &["SET", "small", "x"]), Reply::Ok);
    assert_eq!(call(&mut e, &["SET", "large", &"x".repeat(2 * MB as usize)]), Reply::Ok);
    for i in 0..20 {
        call(&mut e, &["SET", &format!("more{i}"), &"x".repeat(MB as usize)]);
    }
    let r = call(&mut e, &["SET", "small", "x"]);
    assert!(matches!(&r, Reply::Error(e) if e.contains("OOM")), "{r:?}");
}

/// A step isn't refused for what a library keeps, as the step before it in the same transaction made it.
#[test]
fn a_step_after_a_library_that_keeps() {
    let mut e = full(Policy::NoEviction, 50);
    let library = "#!lua name=lib\nlocal kept = {} redis.register_function('keep', function() for i = 1, 20 do kept[i] = string.rep('x', 1048576) .. i end return #kept end)";
    call(&mut e, &["FUNCTION", "LOAD", library]);
    let mut c = Client::new(2);
    let mut send = |e: &mut Engine, args: &[&str]| e.call(&mut c, &args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect::<Vec<_>>()).unwrap_reply();
    for args in [vec!["MULTI"], vec!["FCALL", "keep", "0"], vec!["SETRANGE", "long", "3000000", "x"], vec!["SETRANGE", "longer", "30000000", "x"]] {
        send(&mut e, &args);
    }
    let Reply::Array(done) = send(&mut e, &["EXEC"]) else { panic!("an array") };
    assert_eq!(done[..2], [Reply::Int(20), Reply::Int(3_000_001)]);
    assert!(matches!(&done[2], Reply::Error(e) if e.contains("OOM")), "what the keys have no room for: {:?}", done[2]);
}

use crate::{Client, Engine, Reply};
use bytes::Bytes;

fn run(e: &mut Engine, c: &mut Client, line: &str) -> Reply {
    let args: Vec<Bytes> = redis_proto::split_args(line.as_bytes()).expect("quoting").into_iter().map(Bytes::from).collect();
    e.call(c, &args).unwrap_reply()
}

fn bulk(s: &str) -> Reply {
    Reply::bulk(s)
}

fn err(r: &Reply) -> &str {
    match r {
        Reply::Error(e) => e,
        other => panic!("expected an error, got {other:?}"),
    }
}

/// Every line of the compat script runs (no hangs, no crashes). Set ROLL_SCRIPT_TRACE=1 to print
/// the replies.
#[test]
fn compat_script_runs() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../redis-server/tests/compat/scripting.txt");
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let trace = std::env::var("ROLL_SCRIPT_TRACE").is_ok();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') || line.contains('{') && line.contains("*") {
            continue;
        }
        let line = line.strip_prefix('!').map_or(line, |l| l.split_once(' ').map_or(l, |(_, rest)| rest));
        if trace {
            eprintln!("> {line}");
        }
        let r = run(&mut e, &mut c, line);
        if trace {
            eprintln!("{r:?}");
        }
    }
}

#[test]
fn eval_basics() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    assert_eq!(run(&mut e, &mut c, "EVAL \"return 1\" 0"), Reply::Int(1));
    assert_eq!(run(&mut e, &mut c, "EVAL \"return {KEYS[1], ARGV[1]}\" 1 k a"), Reply::Array(vec![bulk("k"), bulk("a")]));
    assert_eq!(run(&mut e, &mut c, "EVAL \"return redis.call('SET', KEYS[1], ARGV[1])\" 1 k v"), Reply::Ok);
    assert_eq!(run(&mut e, &mut c, "GET k"), bulk("v"));
    assert_eq!(run(&mut e, &mut c, "EVAL \"return 3.99\" 0"), Reply::Int(3));
    assert_eq!(run(&mut e, &mut c, "EVAL \"return nil\" 0"), Reply::Nil);
    let r = run(&mut e, &mut c, "EVAL \"error('boom')\" 0");
    assert!(err(&r).starts_with("ERR user_script:1: boom script: "), "{r:?}");
    let r = run(&mut e, &mut c, "EVAL \"return redis.call('LPUSH', 'k', 'x')\" 0");
    assert!(err(&r).starts_with("WRONGTYPE "), "{r:?}");
}

#[test]
fn script_cache() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let sha = run(&mut e, &mut c, "SCRIPT LOAD \"return 'x'\"");
    let Reply::Bulk(sha) = sha else { panic!() };
    let sha = String::from_utf8(sha.to_vec()).unwrap();
    assert_eq!(run(&mut e, &mut c, &format!("EVALSHA {sha} 0")), bulk("x"));
    assert_eq!(run(&mut e, &mut c, &format!("EVALSHA {} 0", sha.to_uppercase())), bulk("x"));
    assert_eq!(run(&mut e, &mut c, &format!("SCRIPT EXISTS {sha} nope")), Reply::Array(vec![Reply::Int(1), Reply::Int(0)]));
    assert_eq!(run(&mut e, &mut c, "SCRIPT FLUSH"), Reply::Ok);
    assert!(err(&run(&mut e, &mut c, &format!("EVALSHA {sha} 0"))).starts_with("NOSCRIPT"));
}

#[test]
fn eval_scripts_are_evicted_after_500() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let loaded = run(&mut e, &mut c, "SCRIPT LOAD \"return 'kept'\"");
    for i in 0..600 {
        run(&mut e, &mut c, &format!("EVAL \"return {i}\" 0"));
    }
    assert_eq!(e.scripting.cached_scripts(), 501);
    assert_eq!(e.stats.evicted_scripts, 100);
    let Reply::Bulk(sha) = loaded else { panic!() };
    let sha = String::from_utf8(sha.to_vec()).unwrap();
    assert_eq!(run(&mut e, &mut c, &format!("EVALSHA {sha} 0")), bulk("kept"));
}

#[test]
fn script_writes_replicate_as_multi_exec() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    e.take_effects();
    run(&mut e, &mut c, "EVAL \"redis.call('SET', 'a', 1) redis.call('INCR', 'a') return 1\" 0");
    let effects: Vec<Vec<Bytes>> = e.take_effects().into_iter().map(|f| f.args).collect();
    let names: Vec<String> = effects.iter().map(|a| String::from_utf8_lossy(&a[0]).to_lowercase()).collect();
    assert_eq!(names, ["multi", "set", "incr", "exec"]);

    run(&mut e, &mut c, "EVAL \"redis.call('SET', 'b', 1) return 1\" 0");
    let effects = e.take_effects();
    assert_eq!(effects.len(), 1, "a single write isn't wrapped");

    run(&mut e, &mut c, "EVAL \"redis.set_repl(redis.REPL_NONE) redis.call('SET', 'c', 1) return 1\" 0");
    assert!(e.take_effects().is_empty());
    assert_eq!(run(&mut e, &mut c, "GET c"), bulk("1"));

    run(&mut e, &mut c, "EVAL \"return redis.call('GET', 'a')\" 0");
    assert!(e.take_effects().is_empty(), "reads don't replicate");
}

#[test]
fn read_only_scripts() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let r = run(&mut e, &mut c, "EVAL_RO \"return redis.call('SET', 'k', 'v')\" 0");
    assert!(err(&r).starts_with("ERR Write commands are not allowed from read-only scripts."), "{r:?}");
    let r = run(&mut e, &mut c, "EVAL \"#!lua flags=no-writes\nreturn redis.call('PUBLISH', 'c', 'm')\" 0");
    assert!(err(&r).starts_with("ERR Write commands are not allowed"), "{r:?}");
    let r = run(&mut e, &mut c, "EVAL_RO \"#!lua\nreturn 1\" 0");
    assert_eq!(err(&r), "ERR Can not execute a script with write flag using *_ro command.");
    assert_eq!(run(&mut e, &mut c, "EVAL_RO \"#!lua flags=no-writes\nreturn 1\" 0"), Reply::Int(1));
}

#[test]
fn replica_and_oom_flags() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    e.replica = true;
    assert_eq!(err(&run(&mut e, &mut c, "EVAL \"#!lua\nreturn 1\" 0")), "READONLY You can't write against a read only replica.");
    assert_eq!(run(&mut e, &mut c, "EVAL \"#!lua flags=no-writes\nreturn 1\" 0"), Reply::Int(1));
    let r = run(&mut e, &mut c, "EVAL \"return redis.call('SET', 'k', 'v')\" 0");
    assert!(err(&r).starts_with("READONLY"), "{r:?}");
    e.replica = false;

    run(&mut e, &mut c, "SET filler xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
    run(&mut e, &mut c, "CONFIG SET maxmemory 1");
    assert!(err(&run(&mut e, &mut c, "EVAL \"#!lua\nreturn 1\" 0")).starts_with("OOM"));
    assert_eq!(run(&mut e, &mut c, "EVAL \"#!lua flags=allow-oom\nreturn 1\" 0"), Reply::Int(1));
    let r = run(&mut e, &mut c, "EVAL \"return redis.call('SET', 'k', 'v')\" 0");
    assert!(err(&r).starts_with("OOM"), "{r:?}");
    // Reads and DEL still work.
    assert_eq!(run(&mut e, &mut c, "EVAL \"return redis.call('DEL', 'filler')\" 0"), Reply::Int(1));
    run(&mut e, &mut c, "CONFIG SET maxmemory 0");
}

#[test]
fn sandbox() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let r = run(&mut e, &mut c, "EVAL \"x = 1\" 0");
    assert!(err(&r).contains("Attempt to modify a readonly table"), "{r:?}");
    let r = run(&mut e, &mut c, "EVAL \"return nosuch\" 0");
    assert!(err(&r).contains("Script attempted to access nonexistent global variable 'nosuch'"), "{r:?}");
    let r = run(&mut e, &mut c, "EVAL \"return type(io)\" 0");
    assert!(err(&r).contains("nonexistent global variable 'io'"), "{r:?}");
}

#[test]
fn functions() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let lib = "FUNCTION LOAD \"#!lua name=mylib\nredis.register_function('myfunc', function(keys, args) return {keys[1], args[1]} end)\nredis.register_function{function_name='ro', callback=function() return redis.call('GET', 'k') end, flags={'no-writes'}}\"";
    assert_eq!(run(&mut e, &mut c, lib), bulk("mylib"));
    assert_eq!(run(&mut e, &mut c, "FCALL myfunc 1 a b"), Reply::Array(vec![bulk("a"), bulk("b")]));
    assert_eq!(run(&mut e, &mut c, "FCALL MYFUNC 1 a b"), Reply::Array(vec![bulk("a"), bulk("b")]));
    assert_eq!(run(&mut e, &mut c, "FCALL_RO ro 0"), Reply::Nil);
    assert_eq!(err(&run(&mut e, &mut c, "FCALL_RO myfunc 0")), "ERR Can not execute a script with write flag using *_ro command.");
    assert_eq!(err(&run(&mut e, &mut c, "FCALL nope 0")), "ERR Function not found");
    assert_eq!(err(&run(&mut e, &mut c, lib)), "ERR Library 'mylib' already exists");
    assert_eq!(run(&mut e, &mut c, &lib.replace("LOAD", "LOAD REPLACE")), bulk("mylib"));
    assert_eq!(e.scripting.functions_count(), 2);
    let effects = e.take_effects();
    assert!(effects.iter().any(|f| String::from_utf8_lossy(&f.args[0]).eq_ignore_ascii_case("function")), "FUNCTION LOAD replicates");
    assert_eq!(run(&mut e, &mut c, "FUNCTION DELETE mylib"), Reply::Ok);
    assert_eq!(err(&run(&mut e, &mut c, "FCALL myfunc 0")), "ERR Function not found");
}

/// Whatever a script makes of a value that is in itself, or in another many times, has an end.
#[test]
fn what_a_script_hands_over_has_an_end() {
    let mut e = Engine::standalone();
    let mut c = Client::new(1);
    let mut eval = |script: &str| e.call(&mut c, &[Bytes::from_static(b"EVAL"), Bytes::from(script.to_string()), Bytes::from_static(b"0")]).unwrap_reply();
    let twice = "local t={1} for i=1,60 do t={t,t} end";
    for (script, text) in [
        ("local t={} t[1]=t return t", "ERR reached lua stack limit"),
        ("local t={} t[1]=t t[2]=t return t", "ERR reached lua stack limit"),
        ("local t={} local u={1,{2,t}} t[1]=u t[2]=u return t", "ERR reached lua stack limit"),
        ("local t={} t.map={a=t,b=t} return t", "ERR reached lua stack limit"),
        ("redis.setresp(3) local t={} t.set={[t]=true,[{t}]=true} return t", "ERR reached lua stack limit"),
        ("local t={1} for i=1,60 do t={map={a=t,b=t}} end return t", "ERR the script has run, but its answer takes"),
        ("local s=string.rep('x',1048576) local t={} for i=1,2000 do t[i]=s end return t", "ERR the script has run, but its answer takes"),
        ("local s=string.rep('x',1048576) local t={} for i=1,2000 do t[i]={err=s} end return t", "ERR the script has run, but its answer takes"),
        ("local s=string.rep('x',1048576) local t={} for i=1,2000 do t[i]=s end return redis.call('EXISTS',unpack(t))", "OOM the command's arguments"),
        ("local t={} t[1]=t t[2]=t return cjson.encode(t)", "ERR user_script:1: Cannot serialise, excessive nesting"),
        (&format!("{twice} return cjson.encode(t)"), "ERR user_script:1: Cannot serialise number: the text is too long"),
        ("local t={1,1,1,1,1,1,1,1} for i=1,14 do t={t,t,t,t,t,t,t,t} end return cmsgpack.pack(t)", "ERR user_script:1: MessagePack pack: the result is too long"),
    ] {
        let r = eval(script);
        assert!(err(&r).starts_with(text), "{script}: {}", format!("{r:?}").chars().take(200).collect::<String>());
        assert_eq!(eval("local t={1} return {t,t,{t}}"), Reply::Array(vec![Reply::Array(vec![Reply::Int(1)]), Reply::Array(vec![Reply::Int(1)]), Reply::Array(vec![Reply::Array(vec![Reply::Int(1)])])]));
    }
    // What an answer doesn't show isn't copied either, and a text in JSON is asked for as long as it gets.
    let at = std::time::Instant::now();
    for (script, n) in [
        ("local s=string.rep('x',10000000) local e={err='x',source=s,line=s} local t={} for i=1,100000 do t[i]=e end return t", 100_000),
        ("redis.setresp(3) local s=string.rep('x',10000000) local e={verbatim_string={format=s,string='x'}} local t={} for i=1,100000 do t[i]=e end return t", 100_000),
    ] {
        assert!(matches!(eval(script), Reply::Array(a) if a.len() == n), "{script}");
    }
    assert!(err(&eval("return cjson.encode({string.rep('\\1', 50*1048576)})")).contains("the text is too long"));
    assert_eq!(eval("return #cjson.encode({string.rep('\\1', 40*1048576)})"), Reply::Int(4 + 6 * (40 << 20)));
    assert!(at.elapsed().as_secs() < 60, "{:?}", at.elapsed());
    assert!(matches!(eval("local t={} for i=1,100000 do t[i]=i end return {t,t,t}"), Reply::Array(a) if a.len() == 3));
    assert!(matches!(eval("local t={} t[1]=t return #cmsgpack.pack(t)"), Reply::Int(_)), "as deep as MessagePack goes");
}

/// The debugger shows such a value too.
#[test]
fn the_debugger_shows_a_value_that_is_in_itself() {
    use redis_lua::*;
    unsafe {
        let vm = super::vm::Vm::new(super::vm::Flavor::Eval);
        let code = b"local t={} for i=1,8 do t[i]=t end local s=string.rep('x',100000) for i=9,1e5 do t[i]=s end return t";
        assert_eq!(luaL_loadbuffer(vm.l, code.as_ptr().cast(), code.len(), c"t".as_ptr()), 0);
        assert_eq!(lua_pcall(vm.l, 0, 1, 0), 0);
        let (mut out, top) = (Vec::new(), lua_gettop(vm.l));
        super::ldb::cat_value(&mut out, vm.l, -1);
        assert!(out.starts_with(b"{") && out.len() < 64 << 20 && lua_gettop(vm.l) == top, "{}", out.len());
    }
}

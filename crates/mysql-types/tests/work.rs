//! What functions take of their statement: memory before they build something, and time.

use mysql_types::func::{Arg, resolve};
use mysql_types::{Collation, Env, Error, Host, Kind, Result, Type, Value, Work};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Tests that count what is allocated, one at a time.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

const MB: usize = 1 << 20;

#[derive(Default)]
struct Statement {
    held: AtomicUsize,
    most: usize,
    killed: AtomicBool,
}

impl Host for Statement {
    fn take(&self, bytes: usize) -> Result<()> {
        if self.held.fetch_add(bytes, Relaxed) + bytes > self.most {
            self.held.fetch_sub(bytes, Relaxed);
            return Err(Error::new(1041, "Out of memory"));
        }
        Ok(())
    }
    fn give(&self, bytes: usize) {
        assert!(self.held.fetch_sub(bytes, Relaxed) >= bytes, "more is given back than was taken");
    }
    fn taken(&self) -> usize {
        self.held.load(Relaxed)
    }
    fn tick(&self) -> Result<()> {
        if self.killed.load(Relaxed) { Err(Error::new(1317, "Query execution was interrupted")) } else { Ok(()) }
    }
}

fn statement(most: usize) -> (Arc<Statement>, Env) {
    let s = Arc::new(Statement { most, ..Statement::default() });
    (s.clone(), Env { work: Work::on(s), max_allowed_packet: 1 << 30, ..Env::default() })
}

fn arg(v: &Value) -> Arg {
    match v {
        Value::Bytes(b) => Arg::of(Type::varchar(b.len() as u32, Collation::DEFAULT)),
        Value::Json(_) => Arg::of(Type::new(Kind::Json)),
        _ => Arg::of(Type::new(Kind::BigInt)),
    }
}

fn call(name: &str, args: &[Value], env: &mut Env) -> Result<Value> {
    resolve(name, args.iter().map(arg).collect(), env)?.eval(args, env)
}

fn text(s: impl Into<String>) -> Value {
    Value::bytes(s.into())
}

fn list(one: &str, n: usize) -> Value {
    text(format!("[{}{one}]", format!("{one},").repeat(n)))
}

#[test]
fn nothing_large_is_built_that_there_is_no_memory_for() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let long = || text("a'".repeat(3 * MB));
    let n = Value::Int(60 * MB as i64);
    let numbers = || list("1", 2 * MB);
    let paths = |n: usize| std::iter::once(numbers()).chain(std::iter::repeat_n(text("$"), n)).collect::<Vec<_>>();
    let deep = text(format!("{}{}{}", "[".repeat(90), "1,".repeat(200_000) + "1", "]".repeat(90)));
    let asked: Vec<(&str, Vec<Value>)> = vec![
        ("repeat", vec![text("a"), n.clone()]),
        ("space", vec![n.clone()]),
        ("lpad", vec![text("a"), n.clone(), text("bc")]),
        ("rpad", vec![text("a"), n, text("bc")]),
        ("concat", vec![long(); 4]),
        ("concat_ws", vec![text(","), long(), long(), long(), long()]),
        ("make_set", vec![Value::Int(15), long(), long(), long(), long()]),
        ("export_set", vec![Value::Int(5), long(), text("")]),
        ("replace", vec![long(), text("a"), text("a longer one")]),
        ("regexp_replace", vec![long(), text("a"), text("a longer one")]),
        ("insert", vec![long(), Value::Int(1), Value::Int(0), text("b".repeat(15 * MB))]),
        ("hex", vec![text("a".repeat(12 * MB))]),
        ("to_base64", vec![text("a".repeat(15 * MB))]),
        ("quote", vec![text("'".repeat(10 * MB))]),
        ("weight_string", vec![text("a".repeat(12 * MB))]),
        ("upper", vec![text("a".repeat(24 * MB))]),
        ("reverse", vec![text("a".repeat(24 * MB))]),
        ("date_format", vec![text("2024-01-01"), text("%W".repeat(3 * MB))]),
        ("aes_encrypt", vec![text("a".repeat(24 * MB)), text("k")]),
        ("uncompress", vec![call("compress", &[text("a".repeat(60 * MB))], &mut Env::default()).unwrap()]),
        ("json_length", vec![numbers()]),
        ("json_valid", vec![numbers()]),
        ("json_extract", paths(8)),
        ("json_keys", vec![text(format!("{{{}}}", (0..500_000).map(|i| format!("\"{i:09}\":1")).collect::<Vec<_>>().join(",")))]),
        ("json_quote", vec![text("\u{1}".repeat(5 * MB))]),
        ("json_pretty", vec![deep]),
        ("json_array", vec![long(); 4]),
        ("json_set", vec![list("1", MB / 2), text("$[0]"), text("b".repeat(16 * MB))]),
        ("json_merge_preserve", vec![list("1", MB / 4); 4]),
        ("json_search", vec![list("\"a\"", MB / 2), text("all"), text("a")]),
    ];
    const MOST: usize = 20 * MB;
    for (name, args) in asked {
        let (s, mut env) = statement(MOST);
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let said = call(name, &args, &mut env).map(|v| v.heap_size());
        let most = (PEAK.load(Relaxed) - before) as usize;
        assert_eq!(said.map_err(|e| e.code), Err(1041), "{name}");
        // Vectors may be twice as large as what is in them.
        assert!(most < 2 * MOST, "{name} took {} MB of the {} there are", most / MB, MOST / MB);
        assert_eq!(s.held.load(Relaxed), 0, "{name} gives back what it took");
    }
}

/// A call that goes through a megabyte in one piece, or makes several, lets others have its thread before it begins, once.
#[test]
fn others_have_the_thread_before_a_long_text() {
    /// If there is room, and in any case.
    #[derive(Default)]
    struct Aside([AtomicUsize; 2]);
    impl Host for Aside {
        fn take(&self, _: usize) -> Result<()> {
            Ok(())
        }
        fn give(&self, _: usize) {}
        fn taken(&self) -> usize {
            0
        }
        fn tick(&self) -> Result<()> {
            Ok(())
        }
        fn aside_if_there_is_room(&self) -> Result<()> {
            self.0[0].fetch_add(1, Relaxed);
            Ok(())
        }
        fn aside(&self) -> Result<()> {
            self.0[1].fetch_add(1, Relaxed);
            Ok(())
        }
    }
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    for (bytes, times) in [(MB / 2, [0, 0]), (MB, [1, 0]), (16 * MB, [0, 1])] {
        let host = Arc::new(Aside::default());
        let mut env = Env { work: Work::on(host.clone()), max_allowed_packet: 1 << 30, ..Env::default() };
        call("quote", &[text("'".repeat(bytes))], &mut env).unwrap();
        let seen = || host.0.each_ref().map(|n| n.swap(0, Relaxed));
        assert_eq!(seen(), times, "QUOTE of {bytes}");
        let from = Type::varchar(bytes as u32, Collation::DEFAULT);
        mysql_types::cast::convert_lossy(&text("x".repeat(bytes)), &from, Collation::by_name("latin1_swedish_ci").unwrap(), &mut env).unwrap();
        assert_eq!(seen(), times, "CONVERT of {bytes}");
    }
    // What the call before went aside for is over.
    let host = Arc::new(Aside::default());
    let mut env = Env { work: Work::on(host.clone()), max_allowed_packet: 1 << 30, ..Env::default() };
    call("length", &[text("x".repeat(16 * MB))], &mut env).unwrap();
    call("repeat", &[text("a"), Value::Int(4 * MB as i64)], &mut env).unwrap();
    assert_eq!(host.0.each_ref().map(|n| n.load(Relaxed)), [1, 1], "LENGTH and REPEAT");
    // Once, also where the check comes before the text.
    let host = Arc::new(Aside::default());
    let mut env = Env { work: Work::on(host.clone()), max_allowed_packet: 1 << 30, ..Env::default() };
    call("export_set", &[Value::Int(1), text("x".repeat(16 * MB)), text(""), text(","), Value::Int(2)], &mut env).unwrap();
    assert_eq!(host.0.each_ref().map(|n| n.load(Relaxed)), [0, 1], "EXPORT_SET");
    // And before a long one is made of a short one.
    for (n, times) in [(MB, [0, 0]), (4 * MB, [1, 0]), (60 * MB, [1, 0])] {
        let host = Arc::new(Aside::default());
        let mut env = Env { work: Work::on(host.clone()), max_allowed_packet: 1 << 30, ..Env::default() };
        call("repeat", &[text("a"), Value::Int(n as i64)], &mut env).unwrap();
        assert_eq!(host.0.each_ref().map(|n| n.load(Relaxed)), times, "REPEAT to {n}");
    }
}

#[test]
fn a_value_holds_its_memory_until_its_last_copy_is_gone() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let (s, mut env) = statement(usize::MAX);
    let held = || s.held.load(Relaxed);
    let a = call("repeat", &[text("ab"), Value::Int(MB as i64)], &mut env).unwrap();
    assert_eq!(held(), 2 * MB);
    // A part of it takes nothing of its own, and keeps all of it.
    let part = call("substring", &[a.clone(), Value::Int(3)], &mut env).unwrap();
    drop(a);
    assert_eq!((held(), part.heap_size()), (2 * MB, 2 * MB - 2));
    drop(part);
    assert_eq!(held(), 0);
    // However small a part is, it keeps all of it, and says so. Whoever keeps the part has a text of its own instead.
    let a = call("repeat", &[text("ab"), Value::Int(MB as i64)], &mut env).unwrap();
    for (name, args) in [("left", vec![Value::Int(300_000)]), ("right", vec![Value::Int(300_000)]), ("substring", vec![Value::Int(3), Value::Int(300_000)])] {
        let a = a.clone();
        let mut part = call(name, &[&[a.clone()][..], &args].concat(), &mut env).unwrap();
        assert_eq!((held(), part.heap_size(), part.holds()), (2 * MB, 300_000, 2 * MB), "{name}");
        // So does a part of the part.
        let nested = call("left", &[part.clone(), Value::Int(299_999)], &mut env).unwrap();
        assert_eq!((nested.heap_size(), nested.holds()), (299_999, 2 * MB), "{name}");
        part.keep();
        assert_eq!((part.heap_size(), part.holds()), (300_000, 300_000), "{name}");
    }
    drop(a);
    assert_eq!(held(), 0);
    let doc = call("json_array", &[text("x".repeat(MB)), Value::Int(1)], &mut env).unwrap();
    let counted = held();
    assert!((MB..2 * MB).contains(&counted), "{counted}");
    let copy = doc.clone();
    drop(doc);
    assert_eq!(held(), counted);
    // What outlives the statement isn't part of it.
    let own = copy.own();
    assert_eq!((held(), own.heap_size() > MB), (0, true));
    // Small ones aren't worth counting.
    let small = call("concat", &[text("a"), text("b")], &mut env).unwrap();
    assert_eq!((held(), small), (0, text("ab")));
}

#[test]
fn a_long_call_ends_when_its_statement_does() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let a = |n: usize| text("a".repeat(n));
    let objects = |k: &str| list(&format!("{{\"{k}\":1}}"), 20_000);
    let long: Vec<(&str, Vec<Value>)> = vec![
        ("json_overlaps", vec![objects("a"), objects("b")]),
        ("json_contains", vec![objects("a"), objects("b")]),
        ("json_schema_valid", vec![text(r#"{"items":{"enum":[1,2,3,4,5,6,7,8,9,{"a":2}]}}"#), objects("a")]),
        ("like", vec![a(100_000), text(format!("%{}_b%", "a".repeat(20_000)))]),
        ("like", vec![a(MB), text(format!("%{}b%", "a".repeat(1000)))]),
        ("locate", vec![text(format!("{}b", "a".repeat(1000))), a(MB)]),
        ("regexp_instr", vec![a(100_000), text("(?=(a*)*b)"), Value::Int(1)]),
        ("regexp_replace", vec![a(MB), text("a"), text("b")]),
        ("compress", vec![a(MB)]),
        ("json_length", vec![list("1", MB)]),
    ];
    for (name, args) in long {
        let (s, mut env) = statement(usize::MAX);
        s.killed.store(true, Relaxed);
        assert_eq!(call(name, &args, &mut env).map_err(|e| e.code), Err(1317), "{name}");
        assert_eq!(s.held.load(Relaxed), 0, "{name}");
    }
}

/// What took more than a minute before: each grows with its input now, not with its square.
#[test]
fn searches_take_as_long_as_their_input() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let a = |n: usize| "a".repeat(n);
    let mut env = Env::default();
    let began = std::time::Instant::now();
    let mut yes = |name: &str, args: &[Value]| call(name, args, &mut env).unwrap();
    assert_eq!(yes("locate", &[text(a(60_000) + "b"), text(a(200_000) + "B")]), Value::Int(140_001));
    assert_eq!(yes("like", &[text(a(200_000)), text(format!("%{}b%", a(20_000)))]), Value::Int(0));
    assert_eq!(yes("json_overlaps", &[list("1", 60_000), list("2", 60_000)]), Value::Int(0));
    assert_eq!(yes("json_contains", &[text(format!("[{}1]", "2,".repeat(60_000))), list("1", 60_000)]), Value::Int(1));
    assert_eq!(yes("substring_index", &[text(a(200_000)), text(a(100)), Value::Int(-1000)]).heap_size(), 99_900);
    assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
}

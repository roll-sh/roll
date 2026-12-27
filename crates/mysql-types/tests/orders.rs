//! Each collation of utf8mb4 and utf8mb3 beside a MySQL 8.4.13 (tools/orders.py): how it orders some
//! thousand words, their weights, what is equal, LIKE, LOCATE and REPLACE, and both cases; Japanese and Chinese
//! beside it over words of their own, too.
//!
//! And that no order changes once it is out: indexes are kept in it. `tests/orders/keys.txt` has a sum of
//! each collation's keys, and `ROLL_KEYS=add` only adds those that aren't there.

use mysql_types::codec::{KeyPart, Prefix, encode_key};
use mysql_types::collation::Like;
use mysql_types::func::{Arg, resolve};
use mysql_types::{Collation, Env, Kind, Type, Value};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::PathBuf;

fn file(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/orders").join(name)
}

fn call(name: &str, args: &[&[u8]], c: Collation) -> Value {
    let env = &mut Env { max_allowed_packet: 1 << 30, ..Env::default() };
    let args_of = args.iter().map(|_| Arg::of(Type::string(Kind::LongText, u32::MAX, c))).collect();
    let values: Vec<Value> = args.iter().map(|a| Value::bytes(a.to_vec())).collect();
    resolve(name, args_of, env).unwrap().eval(&values, env).unwrap()
}

fn text(v: Value) -> String {
    match v {
        Value::Bytes(b) => String::from_utf8(b.to_vec()).unwrap(),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        v => panic!("{v:?}"),
    }
}

fn md5(s: &str) -> String {
    text(call("md5", &[s.as_bytes()], Collation::BINARY))
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, b| { write!(s, "{b:02X}").unwrap(); s })
}

/// The words, and beside each a part of it, the letters now and then in another case or without accent.
fn words(of: &str) -> Vec<(String, String)> {
    let all = std::fs::read_to_string(file(of)).unwrap().replace('\u{b7}', " ");
    all.lines().map(|l| l.split_once('\t').map(|(w, p)| (w.into(), p.into())).unwrap()).collect()
}

/// Whether they are equal, LIKE '%part%', LOCATE and REPLACE.
fn compared(c: Collation, w: &str, p: &str) -> [String; 4] {
    let like = Like::new(format!("%{}%", p.replace(['%', '_'], "")).as_bytes(), Some('\\'), c);
    let (w, p) = (w.as_bytes(), p.as_bytes());
    [(c.eq(w, p) as u8).to_string(), (like.matches(w) as u8).to_string(), text(call("locate", &[p, w], c)), hex(text(call("replace", &[w, p, b"."], c)).as_bytes())]
}

fn ours(c: Collation, words: &[(String, String)]) -> [String; 4] {
    let w = |n: usize| words[n].0.as_bytes();
    let mut order: Vec<usize> = (0..words.len()).collect();
    order.sort_by(|&a, &b| c.compare(w(a), w(b)).then(a.cmp(&b)));
    let key = |n: usize| { let mut k = Vec::new(); c.sort_key(w(n), &mut k); k };
    let mut by_key: Vec<(Vec<u8>, usize)> = (0..words.len()).map(|n| (key(n), n)).collect();
    by_key.sort();
    assert!(by_key.iter().map(|k| k.1).eq(order.iter().copied()), "{}: its keys sort otherwise than it does", c.name());
    let listed = |f: &dyn Fn(usize) -> String| md5(&(0..words.len()).map(f).collect::<Vec<_>>().join(","));
    [
        md5(&order.iter().map(usize::to_string).collect::<Vec<_>>().join(",")),
        listed(&|n| hex(&c.weight_string(w(n)))),
        listed(&|n| compared(c, &words[n].0, &words[n].1).concat()),
        listed(&|n| format!("{}:{}", hex(&c.upper(w(n))), hex(&c.lower(w(n))))),
    ]
}

/// What a difference is about: `ROLL_ORDER=utf8mb4_unicode_ci cargo test --test orders shown -- --nocapture`
#[test]
fn shown() {
    let Ok(name) = std::env::var("ROLL_ORDER") else { return };
    let (c, words) = (Collation::by_name(&name).unwrap(), words(&std::env::var("ROLL_WORDS").unwrap_or("words.txt".into())));
    for (n, (w, p)) in words.iter().enumerate() {
        println!("{name}|{n}|{}|{}|{}|{}", compared(c, w, p).join("|"), hex(&c.weight_string(w.as_bytes())), hex(&c.upper(w.as_bytes())), hex(&c.lower(w.as_bytes())));
    }
}

fn is_eastern(c: Collation) -> bool {
    c.name().contains("_ja_") || c.name().contains("_zh_")
}

fn unicodes() -> impl Iterator<Item = Collation> {
    Collation::all().iter().copied().filter(|c| c.name().starts_with("utf8mb"))
}

#[test]
fn every_order_is_the_servers() {
    let mut wrong = Vec::new();
    for (of, orders) in [("words.txt", "orders.txt"), ("east.txt", "east-orders.txt")] {
        let (words, theirs) = (words(of), std::fs::read_to_string(file(orders)).unwrap());
        let theirs: BTreeMap<&str, Vec<&str>> = theirs.lines().map(|l| l.split_once(' ').unwrap()).map(|(n, l)| (n, l.split(' ').collect())).collect();
        for c in unicodes().filter(|c| of == "words.txt" || theirs.contains_key(c.name())) {
            let (is, was) = (ours(c, &words), &theirs[c.name()]);
            for (n, what) in ["order", "weights", "comparisons", "cases"].iter().enumerate() {
                if is[n] != was[n] {
                    wrong.push(format!("{of} in {}: {what}", c.name()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn no_order_changes_once_it_is_out() {
    let (words, east) = (words("words.txt"), words("east.txt"));
    let mut kept = std::fs::read_to_string(file("keys.txt")).unwrap_or_default();
    let known: BTreeMap<String, String> = kept.lines().map(|l| l.split_once(' ').unwrap()).map(|(n, k)| (n.into(), k.into())).collect();
    for c in unicodes() {
        let own: &[_] = if is_eastern(c) { &east } else { &[] };
        let sum = md5(&words.iter().chain(own).map(|w| { let mut k = Vec::new(); c.sort_key(w.0.as_bytes(), &mut k); hex(&k) }).collect::<Vec<_>>().join(","));
        match known.get(c.name()) {
            Some(was) => assert_eq!(*was, sum, "{}: kept indexes are in the order it had. It needs another version of its keys, and those indexes to be made anew", c.name()),
            None if std::env::var("ROLL_KEYS").is_ok_and(|m| m == "add") => writeln!(kept, "{} {sum}", c.name()).unwrap(),
            None => panic!("{} is new: ROLL_KEYS=add", c.name()),
        }
    }
    if kept.lines().count() > known.len() {
        std::fs::write(file("keys.txt"), kept).unwrap();
    }
}

/// An index of a column's first letters finds what comparing the whole texts finds.
#[test]
fn an_index_of_first_weights_is_in_the_order_of_whole_texts() {
    let all = [words("words.txt"), words("east.txt")];
    for c in Collation::all().iter().copied().filter(|c| c.charset().name().starts_with("utf8mb") || c.name().starts_with("latin1")) {
        let mut its: Vec<Vec<u8>> = all[..1 + is_eastern(c) as usize].iter().flatten().map(|(w, _)| c.charset().encode(w)).collect();
        its.sort_by(|a, b| c.compare(a, b));
        for n in 1..4 {
            let part = KeyPart { ty: Type::string(Kind::VarChar, 40, c), prefix: Some(Prefix::Weights(n)), desc: false };
            let key = |w: &Vec<u8>| { let mut k = Vec::new(); encode_key(&Value::bytes(w.clone()), &part, &mut k).unwrap(); k };
            for (a, b) in its.iter().zip(&its[1..]) {
                let (x, y) = (key(a), key(b));
                assert!(if c.eq(a, b) { x == y } else { x <= y }, "{}({n}): {:?} and {:?}", c.name(), String::from_utf8_lossy(a), String::from_utf8_lossy(b));
            }
        }
    }
}

/// LIKE 'ab%' reads a range of an index: none that matches is outside of it, in any language.
#[test]
fn what_begins_alike_has_keys_that_begin_alike() {
    let all = [words("words.txt"), words("east.txt")];
    let (mut matched, mut useful) = (0, 0);
    for c in Collation::all().iter().copied().filter(|c| c.charset().name().starts_with("utf8mb") || c.name().starts_with("latin1")) {
        let bytes = |s: &str| c.charset().encode(s);
        let words = all[..1 + is_eastern(c) as usize].concat();
        let keys: Vec<(Vec<u8>, Vec<u8>)> = words.iter().map(|(w, _)| bytes(w)).map(|w| { let mut k = Vec::new(); c.sort_key(&w, &mut k); (w, k) }).collect();
        for (n, (w, _)) in words.iter().enumerate().step_by(7) {
            // Its first letters as they are, and in the other case.
            let first: String = w.chars().take(1 + n % 3).collect();
            for p in [first.clone(), first.to_uppercase(), first.to_lowercase(), format!("{first} ")] {
                let p = p.replace(['%', '_'], "");
                let like = Like::new(&bytes(&format!("{p}%")), Some('\\'), c);
                assert_eq!(like.prefix(), (bytes(&p), false));
                let mut from = Vec::new();
                c.prefix_key(&bytes(&p), usize::MAX, &mut from);
                useful += !from.is_empty() as usize;
                for (w, key) in keys.iter().skip(n % 40).step_by(40).chain([&keys[n]]) {
                    if like.matches(w) {
                        matched += 1;
                        assert!(key.starts_with(&from), "{}: '{p}%' finds {:?}, whose key isn't in its range", c.name(), String::from_utf8_lossy(w));
                    }
                }
            }
        }
    }
    assert!(matched > 50_000 && useful > 80_000, "{matched} matches, {useful} ranges");
}

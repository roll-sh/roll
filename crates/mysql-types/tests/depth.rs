//! No document has more than 100 arrays and objects in one another, whatever makes it: everything that goes through
//! one calls itself for each of them, and so does freeing it. At 100 all of it runs on a small stack, optimised or not.

use mysql_types::agg::{self, Aggregate};
use mysql_types::func::{Arg, resolve};
use mysql_types::json::MAX_DEPTH;
use mysql_types::{Collation, Doc, Env, Error, Json, Kind, Type, Value, cast, codec};
use std::sync::Arc;

/// Less than the 384 KB the engine has left at least when it calls a function. Measured, at 100: 71 KB optimised at
/// most (JSON_MERGE_PATCH), 279 KB not (JSON_VALID). JSON_SCHEMA_VALID asks for its own.
const STACK: usize = if cfg!(debug_assertions) { 320 << 10 } else { 128 << 10 };

fn text(object: bool, n: usize) -> String {
    let (open, close) = if object { (r#"{"a": "#, "}") } else { ("[", "]") };
    format!("{}1{}", open.repeat(n), close.repeat(n))
}

fn document(object: bool, n: usize) -> Value {
    Value::Json(Arc::new(Json::parse(&text(object, n)).unwrap().try_into().unwrap()))
}

fn string(s: &str) -> (Type, Value) {
    (Type::string(Kind::LongText, u32::MAX, Collation::DEFAULT), Value::str(s))
}

fn call(name: &str, args: Vec<(Type, Value)>) -> Result<Value, Error> {
    let env = &mut Env { max_allowed_packet: 1 << 30, ..Env::default() };
    let (types, values): (Vec<Arg>, Vec<Value>) = args.into_iter().map(|(t, v)| (Arg::of(t), v)).unzip();
    resolve(name, types, env)?.eval(&values, env)
}

fn aggregate(name: &str, d: Value) -> Result<Value, Error> {
    let env = &mut Env { max_allowed_packet: 1 << 30, ..Env::default() };
    let json = Type::new(Kind::Json);
    let mut args = vec![(string("k").0, string("k").1), (json, d)];
    if name == "json_arrayagg" {
        args.remove(0);
    }
    let (types, values): (Vec<Arg>, Vec<Value>) = args.into_iter().map(|(t, v)| (Arg::of(t), v)).unzip();
    let f = Aggregate::new(agg::by_name(name).unwrap(), &types, None, env)?;
    let mut state = f.state();
    state.add(&f, &values, env)?;
    state.finish(&f, env)
}

fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(STACK).spawn(f).unwrap().join().unwrap();
}

/// Each of them puts a document into an array or an object.
fn makers(object: bool, n: usize) -> Vec<(String, Result<Value, Error>)> {
    let json = || (Type::new(Kind::Json), document(object, n));
    let mut out: Vec<(String, Result<Value, Error>)> = vec![
        ("json_array".into(), call("json_array", vec![json()])),
        ("json_object".into(), call("json_object", vec![string("k"), json()])),
        ("json_extract".into(), call("json_extract", vec![json(), string("$"), string("$")])),
        ("json_merge_preserve".into(), call("json_merge_preserve", vec![string("[]"), json()]).map(|v| if object { v } else { Value::Null })),
        ("json_merge_patch".into(), call("json_merge_patch", vec![string("{}"), string(&format!(r#"{{"k": {}}}"#, text(object, n)))])),
        ("a text".into(), cast::cast(&string(&format!("[{}]", text(object, n))).1, &string("").0, &Type::new(Kind::Json), &mut Env::default())),
    ];
    for (name, to, path) in [("json_set", "[]", "$[0]"), ("json_insert", "{}", "$.k"), ("json_replace", "[1]", "$[0]"), ("json_array_append", "[]", "$"), ("json_array_insert", "[]", "$[0]")] {
        out.push((name.into(), call(name, vec![string(to), string(path), json()])));
    }
    for name in ["json_arrayagg", "json_objectagg"] {
        out.push((name.into(), aggregate(name, document(object, n))));
    }
    out
}

#[test]
fn whatever_makes_a_document_makes_no_deeper_one() {
    on_a_small_stack(|| {
        for object in [false, true] {
            for (name, made) in makers(object, MAX_DEPTH - 1) {
                made.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            }
            for (name, made) in makers(object, MAX_DEPTH) {
                // (An array isn't put into another one by it.)
                if name == "json_merge_preserve" && !object {
                    continue;
                }
                assert_eq!(made.map(|_| ()).unwrap_err().code, 3157, "{name}");
            }
        }
    });
}

/// The one way to a document refuses it, so a function that is new does; and what is stored isn't read as one.
#[test]
fn a_document_is_made_in_one_place() {
    let mut j = Json::Int(1);
    for _ in 0..MAX_DEPTH {
        j = Json::Array(vec![j]);
    }
    let mut stored = Vec::new();
    j.encode(&mut stored);
    assert!(Json::decode(&stored).is_some());
    assert!(Doc::try_from(j.clone()).is_ok());
    let j = Json::Array(vec![j]);
    stored.clear();
    j.encode(&mut stored);
    assert!(Json::decode(&stored).is_none());
    assert_eq!(Doc::try_from(j).map(|_| ()).unwrap_err().code, 3157);
}

#[test]
fn the_deepest_runs_on_a_small_stack() {
    on_a_small_stack(|| {
        for object in [false, true] {
            let json = || (Type::new(Kind::Json), document(object, MAX_DEPTH));
            let its = text(object, MAX_DEPTH);
            let schema = string(r##"{"items": {"$ref": "#"}, "properties": {"a": {"$ref": "#"}}}"##);
            for (name, args) in [
                ("json_depth", vec![json()]), ("json_pretty", vec![json()]), ("json_unquote", vec![json()]), ("json_valid", vec![string(&its)]), ("json_length", vec![json()]),
                ("json_extract", vec![json(), string("$**.a")]), ("json_search", vec![json(), string("all"), string("%")]), ("json_contains", vec![json(), json()]),
                ("json_overlaps", vec![json(), json()]), ("member of", vec![json(), json()]), ("json_merge_preserve", vec![json(), json()]), ("json_merge_patch", vec![json(), json()]),
                ("json_set", vec![json(), string("$.b"), json()]), ("json_remove", vec![json(), string("$.a")]), ("json_storage_free", vec![json()]), ("json_schema_valid", vec![schema, json()]),
            ] {
                if let Err(e) = call(name, args) {
                    assert!(matches!(e.code, 3157 | 1235), "{name}: {e:?}");
                }
            }
            let (d, t) = (document(object, MAX_DEPTH), Type::new(Kind::Json));
            let Value::Json(j) = &d else { unreachable!() };
            assert_eq!(j.to_string(), its);
            let copy = (***j).clone();
            assert!(j.compare(&copy).is_eq());
            let mut row = Vec::new();
            codec::encode(std::slice::from_ref(&d), std::slice::from_ref(&t), &mut row);
            let mut back = Vec::new();
            codec::decode(&row.into(), &[t], &[0], &mut back).unwrap();
            assert_eq!(back, [Some(d)]);
        }
    });
}

//! Scripts that have much memory in Lua are told to whoever runs the server.

use bytes::Bytes;
use redis_engine::{Client, Engine, Reply};

fn holds(e: &mut Engine, mb: usize) -> Option<usize> {
    let script = format!("local held = {{}} for i = 1, {mb} do held[i] = string.rep('x', 1048576) .. i end held = nil collectgarbage() return 1");
    let args = ["EVAL", &script, "0"].map(|a| Bytes::copy_from_slice(a.as_bytes()));
    assert_eq!(e.call(&mut Client::new(1), &args).unwrap_reply(), Reply::Int(1));
    e.scripting.most_to_log().map(|bytes| bytes >> 20)
}

/// By the most there was, not by what's left; once, until a script has half as much again.
#[test]
fn a_script_with_much_memory_is_logged_once() {
    let mut e = Engine::standalone();
    assert_eq!(holds(&mut e, 20), None);
    let first = holds(&mut e, 60).expect("it's logged");
    assert!((60..100).contains(&first), "{first} MB");
    assert_eq!(holds(&mut e, 60), None);
    let more = holds(&mut e, 200).expect("far more is logged at once");
    assert!((200..320).contains(&more), "{more} MB");
    assert_eq!(holds(&mut e, 20), None);
}

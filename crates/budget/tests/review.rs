//! rv-worker on 53935d5dad: says what should hold, and fails where it doesn't.

use budget::Who;
use budget::cores::Cores;
use std::time::Duration;

/// Many databases that each do a little do much: then their owner is there, and another isn't alone.
#[test]
fn who_does_much_in_small_pieces_is_there() {
    let cores = Cores::new(2);
    let small: Vec<_> = (0..31).map(|n| cores.runs(&Who::new("a", &format!("a{n}")))).collect();
    let other = cores.runs(&Who::new("b", "b"));
    for _ in 0..200 {
        // Each works 0.4 ms of 5: 2.5 cores altogether.
        small.iter().for_each(|r| r.did(Duration::from_micros(400)));
        other.had(Duration::from_millis(3));
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("small: b is alone: {}, a is heavy: {}", other.is_alone(), small[0].is_heavy());
    assert!(!other.is_alone(), "a had two and a half cores all the time");
}

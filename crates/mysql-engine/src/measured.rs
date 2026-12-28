//! For measuring only: what is taken of a stack between one place that asks for it and the next.
#![allow(dead_code)]
use std::collections::HashMap;
use std::panic::Location;
use std::sync::{LazyLock, Mutex};

pub static MODE: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("ROLL_STACK").ok().filter(|m| m == "tight" || m == "table"));
static KNOWN: LazyLock<Mutex<HashMap<(&'static Location<'static>, usize), (usize, usize)>>> = LazyLock::new(Default::default);
const NEAR: usize = 16 << 10;
const PAINT: u8 = 0xa5;

pub fn stack<T>(mode: &str, at: &'static Location<'static>, least: usize, more: usize, f: impl FnOnce() -> T) -> T {
    if mode == "tight" {
        return stacker::grow(least / 2, f);
    }
    let times = {
        let mut known = KNOWN.lock().unwrap();
        let k = known.entry((at, least)).or_default();
        k.0 += 1;
        k.0
    };
    // Twice what it asks for is looked at, to see by how much one goes past it.
    let look = 2 * least;
    stacker::grow(more.max(look + (256 << 10)), || {
        if times > 3_000 && times % 64 != 0 {
            return f();
        }
        let here = 0u8;
        let top = std::ptr::from_ref(&here).cast_mut().wrapping_sub(NEAR);
        let bottom = top.wrapping_sub(look);
        unsafe { std::ptr::write_bytes(bottom, PAINT, look) };
        let out = f();
        let below = unsafe { std::slice::from_raw_parts(bottom, look) };
        let left = below.chunks(1024).take_while(|c| c.iter().all(|b| *b == PAINT)).count() * 1024;
        let took = if left >= look { 0 } else { NEAR + look - left };
        let mut known = KNOWN.lock().unwrap();
        let k = known.entry((at, least)).or_default();
        if took > k.1 + (2 << 10) {
            k.1 = took;
            eprintln!("ST {at} {} {}", least >> 10, took >> 10);
        }
        out
    })
}

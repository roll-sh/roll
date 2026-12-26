//! Whether two texts are close enough to compare line by line. A line diff is for edits: it says
//! little about two texts that share hardly a line. Everything that compares two versions of a
//! file asks [`comparable`] first, but for the diffs shown of many files at once (`far.rs` has this
//! limit too, and is faster for texts close to it).

use std::collections::HashMap;

/// Two texts more lines apart than this (removed and added together) aren't compared.
pub const MAX_APART: usize = 20_000;
/// How many equal lines the search for it may walk over.
const MAX_WALKED: usize = 200_000_000;

/// Whether `old` and `new` are at most [`MAX_APART`] lines apart. A short text always is, and so is
/// one with lines only added, or only removed, in one place.
pub fn comparable(old: &[u8], new: &[u8]) -> bool {
    apart_within(old, new, MAX_APART)
}

fn apart_within(old: &[u8], new: &[u8], max: usize) -> bool {
    let mut ids: HashMap<&[u8], u32> = HashMap::new();
    let mut lines = |text| <[u8]>::split_inclusive(text, |&c| c == b'\n').map(|l| {
        let next = ids.len() as u32;
        *ids.entry(l).or_insert(next)
    }).collect::<Vec<u32>>();
    let (a, b) = (lines(old), lines(new));
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[same..], &b[same..]);
    let same = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - same], &b[..b.len() - same]);
    if a.is_empty() || b.is_empty() || a.len() + b.len() <= max {
        return true;
    }
    if a.len().abs_diff(b.len()) > max {
        return false;
    }
    // Myers' greedy search: `far[k]` is how far into `a` the furthest path on diagonal `k`
    // (`max + 1` in) is with `d` lines apart.
    let mut far = vec![0usize; 2 * max + 3];
    let mut walked = 0;
    for d in 0..=max {
        for k in (max + 1 - d..=max + 1 + d).step_by(2) {
            let mut x = if k == max + 1 - d || (k != max + 1 + d && far[k - 1] < far[k + 1]) { far[k + 1] } else { far[k - 1] + 1 };
            // Its place in `b`; off the texts' ends, there's nothing to walk.
            let y = x + (max + 1) - k;
            if x < a.len() && y < b.len() {
                let on = a[x..].iter().zip(&b[y..]).take_while(|(x, y)| x == y).count();
                walked += on;
                x += on;
            }
            far[k] = x;
            if x >= a.len() && x + (max + 1) - k >= b.len() {
                return true;
            }
        }
        if walked > MAX_WALKED {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: usize, of: impl Fn(usize) -> String) -> String {
        (0..n).map(|i| of(i) + "\n").collect()
    }

    #[test]
    fn close_texts_are_compared_however_long_and_far_ones_never() {
        let is = |a: &str, b: &str| comparable(a.as_bytes(), b.as_bytes());
        let long = lines(100_000, |i| i.to_string());
        assert!(is("", "") && is("", &long) && is(&long, "") && is(&long, &long));
        assert!(is(&long, &format!("first\n{long}last\n")), "a line at each end");
        assert!(is(&long, &lines(100_000, |i| if i % 100 == 0 { format!("{i}, edited") } else { i.to_string() })), "a thousand spread over it");
        assert!(is(&lines(9_000, |i| i.to_string()), &lines(9_000, |i| format!("{i}'"))), "a short one, all of it");
        assert!(!is("one\n", &long), "all of a long one");
        let (a, b) = (lines(5_000, |i| i.to_string()), lines(5_000, |i| (4_999 - i).to_string()));
        assert!(!apart_within(a.as_bytes(), b.as_bytes(), 500), "the same lines in another order");
        // It says so as the search does: exactly `max` apart, and one more.
        let (a, b) = (lines(50, |i| i.to_string()), lines(50, |i| if i % 10 == 0 { "x".into() } else { i.to_string() }));
        assert!(apart_within(a.as_bytes(), b.as_bytes(), 10) && !apart_within(a.as_bytes(), b.as_bytes(), 9));
    }
}

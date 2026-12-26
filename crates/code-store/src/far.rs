//! The diff of two long texts that are far apart, in bounded time. diffy's takes seconds for one large
//! generated file: how long grows with the square of the lines between the two. This one is a
//! shortest diff too, many times faster there, and it stops where it would take long.

use crate::apart::MAX_APART;
use std::collections::HashMap;
use std::fmt::Write;
use std::ops::Range;

/// The lines a change takes out of the old text, and those of the new one it puts there.
pub(crate) type Change = (Range<usize>, Range<usize>);

pub(crate) enum Far {
    /// Close enough for diffy's.
    Near,
    /// What changes, in order.
    Changes(Vec<Change>),
    /// Over [`MAX_APART`] lines apart, or it takes too long to say.
    Over,
}

#[derive(Clone, Copy)]
struct Limits {
    /// Texts up to so many lines apart are near.
    near: usize,
    apart: usize,
    /// What a comparison may take: a step is a path moved on by a line, or a line compared.
    steps: usize,
}

const LIMITS: Limits = Limits { near: 4_000, apart: MAX_APART, steps: 300_000_000 };

/// Compare two texts, each its lines.
pub(crate) fn compare(old: &[&str], new: &[&str]) -> Far {
    compare_within(old, new, LIMITS)
}

fn compare_within<'a>(old: &[&'a str], new: &[&'a str], limits: Limits) -> Far {
    let mut ids: HashMap<&'a str, u32> = HashMap::new();
    let mut numbers = |lines: &[&'a str]| -> Vec<u32> {
        let id = |l: &&'a str| {
            let next = ids.len() as u32;
            *ids.entry(*l).or_insert(next)
        };
        lines.iter().map(id).collect()
    };
    let (a, b) = (numbers(old), numbers(new));
    let (x, y) = trim(&a, &b, 0..a.len(), 0..b.len());
    let lines = x.len() + y.len();
    if x.is_empty() || y.is_empty() || lines <= limits.near {
        return Far::Near;
    }
    let paths = a.len() + b.len() + 3;
    let mut search = Search { a: &a, b: &b, down: vec![0; paths], up: vec![0; paths], left: limits.steps / 10 };
    if let Middle::Met(..) = search.middle(&x, &y, limits.near) {
        return Far::Near;
    }
    // Few lines are always compared, however far apart.
    let long = lines > limits.apart;
    if long && x.len().abs_diff(y.len()) > limits.apart {
        return Far::Over;
    }
    let (mut gone, mut came) = (vec![false; a.len()], vec![false; b.len()]);
    search.left = limits.steps;
    let mut parts = vec![(x, y)];
    while let Some((x, y)) = parts.pop() {
        let (x, y) = trim(&a, &b, x, y);
        let middle = if x.is_empty() || y.is_empty() { Middle::Spent } else { search.middle(&x, &y, limits.apart) };
        match middle {
            Middle::Met(i, j) => {
                parts.push((i..x.end, j..y.end));
                parts.push((x.start..i, y.start..j));
            }
            Middle::Apart => return Far::Over,
            Middle::Spent if search.left == 0 && long => return Far::Over,
            // Nothing left on one side; or no steps, and the rest of it is taken out and put in.
            Middle::Spent => {
                gone[x].fill(true);
                came[y].fill(true);
            }
        }
    }
    settle(&a, &mut gone);
    settle(&b, &mut came);
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let (x, y) = (i, j);
        i += gone[i.min(a.len())..].iter().take_while(|g| **g).count();
        j += came[j.min(b.len())..].iter().take_while(|c| **c).count();
        if (i, j) != (x, y) {
            changes.push((x..i, y..j));
        }
        (i, j) = (i + 1, j + 1);
    }
    Far::Changes(changes)
}

/// `x` of `a` and `y` of `b` without the lines both start with, and end with.
fn trim(a: &[u32], b: &[u32], mut x: Range<usize>, mut y: Range<usize>) -> Change {
    let same = a[x.clone()].iter().zip(&b[y.clone()]).take_while(|(x, y)| x == y).count();
    (x.start, y.start) = (x.start + same, y.start + same);
    let same = a[x.clone()].iter().rev().zip(b[y.clone()].iter().rev()).take_while(|(x, y)| x == y).count();
    (x.end, y.end) = (x.end - same, y.end - same);
    (x, y)
}

/// Moves each run of changed lines as far down as it says the same (the kept lines stay the same
/// ones, in order), and makes those that meet there one.
fn settle(ids: &[u32], changed: &mut [bool]) {
    let (mut start, mut end) = (0, 0);
    while end < ids.len() {
        if changed[end] {
            end += 1;
        } else if start < end && ids[start] == ids[end] {
            (changed[start], changed[end]) = (false, true);
            (start, end) = (start + 1, end + 1);
        } else {
            end += 1;
            start = end;
        }
    }
}

/// Where a search from both ends of a part got to.
enum Middle {
    /// They met here: a shortest diff goes through it.
    Met(usize, usize),
    /// They didn't, so the part's two sides are further apart than asked.
    Apart,
    /// There are no steps left.
    Spent,
}

/// Myers' search (An O(ND) Difference Algorithm, 1986), from both ends at once.
struct Search<'a> {
    a: &'a [u32],
    b: &'a [u32],
    /// How far into `a` the furthest path from the start, and from the end, is on each diagonal: a
    /// place in `a` less the one in `b`, plus `b`'s lines and one.
    down: Vec<i32>,
    up: Vec<i32>,
    left: usize,
}

impl Search<'_> {
    /// `x` of `a` against `y` of `b`, up to `apart` lines apart: neither is empty, and they start and
    /// end with different lines.
    fn middle(&mut self, x: &Range<usize>, y: &Range<usize>, apart: usize) -> Middle {
        let zero = self.b.len() as i32 + 1;
        let at = |k: i32| (k + zero) as usize;
        let (x0, x1, y0, y1) = (x.start as i32, x.end as i32, y.start as i32, y.end as i32);
        let (least, most) = (x0 - y1, x1 - y0);
        let odd = ((x0 - y0) - (x1 - y1)) % 2 != 0;
        // The diagonals each search is on, every other one from the lowest to the highest.
        let (mut down, mut up) = ((x0 - y0, x0 - y0), (x1 - y1, x1 - y1));
        self.down[at(down.0)] = x0;
        self.up[at(up.0)] = x1;
        // Each round is one more line from either end.
        for _ in 0..apart.div_ceil(2) {
            if !self.go(1 + (down.1 - down.0) / 2 + (up.1 - up.0) / 2) {
                return Middle::Spent;
            }
            down = widen(&mut self.down, down, (least, most), at, -1);
            for k in (down.0..=down.1).rev().step_by(2) {
                let from = self.down[at(k + 1)].max(self.down[at(k - 1)] + 1);
                let mut i = from;
                while i < x1 && i - k < y1 && self.a[i as usize] == self.b[(i - k) as usize] {
                    i += 1;
                }
                self.down[at(k)] = i;
                if odd && (up.0..=up.1).contains(&k) && self.up[at(k)] <= i {
                    return Middle::Met(i as usize, (i - k) as usize);
                }
                if i > from && !self.go(i - from) {
                    return Middle::Spent;
                }
            }
            up = widen(&mut self.up, up, (least, most), at, i32::MAX);
            for k in (up.0..=up.1).rev().step_by(2) {
                let from = self.up[at(k - 1)].min(self.up[at(k + 1)] - 1);
                let mut i = from;
                while i > x0 && i - k > y0 && self.a[i as usize - 1] == self.b[(i - k) as usize - 1] {
                    i -= 1;
                }
                self.up[at(k)] = i;
                if !odd && (down.0..=down.1).contains(&k) && i <= self.down[at(k)] {
                    return Middle::Met(i as usize, (i - k) as usize);
                }
                if i < from && !self.go(from - i) {
                    return Middle::Spent;
                }
            }
        }
        Middle::Apart
    }

    /// Whether there are steps left after so many.
    fn go(&mut self, steps: i32) -> bool {
        self.left = self.left.saturating_sub(steps as usize);
        self.left > 0
    }
}

/// The diagonals of a search's next round: one more on each side, within the part's. `none` stands
/// for the path there isn't yet, just past them.
fn widen(paths: &mut [i32], (low, high): (i32, i32), (least, most): (i32, i32), at: impl Fn(i32) -> usize, none: i32) -> (i32, i32) {
    let low = if low > least {
        paths[at(low - 2)] = none;
        low - 1
    } else {
        low + 1
    };
    let high = if high < most {
        paths[at(high + 2)] = none;
        high + 1
    } else {
        high - 1
    };
    (low, high)
}

/// `changes` as the hunks of a unified diff, written as diffy writes them (a blank line around a
/// change has no space before it).
pub(crate) fn hunks(old: &[&str], new: &[&str], changes: &[Change]) -> String {
    const AROUND: usize = 3;
    fn put(out: &mut String, sign: char, lines: &[&str]) {
        for l in lines {
            if sign != ' ' || *l != "\n" {
                out.push(sign);
            }
            out.push_str(l);
            if !l.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    let mut out = String::new();
    let mut rest = changes;
    while let Some(first) = rest.first() {
        // Changes whose lines around them meet are one hunk.
        let n = 1 + rest.windows(2).take_while(|w| w[1].0.start - w[0].0.end <= 2 * AROUND).count();
        let (hunk, later) = rest.split_at(n);
        let last = &hunk[n - 1];
        // Before the first change, and after the last one, both texts have the same lines.
        let (before, after) = (AROUND.min(first.0.start), AROUND.min(old.len() - last.0.end));
        let (x, y) = (first.0.start - before..last.0.end + after, first.1.start - before..last.1.end + after);
        let line = |r: &Range<usize>| r.start + usize::from(!r.is_empty());
        let _ = writeln!(out, "@@ -{},{} +{},{} @@", line(&x), x.len(), line(&y), y.len());
        let mut at = x.start;
        for (gone, came) in hunk {
            put(&mut out, ' ', &old[at..gone.start]);
            put(&mut out, '-', &old[gone.clone()]);
            put(&mut out, '+', &new[came.clone()]);
            at = gone.end;
        }
        put(&mut out, ' ', &old[at..x.end]);
        rest = later;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The new text a patch makes of the old one, each hunk just where it says and as long.
    fn apply(old: &[&str], hunks: &str) -> String {
        let (mut out, mut at) = (String::new(), 0);
        let mut left = (0, 0);
        let mut lines = hunks.split_inclusive('\n').peekable();
        while let Some(l) = lines.next() {
            if let Some(head) = l.strip_prefix("@@ -") {
                assert_eq!(left, (0, 0), "the hunk before it is whole");
                let n: Vec<usize> = head.split([',', ' ', '+', '@', '\n']).filter_map(|n| n.parse().ok()).collect();
                let start = n[0] - usize::from(n[1] > 0);
                out.extend(old[at..start].iter().copied());
                assert_eq!(out.split_inclusive('\n').count(), n[2] - usize::from(n[3] > 0), "its place in the new text");
                (at, left) = (start, (n[1], n[3]));
                continue;
            }
            let (sign, line) = if l == "\n" { (" ", l) } else { l.split_at(1) };
            let line = if lines.next_if(|l| l.starts_with('\\')).is_some() { &line[..line.len() - 1] } else { line };
            if sign != "+" {
                assert_eq!(old[at], line, "what it keeps or takes out is there");
                (at, left.0) = (at + 1, left.0 - 1);
            }
            if sign != "-" {
                out.push_str(line);
                left.1 -= 1;
            }
        }
        assert_eq!(left, (0, 0));
        out.extend(old[at..].iter().copied());
        out
    }

    fn lines(text: &str) -> Vec<&str> {
        text.split_inclusive('\n').collect()
    }

    fn changed(hunks: &str) -> usize {
        hunks.lines().filter(|l| l.starts_with(['+', '-'])).count()
    }

    #[test]
    fn a_diff_makes_the_new_text_and_is_a_shortest_one() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        for round in 0..1_500 {
            let (kinds, long) = ([1, 2, 3, 10, 200][round % 5], 1 + next(120));
            let mut text = |n: usize| (0..n).map(|_| ["\n".to_string(), "a\n".into(), "b\n".into()].into_iter().nth(next(kinds)).unwrap_or_else(|| format!("{}\n", next(kinds)))).collect::<Vec<_>>();
            let old = text(long);
            // Another text of the same lines, or this one with parts of it taken out, put in and moved.
            let mut new = if round % 3 == 0 { text(long) } else { old.clone() };
            for _ in 0..next(6) {
                let (from, n) = (next(new.len() + 1), next(20));
                let part: Vec<String> = new.drain(from..(from + n).min(new.len())).collect();
                if next(2) == 0 {
                    let to = next(new.len() + 1);
                    new.splice(to..to, part);
                }
            }
            let (mut old, mut new) = (old.concat(), new.concat());
            for (text, bare) in [(&mut old, next(4) == 0), (&mut new, next(4) == 0)] {
                if bare {
                    text.push_str("the end");
                }
            }
            let (a, b) = (lines(&old), lines(&new));
            let shortest = changed(&diffy::DiffOptions::new().set_context_len(0).create_patch(&old, &new).to_string()[..]) - 2;
            for steps in [usize::MAX, 50] {
                match compare_within(&a, &b, Limits { near: 0, apart: 1_000, steps }) {
                    Far::Changes(c) => {
                        let made = hunks(&a, &b, &c);
                        assert_eq!(apply(&a, &made), new, "{made}\nof {old:?}");
                        assert!(changed(&made) == shortest || steps == 50 && changed(&made) > shortest, "{made}\nof {old:?}\nto {new:?}");
                    }
                    Far::Near => assert!(in_one_place(&a, &b)),
                    Far::Over => panic!("few lines are always compared"),
                }
            }
        }
    }

    /// Whether one of the two is the other with lines put in, in one place at most.
    fn in_one_place(a: &[&str], b: &[&str]) -> bool {
        let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let end = a[same..].iter().rev().zip(b[same..].iter().rev()).take_while(|(x, y)| x == y).count();
        a.len().min(b.len()) == same + end
    }

    #[test]
    fn a_large_generated_file_is_compared_in_bounded_time() {
        let text = |n: usize, of: &dyn Fn(usize) -> usize| (0..n).map(|i| format!("{}\n", of(i))).collect::<String>();
        let is = |old: &str, new: &str, limits: Limits| compare_within(&lines(old), &lines(new), limits);
        // Every third line another one: far apart, and shown.
        let (old, new) = (text(6_300, &|i| i), text(6_300, &|i| if i % 3 == 0 { i + 10_000 } else { i }));
        let Far::Changes(c) = is(&old, &new, LIMITS) else { panic!("it's far apart, not too far") };
        assert_eq!(c.len(), 2_100);
        assert!(matches!(is(&old, &text(6_300, &|i| if i % 9 == 0 { i + 10_000 } else { i }), LIMITS), Far::Near), "700 edits are diffy's");
        // With the steps used up a long one has no diff, and a short one the rest of it as it was and is.
        let few = Limits { steps: 100_000, ..LIMITS };
        let (old, new) = (text(60_000, &|i| i % 7), text(60_000, &|i| (i * i) % 11));
        assert!(matches!(is(&old, &new, few), Far::Over));
        let (old, new) = (text(9_000, &|i| i % 7), text(9_000, &|i| (i * i) % 11));
        let Far::Changes(c) = is(&old, &new, few) else { panic!("few lines are always compared") };
        assert_eq!(apply(&lines(&old), &hunks(&lines(&old), &lines(&new), &c)), new);
        // The limit is on the lines between them.
        let (old, new) = (text(3_000, &|i| i), text(3_000, &|i| i + 1_500));
        assert!(matches!(is(&old, &new, Limits { near: 10, apart: 3_000, ..LIMITS }), Far::Changes(_)));
        assert!(matches!(is(&old, &new, Limits { near: 10, apart: 2_998, ..LIMITS }), Far::Over));
    }
}

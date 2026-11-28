//! pprof in and out, with no I/O (Cloud Profiler's and Pyroscope's format): a profile an
//! instance sent (gzip or not) read into one kind's value by stack, profiles merged, the merge as
//! a flamegraph tree or as a pprof again (`go tool pprof` reads it), and Pyroscope's push request
//! (`push.v1.PusherService/Push`) unwrapped into its profiles.
//!
//! The decoder is the OTLP reader's (`crate::otlp`): it walks the fields it needs, every length
//! checked against the bytes actually present, and nothing is sized from a count in the input.
//! Tables grow one element per field read, under caps of their own.

use crate::otlp::{Field, fields};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{BinaryHeap, HashMap};
use std::io::{Read, Write};

/// A profile as sent, at most (gzip or not).
pub const MAX_PROFILE: usize = 1 << 20;
/// A profile after its gzip, at most.
const MAX_RAW: u64 = 8 << 20;
/// Strings, functions, locations or samples one profile may have.
const MAX_TABLE: usize = 200_000;
/// Frames a stack keeps (from its root); a deeper one ends in `(deeper)`.
const MAX_DEPTH: usize = 128;
/// A frame's name, at most (characters).
const MAX_NAME: usize = 256;
/// Distinct stacks one profile keeps; the smallest of the rest are folded into `other`.
pub const MAX_STACKS: usize = 5_000;
/// Distinct stacks a merge keeps as it goes.
pub const MAX_MERGED: usize = 50_000;
/// Series and profiles one Pyroscope push may carry.
const MAX_PUSHED: usize = 32;

/// What a profile measures, as roll keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// CPU time (nanoseconds): pprof's `cpu`, else `wall`, else `samples` times its period.
    Cpu,
    /// Memory in use (bytes): pprof's `inuse_space` (Node's and Go's heap profiles).
    Heap,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "cpu" => Some(Kind::Cpu),
            "heap" => Some(Kind::Heap),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cpu => "cpu",
            Kind::Heap => "heap",
        }
    }

    /// Its pprof sample type and unit.
    pub fn sample_type(self) -> (&'static str, &'static str) {
        match self {
            Kind::Cpu => ("cpu", "nanoseconds"),
            Kind::Heap => ("inuse_space", "bytes"),
        }
    }
}

/// One kind's value by stack (frames from the root), names interned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stacks {
    names: Vec<String>,
    index: HashMap<String, u32>,
    stacks: HashMap<Vec<u32>, i64>,
}

impl Stacks {
    fn name(&mut self, n: &str) -> u32 {
        if let Some(&i) = self.index.get(n) {
            return i;
        }
        let i = self.names.len() as u32;
        self.names.push(n.to_string());
        self.index.insert(n.to_string(), i);
        i
    }

    /// `value` more for the stack (root first).
    pub fn add<'a>(&mut self, frames: impl IntoIterator<Item = &'a str>, value: i64) {
        if value <= 0 {
            return;
        }
        let stack: Vec<u32> = frames.into_iter().map(|f| self.name(f)).collect();
        let v = self.stacks.entry(stack).or_insert(0);
        *v = v.saturating_add(value);
    }

    /// Another profile's stacks added to these.
    pub fn merge(&mut self, other: &Stacks) {
        for (stack, v) in &other.stacks {
            let frames: Vec<&str> = stack.iter().map(|&i| other.names[i as usize].as_str()).collect();
            self.add(frames, *v);
        }
        if self.stacks.len() > 2 * MAX_MERGED {
            self.bound(MAX_MERGED);
        }
    }

    /// At most `max` stacks: the largest, the rest as one `other` stack.
    pub fn bound(&mut self, max: usize) {
        if self.stacks.len() <= max {
            return;
        }
        let mut all: Vec<(Vec<u32>, i64)> = self.stacks.drain().collect();
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let rest: i64 = all[max - 1..].iter().fold(0i64, |s, (_, v)| s.saturating_add(*v));
        all.truncate(max - 1);
        self.stacks = all.into_iter().collect();
        let other = self.name("other");
        let v = self.stacks.entry(vec![other]).or_insert(0);
        *v = v.saturating_add(rest);
    }

    pub fn total(&self) -> i64 {
        self.stacks.values().fold(0i64, |s, v| s.saturating_add(*v))
    }

    pub fn len(&self) -> usize {
        self.stacks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stacks.is_empty()
    }

    /// Each stack's frames (root first) and value, largest first.
    pub fn each(&self) -> Vec<(Vec<&str>, i64)> {
        let mut out: Vec<(Vec<&str>, i64)> = self.stacks.iter().map(|(s, v)| (s.iter().map(|&i| self.names[i as usize].as_str()).collect(), *v)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

/// Its bytes without their gzip (when they start with gzip's magic), at most [`MAX_RAW`].
pub fn ungzip(b: &[u8]) -> anyhow::Result<Cow<'_, [u8]>> {
    if !b.starts_with(&[0x1f, 0x8b]) {
        return Ok(Cow::Borrowed(b));
    }
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(b).take(MAX_RAW + 1).read_to_end(&mut raw).map_err(|e| anyhow::anyhow!("its gzip: {e}"))?;
    anyhow::ensure!(raw.len() as u64 <= MAX_RAW, "a profile is at most {} MiB unpacked", MAX_RAW >> 20);
    Ok(Cow::Owned(raw))
}

/// Each varint of a packed (or single, unpacked) repeated field.
fn varints(f: Field<'_>, out: &mut Vec<u64>) -> anyhow::Result<()> {
    match f {
        Field::Varint(v) => out.push(v),
        Field::Bytes(b) => {
            let mut r = fields(b);
            while !r.done() {
                out.push(r.varint()?);
            }
        }
        _ => anyhow::bail!("a repeated number of the wrong wire type"),
    }
    anyhow::ensure!(out.len() <= MAX_DEPTH * 64, "a sample with too many numbers");
    Ok(())
}

fn push_capped<T>(v: &mut Vec<T>, x: T, what: &str) -> anyhow::Result<()> {
    anyhow::ensure!(v.len() < MAX_TABLE, "a profile with over {MAX_TABLE} {what}");
    v.push(x);
    Ok(())
}

/// A pprof `ValueType`'s type and unit (string table indexes).
fn value_type(b: &[u8]) -> anyhow::Result<(u64, u64)> {
    let (mut t, mut u) = (0, 0);
    let mut r = fields(b);
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (1, Field::Varint(v)) => t = v,
            (2, Field::Varint(v)) => u = v,
            _ => {}
        }
    }
    Ok((t, u))
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_NAME).collect()
}

/// A pprof `Profile` (gzip or not): its kind and its stacks, at most [`MAX_STACKS`].
pub fn decode(b: &[u8]) -> anyhow::Result<(Kind, Stacks)> {
    let raw = ungzip(b)?;
    let (mut types, mut samples, mut locations, mut functions, mut strings) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut period_type, mut period) = (None, 0i64);
    let mut r = fields(&raw);
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (1, Field::Bytes(v)) => push_capped(&mut types, value_type(v)?, "sample types")?,
            (2, Field::Bytes(v)) => push_capped(&mut samples, v, "samples")?,
            (4, Field::Bytes(v)) => push_capped(&mut locations, v, "locations")?,
            (5, Field::Bytes(v)) => push_capped(&mut functions, v, "functions")?,
            (6, Field::Bytes(v)) => push_capped(&mut strings, v, "strings")?,
            (11, Field::Bytes(v)) => period_type = Some(value_type(v)?),
            (12, Field::Varint(v)) => period = v as i64,
            _ => {}
        }
    }
    let s = |i: u64| strings.get(i as usize).map(|b| String::from_utf8_lossy(b)).unwrap_or_default();
    let named: Vec<(String, String)> = types.iter().map(|&(t, u)| (s(t).into_owned(), s(u).into_owned())).collect();
    let find = |name: &str| named.iter().position(|(t, _)| t == name);
    // Which value, and what to multiply it by (a sample count by its period's nanoseconds).
    let (kind, at, times) = if let Some(i) = find("inuse_space").or_else(|| find("space")) {
        (Kind::Heap, i, 1)
    } else if let Some(i) = find("cpu").or_else(|| find("wall")) {
        (Kind::Cpu, i, 1)
    } else if let (Some(i), Some((_, unit))) = (find("samples"), period_type.map(|(t, u)| (s(t), s(u)))) {
        anyhow::ensure!(unit == "nanoseconds" && period > 0, "a samples profile without a period in nanoseconds");
        (Kind::Cpu, i, period)
    } else {
        anyhow::bail!("not a CPU profile (cpu, wall or samples) or a heap profile (inuse_space): {}", named.iter().map(|(t, u)| format!("{t}/{u}")).collect::<Vec<_>>().join(", "));
    };
    // Functions' names by id.
    let mut names: HashMap<u64, String> = HashMap::new();
    for f in functions {
        let (mut id, mut name, mut system) = (0, 0, 0);
        let mut r = fields(f);
        while let Some((n, fl)) = r.next()? {
            match (n, fl) {
                (1, Field::Varint(v)) => id = v,
                (2, Field::Varint(v)) => name = v,
                (3, Field::Varint(v)) => system = v,
                _ => {}
            }
        }
        let n = if name != 0 { s(name) } else { s(system) };
        names.insert(id, clip(if n.is_empty() { "(unknown)" } else { &n }));
    }
    // Locations' frames by id: a location's lines are its inlined functions, the caller last.
    let mut frames: HashMap<u64, Vec<String>> = HashMap::new();
    for l in locations {
        let (mut id, mut address, mut lines) = (0, 0, Vec::new());
        let mut r = fields(l);
        while let Some((n, fl)) = r.next()? {
            match (n, fl) {
                (1, Field::Varint(v)) => id = v,
                (3, Field::Varint(v)) => address = v,
                (4, Field::Bytes(line)) => {
                    let mut lr = fields(line);
                    while let Some((ln, lf)) = lr.next()? {
                        if let (1, Field::Varint(fid)) = (ln, lf) {
                            anyhow::ensure!(lines.len() < MAX_DEPTH, "a location with too many lines");
                            lines.push(names.get(&fid).cloned().unwrap_or_else(|| "(unknown)".into()));
                        }
                    }
                }
                _ => {}
            }
        }
        if lines.is_empty() {
            lines.push(format!("0x{address:x}"));
        }
        lines.reverse();
        frames.insert(id, lines);
    }
    let mut out = Stacks::default();
    let (mut ids, mut values) = (Vec::new(), Vec::new());
    for sample in samples {
        ids.clear();
        values.clear();
        let mut r = fields(sample);
        while let Some((n, f)) = r.next()? {
            match n {
                1 => varints(f, &mut ids)?,
                2 => varints(f, &mut values)?,
                _ => {}
            }
        }
        let Some(&v) = values.get(at) else { continue };
        let v = (v as i64).saturating_mul(times);
        // The leaf is first: the stack is read from its end.
        let mut stack: Vec<&str> = Vec::new();
        'walk: for id in ids.iter().rev() {
            for f in frames.get(id).map(|f| f.as_slice()).unwrap_or(&[]) {
                if stack.len() == MAX_DEPTH - 1 {
                    stack.push("(deeper)");
                    break 'walk;
                }
                stack.push(f.as_str());
            }
        }
        out.add(stack, v);
        if out.stacks.len() > 2 * MAX_STACKS {
            out.bound(MAX_STACKS);
        }
    }
    out.bound(MAX_STACKS);
    Ok((kind, out))
}

// ── out ──

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn field_varint(out: &mut Vec<u8>, n: u64, v: u64) {
    varint(out, n << 3);
    varint(out, v);
}

fn field_bytes(out: &mut Vec<u8>, n: u64, b: &[u8]) {
    varint(out, n << 3 | 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// The stacks as a pprof `Profile` of one sample type (the kind's), gzip'd: a function and a
/// location a name.
pub fn encode(kind: Kind, stacks: &Stacks, time_ns: u64) -> Vec<u8> {
    let mut strings: Vec<&str> = vec![""];
    let (ty, unit) = kind.sample_type();
    strings.extend([ty, unit]);
    let mut p = Vec::new();
    let mut vt = Vec::new();
    field_varint(&mut vt, 1, 1);
    field_varint(&mut vt, 2, 2);
    field_bytes(&mut p, 1, &vt);
    for (stack, v) in stacks.each() {
        let mut sample = Vec::new();
        let mut ids = Vec::new();
        for f in stack.iter().rev() {
            varint(&mut ids, u64::from(stacks.index[*f]) + 1);
        }
        field_bytes(&mut sample, 1, &ids);
        let mut vals = Vec::new();
        varint(&mut vals, v as u64);
        field_bytes(&mut sample, 2, &vals);
        field_bytes(&mut p, 2, &sample);
    }
    for (i, name) in stacks.names.iter().enumerate() {
        let id = i as u64 + 1;
        let mut line = Vec::new();
        field_varint(&mut line, 1, id);
        let mut loc = Vec::new();
        field_varint(&mut loc, 1, id);
        field_bytes(&mut loc, 4, &line);
        field_bytes(&mut p, 4, &loc);
        let mut f = Vec::new();
        field_varint(&mut f, 1, id);
        field_varint(&mut f, 2, strings.len() as u64);
        field_varint(&mut f, 3, strings.len() as u64);
        field_bytes(&mut p, 5, &f);
        strings.push(name);
    }
    for s in &strings {
        field_bytes(&mut p, 6, s.as_bytes());
    }
    field_varint(&mut p, 9, time_ns);
    field_bytes(&mut p, 11, &vt);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&p).expect("writing to a Vec");
    gz.finish().expect("writing to a Vec")
}

// ── a flamegraph ──

/// A flamegraph's frame: its own value, its subtree's, and its callees (largest first).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Node {
    pub name: String,
    #[serde(rename = "self")]
    pub own: i64,
    pub total: i64,
    pub children: Vec<Node>,
}

struct Trie {
    name: u32,
    own: i64,
    total: i64,
    children: HashMap<u32, usize>,
}

/// The stacks as a tree under `root`, at most `max` frames named: the largest subtrees first,
/// and what's left of each frame's callees one `other` child.
pub fn flamegraph(stacks: &Stacks, max: usize) -> Node {
    let mut t = vec![Trie { name: u32::MAX, own: 0, total: 0, children: HashMap::new() }];
    for (stack, &v) in &stacks.stacks {
        let mut at = 0;
        t[0].total = t[0].total.saturating_add(v);
        for &f in stack {
            let next = match t[at].children.get(&f) {
                Some(&n) => n,
                None => {
                    t.push(Trie { name: f, own: 0, total: 0, children: HashMap::new() });
                    let n = t.len() - 1;
                    t[at].children.insert(f, n);
                    n
                }
            };
            at = next;
            t[at].total = t[at].total.saturating_add(v);
        }
        t[at].own = t[at].own.saturating_add(v);
    }
    // The largest frames first, each one's parent before it.
    let mut kept = vec![false; t.len()];
    kept[0] = true;
    let mut heap: BinaryHeap<(i64, std::cmp::Reverse<usize>)> = t[0].children.values().map(|&c| (t[c].total, std::cmp::Reverse(c))).collect();
    let mut n = 0;
    while n < max {
        let Some((_, std::cmp::Reverse(c))) = heap.pop() else { break };
        kept[c] = true;
        n += 1;
        heap.extend(t[c].children.values().map(|&g| (t[g].total, std::cmp::Reverse(g))));
    }
    fn build(t: &[Trie], kept: &[bool], names: &[String], at: usize) -> Node {
        let mut children: Vec<Node> = Vec::new();
        let mut other = 0i64;
        for &c in t[at].children.values() {
            if kept[c] {
                children.push(build(t, kept, names, c));
            } else {
                other = other.saturating_add(t[c].total);
            }
        }
        children.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.name.cmp(&b.name)));
        if other > 0 {
            children.push(Node { name: "other".into(), own: other, total: other, children: Vec::new() });
        }
        let name = if at == 0 { "root".to_string() } else { names[t[at].name as usize].clone() };
        Node { name, own: t[at].own, total: t[at].total, children }
    }
    build(&t, &kept, &stacks.names, 0)
}

// ── Pyroscope's push ──

/// One series of a Pyroscope `PushRequest`: its labels and its profiles (each a pprof).
#[derive(Debug, PartialEq)]
pub struct Pushed<'a> {
    pub labels: Vec<(String, String)>,
    pub profiles: Vec<&'a [u8]>,
}

/// A `push.v1.PushRequest` (series at 1; a series' labels at 1, its samples at 2; a sample's
/// `raw_profile` at 1), at most [`MAX_PUSHED`] series of [`MAX_PUSHED`] profiles.
pub fn push_request(b: &[u8]) -> anyhow::Result<Vec<Pushed<'_>>> {
    let mut out = Vec::new();
    let mut r = fields(b);
    while let Some((n, f)) = r.next()? {
        let (1, Field::Bytes(series)) = (n, f) else { continue };
        anyhow::ensure!(out.len() < MAX_PUSHED, "a push with over {MAX_PUSHED} series");
        let mut p = Pushed { labels: Vec::new(), profiles: Vec::new() };
        let mut sr = fields(series);
        while let Some((sn, sf)) = sr.next()? {
            match (sn, sf) {
                (1, Field::Bytes(label)) if p.labels.len() < MAX_PUSHED => {
                    let (mut k, mut v) = (String::new(), String::new());
                    let mut lr = fields(label);
                    while let Some((ln, lf)) = lr.next()? {
                        match (ln, lf) {
                            (1, Field::Bytes(x)) => k = clip(&String::from_utf8_lossy(x)),
                            (2, Field::Bytes(x)) => v = clip(&String::from_utf8_lossy(x)),
                            _ => {}
                        }
                    }
                    p.labels.push((k, v));
                }
                (2, Field::Bytes(sample)) => {
                    let mut xr = fields(sample);
                    while let Some((xn, xf)) = xr.next()? {
                        if let (1, Field::Bytes(raw)) = (xn, xf) {
                            anyhow::ensure!(p.profiles.len() < MAX_PUSHED, "a series with over {MAX_PUSHED} profiles");
                            anyhow::ensure!(raw.len() <= MAX_PROFILE, "a profile is at most 1 MiB");
                            p.profiles.push(raw);
                        }
                    }
                }
                _ => {}
            }
        }
        out.push(p);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pprof of `types` with one sample a stack (leaf first), each with `values`, and a period
    /// (its type, its unit, how much) when there's one.
    pub(crate) fn profile(types: &[(&str, &str)], samples: &[(&[&str], &[i64])], period: Option<(&str, &str, u64)>) -> Vec<u8> {
        let mut strings: Vec<String> = vec![String::new()];
        let idx = |s: &str, strings: &mut Vec<String>| match strings.iter().position(|x| x == s) {
            Some(i) => i as u64,
            None => {
                strings.push(s.to_string());
                strings.len() as u64 - 1
            }
        };
        let mut p = Vec::new();
        for (t, u) in types {
            let mut vt = Vec::new();
            field_varint(&mut vt, 1, idx(t, &mut strings));
            field_varint(&mut vt, 2, idx(u, &mut strings));
            field_bytes(&mut p, 1, &vt);
        }
        let mut funcs: Vec<String> = Vec::new();
        for (stack, values) in samples {
            let mut s = Vec::new();
            for f in stack.iter() {
                let id = match funcs.iter().position(|x| x == f) {
                    Some(i) => i as u64 + 1,
                    None => {
                        funcs.push(f.to_string());
                        funcs.len() as u64
                    }
                };
                // Unpacked, as some writers do.
                field_varint(&mut s, 1, id);
            }
            let mut vals = Vec::new();
            for v in values.iter() {
                varint(&mut vals, *v as u64);
            }
            field_bytes(&mut s, 2, &vals);
            field_bytes(&mut p, 2, &s);
        }
        for (i, f) in funcs.iter().enumerate() {
            let id = i as u64 + 1;
            let mut line = Vec::new();
            field_varint(&mut line, 1, id);
            let mut loc = Vec::new();
            field_varint(&mut loc, 1, id);
            field_bytes(&mut loc, 4, &line);
            field_bytes(&mut p, 4, &loc);
            let mut func = Vec::new();
            field_varint(&mut func, 1, id);
            field_varint(&mut func, 2, idx(f, &mut strings));
            field_bytes(&mut p, 5, &func);
        }
        if let Some((t, u, n)) = period {
            let mut vt = Vec::new();
            field_varint(&mut vt, 1, idx(t, &mut strings));
            field_varint(&mut vt, 2, idx(u, &mut strings));
            field_bytes(&mut p, 11, &vt);
            field_varint(&mut p, 12, n);
        }
        for s in &strings {
            field_bytes(&mut p, 6, s.as_bytes());
        }
        p
    }

    #[test]
    fn profiles_merge_into_one_tree() {
        let node = [("samples", "count"), ("wall", "nanoseconds"), ("cpu", "nanoseconds")];
        let a = profile(&node, &[(&["parse", "handle", "main"], &[1, 10, 7]), (&["handle", "main"], &[1, 5, 3])], None);
        let (kind, sa) = decode(&a).unwrap();
        assert_eq!((kind, sa.total()), (Kind::Cpu, 10), "cpu is read over wall");
        // A samples-only profile counts its period's nanoseconds (gzip'd here); without a period
        // in nanoseconds it's refused.
        let b = |period| profile(&[("samples", "count")], &[(&["parse", "handle", "main"], &[2])], period);
        assert!(decode(&b(Some(("samples", "count", 5)))).is_err());
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&b(Some(("cpu", "nanoseconds", 5)))).unwrap();
        let (kind, sb) = decode(&gz.finish().unwrap()).unwrap();
        assert_eq!((kind, sb.total()), (Kind::Cpu, 10));
        let mut merged = sa.clone();
        merged.merge(&sb);
        let tree = flamegraph(&merged, 100);
        assert_eq!((tree.name.as_str(), tree.total), ("root", 20));
        let main = &tree.children[0];
        let handle = &main.children[0];
        assert_eq!((main.name.as_str(), main.total, handle.name.as_str(), handle.own, handle.total), ("main", 20, "handle", 3, 20));
        assert_eq!((handle.children[0].name.as_str(), handle.children[0].own), ("parse", 17));
        // Bounded: one frame named, the rest of its callees folded.
        let small = flamegraph(&merged, 1);
        assert_eq!(small.children[0].children, vec![Node { name: "other".into(), own: 20, total: 20, children: vec![] }]);
        // Out again as a pprof, read back the same.
        let (k, back) = decode(&encode(Kind::Cpu, &merged, 1)).unwrap();
        assert_eq!((k, back.each()), (Kind::Cpu, merged.each()));
        // A heap profile's in-use bytes.
        let heap = profile(&[("inuse_objects", "count"), ("inuse_space", "bytes")], &[(&["alloc", "main"], &[3, 4096])], None);
        let (k, h) = decode(&heap).unwrap();
        assert_eq!((k, h.total()), (Kind::Heap, 4096));
        assert!(decode(&profile(&[("contentions", "count")], &[], None)).is_err());
    }

    #[test]
    fn a_hostile_profile_is_refused_not_allocated() {
        // A string claiming 2 GiB in a few bytes; a sample's locations claiming as much.
        assert!(decode(&[0x32, 0xff, 0xff, 0xff, 0xff, 0x07, b'x']).is_err());
        let mut p = profile(&[("cpu", "nanoseconds")], &[], None);
        p.extend([0x12, 0x06, 0x0a, 0xff, 0xff, 0xff, 0xff, 0x07]);
        assert!(decode(&p).unwrap_err().to_string().contains("longer than"));
        // A gzip that unpacks past its bound.
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(&vec![0u8; (MAX_RAW + 1) as usize]).unwrap();
        assert!(decode(&gz.finish().unwrap()).unwrap_err().to_string().contains("at most"));
        // A push's profile past 1 MiB.
        let mut sample = Vec::new();
        field_bytes(&mut sample, 1, &vec![0; MAX_PROFILE + 1]);
        let mut series = Vec::new();
        field_bytes(&mut series, 2, &sample);
        let mut push = Vec::new();
        field_bytes(&mut push, 1, &series);
        assert!(push_request(&push).is_err());
    }
}

//! What a data directory durably holds: its names, and where each file's bytes are.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A change to the directory. Paths are relative to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// An empty file, in place of what had the path.
    Create { id: u64, path: String },
    Data { id: u64, off: u64, len: u64, at: At },
    /// A file or a directory with what's in it.
    Rename { from: String, to: String },
    /// Likewise.
    Remove { path: String },
    Dir { path: String },
}

/// Where a change's bytes are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum At {
    Zero,
    /// In the record's own body.
    Here { pos: u64 },
    /// In an object of its own (its whole key: a branch names its parent's).
    Object { key: String, pos: u64 },
}

/// Where a piece of a file is, once its record is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Src {
    Zero,
    /// The body of log record `seq`, or of the checkpoint (`None`).
    Record { seq: Option<u64>, pos: u64 },
    Object { key: String, pos: u64 },
}

impl Src {
    fn skip(&self, n: u64) -> Src {
        match self {
            Src::Zero => Src::Zero,
            Src::Record { seq, pos } => Src::Record { seq: *seq, pos: pos + n },
            Src::Object { key, pos } => Src::Object { key: key.clone(), pos: pos + n },
        }
    }
}

/// The directory's names.
#[derive(Clone, Debug, Default)]
pub struct Names {
    pub paths: BTreeMap<String, u64>,
    pub ids: HashMap<u64, String>,
    pub dirs: BTreeSet<String>,
}

impl Names {
    fn under<T>(map: &BTreeMap<String, T>, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        map.range(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)).map(|(k, _)| k.clone()).collect()
    }

    /// `id` at `path`; the file that had the path is gone.
    fn create(&mut self, id: u64, path: &str) -> Option<u64> {
        let old = self.paths.insert(path.to_string(), id).filter(|o| *o != id);
        if let Some(o) = old {
            self.ids.remove(&o);
        }
        self.ids.insert(id, path.to_string());
        old
    }

    fn remove(&mut self, path: &str) -> Vec<u64> {
        let mut gone = Vec::new();
        for p in Self::under(&self.paths, path).into_iter().chain([path.to_string()]) {
            if let Some(id) = self.paths.remove(&p) {
                self.ids.remove(&id);
                gone.push(id);
            }
        }
        let prefix = format!("{path}/");
        self.dirs.retain(|d| d != path && !d.starts_with(&prefix));
        gone
    }

    fn rename(&mut self, from: &str, to: &str) -> Vec<u64> {
        if from == to {
            return Vec::new();
        }
        let mut gone = Vec::new();
        if let Some(id) = self.paths.remove(from) {
            gone.extend(self.create(id, to));
        } else {
            for p in Self::under(&self.paths, from) {
                let Some(id) = self.paths.remove(&p) else { continue };
                gone.extend(self.create(id, &format!("{to}{}", &p[from.len()..])));
            }
            let prefix = format!("{from}/");
            let moved: Vec<String> = self.dirs.iter().filter(|d| *d == from || d.starts_with(&prefix)).cloned().collect();
            for d in moved {
                self.dirs.remove(&d);
                self.dir(&format!("{to}{}", &d[from.len()..]));
            }
        }
        gone
    }

    fn dir(&mut self, path: &str) {
        for (i, _) in path.match_indices('/') {
            self.dirs.insert(path[..i].to_string());
        }
        self.dirs.insert(path.to_string());
    }

    /// Make a change to the names; the files it removes.
    pub fn apply(&mut self, op: &Op) -> Vec<u64> {
        match op {
            Op::Create { id, path } => self.create(*id, path).into_iter().collect(),
            Op::Rename { from, to } => self.rename(from, to),
            Op::Remove { path } => self.remove(path),
            Op::Dir { path } => {
                self.dir(path);
                Vec::new()
            }
            Op::Data { .. } => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct File {
    /// By offset: length and place. They never overlap; what none covers reads as zeroes.
    pub pieces: BTreeMap<u64, (u64, Src)>,
    pub len: u64,
    /// The record that last changed its bytes.
    pub changed: u64,
}

impl File {
    fn put(&mut self, off: u64, len: u64, src: Src) {
        if len == 0 {
            return;
        }
        let end = off + len;
        let start = self.pieces.range(..off).next_back().filter(|(o, (l, _))| *o + l > off).map_or(off, |(o, _)| *o);
        let hit: Vec<u64> = self.pieces.range(start..end).map(|(o, _)| *o).collect();
        for o in hit {
            let Some((l, s)) = self.pieces.remove(&o) else { continue };
            if o + l > end {
                self.pieces.insert(end, (o + l - end, s.skip(end - o)));
            }
            if o < off {
                self.pieces.insert(o, (off - o, s));
            }
        }
        self.pieces.insert(off, (len, src));
        self.len = self.len.max(end);
    }

    /// Whether any of it is only in the log.
    pub fn in_log(&self) -> bool {
        self.pieces.values().any(|(_, s)| matches!(s, Src::Record { .. }))
    }
}

/// The directory as of one record.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub names: Names,
    pub files: HashMap<u64, File>,
}

impl Image {
    /// Make a change, out of log record `seq` (`None`: the checkpoint's).
    pub fn apply(&mut self, op: &Op, seq: Option<u64>) {
        for gone in self.names.apply(op) {
            self.files.remove(&gone);
        }
        match op {
            Op::Create { id, .. } => {
                self.files.insert(*id, File::default());
            }
            Op::Data { id, off, len, at } => {
                // (Bytes of a file removed meanwhile.)
                let Some(f) = self.files.get_mut(id) else { return };
                f.put(
                    *off,
                    *len,
                    match at {
                        At::Zero => Src::Zero,
                        At::Here { pos } => Src::Record { seq, pos: *pos },
                        At::Object { key, pos } => Src::Object { key: key.clone(), pos: *pos },
                    },
                );
                f.changed = seq.unwrap_or(0);
            }
            _ => {}
        }
    }

    /// The bytes its files have.
    pub fn bytes(&self) -> u64 {
        self.files.values().map(|f| f.len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn here(pos: u64) -> At {
        At::Here { pos }
    }

    #[test]
    fn a_write_covers_what_was_under_it() {
        let mut i = Image::default();
        i.apply(&Op::Create { id: 1, path: "a".into() }, Some(1));
        i.apply(&Op::Data { id: 1, off: 0, len: 100, at: At::Zero }, Some(1));
        i.apply(&Op::Data { id: 1, off: 10, len: 20, at: here(5) }, Some(2));
        i.apply(&Op::Data { id: 1, off: 15, len: 5, at: here(0) }, Some(3));
        let f = &i.files[&1];
        let rec = |seq, pos| Src::Record { seq: Some(seq), pos };
        assert_eq!(
            f.pieces.iter().map(|(o, (l, s))| (*o, *l, s.clone())).collect::<Vec<_>>(),
            [(0, 10, Src::Zero), (10, 5, rec(2, 5)), (15, 5, rec(3, 0)), (20, 10, rec(2, 15)), (30, 70, Src::Zero)]
        );
        assert_eq!((f.len, f.changed), (100, 3));
    }

    #[test]
    fn directories_move_and_go_with_what_is_in_them() {
        let mut i = Image::default();
        for op in [
            Op::Dir { path: "base/5".into() },
            Op::Create { id: 1, path: "base/5/a".into() },
            Op::Create { id: 2, path: "base/50".into() },
            Op::Rename { from: "base/5".into(), to: "base/6".into() },
        ] {
            i.apply(&op, Some(1));
        }
        assert_eq!(i.names.paths.keys().collect::<Vec<_>>(), ["base/50", "base/6/a"]);
        assert_eq!(i.names.dirs.iter().collect::<Vec<_>>(), ["base", "base/6"]);
        i.apply(&Op::Remove { path: "base/6".into() }, Some(2));
        assert_eq!(i.files.keys().collect::<Vec<_>>(), [&2]);
        // A file renamed over another takes its place.
        i.apply(&Op::Create { id: 3, path: "m.tmp".into() }, Some(3));
        i.apply(&Op::Rename { from: "m.tmp".into(), to: "base/50".into() }, Some(3));
        assert_eq!(i.files.keys().collect::<Vec<_>>(), [&3]);
    }
}

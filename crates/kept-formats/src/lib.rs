//! For tests: what a release stored or sent, kept in files that never change, one for each version of each format
//! (docs/databases/README.md, "What a release may write").
//!
//! `crates/<crate>/formats/<format>.v<version>.txt` has the bytes as they are, with a line's end behind them; what isn't text is
//! in a `.hex`. A test writes the same thing with today's code, and it has to be those bytes ([`Kept::same`]); and today's code
//! has to read each of them ([`Kept::all`]).
//!
//! A new version gets a file of its own: `ROLL_FORMATS=record cargo test -p <crate> formats` writes those that aren't there, and
//! never touches one that is.

use std::fmt::Write;
use std::path::{Path, PathBuf};

pub struct Kept {
    dir: PathBuf,
    name: String,
    record: bool,
}

/// Asks an SQLite database for its columns, a line for each: `databases.name TEXT NOT NULL`.
pub const COLUMNS: &str = "SELECT m.name || '.' || c.name || ' ' || c.type || CASE WHEN c.pk > 0 THEN ' KEY' WHEN c.\"notnull\" = 0 THEN '' WHEN c.dflt_value IS NULL THEN ' NOT NULL' \
     ELSE ' DEFAULT ' || c.dflt_value END FROM sqlite_master m JOIN pragma_table_info(m.name) c WHERE m.type = 'table' ORDER BY m.name, c.cid";

/// All objects of a bucket as one text, a line for each: its key, and its bytes.
pub fn to_text(objects: &[(String, Vec<u8>)]) -> Vec<u8> {
    let line = |(key, bytes): &(String, Vec<u8>)| format!("{key} {}", hex(bytes));
    objects.iter().map(line).collect::<Vec<_>>().join("\n").into()
}

pub fn from_text(text: &[u8]) -> Vec<(String, Vec<u8>)> {
    let lines = std::str::from_utf8(text).expect("a text").lines();
    lines.map(|l| l.split_once(' ').expect("a key and its bytes")).map(|(key, bytes)| (key.into(), from_hex(bytes.as_bytes()))).collect()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 * bytes.len());
    bytes.iter().for_each(|b| write!(out, "{b:02x}").expect("into memory"));
    out
}

fn from_hex(hex: &[u8]) -> Vec<u8> {
    let digit = |b: u8| (b as char).to_digit(16).expect("a digit") as u8;
    hex.chunks(2).map(|b| digit(b[0]) << 4 | digit(b[1])).collect()
}

/// The files of one format. `at`: the crate, `env!("CARGO_MANIFEST_DIR")`.
pub fn kept(at: &str, name: &str) -> Kept {
    let record = std::env::var("ROLL_FORMATS").is_ok_and(|v| v == "record");
    Kept { dir: Path::new(at).join("formats"), name: name.into(), record }
}

impl Kept {
    /// The bytes that this version's first release wrote.
    #[track_caller]
    pub fn read(&self, version: u32) -> Vec<u8> {
        self.find(version).unwrap_or_else(|| panic!("there is no {}.v{version} in {}", self.name, self.dir.display()))
    }

    /// Every version there ever was, the first first.
    #[track_caller]
    pub fn all(&self) -> Vec<(u32, Vec<u8>)> {
        let all: Vec<_> = (1..).map_while(|v| Some((v, self.find(v)?))).collect();
        assert!(!all.is_empty(), "there is no {}.v1 in {}", self.name, self.dir.display());
        all
    }

    /// `now` is what today's code writes, and says to be of this version.
    #[track_caller]
    pub fn same(&self, version: u32, now: &[u8]) {
        let Some(kept) = self.find(version) else {
            assert!(self.record, "{}", self.how(version, "is written for the first time, and no file has it"));
            return self.write(version, now);
        };
        if kept != now {
            let at = kept.iter().zip(now).take_while(|(a, b)| a == b).count();
            let near = |b: &[u8]| String::from_utf8_lossy(&b[at.saturating_sub(40)..b.len().min(at + 60)]).into_owned();
            panic!("{}\nfrom byte {at} on:\n  it was {:?}\n  it is  {:?}", self.how(version, "isn't written as it was"), near(&kept), near(now));
        }
    }

    /// `make` something that is only read again, as its bytes aren't the same each time: they are compressed, or random. While
    /// recording, and if it isn't there yet.
    pub fn once(&self, version: u32, make: impl FnOnce() -> Vec<u8>) {
        if self.record && self.find(version).is_none() {
            self.write(version, &make());
        }
    }

    /// The columns of tables in the control planes' database, as [`COLUMNS`] answers them. Nodes of two releases use them at once, so
    /// one that was there stays as it was, and one that comes to a table has a default or may be NULL.
    #[track_caller]
    pub fn columns(&self, now: &[String]) {
        self.once(1, || now.join("\n").into());
        for (version, text) in self.all() {
            let was: Vec<&str> = std::str::from_utf8(&text).expect("a text").lines().collect();
            let table = |line: &str| line.split('.').next().map(String::from);
            let gone: Vec<_> = was.iter().filter(|l| !now.iter().any(|n| n == *l)).collect();
            assert!(gone.is_empty(), "a node of an earlier release uses these columns as they were (\"{}\", version {version}): {gone:?}", self.name);
            let needed = |l: &&String| (l.ends_with(" NOT NULL") || l.ends_with(" KEY")) && was.iter().any(|w| table(w) == table(l)) && !was.contains(&l.as_str());
            let needed: Vec<_> = now.iter().filter(needed).collect();
            assert!(needed.is_empty(), "a node of an earlier release writes rows without these columns (\"{}\", version {version}): {needed:?}", self.name);
        }
    }

    fn how(&self, version: u32, what: &str) -> String {
        format!(
            "version {version} of \"{}\" {what}. Other releases read this, in every deploy and after one is taken back. If it has to change: give it a new version, \
             let one release read both, and only a later one write it (docs/databases/README.md, \"What a release may write\"). \
             ROLL_FORMATS=record writes the new version's file; one that is there is never changed.",
            self.name
        )
    }

    fn file(&self, version: u32, ext: &str) -> PathBuf {
        self.dir.join(format!("{}.v{version}.{ext}", self.name))
    }

    fn find(&self, version: u32) -> Option<Vec<u8>> {
        if let Ok(mut text) = std::fs::read(self.file(version, "txt")) {
            assert_eq!(text.pop(), Some(b'\n'), "{}.v{version} doesn't end with its line", self.name);
            return Some(text);
        }
        let hex: Vec<u8> = std::fs::read(self.file(version, "hex")).ok()?.into_iter().filter(|b| !b.is_ascii_whitespace()).collect();
        Some(from_hex(&hex))
    }

    fn write(&self, version: u32, now: &[u8]) {
        std::fs::create_dir_all(&self.dir).expect("a directory for it");
        let plain = std::str::from_utf8(now).is_ok_and(|t| !t.chars().any(|c| c.is_control() && c != '\n'));
        let (file, bytes) = if plain {
            (self.file(version, "txt"), [now, b"\n"].concat())
        } else {
            (self.file(version, "hex"), now.chunks(60).map(|line| hex(line) + "\n").collect::<String>().into())
        };
        std::fs::write(file, bytes).expect("its file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_comes_back_and_nothing_else_passes() {
        let dir = std::env::temp_dir().join(format!("kept-formats-{}", std::process::id()));
        let of = |name: &str| Kept { record: false, ..kept(dir.to_str().unwrap(), name) };
        for (name, bytes) in [("text", &b"{\"a\":1}\nand more"[..]), ("ends", b"a line\n"), ("bytes", &[0, 1, 255]), ("nothing", b"")] {
            let k = of(name);
            assert!(std::panic::catch_unwind(|| k.same(1, bytes)).is_err(), "{name} has no file yet");
            k.write(1, bytes);
            k.write(2, b"another");
            k.same(1, bytes);
            assert_eq!(k.all(), [(1, bytes.to_vec()), (2, b"another".to_vec())], "{name}");
            for other in [&[bytes, b"x"].concat()[..], b"y"] {
                assert!(std::panic::catch_unwind(|| k.same(1, other)).is_err(), "{name}");
            }
        }
        let lines = |all: &[&str]| all.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        let k = of("columns");
        k.write(1, b"a.id TEXT KEY\na.n INTEGER NOT NULL");
        k.columns(&lines(&["a.n INTEGER NOT NULL", "a.id TEXT KEY", "a.new TEXT", "a.more INTEGER DEFAULT 0", "other.id TEXT KEY"]));
        for not in [&["a.id TEXT KEY"][..], &["a.id TEXT KEY", "a.n TEXT NOT NULL"], &["a.id TEXT KEY", "a.n INTEGER NOT NULL", "a.new TEXT NOT NULL"]] {
            assert!(std::panic::catch_unwind(|| k.columns(&lines(not))).is_err(), "{not:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
        let objects = [("a/b".to_string(), vec![0, 1, 255]), ("c".to_string(), Vec::new())];
        assert_eq!(from_text(&to_text(&objects)), objects);
    }
}

//! What a check used: the watcher that runs beside it (`watch/main.rs`, a small static Linux
//! program this crate embeds) and the report it writes (docs/code/proofs.md).

/// The watcher for this host's architecture; `None` when the build couldn't make it.
pub fn watcher() -> Option<&'static [u8]> {
    const WATCHER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/roll-watch"));
    (!WATCHER.is_empty()).then_some(WATCHER)
}

/// The most a report may hold: the watcher stops at 48 MiB itself.
pub const MAX_REPORT: usize = 49 << 20;

/// What a run touched under its workspace, as paths relative to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Files (and symlinks) whose contents it read.
    pub read: Vec<String>,
    /// What it asked about without reading: a file's metadata, or that a directory is there.
    pub looked: Vec<String>,
    /// Directories it listed (`""`: the workspace itself).
    pub listed: Vec<String>,
    /// What it looked for and didn't find.
    pub missing: Vec<String>,
    /// The addresses outside its container it reached (`1.2.3.4:443`), after its setup.
    pub network: Vec<String>,
    /// Why the lists above aren't everything; empty: they are.
    pub lost: Vec<String>,
    /// No `sh` could start: the kernel's errno.
    pub no_shell: Option<i32>,
}

impl Report {
    /// Read a report. `None`: it isn't a whole one (the watcher was killed, or something else
    /// wrote the file), so nothing is known of the run. A path that isn't UTF-8 can't be a proof's.
    pub fn parse(bytes: &[u8]) -> Option<Report> {
        let mut r = Report::default();
        let body = bytes.strip_prefix(b"roll-watch 1\n")?.strip_suffix(b".")?;
        let body = match body {
            b"" => return Some(r),
            b => b.strip_suffix(b"\0")?,
        };
        for rec in body.split(|b| *b == 0) {
            let (kind, text) = rec.split_first()?;
            let Ok(text) = std::str::from_utf8(text) else {
                r.lost.push("it used a file whose name isn't UTF-8".into());
                continue;
            };
            let to = match kind {
                b'r' => &mut r.read,
                b's' => &mut r.looked,
                b'l' => &mut r.listed,
                b'm' => &mut r.missing,
                b'n' => &mut r.network,
                b'x' => &mut r.lost,
                b'e' => {
                    r.no_shell = Some(text.parse().ok()?);
                    continue;
                }
                _ => return None,
            };
            to.push(text.to_string());
        }
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_read_whole_or_not_at_all() {
        let r = Report::parse(b"roll-watch 1\nrsrc/a.rs\0l\0mnope\0n1.2.3.4:443\0.").unwrap();
        assert_eq!((r.read, r.listed, r.missing, r.network), (vec!["src/a.rs".to_string()], vec![String::new()], vec!["nope".to_string()], vec!["1.2.3.4:443".to_string()]));
        assert_eq!(Report::parse(b"roll-watch 1\n."), Some(Report::default()));
        // Cut short, or not the watcher's.
        for bad in [&b"roll-watch 1\nrsrc/a.rs\0"[..], b"roll-watch 1\nrsrc/a.rs", b"", b"roll-watch 2\n.", b"roll-watch 1\nzwhat\0."] {
            assert_eq!(Report::parse(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }
}

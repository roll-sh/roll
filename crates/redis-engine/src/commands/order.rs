//! The order commands are listed in (COMMAND, COMMAND LIST/DOCS, ACL CAT, INFO commandstats).
//! Valkey walks a hash table keyed by a per-process seed, so clients can't rely on any order:
//! here it's by name, each container followed by its subcommands.

use super::{Command, lookup, lookup_sub};
use std::sync::LazyLock;

/// A top-level command and its subcommands, both in iteration order.
pub struct Entry {
    pub cmd: &'static Command,
    pub subs: Vec<&'static Command>,
}

/// Every command's full name in iteration order, containers followed by their subcommands.
static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let mut out: Vec<String> = super::meta::names_all().cloned().collect();
    // `|` sorts after every character of a name, but a container comes before its subcommands.
    out.sort_by(|a, b| a.split('|').cmp(b.split('|')));
    out
});

static ORDER: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let mut out: Vec<Entry> = Vec::new();
    // Commands roll doesn't have still take their places in the table.
    for name in NAMES.iter() {
        match name.split_once('|') {
            None => {
                if let Some(cmd) = lookup(name.as_bytes()) {
                    out.push(Entry { cmd, subs: Vec::new() });
                }
            }
            Some((top, sub)) => {
                if let Some(e) = out.last_mut().filter(|e| e.cmd.name.eq_ignore_ascii_case(top))
                    && let Some(s) = lookup_sub(e.cmd, sub.as_bytes())
                {
                    e.subs.push(s);
                }
            }
        }
    }
    out
});

/// Every full name (`config|get`, as the commands declare them) in iteration order, the ones
/// roll doesn't have included.
pub fn names() -> &'static [String] {
    &NAMES
}

/// Each full name's place in [`names`], by lowercase name.
static POSITION: LazyLock<std::collections::HashMap<String, usize>> =
    LazyLock::new(|| NAMES.iter().enumerate().map(|(i, n)| (n.to_ascii_lowercase(), i)).collect());

/// Where a full name (any case) comes in the table's iteration order.
pub fn position(name: &str) -> Option<usize> {
    POSITION.get(&name.to_ascii_lowercase()).copied()
}

/// `items` (by full name) in the table's iteration order; names it doesn't know go last.
pub fn in_order<'a, T>(items: impl Iterator<Item = (&'a str, T)>) -> Vec<(&'a str, T)> {
    let mut v: Vec<(usize, &'a str, T)> = items.map(|(n, t)| (position(n).unwrap_or(usize::MAX), n, t)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    v.into_iter().map(|(_, n, t)| (n, t)).collect()
}

/// The commands in `server.commands`' iteration order.
pub fn commands() -> &'static [Entry] {
    &ORDER
}

/// A container's subcommands in its subcommand dict's iteration order.
pub fn subs_of(cmd: &Command) -> &'static [&'static Command] {
    static BY_CMD: LazyLock<std::collections::HashMap<usize, usize>> =
        LazyLock::new(|| ORDER.iter().enumerate().map(|(i, e)| (e.cmd as *const Command as usize, i)).collect());
    BY_CMD.get(&(cmd as *const Command as usize)).map_or(&[], |&i| ORDER[i].subs.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_once() {
        let t = super::super::table();
        assert_eq!(commands().len(), t.all.len());
        for c in &t.all {
            assert_eq!(subs_of(c).len(), c.subs.len(), "{}", c.name);
        }
    }

}

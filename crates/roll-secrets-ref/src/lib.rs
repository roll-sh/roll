//! A roll secrets reference, `roll://[PROJECT@]ENV[/folder…]/KEY` (docs/secrets.md, "References
//! in files"), and the one parser that decides what is one. `roll_secrets` re-exports it as
//! `roll_secrets::Reference`, the path every product uses. It lives apart, with no I/O and no
//! dependencies, so the agents' wire (`agent-proto`) can check a reference without linking roll
//! secrets. The name rules it holds references to (`is_slug`, `is_key`, `is_segment`) are roll
//! secrets' own (`roll_secrets::names` uses them).
//!
//! [`dotenv_value`], [`parse_dotenv`] and [`dotenv_names`] are here for the same reason: roll-cli
//! writes and reads `.env` files exactly as rolld does.

/// An environment slug's longest.
pub const SLUG_MAX: usize = 32;
/// A key's longest.
pub const KEY_MAX: usize = 256;
/// A folder name's longest.
pub const SEGMENT_MAX: usize = 64;
/// The most folders in a path.
pub const DEPTH_MAX: usize = 8;

/// A folder in its one spelling, or `None` for one roll secrets refuses: `""` is `/`, one trailing
/// `/` is dropped, then 1–8 folders of [`is_segment`] (`/api/` is `/api`; `//`, `/a//b`, `..` none).
/// roll secrets' `names::path` and roll-access's gate both read folders through it.
pub fn folder(p: &str) -> Option<String> {
    let p = if p.is_empty() { "/" } else { p };
    let rest = p.strip_prefix('/').filter(|r| !r.starts_with('/'))?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return Some("/".into());
    }
    let segments: Vec<&str> = rest.split('/').collect();
    (segments.len() <= DEPTH_MAX && segments.iter().all(|s| is_segment(s))).then(|| format!("/{rest}"))
}

/// 1–32 characters of `[a-z0-9-]`, not starting or ending with `-`.
pub fn is_slug(s: &str) -> bool {
    (1..=SLUG_MAX).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !s.starts_with('-') && !s.ends_with('-')
}

/// A letter or `_`, then letters, digits and `_`, at most 256 characters.
pub fn is_key(s: &str) -> bool {
    let mut b = s.bytes();
    let first = b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_');
    first && s.len() <= KEY_MAX && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// A folder name: 1–64 characters of `[A-Za-z0-9_-]`.
pub fn is_segment(s: &str) -> bool {
    (1..=SEGMENT_MAX).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Why a value that looks like a reference isn't one. Never holds a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadReference(pub String);

impl std::fmt::Display for BadReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not a roll reference: {}", self.0)
    }
}

impl std::error::Error for BadReference {}

/// `roll://[PROJECT@]ENV[/folder…]/KEY`, as roll-cli reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub project: Option<String>,
    pub env: String,
    /// `/`, or `/a/b`.
    pub path: String,
    pub key: String,
}

impl Reference {
    /// `Some` for a `roll://` value, an error for a malformed one, `None` for anything else.
    ///
    /// Exact: a value that would be a reference only once trimmed or lowercased (` roll://…`,
    /// `ROLL://…`) is an error, never plain text and never a reference, so a product's own
    /// "is this a reference?" check can't disagree with what's resolved.
    pub fn parse(text: &str) -> Result<Option<Reference>, BadReference> {
        let bad = || BadReference("a reference is roll://ENV/KEY, roll://ENV/folder/KEY or roll://PROJECT@ENV/KEY".into());
        let Some(rest) = text.strip_prefix("roll://") else {
            let t = text.trim_start();
            if t.len() >= 7 && t.is_char_boundary(7) && t[..7].eq_ignore_ascii_case("roll://") {
                return Err(BadReference("a reference starts with roll:// exactly: no space before it, lowercase".into()));
            }
            return Ok(None);
        };
        if rest.trim_end().len() != rest.len() {
            return Err(BadReference("a reference has no space after it".into()));
        }
        let (project, rest) = match rest.split_once('@') {
            Some((p, r)) if !p.is_empty() && !p.contains('/') => (Some(p.to_string()), r),
            Some(_) => return Err(bad()),
            None => (None, rest),
        };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() < 2 || parts.len() - 2 > DEPTH_MAX || !parts.iter().all(|p| is_segment(p)) || !is_slug(parts[0]) || !is_key(parts[parts.len() - 1]) {
            return Err(bad());
        }
        let path = if parts.len() == 2 { "/".to_string() } else { format!("/{}", parts[1..parts.len() - 1].join("/")) };
        Ok(Some(Reference { project, env: parts[0].to_string(), path, key: parts[parts.len() - 1].to_string() }))
    }
}

/// A value as a dotenv line's right-hand side, the one quoting every writer of `.env` files uses
/// (rolld's `format=dotenv`, `roll secrets export`, `edit` and `mount`; docs/secrets.md,
/// "Quoting"). A sourcing shell (`set -a; . ./.env`) and the dotenv readers get the value back
/// and run nothing:
/// - as is when it's plain;
/// - in single quotes, which every reader takes literally, line breaks included, when it holds no
///   `'`, `\r` or `\\` and doesn't end with `\` (python-dotenv reads `\\` inside them, and a
///   trailing `\` breaks direnv, Compose and python-dotenv);
/// - else in double quotes with `\`, `"`, `$` and `` ` `` escaped, as a POSIX shell reads them, line
///   breaks as they are, and `\r` written `\r`. A shell never expands `!` in a file it sources.
pub fn dotenv_value(v: &str) -> String {
    let plain = !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@+,=%".contains(c));
    if plain {
        return v.to_string();
    }
    if !v.contains(['\'', '\r']) && !v.contains("\\\\") && !v.ends_with('\\') {
        return format!("'{v}'");
    }
    let mut s = String::with_capacity(v.len() + 8);
    s.push('"');
    for c in v.chars() {
        match c {
            '\\' | '"' | '$' | '`' => {
                s.push('\\');
                s.push(c);
            }
            '\r' => s.push_str("\\r"),
            o => s.push(o),
        }
    }
    s.push('"');
    s
}

/// One `KEY=value` of a `.env` file, as [`parse_dotenv`] reads it. Its `Debug` never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct DotenvEntry {
    /// The 1-based line its key is on.
    pub line: usize,
    pub key: String,
    pub value: String,
    /// The comment on the line before, if any.
    pub comment: String,
}

impl std::fmt::Debug for DotenvEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DotenvEntry").field("line", &self.line).field("key", &self.key).finish_non_exhaustive()
    }
}

/// A line of a `.env` file [`parse_dotenv`] can't read: its 1-based number and why. Never its
/// text, which may hold a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotenvError {
    pub line: usize,
    pub why: &'static str,
}

impl std::fmt::Display for DotenvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.why)
    }
}

impl std::error::Error for DotenvError {}

/// A `.env` file's entries and bad lines, in the file's order: the one reader of what
/// [`dotenv_value`] writes (rolld's import and paste, `roll run --env-file`, `roll apps`; the
/// dashboard's and the VS Code extension's `lib/dotenv.ts` follow it rule for rule).
/// - `KEY=value`, an optional `export `, `#` comments and blank lines;
/// - a value in single quotes is literal, line breaks included;
/// - in double quotes `\\`, `\"`, `\$` and `` \` `` are the character, `\r` a carriage return,
///   `\n` and `\t` a line break and a tab (which files written before [`dotenv_value`] have), and a
///   backslash before anything else stays, as in a shell; line breaks are as written;
/// - only a comment may follow a closing quote;
/// - any other value is trimmed and ends at ` #`.
///
/// A key isn't one when [`is_key`] refuses it. A quote nothing closes is its opening line's error;
/// the lines after it are still read. A key set twice is two entries.
pub fn parse_dotenv(text: &str) -> Vec<Result<DotenvEntry, DotenvError>> {
    let lines: Vec<&str> = text.lines().collect();
    let (mut out, mut comment, mut i) = (Vec::new(), String::new(), 0);
    while i < lines.len() {
        let line = i + 1;
        // Only the start: a quoted value may end its first line with spaces.
        let t = indented(lines[i]);
        i += 1;
        if t.trim_end().is_empty() {
            comment.clear();
            continue;
        }
        if let Some(c) = t.strip_prefix('#') {
            comment = c.trim().to_string();
            continue;
        }
        let t = unexported(t);
        let read = match t.split_once('=') {
            None => Err("expected KEY=value"),
            Some((key, _)) if !is_key(key.trim()) => Err("a key is a letter or _ then letters, digits and _, at most 256 characters"),
            Some((key, rest)) => {
                let rest = rest.trim_start();
                let value = match rest.chars().next() {
                    Some(q @ ('"' | '\'')) => quoted(q, &rest[1..], &lines[i..]).map(|(v, used)| {
                        i += used;
                        v
                    }),
                    _ => Ok(rest.split(" #").next().unwrap_or_default().trim_end().to_string()),
                };
                value.map(|value| DotenvEntry { line, key: key.trim().to_string(), value, comment: std::mem::take(&mut comment) })
            }
        };
        comment.clear();
        out.push(read.map_err(|why| DotenvError { line, why }));
    }
    out
}

/// The keys a `.env` file names, in its order, for a reader that wants no value (a template's
/// keys, an example file's): [`parse_dotenv`]'s lines, so a quoted value's inner lines are never
/// keys. A line [`parse_dotenv`] refuses for its value still names its key, and with `bare` so
/// does a line that is only `KEY` (`export KEY`, `KEY # why`), as templates write one. A key named
/// twice is there twice.
pub fn dotenv_names(text: &str, bare: bool) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    parse_dotenv(text)
        .into_iter()
        .filter_map(|read| match read {
            Ok(entry) => Some(entry.key),
            Err(e) => {
                let t = unexported(indented(lines[e.line - 1]));
                let key = match t.split_once('=') {
                    Some((key, _)) => key,
                    None if bare => t.split(" #").next().unwrap_or_default(),
                    None => return None,
                };
                is_key(key.trim()).then(|| key.trim().to_string())
            }
        })
        .collect()
}

/// A line from its first character: not its indent, nor a byte-order mark.
fn indented(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// A line without the `export ` it may start with.
fn unexported(t: &str) -> &str {
    t.strip_prefix("export ").map(str::trim_start).unwrap_or(t)
}

/// A quoted value, from just after its opening quote `q` to its closing one, going on over as many
/// of `next` (the lines after) as it takes: the value and how many of those lines it used.
fn quoted(q: char, first: &str, next: &[&str]) -> Result<(String, usize), &'static str> {
    let (mut out, mut line, mut used) = (String::new(), first, 0);
    loop {
        let mut it = line.char_indices();
        while let Some((at, c)) = it.next() {
            if c == q {
                let after = &line[at + 1..];
                let ends = after.trim().is_empty() || (after.starts_with(char::is_whitespace) && after.trim_start().starts_with('#'));
                return if ends { Ok((out, used)) } else { Err("only a comment may follow a quoted value") };
            }
            if c != '\\' || q == '\'' {
                out.push(c);
                continue;
            }
            match it.next() {
                Some((_, e @ ('\\' | '"' | '$' | '`'))) => out.push(e),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, e)) => out.extend(['\\', e]),
                None => out.push('\\'),
            }
        }
        line = next.get(used).ok_or(if q == '"' { "the double quote isn't closed" } else { "the single quote isn't closed" })?;
        used += 1;
        out.push('\n');
    }
}

/// The line an export has for a key that didn't resolve, instead of `KEY=`: a comment naming it and
/// why. One line whatever `why` holds (a break in it would start a line of the file's own), for every
/// format `#` starts a comment in (dotenv, shell, Docker's env file, YAML).
pub fn left_out_comment(key: &str, why: &str) -> String {
    let line = |c: char| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c };
    format!("# {} left out: {}\n", key.chars().map(line).collect::<String>(), why.chars().take(300).map(line).collect::<String>().trim_end())
}

/// A value as a shell word (`--format shell`): single quotes, `'` written `'\''`.
pub fn shell_value(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every value in the writers' table (`dotenv-cases.json`; the dashboard's, the VS Code
    /// extension's and roll apps' readers check it too) is written as its `quoted` and read back.
    #[test]
    fn dotenv_files_read_back_what_dotenv_value_writes() {
        let ok = |text: &str| parse_dotenv(text).into_iter().map(|r| r.map(|e| (e.key, e.value))).collect::<Vec<_>>();
        let pair = |k: &str, v: &str| Ok((k.to_string(), v.to_string()));
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../roll-secrets/src/dotenv-cases.json")).unwrap();
        assert!(cases.len() >= 18);
        for c in &cases {
            let (value, quoted) = (c["value"].as_str().unwrap(), c["quoted"].as_str().unwrap());
            assert_eq!(dotenv_value(value), quoted, "{}", c["case"]);
            assert_eq!(ok(&format!("A=1\r\nK={quoted}\nZ=2\n")), [pair("A", "1"), pair("K", value), pair("Z", "2")], "{}", c["case"]);
        }
        // What the writer before it left in double quotes still reads: `\n`, `\t`, a bare `$`.
        let old = "\u{feff}# why\nexport PEM=\"it's\\nab\\\\nc\\t\\r\\n \\\"q\\\" $HOME `x`\"\nC='a' # why\nD=\"\\q\"\nE=b c # d\n";
        assert_eq!(ok(old), [pair("PEM", "it's\nab\\nc\t\r\n \"q\" $HOME `x`"), pair("C", "a"), pair("D", "\\q"), pair("E", "b c")]);
        assert_eq!(parse_dotenv(old)[0].as_ref().unwrap().comment, "why");
        // A quote nothing closes is its line's error, and the lines after it are still read.
        let bad = |line, why| Err(DotenvError { line, why });
        assert_eq!(
            ok("A=\"open\nB=2\nD='a'b\n1E=5\nnope\nF='open\n"),
            [
                bad(1, "the double quote isn't closed"),
                pair("B", "2"),
                bad(3, "only a comment may follow a quoted value"),
                bad(4, "a key is a letter or _ then letters, digits and _, at most 256 characters"),
                bad(5, "expected KEY=value"),
                bad(6, "the single quote isn't closed")
            ]
        );
        // Names only: a value's inner lines aren't keys, a refused value's key still is, and a bare
        // `KEY` when asked.
        let names = "\u{feff}# A=1\nPEM='one\nINNER=2\n'\nexport B=\"x\" y\n  BARE # why\nexport ALSO\ntwo words\n1BAD=x\nPEM=\n";
        assert_eq!(dotenv_names(names, true), ["PEM", "B", "BARE", "ALSO", "PEM"]);
        assert_eq!(dotenv_names(names, false), ["PEM", "B", "PEM"]);
    }

    #[test]
    fn references_read_as_roll_cli_reads_them() {
        let r = |v: &str| Reference::parse(v).unwrap().unwrap();
        assert_eq!(r("roll://production/AWS_SECRET_ACCESS_KEY"), Reference { project: None, env: "production".into(), path: "/".into(), key: "AWS_SECRET_ACCESS_KEY".into() });
        assert_eq!(r("roll://shop@staging/payments/stripe/KEY").path, "/payments/stripe");
        assert_eq!(r("roll://shop@staging/KEY").project.as_deref(), Some("shop"));
        assert_eq!(r("roll://prod/a/b/c/d/e/f/g/h/KEY").path, "/a/b/c/d/e/f/g/h");
        assert!(Reference::parse("not-a-reference").unwrap().is_none());
        for bad in [
            "roll://production",
            "roll://prod/../KEY",
            "roll://@prod/KEY",
            "roll://prod//KEY",
            " roll://prod/KEY",
            "\troll://prod/KEY",
            "ROLL://prod/KEY",
            "Roll://prod/KEY",
            "roll://prod/KEY ",
            "roll://prod/a/b/c/d/e/f/g/h/i/KEY",
        ] {
            assert!(Reference::parse(bad).is_err(), "{bad}");
        }
        assert!(Reference::parse(" roll://prod/KEY").unwrap_err().to_string().starts_with("not a roll reference: "));
    }
}

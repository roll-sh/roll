//! The `Debug` canary's source scan, shared by every crate that holds credentials (AGENTS.md: a
//! value or a credential never goes in a `Debug`).
//!
//! [`check`] walks a crate's sources for structs and enums that derive `Debug` (also through
//! `cfg_attr`) with a field named like a credential (`token`, `secret`, `password`, `value`,
//! `*_key`, a request's `headers` or `query`…), or any field of a type named like a key
//! (`ArchivedKey`, `PublicKey`), held as text or bytes (`String`, `str` however borrowed or boxed, `u8`, `Bytes`,
//! `HeaderValue`, `serde_json::Value`, or a `type` alias of one in the crate). A tuple struct or
//! tuple variant named like a credential (`ApiKey(String)`, `Auth::Bearer(String)`) counts as one
//! too. Each one must be printed by the crate's canary test (which asserts the credential doesn't
//! show), or have a line in the crate's reviewed list saying why it holds none. A type that holds
//! one either keeps it in a type that redacts itself or prints itself by hand. A new field can't be
//! forgotten, and a line for one that's gone fails too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Parts of a field's name that mark it as a credential.
pub const NAMES: &[&str] = &["token", "secret", "password", "passwd", "passphrase", "private", "hmac", "credential", "seed", "api_key", "cookie", "authorization", "bearer", "dsn", "header", "query"];

/// Words of a field's type that hold text or bytes.
const TEXT: &[&str] = &["String", "str", "u8", "Bytes", "BytesMut", "HeaderValue", "OsString"];

/// Panic, naming every unchecked field, unless each `derive(Debug)` type under `src` with a
/// credential-named text or bytes field is printed in `canary` (the source text of the crate's
/// canary test, as `::Type>` or `::Type {`) or has a `file.rs: Type.field: why` line in `list` (the
/// reviewed list's text, `#` comments allowed; the file under `src`, so a line covers that one
/// type, never another of the same name). A tuple struct's field is `Type.0`, a tuple variant's
/// `Type.Variant.0`. `list_name` names the list in the messages.
pub fn check(src: &Path, list_name: &str, list: &str, canary: &str) {
    let allowed: BTreeMap<&str, &str> = list
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let at = l.find(": ").and_then(|f| l[f + 2..].find(": ").map(|w| f + 2 + w));
            let (field, why) = at.map(|at| (&l[..at], &l[at + 2..])).unwrap_or_else(|| panic!("{list_name}: `file.rs: Type.field: why`, not {l}"));
            assert!(!why.trim().is_empty(), "{list_name}: {l}: say why");
            (field, why)
        })
        .collect();
    let mut sources = vec![];
    let mut files = vec![src.to_path_buf()];
    while let Some(p) = files.pop() {
        if p.is_dir() {
            files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
        } else if p.extension().is_some_and(|e| e == "rs") {
            sources.push((p.strip_prefix(src).unwrap().display().to_string(), code(&std::fs::read_to_string(&p).unwrap())));
        }
    }
    let aliases: BTreeSet<String> = sources.iter().flat_map(|(_, text)| text_aliases(text)).collect();
    let mut found = BTreeSet::new();
    let mut missing = vec![];
    for (file, text) in &sources {
        for field in credential_fields(text, &aliases) {
            let ty = &field[..field.find('.').unwrap()];
            let canaried = canary.contains(&format!("::{ty}>")) || canary.contains(&format!("::{ty} {{"));
            let at = format!("{file}: {field}");
            if !canaried && !allowed.contains_key(at.as_str()) {
                missing.push(at.clone());
            }
            found.insert(at);
        }
    }
    missing.sort();
    assert!(missing.is_empty(), "derive(Debug) over a credential's name: keep it in a type that redacts itself, print the type by hand, give it a line in the canary test, or say why it holds none in {list_name}: {missing:#?}");
    let stale: Vec<&&str> = allowed.keys().filter(|f| !found.contains(**f)).collect();
    assert!(stale.is_empty(), "{list_name} names fields no longer found: {stale:?}");
}

/// The source with comments and the insides of string and char literals blanked, so brackets
/// and commas left are the code's own.
fn code(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let blank = |out: &mut String, s: &[u8]| out.extend(s.iter().map(|&c| if c == b'\n' { '\n' } else { ' ' }));
    while i < b.len() {
        let rest = &b[i..];
        let end = if rest.starts_with(b"//") {
            rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            rest.windows(2).position(|w| w == b"*/").map_or(rest.len(), |p| p + 2)
        } else if let Some(hashes) = raw_string(b, i) {
            let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
            rest[hashes + 2..].windows(close.len()).position(|w| w == close).map_or(rest.len(), |p| hashes + 2 + p + close.len())
        } else if rest[0] == b'"' {
            let mut j = 1;
            while j < rest.len() && rest[j] != b'"' {
                j += if rest[j] == b'\\' { 2 } else { 1 };
            }
            j + 1
        } else if let Some(n) = char_literal(&text[i..]) {
            n
        } else {
            let n = text[i..].chars().next().unwrap().len_utf8();
            out.push_str(&text[i..i + n]);
            i += n;
            continue;
        };
        let end = end.min(rest.len());
        blank(&mut out, &rest[..end]);
        i += end;
    }
    out
}

/// The number of `#`s of a raw string (`r"…"`, `r#"…"#`, `br"…"`) starting at `i`; not a raw
/// identifier (`r#type`).
fn raw_string(b: &[u8], i: usize) -> Option<usize> {
    let ident = |at: usize| b[at].is_ascii_alphanumeric() || b[at] == b'_';
    let starts = i == 0 || !ident(i - 1) || (b[i - 1] == b'b' && (i == 1 || !ident(i - 2)));
    let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
    (b[i] == b'r' && starts && b.get(i + 1 + hashes) == Some(&b'"')).then_some(hashes)
}

/// The length of a char literal starting `s` (`'x'`, `'\n'`, `'é'`); a lifetime (`'a`) has no
/// closing quote after its first character.
fn char_literal(s: &str) -> Option<usize> {
    let mut cs = s.char_indices().skip(1);
    let (_, first) = cs.next()?;
    if s.as_bytes()[0] != b'\'' {
        return None;
    }
    if first == '\\' {
        return Some(s[2..].find('\'').map_or(s.len(), |p| p + 3));
    }
    cs.next().filter(|(_, c)| *c == '\'').map(|(at, _)| at + 1)
}

/// The text up to the bracket closing the one `s` starts with, and what follows it.
fn group(s: &str) -> (&str, &str) {
    let mut depth = 0;
    for (n, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (&s[1..n], &s[n + 1..]);
        }
    }
    (&s[1.min(s.len())..], "")
}

/// What follows the generics `s` starts with.
fn generics_end(s: &str) -> &str {
    let (mut depth, mut prev) = (0, ' ');
    for (n, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev != '-' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &s[n + 1..];
        }
        prev = c;
    }
    ""
}

/// `s` split on its top-level commas (not inside brackets or a type's `<…>`).
fn split_top(s: &str) -> Vec<&str> {
    let (mut depth, mut from, mut out, mut prev) = (0, 0, vec![], ' ');
    for (n, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if prev == '-' => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&s[from..n]);
                from = n + 1;
            }
            _ => {}
        }
        prev = c;
    }
    out.push(&s[from..]);
    out.into_iter().map(str::trim).filter(|p| !p.is_empty()).collect()
}

/// `s` past its leading attributes and visibility.
fn bare(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with("#[") {
            s = group(&s[1..]).1;
        } else if s.starts_with("pub(") {
            s = group(&s[3..]).1;
        } else if let Some(r) = s.strip_prefix("pub ") {
            s = r;
        } else {
            return s;
        }
    }
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty())
}

/// `snake_case` of a type's or variant's name (`ApiKey` → `api_key`).
fn snake(name: &str) -> String {
    let mut out = String::new();
    for (n, c) in name.chars().enumerate() {
        if c.is_uppercase() && n > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn credential_name(name: &str) -> bool {
    let n = snake(name);
    NAMES.iter().any(|w| n.contains(w)) || n == "value" || n.ends_with("_value") || n.ends_with("_key")
}

fn text_or_bytes(ty: &str, aliases: &BTreeSet<String>) -> bool {
    ty.contains("serde_json::Value") || words(ty).any(|w| TEXT.contains(&w) || aliases.contains(w))
}

/// Words a `type` alias of text or bytes may wrap them in.
const WRAPS: &[&str] = &["Vec", "Box", "Arc", "Rc", "Option", "Cow", "std", "sync", "rc", "borrow", "boxed", "vec", "bytes", "http", "static"];

/// The `type` aliases in `text` of text or bytes alone (`type Key = [u8; 32];`,
/// `type Name = Arc<str>;`), not of a tuple or a map that holds some.
fn text_aliases(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let (lhs, rhs) = bare(l).strip_prefix("type ")?.split_once('=')?;
            let rhs = rhs.split(';').next()?;
            let mut ws = words(rhs);
            let alone = ws.all(|w| TEXT.contains(&w) || WRAPS.contains(&w) || w.chars().all(|c| c.is_ascii_digit()));
            (alone && !rhs.contains('(')).then(|| words(lhs).next().map(str::to_string))?
        })
        .collect()
}

/// `Type.field` for each credential-named text or bytes field of a `derive(Debug)` struct or enum
/// in one source file (as [`code`] left it).
fn credential_fields(text: &str, aliases: &BTreeSet<String>) -> Vec<String> {
    let mut out = vec![];
    let tuple = |out: &mut Vec<String>, owner: &str, name: &str, body: &str| {
        if credential_name(name) {
            for (n, ty) in split_top(body).into_iter().enumerate() {
                if text_or_bytes(bare(ty), aliases) {
                    out.push(format!("{owner}.{n}"));
                }
            }
        }
    };
    // `owner`: the struct's or variant's own name; a key's (`ArchivedKey`) may hold its bytes in
    // any text field, whatever it's called (`versions`).
    let named = |out: &mut Vec<String>, ty: &str, owner: &str, body: &str| {
        for f in split_top(body) {
            if let Some((name, kind)) = bare(f).split_once(':')
                && (snake(owner).ends_with("_key") || credential_name(name.trim()))
                && text_or_bytes(kind, aliases)
            {
                out.push(format!("{ty}.{}", name.trim()));
            }
        }
    };
    let mut rest = text;
    while let Some(at) = rest.find("#[") {
        // The attributes before one item: does one derive `Debug`?
        let mut item = &rest[at..];
        let mut debug = false;
        while item.starts_with("#[") {
            let (attr, after) = group(&item[1..]);
            let attr = attr.trim_start();
            debug |= (attr.starts_with("derive") || attr.starts_with("cfg_attr")) && attr.contains("derive") && words(attr).any(|w| w == "Debug");
            item = after.trim_start();
        }
        rest = item;
        if !debug {
            continue;
        }
        let item = bare(item);
        let (kind, item) = if let Some(r) = item.strip_prefix("struct ") {
            ("struct", r)
        } else if let Some(r) = item.strip_prefix("enum ") {
            ("enum", r)
        } else {
            continue;
        };
        let ty = words(item).next().unwrap_or_default();
        // Past its generics (`<T: Fn() -> u8>`) and `where`: the body.
        let mut item = item[ty.len()..].trim_start();
        if item.starts_with('<') {
            item = generics_end(item);
        }
        let Some(open) = item.find(['{', '(', ';']) else { continue };
        let item = &item[open..];
        if item.starts_with(';') {
            continue;
        }
        let (body, _) = group(item);
        match (kind, item.starts_with('(')) {
            ("struct", true) => tuple(&mut out, ty, ty, body),
            ("struct", false) => named(&mut out, ty, ty, body),
            _ => {
                for v in split_top(body) {
                    let v = bare(v);
                    let name = words(v).next().unwrap_or_default();
                    let after = v[name.len()..].trim_start();
                    if after.starts_with('(') {
                        tuple(&mut out, &format!("{ty}.{name}"), name, group(after).0);
                    } else if after.starts_with('{') {
                        named(&mut out, ty, name, group(after).0);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// rolld, roll-edge, apps-control, code-github, code-review and roll-cli hold credentials too
    /// (clap's flags, Cloudflare's and AWS's keys, gates' passwords, GitHub's installation tokens,
    /// model providers' keys, the CLI's logins and connection strings): each crate's sources
    /// against the list next to them. roll-secrets runs
    /// [`super::check`] itself, beside its canary test. One thread a crate: one after another,
    /// unoptimised, they were the merge gate's slowest test.
    #[test]
    fn beyond_roll_secrets() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        std::thread::scope(|s| for (name, list) in [
            ("rolld", include_str!("../../rolld/src/debug-no-credential.txt")),
            ("roll-edge", include_str!("../../roll-edge/src/debug-no-credential.txt")),
            ("apps-control", include_str!("../../apps-control/src/debug-no-credential.txt")),
            ("code-github", include_str!("../../code-github/src/debug-no-credential.txt")),
            ("code-review", include_str!("../../code-review/src/debug-no-credential.txt")),
            ("roll-cli", include_str!("../../roll-cli/src/debug-no-credential.txt")),
        ] {
            s.spawn(move || super::check(&crates.join(name).join("src"), &format!("{name}/src/debug-no-credential.txt"), list, ""));
        });
    }

    /// Each shape the scan reads, and what it leaves alone.
    #[test]
    fn shapes() {
        let src = r##"
            type Key = [u8; 32];
            #[derive(Clone, Debug)]
            pub struct OwnLine { pub token: String, id: u64 }
            #[derive(Debug)]
            struct Borrowed<'a> {
                password: &'a str,
                /// "a comment, with: commas { and brackets"
                boxed_secret: Box<str>,
                #[serde(default = "x")]
                pub(crate) dsn: std::borrow::Cow<'static, str>,
                hmac: bytes::Bytes,
                challenge_key: Option<Key>,
                auth_value: http::HeaderValue,
                value: serde_json::Value,
                redacted_token: roll_secrets::Value,
                count: usize,
            }
            #[derive(Debug)]
            pub struct ApiKey(pub String);
            #[derive(Debug)]
            struct Name(String);
            #[cfg_attr(test, derive(PartialEq, Debug))]
            enum Auth<T: Fn() -> u8> { Bearer(String), Basic { user: String, password: String }, None, Other(T) }
            #[derive(Clone)]
            struct NotDebug { token: String }
            #[derive(Debug)]
            pub struct ArchivedKey { pub versions: Vec<(u32, String, i64)>, pub imported: Vec<u32> }
            #[derive(Debug)]
            pub struct Outgoing<'a> { pub host: &'a str, pub headers: &'a mut Vec<(String, String)>, pub query: Option<&'a mut String>, header_bytes: usize }
        "##;
        let mut found = super::credential_fields(&super::code(src), &super::text_aliases(&super::code(src)).into_iter().collect());
        found.sort();
        let want = ["ApiKey.0", "ArchivedKey.versions", "Auth.Bearer.0", "Auth.password", "Borrowed.auth_value", "Borrowed.boxed_secret", "Borrowed.challenge_key", "Borrowed.dsn", "Borrowed.hmac", "Borrowed.password", "Borrowed.value", "Outgoing.headers", "Outgoing.query", "OwnLine.token"];
        assert_eq!(found, want);
    }
}

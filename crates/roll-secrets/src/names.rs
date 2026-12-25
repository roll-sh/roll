//! The rules for slugs, keys, paths, tags and labels (docs/secrets.md, "Model").

use crate::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};

// A reference's parser holds them (`roll-secrets-ref`, re-exported as `crate::Reference`).
pub use roll_secrets_ref::{DEPTH_MAX, KEY_MAX, SEGMENT_MAX, SLUG_MAX};
pub const ENV_NAME_MAX: usize = 48;
pub const VALUE_MAX: usize = 64 * 1024;

/// The tag that makes a key sensitive (docs/secrets.md, "Sensitive keys"): its value reaches only
/// roll's runtimes and syncs, never a person or a token, and the tag can't be taken off.
pub const SENSITIVE: &str = "sensitive";

pub(crate) fn sensitive<S: AsRef<str>>(tags: &[S]) -> bool {
    tags.iter().any(|t| t.as_ref() == SENSITIVE)
}

/// The tag that makes a key plain (docs/secrets.md, "Plain keys"): configuration, not a secret
/// (`PORT`, `NODE_ENV`), as Doppler's unmasked secrets and Vercel's config variables. Health never
/// calls it exposed, weak or in the browser, a leak scan never matches it, and reads name it in
/// `plain` so a consumer may show it. Never together with [`SENSITIVE`].
pub const PLAIN: &str = "plain";

pub(crate) fn plain<S: AsRef<str>>(tags: &[S]) -> bool {
    tags.iter().any(|t| t.as_ref() == PLAIN)
}

/// The tag that keeps a key to its own environment (docs/secrets.md, "Keys kept to their
/// environment"): an environment based on this one doesn't inherit it (imports keep their own
/// rules). It only narrows who reads the key, so any writer may set it; like [`SENSITIVE`], only
/// deleting the key takes it off.
pub const NO_INHERIT: &str = "no-inherit";

pub(crate) fn no_inherit<S: AsRef<str>>(tags: &[S]) -> bool {
    tags.iter().any(|t| t.as_ref() == NO_INHERIT)
}

/// Where the tags start that opt a key in for one of roll's own uses of it (docs/secrets.md,
/// "Sensitive keys"): `use-apps-dns` lets roll apps write a domain's records with it once
/// ([`crate::Secrets::use_once`] with `apps.dns`), even when it's sensitive. Only an admin of the
/// key's folder adds or removes one.
pub const USE_PREFIX: &str = "use-";

/// The tag that opts a key in for the use `id` (`apps.dns` → `use-apps-dns`); None unless `id` is
/// `<product>.<use>`, each a-z and 0-9, so no two ids share a tag.
pub fn use_tag(id: &str) -> Option<String> {
    let (product, what) = id.split_once('.')?;
    let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    (part(product) && part(what) && USE_PREFIX.len() + id.len() <= 32).then(|| format!("{USE_PREFIX}{product}-{what}"))
}

/// The opt-in tags among `tags`.
pub(crate) fn uses(tags: &[String]) -> BTreeSet<String> {
    tags.iter().filter(|t| t.starts_with(USE_PREFIX)).cloned().collect()
}

/// The tags a write that carries a list from elsewhere (a promote's source, a product's chosen
/// tags) leaves on a key that has `current`: `carried` without its opt-ins, plus the key's own
/// opt-ins, `sensitive` and `no-inherit`. Who may use a key is the key's, not what moves between
/// environments: such a write never opts a key in or out (`allow-use` does) and never takes
/// `sensitive` or `no-inherit` off. `current` as it is when nothing changes, so an unchanged key
/// compares equal. Past [`TAGS_MAX`], the carried tags go first, from the last (never those two).
pub fn carried_tags(carried: &[String], current: &[String]) -> Vec<String> {
    let kept = |t: &String| t.starts_with(USE_PREFIX) || t == SENSITIVE || t == NO_INHERIT;
    let mut out: Vec<String> = carried.iter().filter(|t| !t.starts_with(USE_PREFIX)).cloned().collect();
    for t in current.iter().filter(|t| kept(t)) {
        if !out.contains(t) {
            out.push(t.clone());
        }
    }
    if sensitive(&out) {
        out.retain(|t| t != PLAIN);
    }
    while out.len() > TAGS_MAX {
        let Some(i) = out.iter().rposition(|t| !kept(t)) else { break };
        out.remove(i);
    }
    let same = out.len() == current.len() && out.iter().all(|t| current.contains(t));
    if same { current.to_vec() } else { out }
}

/// `tags` with `sensitive`, for a value that comes back from before its key was tagged: as a copy
/// lands on a sensitive key ([`carried_tags`]), with its own opt-ins.
pub(crate) fn with_sensitive(tags: &[String]) -> Vec<String> {
    if sensitive(tags) {
        return tags.to_vec();
    }
    let own: Vec<String> = uses(tags).into_iter().chain([SENSITIVE.to_string()]).collect();
    carried_tags(tags, &own)
}
pub const COMMENT_MAX: usize = 1000;
pub const TAGS_MAX: usize = 16;
pub const LABELS_MAX: usize = 16;
pub const MESSAGE_MAX: usize = 500;
/// The last millisecond of 9999: times callers send (an expiry) stay below it.
pub const MAX_TIME: i64 = 253_402_300_799_999;

fn bad(m: impl Into<String>) -> Error {
    Error::BadRequest(m.into())
}

/// 1–32 characters of `[a-z0-9-]`, not starting or ending with `-`.
pub fn slug(s: &str) -> Result<()> {
    if roll_secrets_ref::is_slug(s) { Ok(()) } else { Err(bad(format!("an environment slug is 1–{SLUG_MAX} characters of a-z, 0-9 and -, not starting or ending with - (got {s:?})"))) }
}

pub fn env_name(s: &str) -> Result<()> {
    match s.trim().chars().count() {
        1..=ENV_NAME_MAX if s.trim() == s && !s.chars().any(char::is_control) => Ok(()),
        _ => Err(bad(format!("an environment name is 1–{ENV_NAME_MAX} characters"))),
    }
}

/// `[A-Za-z_][A-Za-z0-9_]*`, at most 256 characters: an environment variable's name.
pub fn key(s: &str) -> Result<()> {
    if roll_secrets_ref::is_key(s) {
        Ok(())
    } else {
        Err(bad(format!("a key is a letter or _ then letters, digits and _, at most {KEY_MAX} characters (got {:?})", truncate(s, 40))))
    }
}

pub fn value(s: &str) -> Result<()> {
    if s.len() <= VALUE_MAX { Ok(()) } else { Err(bad(format!("a value is at most {} KiB", VALUE_MAX / 1024))) }
}

pub fn comment(s: &str) -> Result<()> {
    if s.chars().count() <= COMMENT_MAX { Ok(()) } else { Err(bad(format!("a comment is at most {COMMENT_MAX} characters"))) }
}

pub fn message(s: &str) -> Result<()> {
    if s.chars().count() <= MESSAGE_MAX { Ok(()) } else { Err(bad(format!("a message is at most {MESSAGE_MAX} characters"))) }
}

/// Why an admin applies something without its approvals (`bypass`): required, and audited with it.
pub fn bypass_reason(reason: Option<&str>) -> Result<String> {
    let r = reason.map(str::trim).unwrap_or_default();
    if r.is_empty() {
        return Err(bad("a bypass needs a reason (why this can't wait for an approval): it goes in the audit log"));
    }
    message(r)?;
    Ok(r.to_string())
}

pub fn tags(t: &[String]) -> Result<()> {
    if t.len() > TAGS_MAX {
        return Err(bad(format!("at most {TAGS_MAX} tags")));
    }
    for tag in t {
        let ok = (1..=32).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !ok {
            return Err(bad(format!("a tag is 1–32 characters of a-z, 0-9 and - (got {:?})", truncate(tag, 40))));
        }
    }
    if sensitive(t) && plain(t) {
        return Err(bad(format!("a key is {SENSITIVE} or {PLAIN}, never both")));
    }
    Ok(())
}

pub fn labels(l: &BTreeMap<String, String>) -> Result<()> {
    if l.len() > LABELS_MAX {
        return Err(bad(format!("at most {LABELS_MAX} labels")));
    }
    let ok = |s: &str| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b));
    for (k, v) in l {
        if !ok(k) || !ok(v) {
            return Err(bad("label keys and values are 1–64 characters of a-z, 0-9, _, . and -"));
        }
    }
    Ok(())
}

/// A folder path in its one spelling: `/`, or `/a/b` with 1–8 segments of `[A-Za-z0-9_-]`.
/// A trailing `/` is dropped.
pub fn path(p: &str) -> Result<String> {
    roll_secrets_ref::folder(p).ok_or_else(|| bad(format!("a path is / or /folder/… with up to {DEPTH_MAX} folders of A-Z, a-z, 0-9, _ and - (got {:?})", truncate(p, 80))))
}

pub fn segment(s: &str) -> bool {
    roll_secrets_ref::is_segment(s)
}

/// The parent folders of `path`, root first, not including `path` itself.
pub fn parents(path: &str) -> Vec<String> {
    let mut out = vec![];
    if path == "/" {
        return out;
    }
    out.push("/".to_string());
    let segs: Vec<&str> = path[1..].split('/').collect();
    for i in 1..segs.len() {
        out.push(format!("/{}", segs[..i].join("/")));
    }
    out
}

/// Whether `path` is `prefix` or under it (segment-wise: `/api` covers `/api/x`, not `/apix`).
pub fn under(path: &str, prefix: &str) -> bool {
    prefix == "/" || path == prefix || path.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `<prefix>_` and `n` random characters of lowercase base32.
pub fn new_id(prefix: &str, n: usize) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = vec![0u8; n];
    roll_crypto::random(&mut b);
    let suffix: String = b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect();
    format!("{prefix}_{suffix}")
}

/// A URL's host (no user info, path or query): what's shown of a URL that's a credential, such as
/// a chat's incoming webhook.
pub(crate) fn url_host(u: &str) -> String {
    u.split("://").nth(1).and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or_default().rsplit('@').next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_have_one_spelling() {
        assert_eq!(path("").unwrap(), "/");
        assert_eq!(path("/").unwrap(), "/");
        assert_eq!(path("/api/").unwrap(), "/api");
        assert_eq!(path("/api/stripe").unwrap(), "/api/stripe");
        for p in ["api", "//", "/a//b", "/a b", "/../x", "/a/b/c/d/e/f/g/h/i"] {
            assert!(path(p).is_err(), "{p}");
        }
        assert_eq!(parents("/a/b/c"), ["/", "/a", "/a/b"]);
        assert!(under("/api/x", "/api") && !under("/apix", "/api") && under("/x", "/"));
    }
}

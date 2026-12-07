//! Names (`<owner>/<name>`), tags, references, and the routes under `/v2/`.
//!
//! `<owner>` is a roll code owner name: 1–39 of `a-z`, `0-9` and single hyphens. `<name>` is one
//! to four components joined by `/`, each OCI's `[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*`, at most 200
//! characters, and none of them a word the routes use (`blobs`, `manifests`, `tags`,
//! `referrers`, `uploads`), so a `/v2` path always parses one way.

use crate::digest::Digest;

pub const MAX_NAME: usize = 200;
pub const MAX_COMPONENTS: usize = 4;
pub const MAX_TAG: usize = 128;
/// Components a name can't have: they end it in a `/v2` path.
pub const RESERVED_COMPONENTS: [&str; 5] = ["blobs", "manifests", "tags", "referrers", "uploads"];

/// Whether `s` is a roll code owner name (lowercase only: a registry name is never folded).
pub fn valid_owner(s: &str) -> bool {
    (1..=39).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !s.starts_with('-') && !s.ends_with('-') && !s.contains("--")
}

/// One component: `[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*`.
pub fn valid_component(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || !alnum(b[0]) || !alnum(b[b.len() - 1]) {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        if alnum(b[i]) {
            i += 1;
            continue;
        }
        // A separator run: `.`, `_`, `__` or one or more `-`.
        let start = i;
        while i < b.len() && !alnum(b[i]) {
            i += 1;
        }
        let sep = &b[start..i];
        let ok = sep == b"." || sep == b"_" || sep == b"__" || sep.iter().all(|&c| c == b'-');
        if !ok {
            return false;
        }
    }
    true
}

fn alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Whether `name` (below the owner) is a package name roll takes.
pub fn valid_package_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    !name.is_empty() && name.len() <= MAX_NAME && parts.len() <= MAX_COMPONENTS && parts.iter().all(|p| valid_component(p) && !RESERVED_COMPONENTS.contains(p))
}

/// A full name split into its owner and the name below it, or `None` when it breaks the grammar.
pub fn split_full_name(full: &str) -> Option<(&str, &str)> {
    let (owner, name) = full.split_once('/')?;
    (valid_owner(owner) && valid_package_name(name)).then_some((owner, name))
}

/// `[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}`.
pub fn valid_tag(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= MAX_TAG && (b[0].is_ascii_alphanumeric() || b[0] == b'_') && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c))
}

/// What `…/manifests/<ref>` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    Tag(String),
    Digest(Digest),
}

/// Why a reference was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefError {
    /// It has a `:`, so it's meant as a digest, and isn't one roll takes.
    Digest(crate::digest::DigestError),
    Tag,
}

impl Reference {
    pub fn parse(s: &str) -> Result<Reference, RefError> {
        if s.contains(':') {
            return Digest::parse(s).map(Reference::Digest).map_err(RefError::Digest);
        }
        if valid_tag(s) { Ok(Reference::Tag(s.to_string())) } else { Err(RefError::Tag) }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Reference::Tag(t) => t,
            Reference::Digest(d) => d.as_str(),
        }
    }
}

/// A request under `/v2/`, its name not yet checked against the grammar (the handler does, so a
/// bad name is `NAME_INVALID` and not a 404).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `/v2/`
    Base,
    /// `/v2/_catalog`
    Catalog,
    Manifest { name: String, reference: String },
    Blob { name: String, digest: String },
    /// `…/blobs/uploads/` (a new session)
    Uploads { name: String },
    /// `…/blobs/uploads/<id>`
    Upload { name: String, id: String },
    Tags { name: String },
    Referrers { name: String, digest: String },
}

impl Route {
    /// The route `rest` (the path after `/v2/`) names. The first segment that is a route word ends
    /// the name: names can't have one.
    pub fn parse(rest: &str) -> Option<Route> {
        if rest.is_empty() {
            return Some(Route::Base);
        }
        if rest == "_catalog" {
            return Some(Route::Catalog);
        }
        let segs: Vec<&str> = rest.split('/').collect();
        let at = segs.iter().position(|s| matches!(*s, "manifests" | "blobs" | "tags" | "referrers"))?;
        if at == 0 {
            return None;
        }
        let name = segs[..at].join("/");
        let tail = &segs[at..];
        Some(match tail {
            ["manifests", r] if !r.is_empty() => Route::Manifest { name, reference: r.to_string() },
            ["blobs", "uploads"] | ["blobs", "uploads", ""] => Route::Uploads { name },
            ["blobs", "uploads", id] => Route::Upload { name, id: id.to_string() },
            ["blobs", d] if !d.is_empty() => Route::Blob { name, digest: d.to_string() },
            ["tags", "list"] => Route::Tags { name },
            ["referrers", d] if !d.is_empty() => Route::Referrers { name, digest: d.to_string() },
            _ => return None,
        })
    }

    /// The full name the route is about, if any.
    pub fn name(&self) -> Option<&str> {
        match self {
            Route::Base | Route::Catalog => None,
            Route::Manifest { name, .. } | Route::Blob { name, .. } | Route::Uploads { name } | Route::Upload { name, .. } | Route::Tags { name } | Route::Referrers { name, .. } => Some(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["api", "shop/api", "a.b", "a_b", "a__b", "a---b", "a/b/c/d", "x9"] {
            assert!(valid_package_name(ok), "{ok}");
        }
        for bad in ["", "API", "a//b", "/a", "a/", "-a", "a-", "a.", ".a", "a..b", "a___b", "a.-b", "a/b/c/d/e", "blobs", "x/manifests", "tags/x", "uploads", "referrers", "a b", "ä"] {
            assert!(!valid_package_name(bad), "{bad}");
        }
        assert!(!valid_package_name(&"a".repeat(201)));
        assert!(valid_package_name(&"a".repeat(200)));
        assert!(valid_owner("acme") && valid_owner("a-b") && !valid_owner("A") && !valid_owner("a--b") && !valid_owner("-a") && !valid_owner(&"a".repeat(40)));
        assert_eq!(split_full_name("acme/shop/api"), Some(("acme", "shop/api")));
        assert_eq!(split_full_name("acme"), None);
        assert_eq!(split_full_name("Acme/api"), None);
    }

    #[test]
    fn tags_and_references() {
        assert!(valid_tag("1.4.0") && valid_tag("_x") && valid_tag("latest") && valid_tag(&"a".repeat(128)));
        assert!(!valid_tag("") && !valid_tag(".x") && !valid_tag("-x") && !valid_tag("a/b") && !valid_tag(&"a".repeat(129)) && !valid_tag("a+b"));
        assert!(matches!(Reference::parse("v1"), Ok(Reference::Tag(_))));
        assert!(matches!(Reference::parse(&format!("sha256:{}", "a".repeat(64))), Ok(Reference::Digest(_))));
        assert!(matches!(Reference::parse("sha256:zz"), Err(RefError::Digest(_))));
        assert_eq!(Reference::parse("bad/tag"), Err(RefError::Tag));
    }

    #[test]
    fn routes_parse_one_way() {
        assert_eq!(Route::parse(""), Some(Route::Base));
        assert_eq!(Route::parse("_catalog"), Some(Route::Catalog));
        assert_eq!(Route::parse("acme/shop/api/manifests/1.0"), Some(Route::Manifest { name: "acme/shop/api".into(), reference: "1.0".into() }));
        assert_eq!(Route::parse("acme/api/blobs/uploads/"), Some(Route::Uploads { name: "acme/api".into() }));
        assert_eq!(Route::parse("acme/api/blobs/uploads"), Some(Route::Uploads { name: "acme/api".into() }));
        assert_eq!(Route::parse("acme/api/blobs/uploads/upl_x"), Some(Route::Upload { name: "acme/api".into(), id: "upl_x".into() }));
        assert_eq!(Route::parse("acme/api/blobs/sha256:x"), Some(Route::Blob { name: "acme/api".into(), digest: "sha256:x".into() }));
        assert_eq!(Route::parse("acme/api/tags/list"), Some(Route::Tags { name: "acme/api".into() }));
        assert_eq!(Route::parse("acme/api/referrers/sha256:x"), Some(Route::Referrers { name: "acme/api".into(), digest: "sha256:x".into() }));
        assert_eq!(Route::parse("manifests/x"), None);
        assert_eq!(Route::parse("acme/api"), None);
        assert_eq!(Route::parse("acme/api/manifests/"), None);
        assert_eq!(Route::parse("acme/api/tags/other"), None);
        assert_eq!(Route::parse("acme/api/blobs/uploads/a/b"), None);
    }
}

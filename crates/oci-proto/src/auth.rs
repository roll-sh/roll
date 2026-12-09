//! Docker's token authentication: scopes (`repository:acme/api:pull,push`), the
//! `WWW-Authenticate` challenge, and `Link` pagination.

use serde::{Deserialize, Serialize};

/// What a registry request does to a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Pull,
    Push,
    Delete,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Pull => "pull",
            Action::Push => "push",
            Action::Delete => "delete",
        }
    }
}

/// One scope a client asks for: `repository:<name>:<actions>`. Other resource types (`registry`,
/// `repository(plugin)`) are kept so the answer can grant nothing for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub kind: String,
    pub name: String,
    pub actions: Vec<Action>,
    /// `*` asked: pull and push (never delete implicitly).
    pub all: bool,
}

impl Scope {
    /// One `scope=` value; a value may hold several scopes separated by spaces.
    pub fn parse_all(value: &str) -> Vec<Scope> {
        value.split(' ').filter(|s| !s.is_empty()).filter_map(Scope::parse).collect()
    }

    pub fn parse(s: &str) -> Option<Scope> {
        if s.len() > 512 {
            return None;
        }
        let (kind, rest) = s.split_once(':')?;
        let (name, actions) = rest.rsplit_once(':')?;
        if name.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        let mut all = false;
        for a in actions.split(',').map(str::trim) {
            match a {
                "pull" => out.push(Action::Pull),
                "push" => out.push(Action::Push),
                "delete" => out.push(Action::Delete),
                "*" => {
                    all = true;
                    out.extend([Action::Pull, Action::Push]);
                }
                _ => {}
            }
        }
        out.sort();
        out.dedup();
        Some(Scope { kind: kind.to_string(), name: name.to_string(), actions: out, all })
    }

    pub fn is_repository(&self) -> bool {
        self.kind == "repository"
    }

    /// `repository:<name>:<actions>`.
    pub fn render(name: &str, actions: &[Action]) -> String {
        format!("repository:{name}:{}", actions.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(","))
    }
}

/// `WWW-Authenticate: Bearer realm="…",service="…"[,scope="…"][,error="insufficient_scope"]`.
pub fn challenge(realm: &str, service: &str, scope: Option<&str>, insufficient: bool) -> String {
    let mut s = format!("Bearer realm=\"{}\",service=\"{}\"", quote(realm), quote(service));
    if let Some(scope) = scope {
        s.push_str(&format!(",scope=\"{}\"", quote(scope)));
    }
    if insufficient {
        s.push_str(",error=\"insufficient_scope\"");
    }
    s
}

fn quote(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().replace('\\', "\\\\").replace('"', "\\\"")
}

/// A next page's `Link: <path?n=&last=>; rel="next"` (`last` percent-encoded).
pub fn next_link(path: &str, n: usize, last: &str, extra: &str) -> String {
    format!("<{path}?n={n}&last={}{extra}>; rel=\"next\"", encode(last))
}

/// Percent-encoding for a query value: everything but unreserved characters.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The token endpoint's answer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenAnswer {
    pub token: String,
    pub access_token: String,
    pub expires_in: u64,
    pub issued_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes() {
        let s = Scope::parse("repository:acme/api:pull,push").unwrap();
        assert_eq!((s.kind.as_str(), s.name.as_str(), s.actions.clone()), ("repository", "acme/api", vec![Action::Pull, Action::Push]));
        let s = Scope::parse("repository:acme/api:*").unwrap();
        assert!(s.all && !s.actions.contains(&Action::Delete));
        assert_eq!(Scope::parse("repository:acme/api:delete").unwrap().actions, vec![Action::Delete]);
        assert_eq!(Scope::parse("repository:acme/api:frobnicate").unwrap().actions, vec![]);
        assert!(!Scope::parse("registry:catalog:*").unwrap().is_repository());
        assert_eq!(Scope::parse("repository::pull"), None);
        assert_eq!(Scope::parse("nonsense"), None);
        assert_eq!(Scope::parse_all("repository:a/b:pull repository:a/c:push").len(), 2);
        assert_eq!(Scope::render("a/b", &[Action::Pull, Action::Push]), "repository:a/b:pull,push");
    }

    #[test]
    fn challenges_and_links() {
        assert_eq!(challenge("http://x/v2/token", "x", None, false), "Bearer realm=\"http://x/v2/token\",service=\"x\"");
        assert_eq!(
            challenge("http://x/v2/token", "x", Some("repository:a/b:pull"), true),
            "Bearer realm=\"http://x/v2/token\",service=\"x\",scope=\"repository:a/b:pull\",error=\"insufficient_scope\""
        );
        assert_eq!(challenge("a\"b", "s", None, false), "Bearer realm=\"a\\\"b\",service=\"s\"");
        assert_eq!(next_link("/v2/a/b/tags/list", 2, "v1.0", ""), "</v2/a/b/tags/list?n=2&last=v1.0>; rel=\"next\"");
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
    }
}

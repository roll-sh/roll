//! `roll://` references (docs/secrets.md, "References in files"), as 1Password's `op://`: a file
//! committed with the shape of its configuration and no value. `roll://ENV/KEY` is a key in this
//! project's environment, `roll://ENV/folder/sub/KEY` one in a folder, `roll://PROJECT@ENV/KEY`
//! one in another project (its name or `prj_…` id). This module only reads them; `secrets.rs`
//! resolves them.

/// One reference.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ref {
    pub project: Option<String>,
    pub env: String,
    pub path: String,
    pub key: String,
}

impl Ref {
    /// The reference as written in a file: `roll://[PROJECT@]ENV[/folder]/KEY`.
    pub fn text(&self) -> String {
        let project = self.project.as_ref().map(|p| format!("{p}@")).unwrap_or_default();
        let folder = if self.path == "/" { "" } else { self.path.as_str() };
        format!("roll://{project}{}{folder}/{}", self.env, self.key)
    }

    /// `value` as a reference, if it's one (`roll://…`); an error if it's a malformed one.
    pub fn parse(value: &str) -> anyhow::Result<Option<Ref>> {
        let Some(rest) = value.trim().strip_prefix("roll://") else { return Ok(None) };
        let bad = || anyhow::anyhow!("{value}: a reference is roll://ENV/KEY, roll://ENV/folder/KEY or roll://PROJECT@ENV/KEY");
        let (project, rest) = match rest.split_once('@') {
            Some((p, r)) if !p.is_empty() && !p.contains('/') => (Some(p.to_string()), r),
            Some(_) => return Err(bad()),
            None => (None, rest),
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let ok = |p: &&str| !p.is_empty() && *p != "." && *p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if parts.len() < 2 || !parts.iter().all(ok) {
            return Err(bad());
        }
        let path = if parts.len() == 2 { "/".to_string() } else { format!("/{}", parts[1..parts.len() - 1].join("/")) };
        Ok(Some(Ref { project, env: parts[0].to_string(), path, key: parts[parts.len() - 1].to_string() }))
    }
}

/// A dotenv file's entries, in order, as every `.env` roll writes is read back
/// (`roll_secrets_ref::parse_dotenv`; docs/secrets.md, "Quoting"): a quoted value may go on over
/// several lines. The first line it can't read is an error naming the line, never its text: it may
/// hold a value.
pub fn parse_env_file(text: &str, file: &str) -> anyhow::Result<Vec<(String, String)>> {
    roll_secrets_ref::parse_dotenv(text).into_iter().map(|r| r.map(|e| (e.key, e.value)).map_err(|e| anyhow::anyhow!("{file}:{}: {}", e.line, e.why))).collect()
}

/// The `roll://` references in a template's text, with where each starts and ends: a reference
/// runs to the first space, quote, bracket or comma.
pub fn find_in_text(text: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut from = 0;
    while let Some(i) = text[from..].find("roll://") {
        let start = from + i;
        let end = text[start..].find(|c: char| c.is_whitespace() || "\"'`)]},;<>".contains(c)).map_or(text.len(), |e| start + e);
        out.push((start, end));
        from = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_and_env_files_read_as_written() {
        let r = |v: &str| Ref::parse(v).unwrap().unwrap();
        assert_eq!(r("roll://production/DB_URL"), Ref { project: None, env: "production".into(), path: "/".into(), key: "DB_URL".into() });
        assert_eq!(r("roll://shop@staging/payments/stripe/KEY").path, "/payments/stripe");
        assert_eq!(r("roll://shop@staging/KEY").project.as_deref(), Some("shop"));
        assert!(Ref::parse("postgres://u:p@h/db").unwrap().is_none());
        assert!(Ref::parse("roll://production").is_err() && Ref::parse("roll://prod/../KEY").is_err());
        let file = "# config\nexport PORT=8080\nDB_URL=roll://production/DB_URL\nGREETING=\"hi\\nthere\"\nRAW='a#b'\nNOTE=plain # comment\n";
        assert_eq!(
            parse_env_file(file, ".env").unwrap(),
            [("PORT", "8080"), ("DB_URL", "roll://production/DB_URL"), ("GREETING", "hi\nthere"), ("RAW", "a#b"), ("NOTE", "plain")].map(|(k, v)| (k.to_string(), v.to_string()))
        );
        let tpl = "url: \"roll://production/DB_URL\"\nkey: roll://shop@staging/KEY, port: 1";
        let refused = parse_env_file("A=1\nKEY=\"line one\nsecret=two\n", ".env").unwrap_err().to_string();
        assert!(refused.contains(".env:2") && !refused.contains("secret"), "{refused}");
        assert_eq!(find_in_text(tpl).iter().map(|(s, e)| &tpl[*s..*e]).collect::<Vec<_>>(), ["roll://production/DB_URL", "roll://shop@staging/KEY"]);
    }
}

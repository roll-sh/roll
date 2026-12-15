//! `roll secrets agent --template FILE` (docs/secrets.md, "A local agent"): `--write`'s file
//! rendered from a template instead of as dotenv or JSON, as Vault Agent's and Infisical's agent's
//! templates are, with as little language as that needs. A template is text with tags:
//!
//! - `{{ .KEY }}` is the value of `KEY` in the agent's own folder, as it is;
//! - `{{ .KEY | json }}` passes it through filters, left to right: `json` (a JSON string, quoted),
//!   `yaml` (a YAML double-quoted scalar), `shell` (a single-quoted shell word), `dotenv` (a dotenv
//!   line's right-hand side, quoted as every `.env` roll writes) and `base64` (standard, padded).
//!
//! Nothing else: no conditions, loops, functions, includes, files, environment or commands, so a
//! template can only arrange the folder's values. Every `{{` opens a tag. A tag that doesn't parse
//! is an error when the template is read, and a key the folder hasn't got is an error at start and
//! at every render: never rendered empty. Errors name tags and keys, never a value.

use std::collections::{BTreeMap, BTreeSet};

/// The largest template read (`--template`'s file).
pub(super) const MAX_BYTES: u64 = 64 << 10;

/// A filter a tag can pass a value through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    Json,
    Yaml,
    Shell,
    Dotenv,
    Base64,
}

impl Filter {
    const ALL: &'static str = "json, yaml, shell, dotenv, base64";

    fn parse(s: &str) -> Option<Filter> {
        Some(match s {
            "json" => Filter::Json,
            "yaml" => Filter::Yaml,
            "shell" => Filter::Shell,
            "dotenv" => Filter::Dotenv,
            "base64" => Filter::Base64,
            _ => return None,
        })
    }

    fn apply(self, v: &str) -> String {
        match self {
            Filter::Json => serde_json::to_string(v).expect("a string"),
            Filter::Yaml => yaml_quoted(v),
            Filter::Shell => roll_secrets_ref::shell_value(v),
            Filter::Dotenv => roll_secrets_ref::dotenv_value(v),
            Filter::Base64 => {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.encode(v)
            }
        }
    }
}

/// A YAML double-quoted scalar any YAML 1.1 or 1.2 reader reads back as `v`: `\` and `"` escaped,
/// and every control character (C0, DEL, C1, which include YAML 1.1's line breaks NEL), the line
/// and paragraph separators and the byte-order mark as `\uXXXX`, so nothing folds or breaks a line.
fn yaml_quoted(v: &str) -> String {
    let mut s = String::with_capacity(v.len() + 2);
    s.push('"');
    for c in v.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '"' => s.push_str("\\\""),
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '\r' => s.push_str("\\r"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}') => s.push_str(&format!("\\u{:04X}", c as u32)),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

enum Part {
    Text(String),
    Key { key: String, filters: Vec<Filter> },
}

/// A template, parsed. No `Debug`: it never holds a value, but a rendered one does.
pub(super) struct Template {
    parts: Vec<Part>,
}

impl Template {
    /// Parses `text`, saying which tag (by line) doesn't parse and why.
    pub(super) fn parse(text: &str) -> Result<Template, String> {
        let mut parts = vec![];
        let mut rest = text;
        let line = |at: &str| text[..text.len() - at.len()].matches('\n').count() + 1;
        while let Some(open) = rest.find("{{") {
            if open > 0 {
                parts.push(Part::Text(rest[..open].to_string()));
            }
            let at = &rest[open..];
            let close = at.find("}}").ok_or_else(|| format!("line {}: a {{{{ that isn't closed with }}}}", line(at)))?;
            let tag = &at[2..close];
            let bad = |why: &str| format!("line {}: {{{{{tag}}}}}: {why}", line(at));
            if tag.contains("{{") || tag.contains('\n') {
                return Err(bad("a tag is one line, {{ .KEY }} or {{ .KEY | filter }}"));
            }
            let mut pieces = tag.split('|').map(str::trim);
            let name = pieces.next().unwrap_or_default();
            let key = name.strip_prefix('.').ok_or_else(|| bad("a tag names a key of the agent's folder, as .KEY"))?;
            if !roll_secrets_ref::is_key(key) {
                return Err(bad("not a key's name (a letter or _, then letters, digits and _)"));
            }
            let filters = pieces.map(|f| Filter::parse(f).ok_or_else(|| bad(&format!("{f:?} isn't a filter (they're {})", Filter::ALL)))).collect::<Result<_, _>>()?;
            parts.push(Part::Key { key: key.to_string(), filters });
            rest = &at[close + 2..];
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_string()));
        }
        Ok(Template { parts })
    }

    /// Reads and parses `--template`'s file, once: at most [`MAX_BYTES`], UTF-8.
    pub(super) fn read(file: &std::path::Path) -> anyhow::Result<Template> {
        use std::io::Read;
        let f = std::fs::File::open(file).map_err(|e| anyhow::anyhow!("--template {}: {e}", file.display()))?;
        let mut bytes = vec![];
        f.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| anyhow::anyhow!("--template {}: {e}", file.display()))?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "--template {}: over {} KiB", file.display(), MAX_BYTES >> 10);
        let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("--template {}: not UTF-8", file.display()))?;
        Template::parse(&text).map_err(|e| anyhow::anyhow!("--template {}: {e}", file.display()))
    }

    /// The keys the template names.
    pub(super) fn keys(&self) -> BTreeSet<&str> {
        self.parts.iter().filter_map(|p| if let Part::Key { key, .. } = p { Some(key.as_str()) } else { None }).collect()
    }

    /// The template with `values`, or which keys it names that aren't there (`withheld`: set, but
    /// not given to this login), saying so without a value.
    pub(super) fn render(&self, values: &BTreeMap<String, String>, withheld: &[String]) -> Result<String, String> {
        let missing: Vec<String> = self.keys().into_iter().filter(|k| !values.contains_key(*k)).map(|k| if withheld.iter().any(|w| w == k) { format!("{k} (not given to this login)") } else { k.to_string() }).collect();
        if !missing.is_empty() {
            return Err(format!("the template names {}, which the folder hasn't got", missing.join(", ")));
        }
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Key { key, filters } => {
                    let v = filters.iter().fold(values[key].clone(), |v, f| f.apply(&v));
                    out.push_str(&v);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Each filter's output reads back as the value in its own language; what isn't a tag is copied.
    #[test]
    fn filters_escape_quotes_and_line_breaks_for_their_reader() {
        let v = "fake \"it's\"\nline\\two\u{85}$HOME `x`";
        let t = Template::parse("j={{ .V | json }}\ny: {{.V|yaml}}\ns={{ .V | shell }}\nd={{ .V | dotenv }}\nb={{ .V | base64 }}\nr={{ .P }}\n").unwrap();
        let out = t.render(&values(&[("V", v), ("P", "plain")]), &[]).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(serde_json::from_str::<String>(lines[0].strip_prefix("j=").unwrap()).unwrap(), v);
        let yaml: BTreeMap<String, String> = serde_yaml_ng::from_str(lines[1]).unwrap();
        assert_eq!(yaml["y"], v);
        // A shell word keeps the line break inside its quotes.
        assert!(out.contains(&format!("\ns={}\n", roll_secrets_ref::shell_value(v))), "{out}");
        assert!(out.contains(&format!("d={}\n", roll_secrets_ref::dotenv_value(v))));
        use base64::Engine;
        let b = out.lines().find_map(|l| l.strip_prefix("b=")).unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(b).unwrap(), v.as_bytes());
        assert!(out.ends_with("r=plain\n"));
    }

    /// A tag that isn't a key with known filters is refused when it's read, by line; a key the
    /// folder hasn't got is refused when it renders, never rendered empty.
    #[test]
    fn a_bad_tag_or_an_unknown_key_is_an_error() {
        for (t, says) in [
            ("a\n{{ .K", "line 2"),
            ("{{ K }}", ".KEY"),
            ("{{ .K | upper }}", "isn't a filter"),
            ("{{ .K | }}", "isn't a filter"),
            ("{{ .1K }}", "not a key"),
            ("{{ .K\n}}", "one line"),
            ("{{ .K }", "isn't closed"),
            ("{{ env \"HOME\" }}", ".KEY"),
        ] {
            let e = Template::parse(t).err().unwrap_or_else(|| panic!("{t:?} parsed"));
            assert!(e.contains(says), "{t:?}: {e}");
        }
        let t = Template::parse("{{ .A }}{{ .B }}{{ .C }}").unwrap();
        let e = t.render(&values(&[("A", "fake-a")]), &["C".into()]).unwrap_err();
        assert!(e.contains("B, C (not given to this login)") && !e.contains("fake-a"), "{e}");
    }
}

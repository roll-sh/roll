//! `roll secrets agent --template FILE` and `--render TEMPLATE=OUT` (docs/secrets.md, "A local
//! agent"): the agent's files rendered from a template instead of as dotenv or JSON, as Vault Agent's and Infisical's agent's
//! templates are, with as little language as that needs. A template is text with tags:
//!
//! - `{{ .KEY }}` is the value of `KEY` in the agent's own folder, as it is;
//! - `{{ .KEY | json }}` passes it through filters, left to right: `json` (a JSON string, quoted),
//!   `yaml` (a YAML double-quoted scalar), `shell` (a single-quoted shell word), `dotenv` (a dotenv
//!   line's right-hand side, quoted as every `.env` roll writes) and `base64` (standard, padded);
//! - `{{ range . }}…{{ end }}` repeats what's between for every key of the folder, in sorted order,
//!   where `{{ .Key }}` is the key's name and `{{ .Value }}` its value (filters as above): `{{ range
//!   . }}{{ .Key }}={{ .Value | shell }}\n{{ end }}`. Inside a range those two are the only tags
//!   (no other key is named there), a range holds no range, and names that steer this machine's
//!   programs (`LD_PRELOAD`, `NODE_OPTIONS`…, `crate::sys::steers_here`) are left out of it as the
//!   dotenv format leaves them out: the template didn't name them. Naming one, `{{ .LD_PRELOAD }}`,
//!   renders it.
//!
//! Nothing else: no conditions, functions, includes, files, environment or commands, so a template
//! can only arrange the folder's values. Every `{{` opens a tag. A tag that doesn't parse is an
//! error when the template is read, and a key the folder hasn't got is an error at start and at
//! every render: never rendered empty. Errors name tags and keys, never a value.

use std::collections::{BTreeMap, BTreeSet};

/// The largest template read (`--template`'s or `--render`'s file).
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
    /// `{{ range . }}…{{ end }}`: its pieces, once for every key.
    Range(Vec<Piece>),
}

/// What a range repeats.
enum Piece {
    Text(String),
    /// `{{ .Key }}`: the key's name.
    Key(Vec<Filter>),
    /// `{{ .Value }}`: its value.
    Value(Vec<Filter>),
}

fn filtered(v: &str, filters: &[Filter]) -> String {
    filters.iter().fold(v.to_string(), |v, f| f.apply(&v))
}

/// A template, parsed. No `Debug`: it never holds a value, but a rendered one does.
pub(super) struct Template {
    parts: Vec<Part>,
}

impl Template {
    /// Parses `text`, saying which tag (by line) doesn't parse and why.
    pub(super) fn parse(text: &str) -> Result<Template, String> {
        let mut parts = vec![];
        // The range being read: the line it opened on, and its pieces so far.
        let mut range: Option<(usize, Vec<Piece>)> = None;
        let mut rest = text;
        let line = |at: &str| text[..text.len() - at.len()].matches('\n').count() + 1;
        let push_text = |t: &str, parts: &mut Vec<Part>, range: &mut Option<(usize, Vec<Piece>)>| {
            if t.is_empty() {
                return;
            }
            match range {
                Some((_, pieces)) => pieces.push(Piece::Text(t.to_string())),
                None => parts.push(Part::Text(t.to_string())),
            }
        };
        while let Some(open) = rest.find("{{") {
            push_text(&rest[..open], &mut parts, &mut range);
            let at = &rest[open..];
            let close = at.find("}}").ok_or_else(|| format!("line {}: a {{{{ that isn't closed with }}}}", line(at)))?;
            let tag = &at[2..close];
            let bad = |why: &str| format!("line {}: {{{{{tag}}}}}: {why}", line(at));
            if tag.contains("{{") || tag.contains('\n') {
                return Err(bad("a tag is one line, {{ .KEY }} or {{ .KEY | filter }}"));
            }
            rest = &at[close + 2..];
            let words: Vec<&str> = tag.split_whitespace().collect();
            match words.as_slice() {
                ["range", "."] => {
                    if range.is_some() {
                        return Err(bad("a range inside a range: one level only"));
                    }
                    range = Some((line(at), vec![]));
                    continue;
                }
                ["range", ..] => return Err(bad("a range is over the folder's keys only, {{ range . }}")),
                ["end"] => match range.take() {
                    Some((_, pieces)) => {
                        parts.push(Part::Range(pieces));
                        continue;
                    }
                    None => return Err(bad("an end with no range open")),
                },
                _ => {}
            }
            let mut pieces = tag.split('|').map(str::trim);
            let name = pieces.next().unwrap_or_default();
            let key = name.strip_prefix('.').ok_or_else(|| bad("a tag names a key of the agent's folder, as .KEY, or is {{ range . }} or {{ end }}"))?;
            let filters = pieces.map(|f| Filter::parse(f).ok_or_else(|| bad(&format!("{f:?} isn't a filter (they're {})", Filter::ALL)))).collect::<Result<_, _>>()?;
            match &mut range {
                Some((_, inside)) => inside.push(match key {
                    "Key" => Piece::Key(filters),
                    "Value" => Piece::Value(filters),
                    _ => return Err(bad("inside a range, a tag is .Key (the key's name) or .Value (its value)")),
                }),
                None => {
                    if !roll_secrets_ref::is_key(key) {
                        return Err(bad("not a key's name (a letter or _, then letters, digits and _)"));
                    }
                    parts.push(Part::Key { key: key.to_string(), filters });
                }
            }
        }
        push_text(rest, &mut parts, &mut range);
        if let Some((at, _)) = range {
            return Err(format!("line {at}: a {{{{ range . }}}} that isn't closed with {{{{ end }}}}"));
        }
        Ok(Template { parts })
    }

    /// Reads and parses a template's file, once: at most [`MAX_BYTES`], UTF-8. Errors start with
    /// the file's name.
    pub(super) fn read(file: &std::path::Path) -> anyhow::Result<Template> {
        use std::io::Read;
        let f = std::fs::File::open(file).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
        let mut bytes = vec![];
        f.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "{}: over {} KiB", file.display(), MAX_BYTES >> 10);
        let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{}: not UTF-8", file.display()))?;
        Template::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", file.display()))
    }

    /// The keys the template names.
    pub(super) fn keys(&self) -> BTreeSet<&str> {
        self.parts.iter().filter_map(|p| if let Part::Key { key, .. } = p { Some(key.as_str()) } else { None }).collect()
    }

    /// Whether a range renders every key (so names that steer programs are left out of it).
    pub(super) fn ranges(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Range(_)))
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
                Part::Key { key, filters } => out.push_str(&filtered(&values[key], filters)),
                Part::Range(pieces) => {
                    for (k, v) in values.iter().filter(|(k, _)| !crate::sys::steers_here(k)) {
                        for piece in pieces {
                            match piece {
                                Piece::Text(t) => out.push_str(t),
                                Piece::Key(filters) => out.push_str(&filtered(k, filters)),
                                Piece::Value(filters) => out.push_str(&filtered(v, filters)),
                            }
                        }
                    }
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
            ("{{ range . }}{{ .K }}{{ end }}", "inside a range"),
            ("{{ range . }}{{ range . }}{{ end }}{{ end }}", "one level"),
            ("{{ range .Values }}{{ end }}", "range ."),
            ("a\n{{ range . }}{{ .Key }}", "line 2: a {{ range . }} that isn't closed"),
            ("{{ end }}", "no range open"),
            ("{{ if .K }}x{{ end }}", ".KEY"),
        ] {
            let e = Template::parse(t).err().unwrap_or_else(|| panic!("{t:?} parsed"));
            assert!(e.contains(says), "{t:?}: {e}");
        }
        let t = Template::parse("{{ .A }}{{ .B }}{{ .C }}").unwrap();
        let e = t.render(&values(&[("A", "fake-a")]), &["C".into()]).unwrap_err();
        assert!(e.contains("B, C (not given to this login)") && !e.contains("fake-a"), "{e}");
    }

    /// A range repeats its pieces for every key, sorted, each filter escaping as outside one; a
    /// name that steers programs is left out of it, though a tag naming it renders it.
    #[test]
    fn a_range_renders_every_key_sorted_and_escaped() {
        let t = Template::parse("# {{ .B }}\n{{ range . }}{{ .Key }}={{ .Value | shell }}\n{{ end }}j={{ range . }}{{ .Key | json }}:{{ .Value | json }},{{ end }}\n").unwrap();
        assert!(t.ranges());
        let out = t.render(&values(&[("B", "fake 'two'\nlines"), ("A", "fake-a"), ("LD_PRELOAD", "fake.so")]), &[]).unwrap();
        let sh = roll_secrets_ref::shell_value;
        assert_eq!(out, format!("# fake 'two'\nlines\nA={}\nB={}\nj=\"A\":\"fake-a\",\"B\":\"fake 'two'\\nlines\",\n", sh("fake-a"), sh("fake 'two'\nlines")));
        let named = Template::parse("{{ .LD_PRELOAD }}{{ range . }}[{{ .Key }}]{{ end }}").unwrap();
        assert_eq!(named.render(&values(&[("LD_PRELOAD", "fake.so"), ("A", "x")]), &[]).unwrap(), "fake.so[A]");
        assert!(!Template::parse("{{ .A }}").unwrap().ranges());
    }
}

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
//! - `{{ with folder "ENV" "/PATH" }}…{{ end }}` reads another folder (`"ENV"` alone is its `/`):
//!   inside it `{{ .KEY }}` and `{{ range . }}` are that folder's. `{{ range folder "ENV" "/PATH"
//!   }}…{{ end }}` is a range over it at once. A `with` holds no `with` and sits in no range. Each
//!   folder named is read as the agent's own login reads any (Vault Agent's templates read several
//!   paths, Infisical's `getSecretByName` takes one), [`MAX_FOLDERS`] at most.
//!
//! Nothing else: no conditions, functions, includes, files, environment or commands, so a template
//! can only arrange the folders' values. Every `{{` opens a tag. A tag that doesn't parse is an
//! error when the template is read, and a key the folder hasn't got is an error at start and at
//! every render: never rendered empty. Errors name tags, folders and keys, never a value.

use std::collections::{BTreeMap, BTreeSet};

/// The largest template read (`--template`'s or `--render`'s file).
pub(super) const MAX_BYTES: u64 = 64 << 10;
/// The most folders one template names (`with folder`, `range folder`).
pub(super) const MAX_FOLDERS: usize = 16;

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

/// Which folder a tag reads: the agent's own, or one the template names ([`Template::folders`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Src {
    Own,
    Named(usize),
}

enum Part {
    Text(String),
    Key { src: Src, key: String, filters: Vec<Filter> },
    /// `{{ range . }}…{{ end }}`: its pieces, once for every key of its folder.
    Range(Src, Vec<Piece>),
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

/// A folder a template names: its environment and path, as roll spells it.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) struct Named {
    pub(super) env: String,
    pub(super) path: String,
}

impl std::fmt::Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.env, self.path)
    }
}

/// One folder's answer, as a render reads it. No `Debug`: it holds values.
#[derive(Clone, Copy)]
pub(super) struct Values<'a> {
    pub(super) values: &'a BTreeMap<String, String>,
    /// Keys set but not given to this login.
    pub(super) withheld: &'a [String],
}

/// A template, parsed. No `Debug`: it never holds a value, but a rendered one does.
pub(super) struct Template {
    parts: Vec<Part>,
    folders: Vec<Named>,
}

/// `folder "ENV"` or `folder "ENV" "/PATH"`: the folder, or why not.
fn named(words: &[&str]) -> Result<Named, String> {
    let quoted = |w: &str| w.strip_prefix('"').and_then(|w| w.strip_suffix('"')).map(str::to_string);
    let shape = "a folder is named as folder \"ENV\" or folder \"ENV\" \"/PATH\"";
    let (env, path) = match words {
        ["folder", env] => (quoted(env).ok_or(shape)?, "/".to_string()),
        ["folder", env, path] => (quoted(env).ok_or(shape)?, quoted(path).ok_or(shape)?),
        _ => return Err(shape.into()),
    };
    if !roll_secrets_ref::is_slug(&env) {
        return Err(format!("{env:?} isn't an environment's name (lowercase letters, digits and -)"));
    }
    let path = roll_secrets_ref::folder(&path).ok_or_else(|| format!("{path:?} isn't a folder (/, or /name/… of letters, digits, _ and -)"))?;
    Ok(Named { env, path })
}

impl Template {
    /// Parses `text`, saying which tag (by line) doesn't parse and why.
    pub(super) fn parse(text: &str) -> Result<Template, String> {
        let mut parts = vec![];
        let mut folders: Vec<Named> = vec![];
        // The `with` open (its line and folder), and the range being read (its line, folder and
        // pieces so far).
        let mut with: Option<(usize, Src)> = None;
        let mut range: Option<(usize, Src, Vec<Piece>)> = None;
        let mut rest = text;
        let line = |at: &str| text[..text.len() - at.len()].matches('\n').count() + 1;
        let push_text = |t: &str, parts: &mut Vec<Part>, range: &mut Option<(usize, Src, Vec<Piece>)>| {
            if t.is_empty() {
                return;
            }
            match range {
                Some((_, _, pieces)) => pieces.push(Piece::Text(t.to_string())),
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
            // The folder a `with` or a range names, numbered in the order first named.
            let mut src_of = |words: &[&str]| -> Result<Src, String> {
                let f = named(words).map_err(|why| bad(&why))?;
                let i = match folders.iter().position(|g| *g == f) {
                    Some(i) => i,
                    None => {
                        if folders.len() == MAX_FOLDERS {
                            return Err(bad(&format!("a template names {MAX_FOLDERS} folders at most")));
                        }
                        folders.push(f);
                        folders.len() - 1
                    }
                };
                Ok(Src::Named(i))
            };
            match words.as_slice() {
                ["range", args @ ..] => {
                    if range.is_some() {
                        return Err(bad("a range inside a range: one level only"));
                    }
                    let src = match args {
                        ["."] => with.map_or(Src::Own, |(_, s)| s),
                        ["folder", ..] => src_of(args)?,
                        _ => return Err(bad("a range is over a folder's keys, {{ range . }} or {{ range folder \"ENV\" \"/PATH\" }}")),
                    };
                    range = Some((line(at), src, vec![]));
                    continue;
                }
                ["with", args @ ..] => {
                    if range.is_some() || with.is_some() {
                        return Err(bad("a with inside a with or a range: it's at the top level"));
                    }
                    with = Some((line(at), src_of(args)?));
                    continue;
                }
                ["end"] => {
                    if let Some((_, src, pieces)) = range.take() {
                        parts.push(Part::Range(src, pieces));
                    } else if with.take().is_none() {
                        return Err(bad("an end with nothing open"));
                    }
                    continue;
                }
                _ => {}
            }
            let mut pieces = tag.split('|').map(str::trim);
            let name = pieces.next().unwrap_or_default();
            let key = name.strip_prefix('.').ok_or_else(|| bad("a tag names a key of the folder, as .KEY, or is {{ range . }}, {{ with folder \"ENV\" \"/PATH\" }} or {{ end }}"))?;
            let filters = pieces.map(|f| Filter::parse(f).ok_or_else(|| bad(&format!("{f:?} isn't a filter (they're {})", Filter::ALL)))).collect::<Result<_, _>>()?;
            match &mut range {
                Some((_, _, inside)) => inside.push(match key {
                    "Key" => Piece::Key(filters),
                    "Value" => Piece::Value(filters),
                    _ => return Err(bad("inside a range, a tag is .Key (the key's name) or .Value (its value)")),
                }),
                None => {
                    if !roll_secrets_ref::is_key(key) {
                        return Err(bad("not a key's name (a letter or _, then letters, digits and _)"));
                    }
                    parts.push(Part::Key { src: with.map_or(Src::Own, |(_, s)| s), key: key.to_string(), filters });
                }
            }
        }
        push_text(rest, &mut parts, &mut range);
        if let Some((at, _, _)) = range {
            return Err(format!("line {at}: a range that isn't closed with {{{{ end }}}}"));
        }
        if let Some((at, _)) = with {
            return Err(format!("line {at}: a with that isn't closed with {{{{ end }}}}"));
        }
        Ok(Template { parts, folders })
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

    /// The folders it names besides the agent's own, in the order [`Template::render`] takes them.
    pub(super) fn folders(&self) -> &[Named] {
        &self.folders
    }

    /// Whether a tag reads the agent's own folder.
    pub(super) fn reads_own(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::Key { src: Src::Own, .. } | Part::Range(Src::Own, _)))
    }

    /// The folders a range renders every key of (so names that steer programs are left out of
    /// them): `None` for the agent's own, else the index into [`Template::folders`].
    pub(super) fn ranges(&self) -> Vec<Option<usize>> {
        let mut out: Vec<Option<usize>> = self
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Range(Src::Own, _) => Some(None),
                Part::Range(Src::Named(i), _) => Some(Some(*i)),
                _ => None,
            })
            .collect();
        out.dedup();
        out
    }

    /// The template with `own`'s values and each named folder's (`named`, as [`Template::folders`]
    /// orders them), or which keys it names that aren't there (and in which folder; `withheld`:
    /// set, but not given to this login), saying so without a value.
    pub(super) fn render(&self, own: Values<'_>, named: &[Values<'_>]) -> Result<String, String> {
        let of = |src: Src| match src {
            Src::Own => own,
            Src::Named(i) => named[i],
        };
        let mut missing: BTreeMap<Option<usize>, BTreeSet<String>> = BTreeMap::new();
        for p in &self.parts {
            if let Part::Key { src, key, .. } = p {
                let v = of(*src);
                if !v.values.contains_key(key) {
                    let said = if v.withheld.iter().any(|w| w == key) { format!("{key} (not given to this login)") } else { key.clone() };
                    missing.entry(match src {
                        Src::Own => None,
                        Src::Named(i) => Some(*i),
                    })
                    .or_default()
                    .insert(said);
                }
            }
        }
        if !missing.is_empty() {
            let said: Vec<String> = missing
                .into_iter()
                .map(|(at, keys)| {
                    let keys = keys.into_iter().collect::<Vec<_>>().join(", ");
                    match at {
                        None => format!("the template names {keys}, which the folder hasn't got"),
                        Some(i) => format!("the template names {keys} in {}, which that folder hasn't got", self.folders[i]),
                    }
                })
                .collect();
            return Err(said.join("; "));
        }
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Key { src, key, filters } => out.push_str(&filtered(&of(*src).values[key], filters)),
                Part::Range(src, pieces) => {
                    for (k, v) in of(*src).values.iter().filter(|(k, _)| !crate::sys::steers_here(k)) {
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

    fn own(v: &BTreeMap<String, String>) -> Values<'_> {
        Values { values: v, withheld: &[] }
    }

    /// Each filter's output reads back as the value in its own language; what isn't a tag is copied.
    #[test]
    fn filters_escape_quotes_and_line_breaks_for_their_reader() {
        let v = "fake \"it's\"\nline\\two\u{85}$HOME `x`";
        let t = Template::parse("j={{ .V | json }}\ny: {{.V|yaml}}\ns={{ .V | shell }}\nd={{ .V | dotenv }}\nb={{ .V | base64 }}\nr={{ .P }}\n").unwrap();
        let out = t.render(own(&values(&[("V", v), ("P", "plain")])), &[]).unwrap();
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

    /// A tag that isn't a key with known filters, or a folder that isn't one, is refused when it's
    /// read, by line; a key the folder hasn't got is refused when it renders, never rendered empty.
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
            ("a\n{{ range . }}{{ .Key }}", "line 2: a range that isn't closed"),
            ("{{ end }}", "nothing open"),
            ("{{ if .K }}x{{ end }}", ".KEY"),
            ("{{ with folder production }}{{ end }}", "folder \"ENV\""),
            ("{{ with folder \"Prod\" }}{{ end }}", "isn't an environment"),
            ("{{ with folder \"production\" \"/a/../b\" }}{{ end }}", "isn't a folder"),
            ("{{ with folder \"production\" \"/db\" \"x\" }}{{ end }}", "folder \"ENV\""),
            ("{{ with folder \"a\" }}{{ with folder \"b\" }}{{ end }}{{ end }}", "top level"),
            ("{{ range . }}{{ with folder \"b\" }}{{ end }}{{ end }}", "top level"),
            ("a\n{{ with folder \"a\" }}", "line 2: a with that isn't closed"),
        ] {
            let e = Template::parse(t).err().unwrap_or_else(|| panic!("{t:?} parsed"));
            assert!(e.contains(says), "{t:?}: {e}");
        }
        let t = Template::parse("{{ .A }}{{ .B }}{{ .C }}{{ with folder \"production\" \"/db\" }}{{ .D }}{{ end }}").unwrap();
        let (a, db) = (values(&[("A", "fake-a")]), values(&[]));
        let e = t.render(Values { values: &a, withheld: &["C".into()] }, &[own(&db)]).unwrap_err();
        assert!(e.contains("names B, C (not given to this login), which the folder hasn't got") && e.contains("names D in production:/db, which that folder hasn't got") && !e.contains("fake-a"), "{e}");
        // At most so many folders.
        let many: String = (0..=MAX_FOLDERS).map(|i| format!("{{{{ with folder \"e{i}\" }}}}{{{{ end }}}}")).collect();
        assert!(Template::parse(&many).err().unwrap().contains(&format!("{MAX_FOLDERS} folders at most")));
    }

    /// A range repeats its pieces for every key, sorted, each filter escaping as outside one; a
    /// name that steers programs is left out of it, though a tag naming it renders it.
    #[test]
    fn a_range_renders_every_key_sorted_and_escaped() {
        let t = Template::parse("# {{ .B }}\n{{ range . }}{{ .Key }}={{ .Value | shell }}\n{{ end }}j={{ range . }}{{ .Key | json }}:{{ .Value | json }},{{ end }}\n").unwrap();
        assert_eq!(t.ranges(), [None]);
        let out = t.render(own(&values(&[("B", "fake 'two'\nlines"), ("A", "fake-a"), ("LD_PRELOAD", "fake.so")])), &[]).unwrap();
        let sh = roll_secrets_ref::shell_value;
        assert_eq!(out, format!("# fake 'two'\nlines\nA={}\nB={}\nj=\"A\":\"fake-a\",\"B\":\"fake 'two'\\nlines\",\n", sh("fake-a"), sh("fake 'two'\nlines")));
        let named = Template::parse("{{ .LD_PRELOAD }}{{ range . }}[{{ .Key }}]{{ end }}").unwrap();
        assert_eq!(named.render(own(&values(&[("LD_PRELOAD", "fake.so"), ("A", "x")])), &[]).unwrap(), "fake.so[A]");
        assert!(Template::parse("{{ .A }}").unwrap().ranges().is_empty());
    }

    /// A named folder's tags read that folder, inside a `with` or a range over it; a folder named
    /// twice is one folder; the agent's own is read only when a tag outside them reads it.
    #[test]
    fn a_template_reads_the_folders_it_names() {
        let t = Template::parse("{{ with folder \"production\" \"/db/\" }}url={{ .URL | shell }}\n{{ range . }}{{ .Key }};{{ end }}{{ end }}\n{{ range folder \"staging\" }}{{ .Key }}={{ .Value }},{{ end }}{{ with folder \"production\" \"/db\" }}{{ .URL }}{{ end }}").unwrap();
        assert_eq!(t.folders().iter().map(ToString::to_string).collect::<Vec<_>>(), ["production:/db", "staging:/"]);
        assert!(!t.reads_own());
        assert_eq!(t.ranges(), [Some(0), Some(1)]);
        let (none, db, stg) = (values(&[]), values(&[("URL", "fake-url"), ("USER", "fake-user")]), values(&[("A", "fake-a")]));
        assert_eq!(t.render(own(&none), &[own(&db), own(&stg)]).unwrap(), "url='fake-url'\nURL;USER;\nA=fake-a,fake-url");
        assert!(Template::parse("{{ with folder \"production\" }}{{ end }}{{ .A }}").unwrap().reads_own());
    }
}

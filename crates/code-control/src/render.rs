//! READMEs (GitHub-flavoured markdown, sanitized), languages by extension, content types.

use comrak::nodes::NodeValue;

use std::sync::atomic::Ordering::Relaxed;

pub use crate::render_room::Room;

/// Where relative links and images in a README point.
pub struct LinkBase<'a> {
    /// `{web}/{owner}/{repo}`: links become `…/blob/{rev}/{path}`.
    pub web: &'a str,
    /// `{api}/v1/code/repos/{owner}/{repo}`: images become `…/blob/{rev}/{path}` (raw bytes).
    pub raw: &'a str,
    pub rev: &'a str,
    /// The README's directory ("" at the root).
    pub dir: &'a str,
}

/// A notebook cell's pictures (`![](attachment:plot.png)`): each name's `data:` address, a
/// checked base64 image (`picture`).
pub type Attachments = std::collections::HashMap<String, String>;

/// Render markdown to sanitized HTML. Relative links and images are rewritten to absolute URLs
/// in the repo; anything ammonia doesn't allow (scripts, event handlers, `javascript:` URLs,
/// styles) is dropped. Math (`$…$`, `$$…$$`, ```` ```math ````) is MathML, GitHub's syntax.
/// A document of more HTML than a page takes ([`Room`]) reads as its source.
pub fn markdown(md: &str, base: &LinkBase) -> String {
    markdown_with(md, base, &Attachments::new(), &mut Room::new(0))
}

/// [`markdown`], with a notebook cell's attached pictures.
/// `room`: what the notebook may still take. A picture past the bytes left for them shows nothing
/// (each use is the whole picture again, so a cell naming one a thousand times would be a thousand
/// pictures).
pub fn markdown_with(md: &str, base: &LinkBase, attachments: &Attachments, room: &mut Room) -> String {
    let mut opts = comrak::Options::default();
    opts.extension.strikethrough = true;
    opts.extension.table = true;
    opts.extension.autolink = true;
    opts.extension.tasklist = true;
    opts.extension.footnotes = true;
    // GitHub's `> [!NOTE]` (and TIP, IMPORTANT, WARNING, CAUTION): a titled block.
    opts.extension.alerts = true;
    opts.extension.header_id_prefix = Some("user-content-".into());
    // A heading's own link goes to the id the heading has (the prefixed one), and keeps the
    // name comrak gives it (`aria-label`, allowed below): an empty, nameless link otherwise.
    opts.extension.header_id_prefix_in_href = true;
    // `:tada:` as 🎉 (GitHub's shortcodes; an unknown one stays as written).
    opts.extension.shortcodes = true;
    opts.extension.math_dollars = true;
    opts.extension.math_code = true;
    // Raw HTML is common in READMEs (centered logos, badges); ammonia sanitizes it below.
    opts.render.r#unsafe = true;
    if !room.read(md) {
        return source(md);
    }
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, md, &opts);
    let (mut maths, mut fits) = (0, true);
    for node in root.descendants() {
        let mut data = node.data_mut();
        let replace = match &mut data.value {
            NodeValue::Link(l) => {
                l.url = rewrite(&l.url, base, false);
                fits = room.address(&l.url);
                None
            }
            NodeValue::Image(l) => {
                l.url = match l.url.strip_prefix("attachment:").and_then(|name| attachments.get(name)) {
                    Some(src) if src.len() <= room.pictures => {
                        room.pictures -= src.len();
                        src.clone()
                    }
                    Some(_) => String::new(),
                    None => {
                        let url = rewrite(&l.url, base, true);
                        fits = room.address(&url);
                        url
                    }
                };
                None
            }
            NodeValue::Math(m) => {
                maths += 1;
                Some(match (maths <= MATHS_MAX).then(|| mathml(&m.literal, m.display_math)).flatten() {
                    Some(ml) => NodeValue::HtmlInline(ml),
                    // Math it won't draw reads as its source.
                    None => NodeValue::Code(comrak::nodes::NodeCode { num_backticks: 1, literal: m.literal.clone() }),
                })
            }
            NodeValue::CodeBlock(c) if c.info.trim() == "math" => {
                maths += 1;
                (maths <= MATHS_MAX)
                    .then(|| mathml(c.literal.trim_end(), true))
                    .flatten()
                    .map(|ml| NodeValue::HtmlBlock(comrak::nodes::NodeHtmlBlock { block_type: 6, literal: format!("<p>{ml}</p>\n") }))
            }
            _ => None,
        };
        if let Some(v) = replace {
            data.value = v;
        }
        if !fits {
            return source(md);
        }
    }
    let mut html = String::new();
    if comrak::format_html(root, &opts, &mut html).is_err() {
        return String::new();
    }
    if !room.take(&html) {
        return source(md);
    }
    // Raw HTML (`<img src="docs/logo.png">`, `<a href="CONTRIBUTING.md">`) gets the same
    // rewriting as markdown links. Already-absolute URLs (everything comrak rewrote) pass through.
    let (web, raw, rev, dir) = (base.web.to_string(), base.raw.to_string(), base.rev.to_string(), base.dir.to_string());
    let relative = move |element: &str, attribute: &str, value: &str| -> Option<String> {
        let b = LinkBase { web: &web, raw: &raw, rev: &rev, dir: &dir };
        match (element, attribute) {
            ("a", "href") => Some(rewrite(value, &b, false)),
            ("img" | "source", "src") => Some(rewrite(value, &b, true)),
            ("img" | "source", "srcset") => Some(
                value
                    .split(',')
                    .take(SRCSET_MAX)
                    .map(|c| match c.trim().split_once(char::is_whitespace) {
                        Some((u, descriptor)) => format!("{} {}", rewrite(u, &b, true), descriptor.trim()),
                        None => rewrite(c.trim(), &b, true),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            _ => None,
        }
    };
    // Past the room left for addresses, one is left out.
    let left = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(room.addresses));
    let addresses = left.clone();
    let mut clean = ammonia::Builder::default();
    for tag in MATHML_TAGS {
        clean.add_tag_attributes(tag, MATHML_ATTRIBUTES);
    }
    clean
        .attribute_filter(move |element, attribute, value| match (element, attribute) {
            // Classes only say what roll styles: an alert's and a code block's language. Any other
            // class could take the page's own styles (a README drawn over the page).
            ("div" | "p" | "code", "class") => {
                let kept: Vec<&str> = value.split_whitespace().filter(|c| c.starts_with("markdown-alert") || (element == "code" && c.starts_with("language-"))).collect();
                (!kept.is_empty()).then(|| kept.join(" ").into())
            }
            // A formula's table: how its cells align and where its rules are (pulldown-latex's
            // classes, styled by globals.css under `.markdown`).
            ("mtable" | "mtr" | "mtd", "class") => {
                let kept: Vec<&str> = value.split_whitespace().filter(|c| c.starts_with("menv-") || c.starts_with("cell-")).collect();
                (!kept.is_empty()).then(|| kept.join(" ").into())
            }
            // A `data:` address only as a picture's, a checked base64 image (a notebook's attachment).
            _ if value.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) => ((element, attribute) == ("img", "src") && picture(value)).then(|| value.into()),
            _ => match relative(element, attribute, value) {
                Some(url) if url != value => addresses.try_update(Relaxed, Relaxed, |left| left.checked_sub(url.len())).is_ok().then(|| url.into()),
                _ => Some(value.into()),
            },
        })
        .add_url_schemes(["data"])
        .add_tags(MATHML_TAGS)
        .add_tag_attributes("math", ["display"])
        // A formula's spaces (`\quad`, `\,`) and struts.
        .add_tag_attributes("mspace", ["width", "height", "depth"])
        .add_tag_attributes("mpadded", ["width", "height", "depth", "lspace", "voffset"])
        .add_tag_attributes("mtable", ["class"])
        .add_tag_attributes("mtr", ["class"])
        .add_tag_attributes("mtd", ["class"])
        .add_tags(["details", "summary", "picture", "source", "input"])
        .add_tag_attributes("input", ["type", "checked", "disabled"])
        .add_tag_attributes("source", ["srcset", "media", "type"])
        .add_tag_attributes("img", ["width", "height", "align"])
        .add_tag_attributes("p", ["align", "class"])
        .add_tag_attributes("div", ["align", "class"])
        .add_tag_attributes("td", ["align"])
        .add_tag_attributes("th", ["align"])
        .add_tag_attributes("code", ["class"])
        .add_tag_attributes("pre", ["lang"])
        .add_tag_attributes("a", ["id", "aria-hidden", "aria-label"])
        .add_generic_attributes(["id"])
        .link_rel(Some("noopener noreferrer nofollow"));
    let clean = clean.clean(&html).to_string();
    room.addresses = left.load(Relaxed);
    clean
}

/// A document past what a page takes: its source.
pub fn source(md: &str) -> String {
    format!("<pre>{}</pre>", ammonia::clean_text(md))
}

/// Pictures one `srcset` offers at most.
const SRCSET_MAX: usize = 50;
/// Formulas drawn per document; past it they read as their source.
const MATHS_MAX: usize = 1000;
/// A formula longer than this reads as its source.
const MATH_MAX_BYTES: usize = 4096;
/// TeX that defines macros reads as its source: nothing bounds how far a macro expands (`\def\a{\a}\a`).
const DEFINES: &[&str] = &["def", "gdef", "edef", "xdef", "let", "futurelet", "newcommand", "renewcommand", "providecommand", "DeclareMathOperator", "expandafter", "csname"];
/// Events read from one formula at most.
const MATH_EVENTS_MAX: usize = 20_000;

/// MathML Core's elements (what pulldown-latex writes), allowed in rendered markdown.
const MATHML_TAGS: [&str; 26] = [
    "math", "mi", "mn", "mo", "ms", "mspace", "mtext", "menclose", "merror", "mfrac", "mpadded", "mphantom", "mroot", "mrow", "msqrt", "mstyle", "mmultiscripts",
    "mprescripts", "mover", "msub", "msubsup", "msup", "mtable", "mtd", "mtr", "munder",
];
const MATHML_ATTRIBUTES: [&str; 22] = [
    "displaystyle", "scriptlevel", "mathvariant", "stretchy", "fence", "separator", "lspace", "rspace", "minsize", "maxsize", "movablelimits", "largeop",
    "symmetric", "accent", "accentunder", "linethickness", "columnalign", "rowalign", "columnspan", "rowspan", "notation", "form",
];

/// One formula as MathML; `None` when it's one roll won't draw (too long, or defining macros).
fn mathml(tex: &str, display: bool) -> Option<String> {
    if tex.len() > MATH_MAX_BYTES || control_words(tex).any(|w| DEFINES.contains(&w)) {
        return None;
    }
    let storage = pulldown_latex::Storage::new();
    let parser = pulldown_latex::Parser::new(tex, &storage);
    let mode = if display { pulldown_latex::config::DisplayMode::Block } else { pulldown_latex::config::DisplayMode::Inline };
    let config = pulldown_latex::RenderConfig { display_mode: mode, ..Default::default() };
    let mut out = String::new();
    pulldown_latex::push_mathml(&mut out, parser.take(MATH_EVENTS_MAX), config).ok()?;
    Some(out)
}

/// TeX's control words (`\frac` → `frac`); a control symbol (`\\`, `\{`) isn't one.
fn control_words(tex: &str) -> impl Iterator<Item = &str> {
    let b = tex.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            if b[i] != b'\\' {
                i += 1;
                continue;
            }
            let start = i + 1;
            let mut end = start;
            while end < b.len() && b[end].is_ascii_alphabetic() {
                end += 1;
            }
            i = if end == start { start + 1 } else { end };
            if end > start {
                return Some(&tex[start..end]);
            }
        }
        None
    })
}

/// A `data:` address that's a picture: PNG, JPEG, GIF or WebP, in base64 (never SVG, which runs).
pub fn picture(src: &str) -> bool {
    ["image/png", "image/jpeg", "image/gif", "image/webp"].iter().any(|t| {
        src.strip_prefix("data:").and_then(|s| s.strip_prefix(t)).and_then(|s| s.strip_prefix(";base64,")).is_some_and(|b64| {
            let body = b64.trim_end_matches('=');
            !body.is_empty() && b64.len() - body.len() <= 2 && body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
        })
    })
}

fn rewrite(url: &str, base: &LinkBase, image: bool) -> String {
    let u = url.trim();
    let absolute = u.is_empty()
        || u.starts_with('#')
        || u.starts_with("//")
        || u.split_once(':').is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)));
    if absolute {
        return url.to_string();
    }
    let (path, fragment) = match u.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (u, None),
    };
    // A link written encoded (`my%20file.md`) is decoded first: it's encoded once, below.
    let path = decode(path.split('?').next().unwrap_or(""));
    let path = path.as_str();
    let joined = if let Some(abs) = path.strip_prefix('/') { abs.to_string() } else if base.dir.is_empty() { path.to_string() } else { format!("{}/{path}", base.dir) };
    let Some(norm) = normalize(&joined) else { return "#".into() };
    let rev = encode(base.rev);
    let p = norm.split('/').map(encode).collect::<Vec<_>>().join("/");
    let mut out = if image {
        format!("{}/blob/{rev}/{p}", base.raw)
    } else if norm.is_empty() {
        format!("{}/tree/{rev}", base.web)
    } else {
        format!("{}/blob/{rev}/{p}", base.web)
    };
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// `%XX` escapes as the bytes they stand for, when what they make is UTF-8 (else as written).
fn decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Resolve `.` and `..`; `None` when it climbs out of the repo.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    Some(parts.join("/"))
}

fn encode(s: &str) -> String {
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

/// `.gitmodules`' submodules: each one's path and the address it's fetched from.
pub fn gitmodules(text: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let (mut path, mut url): (Option<String>, Option<String>) = (None, None);
    let mut flush = |path: &mut Option<String>, url: &mut Option<String>| {
        if let (Some(p), Some(u)) = (path.take(), url.take()) {
            out.insert(p.trim_matches('/').to_string(), u);
        }
    };
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            flush(&mut path, &mut url);
        } else if let Some((k, v)) = line.split_once('=') {
            // git's keys are any case; a value ends at a `#` or `;` outside its quotes.
            let v = v.trim();
            let v = if v.starts_with('"') { v.trim_start_matches('"').split('"').next().unwrap_or("") } else { v.split([';', '#']).next().unwrap_or("").trim() };
            let v = v.to_string();
            match k.trim().to_ascii_lowercase().as_str() {
                "path" => path = Some(v),
                "url" => url = Some(v),
                _ => {}
            }
        }
    }
    flush(&mut path, &mut url);
    out
}

/// A submodule's address as a page a person opens: `https://host/org/repo` (from an `https://`,
/// `ssh://git@host/…` or `git@host:org/repo` address, without `.git`); nothing else (a relative
/// path, a local file, another scheme) is a link.
pub fn web_url(url: &str) -> Option<String> {
    let u = url.trim();
    let (host, path, web) = if let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) {
        let (h, p) = rest.split_once('/')?;
        (h, p, true)
    } else if let Some(rest) = u.strip_prefix("ssh://") {
        let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
        let (h, p) = rest.split_once('/')?;
        (h, p, false)
    } else if let Some((user_host, path)) = u.split_once(':').filter(|(h, _)| h.contains('@') && !h.contains('/')) {
        (user_host.split_once('@')?.1, path, false)
    } else {
        return None;
    };
    // An https address keeps its port (its web page is there too); ssh's isn't the web's.
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if web { host } else { host.split(':').next()? };
    let path = path.trim_matches('/').trim_end_matches(".git");
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-._/~".contains(c));
    let port_ok = host.split_once(':').is_none_or(|(h, p)| ok(h) && !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    let bare = host.split(':').next().unwrap_or("");
    (ok(bare) && port_ok && ok(path) && !path.split('/').any(|p| p == "..")).then(|| format!("https://{host}/{path}"))
}

/// A repo's web page (`https://host/path`, from [`web_url`] or [`relative_url`]) at commit `sha`,
/// in its host's own form: GitHub's and roll's `/tree/<sha>`, GitLab's `/-/tree/<sha>`,
/// Bitbucket's `/src/<sha>/`, Gitea's and Forgejo's `/src/commit/<sha>`, Azure DevOps'
/// `?version=GC<sha>`; none for a host it can't tell (its page is the repo's own address).
pub fn at_commit(web: &str, sha: &str, roll_web: &str) -> Option<String> {
    let host = web.strip_prefix("https://")?.split('/').next()?.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or("");
    let roll = roll_web.trim_end_matches('/');
    let tail = if host == "github.com" || (!roll.is_empty() && web.starts_with(&format!("{roll}/"))) {
        format!("/tree/{sha}")
    } else if host == "gitlab.com" || host.starts_with("gitlab.") {
        format!("/-/tree/{sha}")
    } else if host == "bitbucket.org" {
        format!("/src/{sha}/")
    } else if ["codeberg.org", "gitea.com"].contains(&host) || host.starts_with("gitea.") || host.starts_with("forgejo.") {
        format!("/src/commit/{sha}")
    } else if host == "dev.azure.com" || host.ends_with(".visualstudio.com") {
        format!("?version=GC{sha}")
    } else {
        return None;
    };
    Some(format!("{web}{tail}"))
}

/// A relative submodule address (`../lib`, git's: relative to the repo's own address) as the roll
/// repo it names, `{web}/{owner}/{repo}`; anything that climbs out or isn't `owner/repo`, none.
pub fn relative_url(url: &str, web: &str, full_name: &str) -> Option<String> {
    let u = url.trim();
    if !u.starts_with("./") && !u.starts_with("../") {
        return None;
    }
    let mut parts: Vec<&str> = full_name.split('/').collect();
    for p in u.trim_end_matches('/').split('/') {
        match p {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    let last = parts.last_mut()?;
    *last = last.trim_end_matches(".git");
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c));
    (parts.len() == 2 && parts.iter().all(|p| ok(p))).then(|| format!("{}/{}", web.trim_end_matches('/'), parts.join("/")))
}

/// Pick the README to show from a directory's file names.
pub fn pick_readme<'a>(names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    const ORDER: &[&str] = &["readme.md", "readme.markdown", "readme.mdown", "readme", "readme.txt", "readme.rst"];
    names.filter_map(|n| ORDER.iter().position(|o| n.eq_ignore_ascii_case(o)).map(|i| (i, n))).min_by_key(|(i, _)| *i).map(|(_, n)| n)
}

/// Is this README rendered as markdown (else shown as text)?
pub fn is_markdown(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".md") || n.ends_with(".markdown") || n.ends_with(".mdown")
}

/// The language of a file, by name.
pub fn language(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "dockerfile" | "containerfile" => return Some("Dockerfile"),
        "makefile" | "gnumakefile" => return Some("Makefile"),
        _ => {}
    }
    // Generated and vendored files don't count.
    if lower.ends_with(".min.js") || lower.ends_with(".lock") || lower == "package-lock.json" || lower == "pnpm-lock.yaml" {
        return None;
    }
    let ext = lower.rsplit_once('.')?.1;
    Some(match ext {
        "rs" => "Rust",
        "ts" | "mts" | "cts" => "TypeScript",
        "tsx" => "TSX",
        "js" | "mjs" | "cjs" => "JavaScript",
        "jsx" => "JSX",
        "py" => "Python",
        "go" => "Go",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "scala" => "Scala",
        "swift" => "Swift",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "C++",
        "cs" => "C#",
        "rb" => "Ruby",
        "php" => "PHP",
        "ex" | "exs" => "Elixir",
        "erl" => "Erlang",
        "hs" => "Haskell",
        "ml" | "mli" => "OCaml",
        "clj" | "cljs" => "Clojure",
        "dart" => "Dart",
        "lua" => "Lua",
        "zig" => "Zig",
        "nim" => "Nim",
        "sh" | "bash" | "zsh" => "Shell",
        "sql" => "SQL",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "scss" | "sass" => "SCSS",
        "vue" => "Vue",
        "svelte" => "Svelte",
        "md" | "mdx" => "Markdown",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "json" => "JSON",
        "proto" => "Protocol Buffers",
        "tf" => "HCL",
        "nix" => "Nix",
        "sol" => "Solidity",
        _ => return None,
    })
}

/// Content type for a raw file. Text is served as `text/plain` (never HTML), so the browser
/// never runs anything from a repo; the response also carries a sandboxing CSP.
pub fn content_type(path: &str, data: &[u8]) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        // Sound: inert like video (the dashboard's file page plays it).
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "woff2" => "font/woff2",
        _ if code_store::git::is_binary(data) => "application/octet-stream",
        _ => "text/plain; charset=utf-8",
    }
}

/// Whether a browser opening a file of this type would render it as a document (one that can
/// hold scripts or links): served as an attachment, never inline on the API's origin.
pub fn opens_as_page(content_type: &str) -> bool {
    matches!(content_type, "image/svg+xml" | "application/pdf")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_links_are_encoded_once() {
        let html = markdown("[guide](my%20file.md) [notes](docs/caf%C3%A9.md#top) [odd](a%zz.md)", &base());
        assert!(html.contains("/blob/main/my%20file.md\""), "{html}");
        assert!(html.contains("/blob/main/docs/caf%C3%A9.md#top"), "{html}");
        assert!(html.contains("/blob/main/a%25zz.md"), "an escape that isn't one stays as written: {html}");
    }

    fn base() -> LinkBase<'static> {
        LinkBase { web: "https://roll.sh/o/r", raw: "https://api/v1/code/repos/o/r", rev: "main", dir: "" }
    }

    #[test]
    fn sanitizes_and_rewrites() {
        let html = markdown(
            "# Hi\n\n<script>alert(1)</script>\n\n[docs](docs/a.md#x) [ext](https://x.dev) [up](../../etc)\n\n![logo](./img/logo.png)\n\n<a href=\"javascript:alert(1)\" onclick=\"x()\">bad</a>\n\n- [x] done",
            &base(),
        );
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/main/docs/a.md#x\""), "{html}");
        assert!(html.contains("href=\"https://x.dev\""), "{html}");
        assert!(html.contains("src=\"https://api/v1/code/repos/o/r/blob/main/img/logo.png\""), "{html}");
        assert!(html.contains("id=\"user-content-hi\""), "{html}");
        // The heading's link resolves (to the heading's own id) and has a name.
        assert!(html.contains("href=\"#user-content-hi\"") && html.contains("aria-label=\"Link to heading 'Hi'\""), "{html}");
        assert!(html.contains("type=\"checkbox\""), "{html}");
    }

    #[test]
    fn relative_urls_resolve_from_the_readme_directory() {
        let b = LinkBase { web: "https://roll.sh/o/r", raw: "https://api/v1/code/repos/o/r", rev: "main", dir: "docs/guide" };
        let html = markdown(
            "[a](a.md) [up](../intro.md#top) [root](/LICENSE) [q](b.md?plain=1) [dir](../../) [out](../../../x) [ftp](ftp://h/f) [anchor](#here) [proto](//cdn/x.js)\n\n![shot](../img/s.png)",
            &b,
        );
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/main/docs/guide/a.md\""), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/main/docs/intro.md#top\""), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/main/LICENSE\""), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/main/docs/guide/b.md\""), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/tree/main\""), "the repo root is a tree: {html}");
        assert!(html.contains("href=\"#\""), "climbing out of the repo goes nowhere: {html}");
        assert!(html.contains("href=\"ftp://h/f\""), "{html}");
        assert!(html.contains("href=\"#here\""), "{html}");
        assert!(html.contains("href=\"//cdn/x.js\""), "{html}");
        assert!(html.contains("src=\"https://api/v1/code/repos/o/r/blob/main/docs/img/s.png\""), "{html}");
    }

    #[test]
    fn raw_html_links_and_images_are_rewritten() {
        let b = LinkBase { web: "https://roll.sh/o/r", raw: "https://api/v1/code/repos/o/r", rev: "release/1.0", dir: "" };
        let html = markdown(
            "<p align=\"center\"><img src=\"assets/logo.png\" width=\"80\"><a href=\"CONTRIBUTING.md\">contribute</a>\
             <picture><source srcset=\"a/dark.png 1x, a/dark@2x.png 2x\" media=\"(prefers-color-scheme: dark)\"><img src=\"https://x.dev/l.png\"></picture></p>",
            &b,
        );
        assert!(html.contains("src=\"https://api/v1/code/repos/o/r/blob/release%2F1.0/assets/logo.png\""), "{html}");
        assert!(html.contains("href=\"https://roll.sh/o/r/blob/release%2F1.0/CONTRIBUTING.md\""), "{html}");
        assert!(
            html.contains("srcset=\"https://api/v1/code/repos/o/r/blob/release%2F1.0/a/dark.png 1x, https://api/v1/code/repos/o/r/blob/release%2F1.0/a/dark%402x.png 2x\""),
            "{html}"
        );
        assert!(html.contains("src=\"https://x.dev/l.png\""), "{html}");
        assert!(html.contains("width=\"80\""), "{html}");
    }

    #[test]
    fn alerts_render_and_classes_stay_roll_s() {
        let html = markdown("> [!WARNING]\n> Back up first.\n\n```rust\nfn x() {}\n```\n\n<div class=\"fixed inset-0 markdown-alert-note\">x</div><p class=\"z-50\">y</p>", &base());
        assert!(html.contains("<div class=\"markdown-alert markdown-alert-warning\">"), "{html}");
        assert!(html.contains("<p class=\"markdown-alert-title\">Warning</p>"), "{html}");
        assert!(html.contains("<code class=\"language-rust\">"), "{html}");
        assert!(!html.contains("fixed") && !html.contains("z-50"), "{html}");
        assert!(html.contains("<div class=\"markdown-alert-note\">"), "{html}");
    }

    #[test]
    fn submodules_link_to_where_they_live() {
        let m = gitmodules("[submodule \"lib\"]\n\tpath = vendor/lib\n\turl = git@github.com:acme/lib.git\n[submodule \"x\"]\n path = x\n url = ../x\n");
        assert_eq!(m.get("vendor/lib").and_then(|u| web_url(u)).as_deref(), Some("https://github.com/acme/lib"));
        assert_eq!(m.get("x").and_then(|u| web_url(u)), None, "a relative address isn't a web one");
        // A relative one names a roll repo beside this one.
        assert_eq!(relative_url("../lib.git", "https://roll.sh", "acme/web").as_deref(), Some("https://roll.sh/acme/lib"));
        assert_eq!(relative_url("../../other/lib", "https://roll.sh/", "acme/web").as_deref(), Some("https://roll.sh/other/lib"));
        assert_eq!(relative_url("../../../x", "https://roll.sh", "acme/web"), None, "it climbs out");
        assert_eq!(relative_url("./sub", "https://roll.sh", "acme/web"), None, "not owner/repo");
        assert_eq!(web_url("https://gitlab.com/a/b.git").as_deref(), Some("https://gitlab.com/a/b"));
        assert_eq!(web_url("ssh://git@host.dev:2222/a/b").as_deref(), Some("https://host.dev/a/b"));
        assert_eq!(web_url("javascript:alert(1)"), None);
        assert_eq!(web_url("https://evil.dev/a\"onmouseover=x"), None);
        assert_eq!(web_url("https://git.corp:8443/a/b.git").as_deref(), Some("https://git.corp:8443/a/b"), "an https port stays");
        let m = gitmodules("[submodule \"a\"]\n\tPath = a\n\tURL = https://h.dev/a/b ; a comment\n");
        assert_eq!(m.get("a").map(String::as_str), Some("https://h.dev/a/b"), "keys any case, a comment after");
    }

    #[test]
    fn content_types_never_serve_html() {
        assert_eq!(content_type("x.html", b"<script>1</script>"), "text/plain; charset=utf-8");
        assert_eq!(content_type("logo.PNG", b"\x89PNG"), "image/png");
        assert_eq!(content_type("a.svg", b"<svg/>"), "image/svg+xml");
        assert_eq!(content_type("talk.MP3", b"ID3\0"), "audio/mpeg");
        assert!(!opens_as_page(content_type("talk.mp3", b"ID3\0")) && !opens_as_page(content_type("demo.mov", b"\0")));
        assert_eq!(content_type("blob.bin", b"\0\x01\x02"), "application/octet-stream");
        assert_eq!(content_type("notes", b"plain"), "text/plain; charset=utf-8");
    }

    #[test]
    fn math_keeps_its_spaces_and_alignment() {
        let html = markdown("$a \\quad b$\n\n$$\\begin{aligned} x &= 1 \\\\ y &= 2 \\end{aligned}$$\n\n$$\\begin{array}{l|r} a & b \\end{array}$$", &base());
        assert!(html.contains("<mspace width=\""), "{html}");
        assert!(html.contains("class=\"menv-alignlike"), "{html}");
        assert!(html.contains("cell-left") || html.contains("menv-left-solid"), "{html}");
        assert!(!html.contains("style="), "{html}");
        // Hostile TeX of the most a formula may be ends, without running out of stack.
        for unit in ["\\sqrt{", "x^{", "{", "\\frac{1}{", "\\underbrace{", "\\left(", "\\begin{array}{c}"] {
            let tex = unit.repeat(4000 / unit.len());
            let _ = markdown(&format!("${tex}$"), &base());
        }
    }

    #[test]
    fn a_submodule_links_its_commit_as_its_host_does() {
        let at = |web: &str| at_commit(web, "abc123", "https://roll.sh");
        assert_eq!(at("https://github.com/o/r").as_deref(), Some("https://github.com/o/r/tree/abc123"));
        assert_eq!(at("https://roll.sh/o/r").as_deref(), Some("https://roll.sh/o/r/tree/abc123"));
        assert_eq!(at("https://gitlab.com/g/sub/r").as_deref(), Some("https://gitlab.com/g/sub/r/-/tree/abc123"));
        assert_eq!(at("https://bitbucket.org/o/r").as_deref(), Some("https://bitbucket.org/o/r/src/abc123/"));
        assert_eq!(at("https://codeberg.org/o/r").as_deref(), Some("https://codeberg.org/o/r/src/commit/abc123"));
        assert_eq!(at("https://dev.azure.com/org/p/_git/r").as_deref(), Some("https://dev.azure.com/org/p/_git/r?version=GCabc123"));
        assert_eq!(at("https://git.example.com/o/r"), None);
    }

    #[test]
    fn shortcodes_are_emoji() {
        let html = markdown("Ship it :rocket: :+1: :not_one: `:tada:`", &base());
        assert!(html.contains("Ship it 🚀 👍 :not_one: <code>:tada:</code>"), "{html}");
    }

    #[test]
    fn math_is_mathml_and_stays_clean() {
        let html = markdown("Euler: $e^{i\\pi} + 1 = 0$\n\n$$\\frac{a}{b}$$\n\n```math\n\\sqrt{2}\n```\n\n$<script>alert(1)</script>$ $\\def\\a{\\a}\\a$", &base());
        assert!(html.contains("<math") && html.contains("<msup>") && html.contains("<mfrac>") && html.contains("<msqrt>"), "{html}");
        assert!(html.contains("display=\"block\""), "{html}");
        assert!(!html.contains("<script"), "{html}");
        // A macro reads as its source (nothing bounds how far one expands).
        assert!(html.contains("<code>\\def\\a{\\a}\\a</code>"), "{html}");
        // Deep nesting is drawn without running out of stack.
        let deep = format!("${}x{}$", "{".repeat(5000), "}".repeat(5000));
        let _ = markdown(&deep, &base());
        let fracs = format!("${}$", "\\frac{1}{".repeat(1000) + &"}".repeat(1000));
        let _ = markdown(&fracs, &base());
    }

    #[test]
    fn a_notebook_cells_attachments_are_checked_pictures() {
        let mut att = Attachments::new();
        att.insert("plot.png".into(), "data:image/png;base64,iVBORw0KGgo=".into());
        let html = markdown_with("![p](attachment:plot.png) ![q](attachment:none.png) <img src=\"data:image/svg+xml;base64,PHN2Zz4=\"> <a href=\"data:text/html;base64,PHNjcmlwdD4=\">x</a> <img src=\"data:image/png;base64,a\"b\">", &base(), &att, &mut Room::new(1000));
        assert!(html.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""), "{html}");
        assert!(html.contains("/blob/main/attachment%3Anone.png") || !html.contains("attachment:none"), "{html}");
        assert!(!html.contains("svg+xml") && !html.contains("text/html"), "{html}");
        // A picture used again and again costs its bytes each time: past the budget, none.
        let mut left = Room::new(110); // three of its 34 bytes
        let again = markdown_with(&"![p](attachment:plot.png) ".repeat(5), &base(), &att, &mut left);
        assert_eq!(again.matches("iVBORw0KGgo=").count(), 3, "{again}");
        assert!(picture("data:image/webp;base64,UklGRg==") && !picture("data:image/png;base64,") && !picture("data:image/png;base64,a===") && !picture("data:image/png,abc"));
    }

    #[test]
    fn readme_choice() {
        assert_eq!(pick_readme(["a.rs", "README", "readme.md"].into_iter()), Some("readme.md"));
        assert_eq!(pick_readme(["a.rs"].into_iter()), None);
        assert!(is_markdown("README.md") && is_markdown("x.MARKDOWN") && is_markdown("a.mdown"));
        assert!(!is_markdown("README") && !is_markdown("README.txt"));
        assert_eq!(pick_readme(["README.rst", "README.txt"].into_iter()), Some("README.txt"));
    }
}

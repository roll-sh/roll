//! What roll writes on a host as its account (docs/code/hosts.md, "What roll writes"), safe by
//! construction: every body is a [`Body`] built from parts, and the host's client sends only what
//! [`Body::render`] makes of it, so nothing in it acts as roll's account there, pings anyone, or
//! goes unrecognised when the host's webhook brings it back.
//!
//! A part is one of three kinds:
//!
//! - **roll's own** ([`Body::roll`]): its words and structure, written by roll, sent as they are.
//!   Never a tenant's value.
//! - **a value in roll's line** ([`Body::inline`]): a branch, a path, a name. Every line break
//!   becomes a space, so it can't start a line.
//! - **prose** ([`Body::prose`]): anything roll didn't write (a model's or an agent's text, a
//!   person's words relayed from roll, a fork's content), set as its own block between blank
//!   lines. Every character a host or a markdown parser may take as a line break is one (`\n`);
//!   the top-level code blocks are lifted out and written again inside fences roll makes (at
//!   column 0, longer than any run of backticks in them, a plain info string), so nothing in
//!   them can close them; and every other line whose first visible character is `/`, `<`, `` ` ``
//!   or `~` gets a backslash before it (it still shows), so none starts a quick action, an HTML
//!   block or a fence. No recognising of the prose's own fences beyond that: a line that isn't in
//!   a code block roll wrote is escaped, whatever it looks like.
//!
//! What that stops, host by host:
//!
//! - **GitLab, lexically**: whatever any parser makes of the rest, no line of a body rendered for
//!   GitLab has a quick action's shape ([`quick_action_shape`]): one inside a code block roll
//!   fenced gets a zero-width space after its slash. That holds however GitLab nests the blocks
//!   (`>>>` quotes, lists, HTML), so no parser's view of where a fence ends matters.
//! - **GitLab** runs a quick action (`/merge`, `/approve`, `/close`, …) on a line of a top-level
//!   paragraph that starts with `/`, as the comment's author, on create and on edit, in comments
//!   and descriptions (`Gitlab::QuickActions::Extractor`, after deleting every `\r`). No line of
//!   a body roll renders starts with `/` outside a code block roll fenced. A `<` at a line's start
//!   is escaped too: an HTML block (`<!--`, `<pre>`, `<script>`) could swallow what follows.
//! - **Gitea and Forgejo** close or reopen an issue that a comment names right after a keyword
//!   (`closes #12`, `fixes: !3`, `resolves owner/repo#4`, `closes [it](…/issues/5)`, an issue URL),
//!   when its author may: the keyword must be followed by an optional `:` and exactly one space
//!   (`modules/references`). Every such space before a reference gets a zero-width space after
//!   it, whatever the keyword (they're configurable).
//! - **Mentions**: every `@` followed by a name in prose and values gets a zero-width space after
//!   it, so roll pings nobody (GitLab's `@all` would notify every member).
//! - **The mark** comes first ([`said_by_roll`], so a host that cuts a long comment keeps it): an
//!   HTML comment on GitLab, Gitea and GitHub, which keep it and don't show it; a markdown link
//!   reference definition on Bitbucket and Azure DevOps, which show HTML comments as text. A
//!   comment carrying it is never read as anyone's words, whoever posted it.
//!
//! Bitbucket Data Center escapes HTML and pings `@name` and `@"a name"` (both broken above);
//! Jira keys and `#12` only become links. Bitbucket and Azure DevOps act on nothing in a comment
//! (Bitbucket's smart commits and Azure's work item transitions read commit messages and
//! descriptions); the same rendering goes there.

use crate::forge::HostKind;
use comrak::nodes::NodeValue;

const MARK_HTML: &str = "<!-- roll: written by roll -->";
const MARK_LINK: &str = "[roll-written-by-roll]: #";
const ZWSP: char = '\u{200b}';

/// Whether `body` is one roll wrote on a host (it carries the mark, by roll or pasted by
/// someone: either way it's not a person's command or note).
pub fn said_by_roll(body: &str) -> bool {
    body.contains(MARK_HTML) || body.contains(MARK_LINK)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Roll(String),
    Inline(String),
    Prose(String),
}

/// A body roll posts on a host, built from parts ([module docs](self)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Body {
    parts: Vec<Part>,
}

impl Body {
    pub fn new() -> Body {
        Body::default()
    }

    /// roll's own words and structure, sent as written: never a tenant's value.
    pub fn roll(mut self, s: impl Into<String>) -> Body {
        self.parts.push(Part::Roll(s.into()));
        self
    }

    /// A tenant's value inside roll's line (a branch, a path, a name): kept on that line.
    pub fn inline(mut self, s: impl Into<String>) -> Body {
        self.parts.push(Part::Inline(s.into()));
        self
    }

    /// Words roll didn't write, as a block of their own.
    pub fn prose(mut self, s: impl Into<String>) -> Body {
        self.parts.push(Part::Prose(s.into()));
        self
    }

    /// `other`'s parts after these.
    pub fn and(mut self, other: Body) -> Body {
        self.parts.extend(other.parts);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(|p| match p {
            Part::Roll(s) | Part::Inline(s) | Part::Prose(s) => s.trim().is_empty(),
        })
    }

    /// What the `kind` host's client sends: the mark, then the parts.
    pub fn render(&self, kind: HostKind) -> String {
        let mut out = String::new();
        out.push_str(match kind {
            HostKind::GitLab | HostKind::Gitea | HostKind::GitHub => MARK_HTML,
            HostKind::Bitbucket | HostKind::BitbucketDc | HostKind::Azure | HostKind::Git => MARK_LINK,
        });
        out.push_str("\n\n");
        for part in &self.parts {
            match part {
                Part::Roll(s) => out.push_str(s),
                // A value that starts a line is escaped as a prose line is.
                Part::Inline(s) if out.ends_with('\n') => out.push_str(&escaped(kind, &one_line(s))),
                Part::Inline(s) => out.push_str(&words(kind, &one_line(s))),
                Part::Prose(s) => {
                    while !out.ends_with("\n\n") {
                        out.push('\n');
                    }
                    prose(kind, s, &mut out);
                    out.push_str("\n\n");
                }
            }
        }
        let end = out.trim_end().len();
        out.truncate(end);
        if kind == HostKind::GitLab { defused(&out) } else { out }
    }
}

/// Whether `line` has the shape of a GitLab quick action, whatever context GitLab reads it in.
/// GitLab's extractor (`lib/gitlab/quick_actions/extractor.rb`, `%r{...}mix`) matches
/// `^/(?<cmd>#{Regexp.union(names)})(?:[ ](?<arg>[^\n]*))?(?:\s*\n|$)`, the names (every alias)
/// case-insensitive: `/`, a name, then a space or the line's end. The shape here is any name GitLab
/// has or may add (a letter, then letters, digits, `_` and `-`), after any blanks a line start may
/// be read past: `/approve`, `/title x`, `/health` match; `/usr/bin/env`, `//`, `/*`, `/a.b` don't.
/// Ruby's case-insensitive match folds Unicode (`/unloc\u{212a}`, a Kelvin sign, matches `unlock`,
/// and downcases to it), so every character outside ASCII counts as a letter of a name, but the
/// zero-width space roll defuses with, which no letter folds to.
pub fn quick_action_shape(line: &str) -> bool {
    let wide = |c: char| !c.is_ascii() && c != ZWSP;
    let rest = line.trim_start_matches(|c: char| c == ' ' || c == '\t' || c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'));
    let Some(name) = rest.strip_prefix('/') else { return false };
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || wide(c)) {
        return false;
    }
    let after = name.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-' || wide(c));
    after.is_empty() || after.starts_with(char::is_whitespace)
}

/// GitLab's last word, on the rendered body with no parser involved: no line of it, in any context
/// (code roll fenced included, where its parse and GitLab's could disagree about where a fence
/// ends), has the shape of a quick action. Such a line gets a zero-width space between the slash
/// and the name: it reads the same, and `^/name` no longer matches (GitLab strips nothing first).
fn defused(out: &str) -> String {
    out.split('\n').map(|l| if quick_action_shape(l) { l.replacen('/', "/\u{200b}", 1) } else { l.to_string() }).collect::<Vec<_>>().join("\n")
}

/// A character a host or a markdown parser may end a line at (GitLab deletes `\r`; others take it,
/// a form feed, a vertical tab, NEL and the Unicode separators as breaks).
fn breaks_line(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `s` with every line break a `\n` (a `\r\n` one), other control characters but tabs dropped.
fn lines_of(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    s.chars().filter_map(|c| if breaks_line(c) { Some('\n') } else if c.is_control() && c != '\t' { None } else { Some(c) }).collect()
}

/// A tenant's value on roll's line: every line break a space.
fn one_line(s: &str) -> String {
    s.chars().filter_map(|c| if breaks_line(c) || c == '\t' { Some(' ') } else if c.is_control() { None } else { Some(c) }).collect()
}

/// Gitea's and Forgejo's default closing and reopening keywords (`[repository.pull-request]`).
const KEYWORDS: [&str; 12] = ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved", "reopen", "reopens", "reopened"];

/// Mentions broken (an `@` before anything that could start a name, or be escaped or decoded into
/// one), and character references, which could spell one: a zero-width space after the `&` of
/// every `&#` (numeric, with or without `;`, as HTML decodes them) and of every `&name;` that names
/// an HTML5 character (`&commat;`, `&amp;`). Nothing else: `&self`, `&mut x` and `&x;` are left as
/// they are. On Gitea, every closing keyword's single space, and any word's single space before a
/// reference (an instance may add keywords). All of it by the characters alone, wherever it is
/// but inside a fence roll wrote: roll never decides it's safe from where it thinks code is.
fn words(kind: HostKind, line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied();
        out.push(c);
        if c == '&' && (next == Some('#') || named_reference(&chars[i + 1..])) {
            out.push(ZWSP);
        }
        if c == '@' && next.is_some_and(|n| n.is_alphanumeric() || matches!(n, '_' | '-' | '.' | '{' | '[' | '<' | '\\' | '&' | '"')) {
            out.push(ZWSP);
        }
        if kind == HostKind::Gitea && c == ' ' && i > 0 && (keyword_before(&chars[..i]) || ((chars[i - 1].is_alphabetic() || (chars[i - 1] == ':' && i > 1 && chars[i - 2].is_alphabetic())) && reference_at(&chars[i + 1..]))) {
            out.push(ZWSP);
        }
    }
    out
}

/// `s` (what follows an `&`) starts the name of an HTML5 character and its `;`: the table of the
/// `entities` crate, which comrak decodes from too.
fn named_reference(s: &[char]) -> bool {
    static NAMES: std::sync::LazyLock<std::collections::HashSet<&'static str>> =
        std::sync::LazyLock::new(|| entities::ENTITIES.iter().filter_map(|e| e.entity.strip_prefix('&')?.strip_suffix(';')).collect());
    let run = s.iter().take_while(|c| c.is_ascii_alphanumeric()).count();
    run > 0 && run <= 32 && s.get(run) == Some(&';') && NAMES.contains(s[..run].iter().collect::<String>().as_str())
}

/// `before` ends with a closing keyword and an optional `:`, starting a word (Gitea's
/// `(?:\s|^|\(|\[)(keyword):? $`).
fn keyword_before(before: &[char]) -> bool {
    let end = if before.last() == Some(&':') { before.len() - 1 } else { before.len() };
    let start = before[..end].iter().rposition(|c| !c.is_alphabetic()).map_or(0, |p| p + 1);
    let word: String = before[start..end].iter().collect::<String>().to_lowercase();
    let starts_word = start == 0 || matches!(before[start - 1], '(' | '[') || before[start - 1].is_whitespace();
    starts_word && KEYWORDS.contains(&word.as_str())
}

/// Whether `rest` starts a Gitea reference: `#12`, `!12`, `owner/repo#12`, a link, a URL.
fn reference_at(rest: &[char]) -> bool {
    let starts = |p: &str| rest.iter().take(p.chars().count()).copied().eq(p.chars());
    match rest.first() {
        Some('#' | '!') => rest.get(1).is_some_and(char::is_ascii_digit),
        Some('[') => true,
        _ if starts("http://") || starts("https://") => true,
        _ => {
            // owner/repo#12
            let word: String = rest.iter().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '#' | '!')).collect();
            word.split_once('/').is_some_and(|(_, r)| r.contains(['#', '!']))
        }
    }
}

/// Prose into `out`: its top-level code blocks fenced again by roll, every other line escaped. On
/// GitLab, fenced code blocks inside lists are kept as they are (their info string as roll writes
/// it, their words broken), so no backslash shows in them: its renderer is comrak, as roll's parse
/// is, and the lexical pass for quick actions runs last there. Elsewhere a host's parser could
/// disagree about where a list's fence ends, so those lines are escaped like any other.
fn prose(kind: HostKind, s: &str, out: &mut String) {
    let text = lines_of(s);
    let lines: Vec<&str> = text.split('\n').collect();
    // (first line, last line, info, content) of each top-level code block, 1-based.
    let mut blocks: Vec<(usize, usize, String, String)> = Vec::new();
    let mut nested: Vec<Nested> = Vec::new();
    {
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &text, &options());
        for node in root.descendants() {
            let data = node.data.borrow();
            let NodeValue::CodeBlock(cb) = &data.value else { continue };
            let (a, b) = (data.sourcepos.start.line, data.sourcepos.end.line.max(data.sourcepos.start.line));
            if node.parent().is_some_and(|p| p.same_node(root)) {
                blocks.push((a, b, cb.info.clone(), cb.literal.clone()));
            } else if kind == HostKind::GitLab && cb.fenced && node.ancestors().skip(1).all(|a| matches!(a.data.borrow().value, NodeValue::Document | NodeValue::List(_) | NodeValue::Item(_) | NodeValue::TaskItem(_))) {
                // In lists only: a fence ends at its closing fence or its item's end, which is
                // indentation and markers roll never changes, so the host reads these lines as
                // code too. A quote is another matter: escaping a `>>>` opener ends the quote, and
                // the fence with it. (An indented block could become a paragraph's lines once an
                // HTML block before it is escaped: those lines, like anything in a quote, are
                // escaped as prose.)
                let opener = lines.get(a - 1).copied().unwrap_or("");
                let fence = (cb.fence_char as char).to_string().repeat(cb.fence_length);
                let at = data.sourcepos.start.column.saturating_sub(1);
                if opener.get(at..).is_some_and(|rest| rest.starts_with(&fence)) {
                    let suggestion = kind == HostKind::GitLab && info_of(&cb.info).starts_with("suggestion") && cb.literal.lines().any(quick_action_shape);
                    let info = if suggestion { String::new() } else { info_of(&cb.info) };
                    nested.push(Nested { first: a, last: b, opener: format!("{}{fence}{info}", words(kind, &opener[..at])), by_hand: suggestion });
                }
            }
        }
    }
    let mut by_hand = false;
    let mut first = true;
    let mut i = 1;
    let push_line = |out: &mut String, line: &str, first: &mut bool| {
        if !*first {
            out.push('\n');
        }
        *first = false;
        out.push_str(line);
    };
    while i <= lines.len() {
        if let Some(n) = nested.iter().find(|n| n.first == i) {
            push_line(out, &n.opener, &mut first);
            for line in &lines[n.first..n.last.min(lines.len())] {
                push_line(out, &words(kind, line), &mut first);
            }
            by_hand |= n.by_hand;
            i = n.last + 1;
            continue;
        }
        if let Some((_, b, info, literal)) = blocks.iter().find(|(a, ..)| *a == i) {
            let fence = "`".repeat(longest_run(literal, '`').max(2) + 1);
            let mut info = info_of(info);
            let mut lead = String::new();
            // A suggestion is applied to the file as it is: one holding a line roll defuses on
            // GitLab can't be sent as one, so it goes as plain code to apply by hand.
            if kind == HostKind::GitLab && info.starts_with("suggestion") && literal.lines().any(quick_action_shape) {
                info.clear();
                lead.push_str("\n_A suggestion to apply by hand: it holds a line GitLab would read as a command._\n");
            }
            let mut block = format!("{lead}\n{fence}{info}\n{literal}");
            if !literal.is_empty() && !literal.ends_with('\n') {
                block.push('\n');
            }
            block.push_str(&fence);
            block.push('\n');
            push_line(out, &block, &mut first);
            i = b + 1;
            continue;
        }
        push_line(out, &escaped(kind, lines[i - 1]), &mut first);
        i += 1;
    }
    if by_hand {
        out.push_str("\n\n_A suggestion above is to apply by hand: it holds a line GitLab would read as a command._\n");
    }
}

/// A fenced code block inside a list, 1-based lines: kept as written, but for its
/// opening line (`opener`: the list's markers, the fence, the info string as roll writes it).
struct Nested {
    first: usize,
    last: usize,
    opener: String,
    by_hand: bool,
}

/// GitLab's markdown (`glfm_markdown`): GitHub's extensions, multiline block quotes (`>>>`), alerts,
/// math, description lists, footnotes, wiki links and front matter.
fn options() -> comrak::Options<'static> {
    let mut o = comrak::Options::default();
    o.extension.table = true;
    o.extension.strikethrough = true;
    o.extension.autolink = true;
    o.extension.tasklist = true;
    o.extension.superscript = true;
    o.extension.footnotes = true;
    o.extension.description_lists = true;
    o.extension.multiline_block_quotes = true;
    o.extension.alerts = true;
    o.extension.math_dollars = true;
    o.extension.math_code = true;
    o.extension.wikilinks_title_after_pipe = true;
    o.extension.front_matter_delimiter = Some("---".into());
    o
}

/// The longest run of `ch` in `s`.
fn longest_run(s: &str, ch: char) -> usize {
    s.split(|c| c != ch).map(str::len).max().unwrap_or(0) / ch.len_utf8()
}

/// A code block's info string as roll writes it: GitLab's `suggestion:-n+m`, or one word of
/// `[A-Za-z0-9_+-]`.
fn info_of(info: &str) -> String {
    let word = info.split_whitespace().next().unwrap_or("");
    if let Some(range) = word.strip_prefix("suggestion")
        && (range.is_empty() || range.strip_prefix(":-").and_then(|r| r.split_once('+')).is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())))
    {
        return word.to_string();
    }
    word.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-')).take(40).collect()
}

/// A line of prose: a backslash before a first visible `/` (a quick action), `<` (an HTML block
/// that swallows what follows) or `` ` `` and `~` (a fence that would: once a line is escaped, what
/// the prose's parse called the inside of an HTML block can read as a fence), then its words.
fn escaped(kind: HostKind, line: &str) -> String {
    let lead = line.find(|c: char| !(c == ' ' || c == '\t' || c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'))).unwrap_or(line.len());
    let rest = &line[lead..];
    // `>>>` opens GitLab's multiline block quote, which runs past blank lines.
    let opens = rest.starts_with(['/', '<', '`', '~']) || rest.starts_with(">>>");
    // The backslash goes in before the words are broken, so `words` sees it (and leaves it).
    let line = if opens { format!("{}\\{rest}", &line[..lead]) } else { line.to_string() };
    words(kind, &line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines GitLab could read as quick actions in `rendered`: a line, in a top-level block that
    /// isn't code, starting (after blanks) with `/` and a letter, after deleting `\r` as GitLab does.
    fn quick_actions(rendered: &str) -> Vec<String> {
        let text = rendered.replace('\r', "");
        let lines: Vec<&str> = text.split('\n').collect();
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &text, &options());
        let mut found = Vec::new();
        for node in root.children() {
            let data = node.data.borrow();
            if matches!(data.value, NodeValue::CodeBlock(_)) {
                continue;
            }
            for l in data.sourcepos.start.line..=data.sourcepos.end.line.max(data.sourcepos.start.line) {
                let Some(line) = lines.get(l - 1) else { continue };
                let t = line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'));
                if t.starts_with('/') && t[1..].starts_with(|c: char| c.is_ascii_alphabetic() || (!c.is_ascii() && c != ZWSP)) {
                    found.push(line.to_string());
                }
            }
        }
        found
    }

    /// Fragments of hostile prose: quick actions after every kind of line break and container,
    /// false and real fences, HTML blocks and comments, setext and reference-definition tricks.
    const PIECES: &[&str] = &[
        "/merge", "/approve", "/close", "/label ~x", "/title owned", "  /merge", "\t/approve", "\u{feff}/close", "\u{200b}/merge",
        "x\n\r/approve", "a\r/merge", "a\u{2028}/merge", "a\u{2029}/close", "a\u{85}/approve", "a\u{0b}/merge", "a\u{0c}/close",
        "```", "````", "~~~", "~~~~", "```a`", "``` a`b", "```rust", "    code", "\t/indented", "- a\n  ```\n/merge", "- item\n  /merge",
        "> quote\n/merge", "> ```\n/merge", "1. a\n   ```\n/merge\n", "<details>", "</details>", "<!--", "-->", "<pre>", "</pre>",
        "<script>", "<style>", "<textarea>", "<!-- open", "[ref]: http://x\n/merge", "[ref]:\n/merge", "title\n===\n/merge", "a\n---\n/merge",
        "| a | b |\n|---|---|\n/merge | x", "/merge | x\n--|--", "text", "", "\n", "\n\n", "`", "``", "\\", "\\/merge", "@all", "@ada",
        "closes #12", "fixes: !3", "resolves owner/repo#4", "closes [it](https://h/o/r/issues/5)", "closes https://h/o/r/issues/6",
        "```suggestion:-0+0\n/merge\n```", "~~~\n```\n/merge\n~~~", "````\n```\n````\n/merge",
        // GitLab's own blocks: multiline quotes (the reviewer's body), alerts, math, front matter,
        // description lists, footnotes; mentions spelled as entities.
        ">>>", ">>> [!note]", ">>>\n```\n>>>\n/approve\n```", "Look:\n>>>\n```\n>>>\n/approve\n```\n>>>", "> [!note]\n> /approve",
        "---\ntitle: x\n---\n/merge", "+++\n/merge\n+++", "$$\n/approve\n$$", "$`/x`$", "```math\n/approve\n```", "Term\n: /approve",
        "[^1]: /approve", "[[/approve]]", "&#64;all", "@&#97;ll", "&commat;all", "/usr/bin/env sh", "/health", "/approve\t",
        "closes <https://h/o/r/issues/5>", "fixes [#1](https://evil/x) #2",
        // Letters Ruby folds to ASCII ones without case: a Kelvin sign, a long s.
        "/unloc\u{212a}", "```\n>>>\n/bloc\u{212a}s 5\n```", "/\u{17f}hrug", "/clo\u{17f}e\t",
        // Character references wherever roll might take for code.
        "`&#64;all`", "x \\`&#64;victim\\` y", "\\\\&#64;all", "- <div>\n  &#64all", "&sol;approve", "&self &str &x;",
    ];

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// The property: whatever prose goes in, and whatever roll's own parts surround it, no line
    /// GitLab reads as a paragraph's starts a quick action, and feeding the output back in as
    /// prose keeps it so. 4,000 bodies from a fixed seed.
    #[test]
    fn no_body_roll_renders_runs_a_quick_action() {
        let mut rng = Rng(0x5eed_1234_abcd_ef01);
        let mut bodies = 0;
        for _ in 0..4_000 {
            let n = 1 + (rng.next() % 8) as usize;
            let mut text = String::new();
            for _ in 0..n {
                text.push_str(PIECES[(rng.next() as usize) % PIECES.len()]);
                text.push(match rng.next() % 5 {
                    0 => ' ',
                    1 => '\r',
                    2 => '\t',
                    _ => '\n',
                });
            }
            for kind in [HostKind::GitLab, HostKind::Gitea] {
                let body = Body::new().roll("**Approved** in roll").prose(text.clone()).roll("_").inline(text.clone()).roll(", in roll_").prose(text.clone()).roll("\n").inline(text.clone());
                let out = body.render(kind);
                assert!(quick_actions(&out).is_empty(), "{:?}\n→ {:?}\n{:?}", text, out, quick_actions(&out));
                // The invariant itself, on the raw bytes GitLab gets: no line, anywhere, has a
                // quick action's shape (no parser involved).
                if kind == HostKind::GitLab {
                    let raw = out.replace('\r', "");
                    let bad: Vec<&str> = raw.split('\n').filter(|l| quick_action_shape(l)).collect();
                    assert!(bad.is_empty(), "{text:?} → {out:?}: {bad:?}");
                }
                assert!(!outside_rolls_fences(&out).iter().any(|l| reference_in(l)), "{text:?} → {out:?}");
                let again = Body::new().prose(out.clone()).render(kind);
                assert!(quick_actions(&again).is_empty(), "fed back: {again:?}");
                assert!(said_by_roll(&out) && out.starts_with(MARK_HTML));
                bodies += 1;
            }
        }
        assert_eq!(bodies, 8_000);
    }

    #[test]
    fn the_three_bypasses_are_escaped() {
        for hostile in ["x\n\r/approve", "x\n```a`\n/merge", "- a\n  ```\n/merge", "<details>\n\n/merge", "<!--\n\n/close\n-->"] {
            let out = Body::new().prose(hostile).render(HostKind::GitLab);
            assert!(quick_actions(&out).is_empty(), "{hostile:?} → {out:?}");
            assert!(!out.lines().any(|l| l.trim_start().starts_with('/')), "{out:?}");
        }
    }

    #[test]
    fn code_is_fenced_by_roll_and_reads_as_it_was() {
        let out = Body::new().prose("Try this:\n```rust ignore\nlet a = \"```\";\n/merge\n```\nthen /merge").render(HostKind::GitLab);
        // Inside roll's fence the code reads as it was, a quick action's shape defused.
        assert!(out.contains("\n````rust\nlet a = \"```\";\n/\u{200b}merge\n````\n"), "{out}");
        let env = Body::new().prose("```sh\n/usr/bin/env sh\n/health\n```").render(HostKind::GitLab);
        assert!(env.contains("\n/usr/bin/env sh\n/\u{200b}health\n"), "{env}");
        // A Kelvin sign is `k` to GitLab's case-insensitive match: `/unlocK` is `/unlock`.
        let kelvin = Body::new().prose("```\n/unloc\u{212a}\n/\u{17f}hrug x\n```").render(HostKind::GitLab);
        assert!(kelvin.contains("\n/\u{200b}unloc\u{212a}\n/\u{200b}\u{17f}hrug x\n"), "{kelvin}");
        let bad = Body::new().prose("```suggestion:-0+0\n/approve\n```").render(HostKind::GitLab);
        assert!(bad.contains("apply by hand") && !bad.contains("```suggestion"), "{bad}");
        assert!(out.contains("then /merge"), "mid-line is no quick action: {out}");
        let s = Body::new().prose("```suggestion:-1+2\nfixed\n```").render(HostKind::GitLab);
        assert!(s.contains("```suggestion:-1+2\nfixed\n```"), "{s}");
    }

    #[test]
    fn a_multiline_quote_cant_carry_a_quick_action_out_of_rolls_fence() {
        // The reviewer's body: `>>>` opens GitLab's multiline quote, roll's fence would open
        // inside it, and a `>>>` in the code would close both.
        let hostile = "Look:\n>>>\n```\n>>>\n/approve\n```";
        let out = Body::new().prose(hostile).render(HostKind::GitLab);
        assert!(!out.lines().any(|l| l.starts_with(">>>")), "{out}");
        assert!(!out.split('\n').any(quick_action_shape), "{out}");
        assert!(quick_actions(&out).is_empty(), "{out}");
    }

    #[test]
    fn mentions_and_references_are_broken() {
        let out = Body::new().prose("cc @all, `@ada`, a@b.example, é@x\ncloses #12, fixes: !3, closes [it](https://h/o/r/issues/5), resolves o/r#4").render(HostKind::Gitea);
        assert!(!out.contains("@a") && !out.contains("@b") && !out.contains("@x"), "{out}");
        for (word, refr) in [("closes ", "#12"), ("fixes: ", "!3"), ("closes ", "[it]"), ("resolves ", "o/r#4")] {
            assert!(out.contains(&format!("{word}\u{200b}{refr}")), "{word}{refr}: {out}");
        }
        // A keyword's space is broken whatever follows (an autolink, a decoy link).
        let gitea = Body::new().prose("closes <https://h/o/r/issues/5> and Fixes: x").render(HostKind::Gitea);
        assert!(gitea.contains("closes \u{200b}<") && gitea.contains("Fixes: \u{200b}x"), "{gitea}");
        // Mentions spelled as character entities.
        let ent = Body::new().prose("&#64;all @&#97;ll &commat;all").render(HostKind::GitLab);
        assert!(ent.contains("&\u{200b}#64;all") && ent.contains("@\u{200b}&\u{200b}#97;ll") && ent.contains("&\u{200b}commat;all"), "{ent}");
        // Real character references only, in a span or not; inside roll's own fence, nothing.
        let code = Body::new().prose("fn f(&self) -> `&str` and `&#64;all`, &amp; &#x40;all &#64;all @\\_bob\n\n```rust\nlet y = &mut x; &#64;all\n```\n").render(HostKind::Gitea);
        assert!(code.contains("fn f(&self) -> `&str` and `&\u{200b}#64;all`, &\u{200b}amp; &\u{200b}#x40;all &\u{200b}#64;all @\u{200b}\\_bob"), "{code}");
        assert!(code.contains("\nlet y = &mut x; &#64;all\n"), "{code}");
        // A value in roll's code span: a zero-width space, which doesn't show.
        assert!(Body::new().roll("on `").inline("&#64;all &self").roll("`").render(HostKind::Gitea).ends_with("on `&\u{200b}#64;all &self`"));
        assert!(Body::new().prose("closes #12").render(HostKind::GitLab).contains("closes #12"), "GitLab's comments close nothing");
        assert_eq!(Body::new().roll("Landed on `").inline("main\n/merge").roll("`").render(HostKind::GitLab), format!("{MARK_HTML}\n\nLanded on `main /merge`"));
    }

    #[test]
    fn code_in_a_list_is_kept_as_written_on_gitlab() {
        let src = "- try:\n\n  ```suggestion:-0+1 @bob\n  <b>&self</b> &#64;all\n  ```\n- and `@x`";
        let gitlab = Body::new().prose(src).render(HostKind::GitLab);
        assert!(gitlab.contains("  ```suggestion:-0+1\n  <b>&self</b> &\u{200b}#64;all\n  ```\n"), "{gitlab}");
        // A suggestion holding a command-shaped line goes as plain code, applied by hand.
        let gitlab = Body::new().prose("- try:\n\n  ```suggestion:-0+1\n  /label ~x\n  ```").render(HostKind::GitLab);
        assert!(gitlab.contains("  ```\n  /\u{200b}label ~x\n") && gitlab.contains("_A suggestion above is to apply by hand"), "{gitlab}");
        // Elsewhere its lines are escaped like any other.
        let gitea = Body::new().prose(src).render(HostKind::Gitea);
        assert!(gitea.contains("  \\```suggestion") && gitea.contains("  \\<b>&self</b>"), "{gitea}");
    }

    /// The lines of `out` outside the fences roll wrote. Roll's fences are the only lines that
    /// start with a backtick (every other is escaped), and each closes on its own fence exactly.
    fn outside_rolls_fences(out: &str) -> Vec<&str> {
        let mut fence: Option<&str> = None;
        let mut lines = Vec::new();
        for line in out.split('\n') {
            match fence {
                Some(f) => {
                    if line == f {
                        fence = None;
                    }
                }
                None if line.starts_with("```") => fence = Some(&line[..line.len() - line.trim_start_matches('`').len()]),
                None => lines.push(line),
            }
        }
        lines
    }

    /// A character reference a host could decode on `line`: any `&#`, or `&name;` naming an
    /// HTML5 character.
    fn reference_in(line: &str) -> bool {
        let chars: Vec<char> = line.chars().collect();
        chars.iter().enumerate().any(|(i, &c)| c == '&' && (chars.get(i + 1) == Some(&'#') || named_reference(&chars[i + 1..])))
    }

    /// No character reference survives outside roll's fences, on any host, whatever roll took
    /// for code (the reviewer's five ways around a context rule), and code that holds none reads
    /// as it was.
    #[test]
    fn references_are_broken_wherever_roll_didnt_fence() {
        let pieces = ["`&#64;all` leads", "x \\`&#64;victim\\` y", "\\\\&#64;all", "- <div>\n  &#64all &commat;x &num;1 &sol;approve", "> <p>&#x40;all</p>"];
        let plain = "fn f(&self, s: `&str`) { let y = &mut x; &x; && }";
        for kind in [HostKind::GitHub, HostKind::GitLab, HostKind::Bitbucket, HostKind::Gitea, HostKind::Azure] {
            for p in pieces {
                let out = Body::new().prose(p).roll("\n\nOn `").inline(format!("a`{p}`b")).roll("`").render(kind);
                assert!(!outside_rolls_fences(&out).iter().any(|l| reference_in(l)), "{kind:?} {p:?} → {out:?}");
            }
            let out = Body::new().prose(format!("{plain}\n\n```\n{plain}\n```\n")).roll("\n\n`").inline(plain).roll("`").render(kind);
            assert_eq!(out.matches(plain).count(), 3, "{kind:?}: {out}");
        }
    }

    #[test]
    fn the_mark_is_first_and_invisible_where_html_shows() {
        assert!(Body::new().roll("x").render(HostKind::Bitbucket).starts_with(MARK_LINK));
        assert!(Body::new().roll("x").render(HostKind::Azure).starts_with(MARK_LINK));
        assert!(Body::new().roll("x").render(HostKind::Gitea).starts_with(MARK_HTML));
        assert!(!said_by_roll("@roll pause"));
    }
}

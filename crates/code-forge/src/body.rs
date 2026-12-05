//! What roll writes on a host, made safe to post as roll's account (docs/code/hosts.md, "What
//! roll writes"). Every client passes every body it sends through [`prepare`], so nothing in a
//! comment roll posts acts as its author on the host, pings a whole group, or goes unrecognised
//! when the host's webhook brings it back:
//!
//! - **GitLab** runs quick actions as the comment's author: a line that starts (column 0) with
//!   `/` and a command's name (`/merge`, `/approve`, `/close`…), outside code blocks, quote blocks,
//!   HTML blocks and inline code (`Gitlab::QuickActions::Extractor`). Such a line gets a backslash
//!   before the slash, which still shows as `/`; up to three leading spaces are escaped too, in
//!   case a list item's text is read without its indent.
//! - **Gitea and Forgejo** close or reopen an issue a comment names after a keyword (`closes #12`,
//!   `fixes owner/repo#3`) when its author may close it. Every `#` before a digit gets a
//!   backslash, so no issue reference is made at all.
//! - **Every host**: `@all`, `@here`, `@everyone` and `@channel` are broken with a zero-width space
//!   (GitLab's `@all` notifies every member). Text roll didn't write itself and no person wrote
//!   in roll (a model's output, a file path, a fork's content) goes through [`quiet`] first, which
//!   breaks every `@mention`.
//! - **A mark** at the end ([`said_by_roll`]): an HTML comment on GitLab and Gitea, which keep it
//!   and don't show it; a markdown link reference definition on Bitbucket and Azure DevOps, which
//!   show HTML comments as text (a definition with nothing using it renders as nothing). A comment
//!   carrying it is never read as anyone's words, whoever posted it.
//!
//! Code blocks are left as they are (a quick action or a reference there does nothing).

use crate::forge::HostKind;

const MARK_HTML: &str = "<!-- roll: written by roll -->";
const MARK_LINK: &str = "[roll-written-by-roll]: #";
const ZWSP: char = '\u{200b}';

/// Whether `body` is one roll wrote on a host (it carries the mark, by roll or pasted by
/// someone: either way it's not a person's command or note).
pub fn said_by_roll(body: &str) -> bool {
    body.contains(MARK_HTML) || body.contains(MARK_LINK)
}

/// Every `@mention` in `text` broken (a zero-width space after the `@`), for text that isn't a
/// person's own words in roll: a model's output, a path, a title, a fork's content. Code (fenced
/// blocks, inline spans) mentions nobody on any host and is left as it is, so a command quoted
/// there can still be copied.
pub fn quiet(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut fence: Option<(char, usize)> = None;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let rest = line.trim_start_matches(' ');
        if line.len() - rest.len() <= 3 && let Some(f) = fence_of(rest) {
            match fence {
                None => fence = Some(f),
                Some((ch, n)) if f.0 == ch && f.1 >= n => fence = None,
                Some(_) => {}
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        quiet_line(line, &mut out);
    }
    out
}

/// One line's mentions broken, its inline code spans (a run of backticks to the next run as long)
/// left as they are.
fn quiet_line(line: &str, out: &mut String) {
    let mut prev: Option<char> = None;
    let mut i = 0;
    while i < line.len() {
        let c = line[i..].chars().next().unwrap_or_default();
        if c == '`' {
            let n = line[i..].chars().take_while(|c| *c == '`').count();
            let ticks = "`".repeat(n);
            let after = i + n;
            let close = line[after..].match_indices(ticks.as_str()).map(|(at, _)| after + at).find(|at| !line[at + n..].starts_with('`') && !line[..*at].ends_with('`'));
            let end = close.map_or(after, |at| at + n);
            out.push_str(&line[i..end]);
            i = end;
            prev = Some('`');
            continue;
        }
        out.push(c);
        let next = line[i + c.len_utf8()..].chars().next();
        if c == '@' && !prev.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '.') && next.is_some_and(|n| n.is_alphanumeric() || matches!(n, '_' | '{' | '[' | '<')) {
            out.push(ZWSP);
        }
        prev = Some(c);
        i += c.len_utf8();
    }
}

/// `body` as roll posts it on a `kind` host: escaped as that host needs, group mentions broken,
/// and marked.
pub fn prepare(kind: HostKind, body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 64);
    let mut fence: Option<(char, usize)> = None;
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[indent..];
        if indent <= 3 && let Some(f) = fence_of(rest) {
            match fence {
                None => fence = Some(f),
                Some((ch, n)) if f.0 == ch && f.1 >= n && rest.trim_start_matches(ch).trim().is_empty() => fence = None,
                Some(_) => {}
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        let line = groups(line);
        let line = match kind {
            HostKind::GitLab if indent <= 3 && rest.starts_with('/') => format!("{}\\{}", &line[..indent], &line[indent..]),
            HostKind::Gitea => no_references(&line),
            _ => line,
        };
        out.push_str(&line);
    }
    out.push_str("\n\n");
    out.push_str(match kind {
        HostKind::GitLab | HostKind::Gitea | HostKind::GitHub => MARK_HTML,
        _ => MARK_LINK,
    });
    out
}

/// A fence's character and length, when `rest` opens or closes one.
fn fence_of(rest: &str) -> Option<(char, usize)> {
    let ch = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = rest.chars().take_while(|c| *c == ch).count();
    (n >= 3).then_some((ch, n))
}

/// `@all`, `@here`, `@everyone` and `@channel` broken.
fn groups(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < line.len() {
        let c = bytes[i];
        if c == b'@' && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) {
            let word: String = line[i + 1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            if matches!(word.to_ascii_lowercase().as_str(), "all" | "here" | "everyone" | "channel") {
                out.push('@');
                out.push(ZWSP);
                i += 1;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Every `#` before a digit escaped: Gitea makes no issue reference of `\#12`.
fn no_references(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 4);
    let mut it = line.chars().peekable();
    let mut prev: Option<char> = None;
    while let Some(c) = it.next() {
        if c == '#' && prev != Some('\\') && it.peek().is_some_and(char::is_ascii_digit) {
            out.push('\\');
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_actions_are_escaped_outside_code_on_gitlab() {
        let body = "Looks fine.\n/merge\n  /approve now\n- /close\n```\n/label ~x\n```\nkeep `/merge`\n    /indented code";
        let out = prepare(HostKind::GitLab, body);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[1], "\\/merge");
        assert_eq!(lines[2], "  \\/approve now");
        assert_eq!(lines[3], "- /close", "a list item's marker isn't a slash");
        assert_eq!(lines[5], "/label ~x", "a fenced block is GitLab's code: left alone");
        assert_eq!(lines[7], "keep `/merge`");
        assert_eq!(lines[8], "    /indented code", "indented code is code");
        assert!(said_by_roll(&out));
        // Other hosts run nothing from a slash.
        assert!(prepare(HostKind::Bitbucket, "/merge").starts_with("/merge"));
    }

    #[test]
    fn a_path_with_a_newline_cant_start_a_quick_action() {
        let path = "src/a.rs\n/merge";
        let out = prepare(HostKind::GitLab, &format!("**`{}`, line 3**\n\nhm", quiet(path)));
        assert!(out.contains("\n\\/merge"), "{out}");
    }

    #[test]
    fn group_mentions_and_references_are_broken() {
        let out = prepare(HostKind::Gitea, "cc @all and @Here, mail a@all.example; closes #12 and acme/app#3, not \\#4");
        assert!(out.contains("@\u{200b}all and @\u{200b}Here"), "{out}");
        assert!(out.contains("a@all.example"), "an address isn't a mention: {out}");
        assert!(out.contains("closes \\#12 and acme/app\\#3, not \\#4"), "{out}");
        assert!(!prepare(HostKind::GitLab, "#12").contains('\\'), "GitLab's comments close nothing");
        assert_eq!(quiet("ping @ada and {@bob}, mail ada@example.com"), "ping @\u{200b}ada and {@\u{200b}bob}, mail ada@example.com");
        // Code mentions nobody: a quoted command stays one to copy.
        assert_eq!(quiet("say `@roll resume` or ``@x`` to @ada\n```\n@all\n```"), "say `@roll resume` or ``@x`` to @\u{200b}ada\n```\n@all\n```");
        assert_eq!(quiet("an open ` then @ada"), "an open ` then @\u{200b}ada");
    }

    #[test]
    fn the_mark_is_invisible_where_the_host_shows_html() {
        assert!(prepare(HostKind::Bitbucket, "x").ends_with(MARK_LINK));
        assert!(prepare(HostKind::Azure, "x").ends_with(MARK_LINK));
        assert!(prepare(HostKind::Gitea, "x").ends_with(MARK_HTML));
        assert!(!said_by_roll("@roll pause"));
    }
}

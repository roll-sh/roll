//! Mentions in a comment (docs/code/bots.md §5.2): `@handle` and `@owner/handle` in its text,
//! never inside code (fenced blocks and inline spans), quotes, links or an email address. A
//! mention is only a name here: who it is and whether the author may summon it is the caller's.

/// One mention: `@handle` (`owner` none: the repo's owner's bot) or `@owner/handle`. Lowercase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub owner: Option<String>,
    pub handle: String,
}

/// Most mentions read from one comment.
pub const MAX_MENTIONS: usize = 10;

/// The mentions in `body`, in order, each once, at most [`MAX_MENTIONS`].
pub fn mentions(body: &str) -> Vec<Mention> {
    let mut out: Vec<Mention> = Vec::new();
    let mut fence: Option<&str> = None;
    for line in body.lines() {
        let t = line.trim_start();
        let opener = ["```", "~~~"].into_iter().find(|f| t.starts_with(f));
        match (fence, opener) {
            (Some(f), Some(o)) if f == o => {
                fence = None;
                continue;
            }
            (None, Some(o)) => {
                fence = Some(o);
                continue;
            }
            _ => {}
        }
        // Fenced code, an indented code block, a quote.
        if fence.is_some() || line.starts_with("    ") || line.starts_with('\t') || t.starts_with('>') {
            continue;
        }
        for m in in_line(&prose(line)) {
            if out.len() >= MAX_MENTIONS {
                return out;
            }
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    out
}

/// `line` with inline code, links (`[text](url)`, `<url>`) and their text blanked out.
fn prose(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '`' => {
                // An inline code span: as many backticks close it as opened it.
                let n = chars[i..].iter().take_while(|c| **c == '`').count();
                let rest = &chars[i + n..];
                let close = (0..rest.len()).find(|&j| rest[j..].iter().take_while(|c| **c == '`').count() == n && (j == 0 || rest[j - 1] != '`'));
                match close {
                    Some(j) => {
                        out.push(' ');
                        i += n + j + n;
                    }
                    None => {
                        out.extend(std::iter::repeat_n(' ', n));
                        i += n;
                    }
                }
            }
            '[' => {
                // `[text](target)`: neither the text nor the target mentions anyone.
                let close = chars[i..].iter().position(|c| *c == ']').map(|p| i + p);
                match close {
                    Some(c) if chars.get(c + 1) == Some(&'(') => {
                        let end = chars[c..].iter().position(|ch| *ch == ')').map(|p| c + p);
                        out.push(' ');
                        i = end.map_or(chars.len(), |e| e + 1);
                    }
                    _ => {
                        out.push('[');
                        i += 1;
                    }
                }
            }
            '<' => match chars[i..].iter().position(|c| *c == '>') {
                Some(p) if !chars[i + 1..i + p].iter().any(|c| c.is_whitespace()) => {
                    out.push(' ');
                    i += p + 1;
                }
                _ => {
                    out.push('<');
                    i += 1;
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// A name at the start of `s`: 1–39 of `[A-Za-z0-9-]`, starting with a letter or digit, without a
/// trailing `-`. Its length in bytes, lowercase.
fn name_at(s: &str) -> Option<(String, usize)> {
    let first = s.chars().next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let len = s.chars().take_while(|c| name_char(*c)).count();
    let name = s[..len].trim_end_matches('-');
    (!name.is_empty() && name.len() <= 39).then(|| (name.to_ascii_lowercase(), name.len()))
}

fn in_line(line: &str) -> Vec<Mention> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(p) = line[from..].find('@') {
        let at = from + p;
        from = at + 1;
        // `a@b` is an address, `x/@y` a path: a mention starts a word.
        let before = line[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '@' | '-' | '+')) {
            continue;
        }
        let rest = &line[at + 1..];
        let Some((first, n)) = name_at(rest) else { continue };
        let after = &rest[n..];
        let m = match after.strip_prefix('/').and_then(name_at) {
            Some((second, m)) => {
                from = at + 1 + n + 1 + m;
                Mention { owner: Some(first), handle: second }
            }
            None => {
                from = at + 1 + n;
                Mention { owner: None, handle: first }
            }
        };
        // `@rev.example.com` and `@rev_x` aren't mentions of `rev`.
        if line[from..].chars().next().is_some_and(|c| c == '_' || (c == '.' && line[from + 1..].chars().next().is_some_and(|d| d.is_ascii_alphanumeric()))) {
            continue;
        }
        out.push(m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(body: &str) -> Vec<String> {
        mentions(body).into_iter().map(|m| m.owner.map(|o| format!("{o}/{}", m.handle)).unwrap_or(m.handle)).collect()
    }

    #[test]
    fn mentions_are_read_from_prose_only() {
        assert_eq!(names("@rev the retry test is flaky, can you look?"), ["rev"]);
        assert_eq!(names("cc @Ana/Rev and @lint-bot, then @rev again."), ["ana/rev", "lint-bot", "rev"]);
        assert_eq!(names("mail ana@rev.dev or see x/@rev"), Vec::<String>::new());
        assert_eq!(names("`@rev` and ``a ` @rev`` stay code"), Vec::<String>::new());
        assert_eq!(names("```\n@rev in a fence\n```\n~~~\n@rev\n~~~\nnow @lead"), ["lead"]);
        assert_eq!(names("> @rev said so\n    @rev indented\n@ops"), ["ops"]);
        assert_eq!(names("[@rev](https://roll.sh/@rev) <https://x/@rev> @(nobody) @-x @rev."), ["rev"]);
        assert_eq!(names("@rev_x @rev.example.com"), Vec::<String>::new());
        let many: String = (0..20).map(|i| format!("@b{i} ")).collect();
        assert_eq!(mentions(&many).len(), MAX_MENTIONS);
    }
}

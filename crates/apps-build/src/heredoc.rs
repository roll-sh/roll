//! The heredocs a Dockerfile instruction opens, as BuildKit's Dockerfile parser finds them
//! (`frontend/dockerfile/parser`: `canContainHeredoc`, `heredocsFromLine`, `ParseHeredoc`, and
//! the `shell.Lex` they run, with no variable set): which instructions can open one, how the line
//! splits into words, and each heredoc's end word. Its body is every line after the instruction
//! up to one equal to that word, read raw: no comment, blank or continuation handling.

use crate::fetches::after_flags;

/// One heredoc: the word that ends it and whether `<<-` strips the leading tabs of its lines.
#[derive(Debug, PartialEq)]
pub(crate) struct Heredoc {
    pub end: String,
    pub chomp: bool,
}

/// Whether BuildKit looks for heredocs in this (joined) instruction: a `RUN`, `COPY` or `ADD`,
/// alone or after `ONBUILD`, not in its JSON form.
pub(crate) fn can_contain(line: &str) -> bool {
    let (cmd, rest) = split_command(line);
    let (cmd, rest) = if cmd.eq_ignore_ascii_case("onbuild") { split_command(rest) } else { (cmd, rest) };
    ["run", "copy", "add"].iter().any(|c| cmd.eq_ignore_ascii_case(c)) && !string_array(&after_flags(rest))
}

/// `splitCommand`: the instruction's word and the rest, split at the first run of blanks.
fn split_command(line: &str) -> (&str, &str) {
    let line = line.trim();
    let blank = |c: char| matches!(c, '\t' | '\x0b' | '\x0c' | '\r' | ' ');
    match line.find(blank) {
        Some(i) => (&line[..i], line[i..].trim_start_matches(blank)),
        None => (line, ""),
    }
}

/// `parseJSON` succeeding: a JSON array of strings.
fn string_array(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.starts_with('[') && serde_json::from_str::<Vec<String>>(rest).is_ok()
}

/// `heredocsFromLine`: the line's words (a line that doesn't lex has none), then each word that
/// is a heredoc. An error is one BuildKit fails the Dockerfile with.
pub(crate) fn heredocs(line: &str) -> Result<Vec<Heredoc>, String> {
    if !line.contains("<<") {
        return Ok(Vec::new());
    }
    let Ok(words) = Lex::words(line, true, true)? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for word in words {
        out.extend(parse(&word)?);
    }
    Ok(out)
}

/// `ParseHeredoc`: `^(\d*)<<(-?)\s*([^<]*)$`, then the rest as exactly one word, its quotes
/// taken out.
fn parse(word: &str) -> Result<Option<Heredoc>, String> {
    let Some(w) = word.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("<<") else { return Ok(None) };
    let (chomp, w) = match w.strip_prefix('-') {
        Some(w) => (true, w),
        None => (false, w),
    };
    let rest = w.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    if rest.is_empty() || rest.contains('<') {
        return Ok(None);
    }
    let fail = || format!("a heredoc BuildKit can't read: {word}");
    let words = Lex::words(rest, false, false)?.map_err(|_| fail())?;
    if words.len() != 1 {
        return Ok(None);
    }
    if Lex::words(rest, true, false)?.map_err(|_| fail())?.len() != 1 {
        return Err(fail());
    }
    Ok(words.into_iter().next().map(|end| Heredoc { end, chomp }))
}

/// BuildKit's `shell.Lex` with the escape `\`, `SkipUnsetEnv` and no variable set: a variable
/// stays as written. Its words share one buffer with the words of a `${…}` inside them, which
/// clears it, as BuildKit's does.
struct Lex {
    chars: Vec<char>,
    at: usize,
    /// How many `${…}` it's inside of.
    depth: usize,
    raw_quotes: bool,
    raw_escapes: bool,
    buf: String,
}

/// The most `${…}` inside one another in a line that can open a heredoc.
const MAX_DEPTH: usize = 32;

/// A failure to lex (an unclosed quote or `${`, a bad substitution).
struct Bad;

#[derive(Default)]
struct Words {
    words: Vec<String>,
    in_word: bool,
}

impl Lex {
    /// `ProcessWords`. The outer error is a line roll doesn't read, so refuses.
    fn words(text: &str, raw_quotes: bool, raw_escapes: bool) -> Result<Result<Vec<String>, Bad>, String> {
        let mut lex = Lex { chars: text.chars().collect(), at: 0, depth: 0, raw_quotes, raw_escapes, buf: String::new() };
        let words = lex.stop_on(None, raw_escapes, false).map(|(_, words)| words);
        // Nothing else ends past the limit: any other failure stops at a depth within it.
        if lex.depth > MAX_DEPTH {
            return Err(format!("a line with a heredoc and more than {MAX_DEPTH} ${{…}} inside one another: roll doesn't read it"));
        }
        Ok(words)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        self.at += c.is_some() as usize;
        c
    }

    fn add_char(&mut self, w: &mut Words, c: char) {
        if c.is_whitespace() {
            if w.in_word && !self.buf.is_empty() {
                w.words.push(std::mem::take(&mut self.buf));
                w.in_word = false;
            }
        } else {
            self.add_raw(w, c);
        }
    }

    fn add_raw(&mut self, w: &mut Words, c: char) {
        self.buf.push(c);
        w.in_word = true;
    }

    fn add_raw_str(&mut self, w: &mut Words, s: &str) {
        self.buf.push_str(s);
        w.in_word = true;
    }

    fn finish(&mut self, mut w: Words) -> Vec<String> {
        if !self.buf.is_empty() {
            w.words.push(std::mem::take(&mut self.buf));
        }
        w.words
    }

    /// `processStopOn`: up to `stop` (consumed; a missing one fails) or the end.
    fn stop_on(&mut self, stop: Option<char>, raw_escapes: bool, patterns: bool) -> Result<(String, Vec<String>), Bad> {
        let saved = std::mem::replace(&mut self.raw_escapes, raw_escapes);
        let out = self.stop_on_inner(stop, patterns);
        self.raw_escapes = saved;
        out
    }

    fn stop_on_inner(&mut self, stop: Option<char>, patterns: bool) -> Result<(String, Vec<String>), Bad> {
        let mut result = String::new();
        self.buf.clear();
        let mut w = Words::default();
        while let Some(c) = self.peek() {
            if Some(c) == stop {
                self.next();
                return Ok((result, self.finish(w)));
            }
            match c {
                '$' => {
                    let s = self.dollar()?;
                    result.push_str(&s);
                    for c in s.chars() {
                        self.add_char(&mut w, c);
                    }
                }
                '<' | '\'' | '"' => {
                    let s = match c {
                        '<' => self.possible_heredoc(),
                        '\'' => self.single_quote(patterns)?,
                        _ => self.double_quote(patterns)?,
                    };
                    result.push_str(&s);
                    self.add_raw_str(&mut w, &s);
                }
                _ => {
                    self.next();
                    if c == '\\' {
                        if self.raw_escapes {
                            self.add_raw(&mut w, c);
                            result.push(c);
                        }
                        let Some(c) = self.next() else { break };
                        self.add_raw(&mut w, c);
                        result.push(c);
                    } else {
                        self.add_char(&mut w, c);
                        result.push(c);
                    }
                }
            }
        }
        if stop.is_some() {
            return Err(Bad);
        }
        Ok((result, self.finish(w)))
    }

    fn single_quote(&mut self, patterns: bool) -> Result<String, Bad> {
        let mut out = String::new();
        let q = self.next();
        if self.raw_quotes {
            out.extend(q);
        }
        loop {
            match self.next() {
                None => return Err(Bad),
                Some('\'') => {
                    if self.raw_quotes {
                        out.push('\'');
                    }
                    return Ok(out);
                }
                Some(c) => {
                    if patterns && c == '\\' {
                        out.push(c);
                    }
                    out.push(c);
                }
            }
        }
    }

    fn double_quote(&mut self, patterns: bool) -> Result<String, Bad> {
        let mut out = String::new();
        let q = self.next();
        if self.raw_quotes {
            out.extend(q);
        }
        loop {
            match self.peek() {
                None => return Err(Bad),
                Some('"') => {
                    self.next();
                    if self.raw_quotes {
                        out.push('"');
                    }
                    return Ok(out);
                }
                Some('$') => out.push_str(&self.dollar()?),
                Some(_) => {
                    let mut c = self.next().unwrap_or_default();
                    if c == '\\' {
                        match self.peek() {
                            None => continue,
                            Some('"' | '$' | '\\') => {
                                if self.raw_escapes {
                                    out.push(c);
                                }
                                c = self.next().unwrap_or_default();
                            }
                            Some(_) => {
                                if self.raw_escapes && (!self.raw_quotes || patterns) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                    out.push(c);
                }
            }
        }
    }

    /// `processDollar` with every variable unset: the reference as written.
    fn dollar(&mut self) -> Result<String, Bad> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Bad);
        }
        let out = self.reference()?;
        self.depth -= 1;
        Ok(out)
    }

    fn reference(&mut self) -> Result<String, Bad> {
        self.next();
        if self.peek() != Some('{') {
            let name = self.name();
            return Ok(format!("${name}"));
        }
        self.next();
        if matches!(self.peek(), None | Some('{' | '}' | ':')) {
            return Err(Bad);
        }
        let name = self.name();
        match self.next() {
            Some('}') => Ok(format!("${{{name}}}")),
            Some(first @ (':' | '+' | '-' | '?' | '#' | '%')) => {
                let mut op = first.to_string();
                let mut c = first;
                if first == ':' {
                    c = self.next().ok_or(Bad)?;
                    op.push(c);
                }
                let raw = c == '#' || c == '%';
                if first == ':' && raw {
                    return Err(Bad);
                }
                let (word, _) = self.stop_on(Some('}'), raw, raw)?;
                Ok(format!("${{{name}{op}{word}}}"))
            }
            Some('/') => {
                if self.peek() == Some('/') {
                    self.next();
                }
                let (pattern, _) = self.stop_on(Some('/'), true, true)?;
                let (with, _) = self.stop_on(Some('}'), true, false)?;
                Ok(format!("${{{name}/{pattern}/{with}}}"))
            }
            _ => Err(Bad),
        }
    }

    /// `processName`: digits, one special parameter, or letters, digits and `_`.
    fn name(&mut self) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if name.is_empty() && c.is_numeric() {
                while let Some(d) = self.peek().filter(|d| d.is_numeric()) {
                    self.next();
                    name.push(d);
                }
                return name;
            }
            if name.is_empty() && matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!' | '0') {
                self.next();
                return c.to_string();
            }
            if !(c.is_alphabetic() || c.is_numeric() || c == '_') {
                break;
            }
            self.next();
            name.push(c);
        }
        name
    }

    /// `processPossibleHeredoc`: `<<` keeps the blanks after it in its word.
    fn possible_heredoc(&mut self) -> String {
        self.next();
        if self.peek() != Some('<') {
            return "<".into();
        }
        self.next();
        let mut out = String::from("<<");
        while let Some(c) = self.peek().filter(|c| matches!(c, '\t' | '\r' | ' ')) {
            self.next();
            out.push(c);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(line: &str) -> Vec<(String, bool)> {
        heredocs(line).unwrap().into_iter().map(|h| (h.end, h.chomp)).collect()
    }

    #[test]
    fn heredocs_are_found_as_buildkit_finds_them() {
        let e = |s: &str, chomp| (s.to_string(), chomp);
        assert_eq!(ends("RUN <<EOF"), [e("EOF", false)]);
        assert_eq!(ends("RUN <<-'E O' 3<< \"x\" cat"), [e("E O", true), e("x", false)]);
        assert_eq!(ends("RUN <<'#E'"), [e("#E", false)]);
        assert_eq!(ends("RUN <<'E\\'"), [e("E\\", false)]);
        assert_eq!(ends("COPY <<a <<b /x/"), [e("a", false), e("b", false)]);
        // Not heredocs: a shift, inside quotes, `<<` alone, an unclosed quote anywhere.
        for none in ["RUN echo $((1<<20))", "RUN echo '<<E'", "RUN echo <<", "RUN <<''", "RUN <<E 'x", "RUN x<<E"] {
            assert_eq!(ends(none), [], "{none}");
        }
        // `${…}` inside one another, up to a limit; past it the line is refused, never read as
        // one without heredocs.
        let nested = |n: usize| heredocs(&format!("RUN <<E {}x{}", "${a:-".repeat(n), "}".repeat(n))).map(|d| d.len());
        assert_eq!(nested(MAX_DEPTH), Ok(1));
        assert!(nested(MAX_DEPTH + 1).is_err());
        // A `${…}` clears what its word held before it.
        assert_eq!(ends("RUN 1<<E${a:-b}"), []);
        assert!(can_contain("run --mount=type=cache,target=/x <<E") && can_contain("ONBUILD  COPY <<E /x"));
        assert!(!can_contain("RUN [\"a\", \"<<E\"]") && !can_contain("LABEL a=<<E") && !can_contain("ONBUILD LABEL a=<<E"));
    }
}

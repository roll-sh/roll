//! A recording's CSS (a `<style>`'s text, a `style=` attribute), cleaned before it's kept. The
//! recorder inlines a page's stylesheets and fonts so a replay loads nothing (docs/previews.md,
//! "Feedback on the preview page"); what it sent is still the page's own words. Kept: rules
//! as they are, images by `https:` or as `data:` images, fonts as `data:` fonts, by a URL on one
//! of the preview's own hosts, or by another site's `https:` URL (roll keeps those, the last
//! fetched from that site when the recording is kept: [`super::assets`]; the player loads none
//! of them). Left out: `@import`, any other URL (`javascript:`, `http:` but the preview's own
//! hosts'), `expression()`, a
//! `var()` or another function a browser fills in inside an `image-set()` (its strings are URLs),
//! and the properties that once ran code (`behavior`, `-moz-binding`).
//!
//! It reads the text as a browser does (CSS Syntax's tokens: comments, strings, escapes, `url()`),
//! so `@\69mport` or `u\72l(…)` is what it says, and writes back everything it keeps as it was.
//! `differential.rs` reads what it keeps with a browser's tokenizer (`cssparser`).

#[cfg(test)]
mod differential;

/// The longest `<style>` text kept: a stylesheet's 256 KiB of CSS with other hosts' fonts as
/// `data:` URLs (the recorder's budgets). A longer one is kept empty.
pub const MAX: usize = 640 << 10;
/// The longest `data:` URL kept: a 96 KiB font in base64, with its type.
const DATA_MAX: usize = (128 << 10) + 64;
/// The longest other URL kept.
const URL_MAX: usize = 4 << 10;
/// Font types a `data:` font may say it is.
const FONTS: &[&str] = &["woff2", "woff", "ttf", "otf", "sfnt", "collection"];
/// Image types a `data:` image may say it is.
const IMAGES: &[&str] = &["png", "jpeg", "gif", "webp", "avif", "svg+xml"];
/// What a dropped URL or function is written as: with a space, so it never joins what follows
/// (`if(…)type(` as `nonetype(`).
const NONE: &str = "none ";
/// Properties that ran code in some browser: renamed to one nobody knows.
const VECTORS: &[&str] = &["behavior", "-ms-behavior", "-moz-binding", "binding", "-o-link", "-o-link-source"];

/// A `<style>`'s text as it's kept: its fonts by URL from `hosts` (the origins of the preview's
/// services, `https://host[:port]`), and from other sites by `https:`.
pub fn sheet(text: &str, hosts: &[String]) -> String {
    if text.len() > MAX { String::new() } else { clean(text, true, hosts, None) }
}

/// What a kept sheet's text (or a kept `style=`) names: each URL it keeps but a `data:` one or a
/// place in the document, and whether it's a font's (in a `@font-face`), in the order it names
/// them. Read as [`sheet`] reads it, so a URL in a comment or a string is none.
pub fn urls(text: &str, hosts: &[String]) -> Vec<(bool, String)> {
    let mut found = Vec::new();
    clean(text, true, hosts, Some(&mut found));
    found
}

/// A `style=` attribute as it's kept (its length is bounded as every attribute's is): with no
/// picture when it's a masked region's (`masked`), as its `src` isn't kept either.
pub fn inline(text: &str, masked: bool) -> String {
    clean(text, !masked, &[], None)
}

#[derive(Debug)]
enum Tok {
    Ws,
    Comment,
    Str(String),
    /// `url(…)` unquoted (`None`: a bad one).
    Url(Option<String>),
    Func(String),
    At(String),
    Ident(String),
    Open(char),
    Close(char),
    Semi,
    Other,
}

struct T {
    tok: Tok,
    raw: String,
}

/// CSS's input preprocessing: newlines one character, no NUL.
fn preprocess(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push('\n');
            }
            '\x0c' => out.push('\n'),
            '\0' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

fn name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c as u32 >= 0x80
}

fn name_char(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || c == '-'
}

struct Lex<'a> {
    c: &'a [char],
    i: usize,
}

impl Lex<'_> {
    fn at(&self, k: usize) -> Option<char> {
        self.c.get(self.i + k).copied()
    }

    fn escape_at(&self, k: usize) -> bool {
        self.at(k) == Some('\\') && self.at(k + 1).is_some_and(|c| c != '\n')
    }

    fn ident_at(&self, k: usize) -> bool {
        match self.at(k) {
            Some('-') => self.at(k + 1).is_some_and(|c| name_start(c) || c == '-') || self.escape_at(k + 1),
            Some('\\') => self.escape_at(k),
            Some(c) => name_start(c),
            None => false,
        }
    }

    /// After a `\`: the character it stands for.
    fn escape(&mut self) -> char {
        let Some(c) = self.at(0) else { return '\u{fffd}' };
        if !c.is_ascii_hexdigit() {
            self.i += 1;
            return c;
        }
        let mut n = 0u32;
        let mut len = 0;
        while len < 6 && self.at(0).is_some_and(|c| c.is_ascii_hexdigit()) {
            n = n * 16 + self.at(0).and_then(|c| c.to_digit(16)).unwrap_or(0);
            self.i += 1;
            len += 1;
        }
        if self.at(0).is_some_and(ws) {
            self.i += 1;
        }
        char::from_u32(n).filter(|&c| c != '\0').unwrap_or('\u{fffd}')
    }

    fn name(&mut self) -> String {
        let mut s = String::new();
        loop {
            match self.at(0) {
                Some(c) if name_char(c) => {
                    s.push(c);
                    self.i += 1;
                }
                _ if self.escape_at(0) => {
                    self.i += 1;
                    s.push(self.escape());
                }
                _ => return s,
            }
        }
    }

    fn string(&mut self, quote: char) -> String {
        let mut s = String::new();
        while let Some(c) = self.at(0) {
            match c {
                // A bad string ends at its line (the newline isn't its).
                '\n' => return s,
                '\\' => {
                    self.i += 1;
                    match self.at(0) {
                        None => {}
                        Some('\n') => self.i += 1,
                        Some(_) => s.push(self.escape()),
                    }
                    continue;
                }
                c if c == quote => {
                    self.i += 1;
                    return s;
                }
                c => s.push(c),
            }
            self.i += 1;
        }
        s
    }

    /// After `url(` and its whitespace, unquoted: its value, or `None` for a bad one (what's left
    /// of it, to its `)`, consumed).
    fn url(&mut self) -> Option<String> {
        let mut s = String::new();
        loop {
            match self.at(0) {
                None => return Some(s),
                Some(')') => {
                    self.i += 1;
                    return Some(s);
                }
                Some(c) if ws(c) => {
                    while self.at(0).is_some_and(ws) {
                        self.i += 1;
                    }
                    if matches!(self.at(0), None | Some(')')) {
                        continue;
                    }
                    break;
                }
                Some('"' | '\'' | '(') => break,
                Some(c) if (c as u32) < 0x20 || c as u32 == 0x7f => break,
                Some('\\') if self.escape_at(0) => {
                    self.i += 1;
                    s.push(self.escape());
                    continue;
                }
                Some('\\') => break,
                Some(c) => s.push(c),
            }
            self.i += 1;
        }
        // A bad url: the rest of it, to its `)`.
        while let Some(c) = self.at(0) {
            if self.escape_at(0) {
                self.i += 1;
                self.escape();
                continue;
            }
            self.i += 1;
            if c == ')' {
                break;
            }
        }
        None
    }

    fn number(&mut self) {
        if matches!(self.at(0), Some('+' | '-')) {
            self.i += 1;
        }
        while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.at(0) == Some('.') && self.at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
            while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.at(0), Some('e' | 'E')) {
            let k = if matches!(self.at(1), Some('+' | '-')) { 2 } else { 1 };
            if self.at(k).is_some_and(|c| c.is_ascii_digit()) {
                self.i += k;
                while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
        }
        if self.ident_at(0) {
            self.name();
        } else if self.at(0) == Some('%') {
            self.i += 1;
        }
    }

    fn number_at(&self) -> bool {
        let digit = |k| self.at(k).is_some_and(|c: char| c.is_ascii_digit());
        match self.at(0) {
            Some('+' | '-') => digit(1) || (self.at(1) == Some('.') && digit(2)),
            Some('.') => digit(1),
            _ => digit(0),
        }
    }

    fn next(&mut self) -> Option<Tok> {
        let c = self.at(0)?;
        if c == '/' && self.at(1) == Some('*') {
            self.i += 2;
            while self.i < self.c.len() && !(self.at(0) == Some('*') && self.at(1) == Some('/')) {
                self.i += 1;
            }
            self.i = (self.i + 2).min(self.c.len());
            return Some(Tok::Comment);
        }
        if ws(c) {
            while self.at(0).is_some_and(ws) {
                self.i += 1;
            }
            return Some(Tok::Ws);
        }
        if c == '"' || c == '\'' {
            self.i += 1;
            return Some(Tok::Str(self.string(c)));
        }
        if c == '<' && self.at(1) == Some('!') && self.at(2) == Some('-') && self.at(3) == Some('-') {
            // `<!--` is one token: never `<`, `!` and a name starting `--` (`<!--url(…)`).
            self.i += 4;
            return Some(Tok::Other);
        }
        if self.number_at() {
            self.number();
            return Some(Tok::Other);
        }
        if c == '-' && self.at(1) == Some('-') && self.at(2) == Some('>') {
            self.i += 3;
            return Some(Tok::Other);
        }
        if self.ident_at(0) {
            let name = self.name();
            if self.at(0) != Some('(') {
                return Some(Tok::Ident(name));
            }
            self.i += 1;
            if !name.eq_ignore_ascii_case("url") {
                return Some(Tok::Func(name));
            }
            let mut k = 0;
            while self.at(k).is_some_and(ws) {
                k += 1;
            }
            if matches!(self.at(k), Some('"' | '\'')) {
                return Some(Tok::Func(name));
            }
            self.i += k;
            return Some(Tok::Url(self.url()));
        }
        self.i += 1;
        Some(match c {
            '@' if self.ident_at(0) => Tok::At(self.name()),
            '#' if self.at(0).is_some_and(name_char) || self.escape_at(0) => {
                self.name();
                Tok::Other
            }
            '{' | '(' | '[' => Tok::Open(c),
            '}' | ')' | ']' => Tok::Close(c),
            ';' => Tok::Semi,
            _ => Tok::Other,
        })
    }
}

fn lex(c: &[char]) -> Vec<T> {
    let mut l = Lex { c, i: 0 };
    let mut out = Vec::new();
    loop {
        let from = l.i;
        let Some(tok) = l.next() else { return out };
        // A comment is written back empty: never nothing, which would join what it parted.
        let raw = if matches!(tok, Tok::Comment) { "/**/".to_string() } else { c[from..l.i].iter().collect() };
        out.push(T { tok, raw });
    }
}

fn closer(open: char) -> char {
    match open {
        '{' => '}',
        '(' => ')',
        _ => ']',
    }
}

/// From `j` (just inside a block or function that `close` ends), the index after its end.
fn skip_block(toks: &[T], mut j: usize, close: char) -> usize {
    let mut stack = vec![close];
    while j < toks.len() {
        match &toks[j].tok {
            Tok::Open(c) => stack.push(closer(*c)),
            Tok::Func(_) => stack.push(')'),
            Tok::Close(c) if stack.last() == Some(c) => {
                stack.pop();
                if stack.is_empty() {
                    return j + 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
    j
}

/// From `j` (after an at-keyword), the index after its rule: its `;` or its block, or the `}`
/// of the block it's in (not taken).
fn skip_at_rule(toks: &[T], mut j: usize) -> usize {
    while j < toks.len() {
        match &toks[j].tok {
            Tok::Semi => return j + 1,
            Tok::Open(c) => {
                j = skip_block(toks, j + 1, closer(*c));
                if *c == '{' {
                    return j;
                }
                continue;
            }
            Tok::Func(_) => {
                j = skip_block(toks, j + 1, ')');
                continue;
            }
            Tok::Close('}') => return j,
            _ => {}
        }
        j += 1;
    }
    j
}

/// A font's URL on one of `hosts` (`http:` or `https:`), or another site's `https:` one, made
/// whole as a browser makes it (what's kept, and what roll lists and asks that host for), never
/// with credentials or at roll's own `/__roll/` paths.
fn kept_font(value: &str, hosts: &[String]) -> Option<String> {
    let v = value.trim_matches(ws);
    if v.len() > URL_MAX || v.chars().any(|c| c.is_control()) {
        return None;
    }
    let u = url::Url::parse(v).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none() && u.host_str().is_some())?;
    let origin = u.origin().ascii_serialization();
    ((hosts.contains(&origin) || u.scheme() == "https") && super::picture_path_ok(&u[url::Position::BeforePath..])).then(|| u.to_string())
}

/// Whether `value` is a URL a replay may load: in a `@font-face`, a `data:` font only (one by
/// URL is [`kept_font`]'s); elsewhere an `https:` URL, a `data:` image, or a
/// place in the document (SVG's `url(#id)`).
fn url_ok(value: &str, font: bool, images: bool) -> bool {
    let v = value.trim_matches(ws);
    if v.is_empty() || v.chars().any(|c| c.is_control()) {
        return false;
    }
    let head: String = v.chars().take(32).collect::<String>().to_ascii_lowercase();
    let data = |kind: &str, types: &[&str]| {
        v.len() <= DATA_MAX
            && types.iter().any(|t| {
                let p = format!("data:{kind}/{t}");
                head.starts_with(&p) && matches!(head[p.len()..].chars().next(), Some(';' | ','))
            })
    };
    if font {
        return data("font", FONTS);
    }
    if let Some(id) = v.strip_prefix('#') {
        return !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || "-_.:".contains(c));
    }
    if !images {
        return false;
    }
    if head.starts_with("https://") {
        return v.len() <= URL_MAX && v[8..].chars().next().is_some_and(|c| c != '/' && c != '\\');
    }
    data("image", IMAGES)
}

/// A URL as it's written back: quoted, or `none` when it's not one to keep (the declaration it's
/// in then means nothing, or nothing loads). A font [`kept_font`] keeps is written whole; each kept
/// URL that isn't `data:` or `#…` goes in `found` (with whether it's a font's).
fn url(value: Option<&str>, font: bool, images: bool, hosts: &[String], found: &mut Option<&mut Vec<(bool, String)>>) -> String {
    let own = value.filter(|_| font).and_then(|v| kept_font(v, hosts));
    let value = own.as_deref().or(value);
    match value.filter(|v| own.is_some() || url_ok(v, font, images)) {
        Some(v) => {
            let t = v.trim_matches(ws);
            if let Some(found) = found.as_deref_mut().filter(|_| !t.starts_with('#') && !t.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("data:"))) {
                found.push((font, t.to_string()));
            }
            let mut s = String::from("url(\"");
            for c in v.trim_matches(ws).chars() {
                match c {
                    '"' => s.push_str("\\22 "),
                    '\\' => s.push_str("\\5c "),
                    c => s.push(c),
                }
            }
            s.push_str("\")");
            s
        }
        None => NONE.to_string(),
    }
}

enum Frame {
    /// A `{}` block, and whether it's a `@font-face`'s.
    Block(bool),
    /// A function whose strings are URLs however deep (`image-set("a.png" 1x)`).
    Images,
    /// `image-set()`'s `type("image/png")`: its string is a type.
    Type,
    Other(char),
}

/// Functions a browser replaces with other tokens (a string, perhaps): in an `image-set()`, a URL
/// nobody read.
const SUBSTITUTIONS: &[&str] = &["var", "env", "attr", "if", "inherit"];

/// `images`: an image's URL may stay (never in a masked region's own `style=`). `hosts`: where
/// a font may be kept from by any URL ([`kept_font`]); `found`: what's kept, by [`urls`].
fn clean(text: &str, images: bool, hosts: &[String], mut found: Option<&mut Vec<(bool, String)>>) -> String {
    let chars = preprocess(text);
    let toks = lex(&chars);
    let mut out = String::with_capacity(text.len());
    let mut stack: Vec<Frame> = Vec::new();
    // An `@font-face` was read at this depth: the next `{}` at this depth is its block.
    let mut face: Option<usize> = None;
    let mut i = 0;
    while i < toks.len() {
        let font = stack.iter().rev().find_map(|f| if let Frame::Block(face) = f { Some(*face) } else { None }).unwrap_or(false);
        // In an `image-set()` (not in its `type()`), however deep: strings are URLs.
        let in_images = stack.iter().rev().find_map(|f| match f {
            Frame::Images => Some(true),
            Frame::Type | Frame::Block(_) => Some(false),
            _ => None,
        });
        let in_images = in_images.unwrap_or(false);
        let t = &toks[i];
        match &t.tok {
            Tok::At(name) => {
                let name = name.to_ascii_lowercase();
                if name == "import" {
                    i = skip_at_rule(&toks, i + 1);
                    out.push(' ');
                    continue;
                }
                if name == "font-face" {
                    face = Some(stack.len());
                } else if face == Some(stack.len()) {
                    face = None;
                }
                out.push_str(&t.raw);
            }
            Tok::Func(name) => {
                let name = name.to_ascii_lowercase();
                match name.as_str() {
                    "expression" => {
                        i = skip_block(&toks, i + 1, ')');
                        out.push_str(NONE);
                        continue;
                    }
                    "url" | "src" => {
                        let end = skip_block(&toks, i + 1, ')');
                        let value = toks[i + 1..end].iter().find_map(|t| if let Tok::Str(s) = &t.tok { Some(s.as_str()) } else { None });
                        out.push_str(&url(value, font, images, hosts, &mut found));
                        i = end;
                        continue;
                    }
                    n if in_images && SUBSTITUTIONS.contains(&n) => {
                        i = skip_block(&toks, i + 1, ')');
                        out.push_str(NONE);
                        continue;
                    }
                    "image-set" | "-webkit-image-set" | "image" => stack.push(Frame::Images),
                    "type" => stack.push(Frame::Type),
                    _ => stack.push(Frame::Other(')')),
                }
                out.push_str(&t.raw);
            }
            Tok::Url(value) => out.push_str(&url(value.as_deref(), font, images, hosts, &mut found)),
            Tok::Str(value) if in_images => out.push_str(&url(Some(value), font, images, hosts, &mut found)),
            Tok::Ident(name) if VECTORS.iter().any(|v| name.eq_ignore_ascii_case(v)) => out.push_str("-roll-dropped"),
            Tok::Open(c) => {
                let frame = if *c == '{' { Frame::Block(face.take_if(|d| *d == stack.len()).is_some()) } else { Frame::Other(closer(*c)) };
                stack.push(frame);
                out.push(*c);
            }
            Tok::Close(c) => {
                let top = match stack.last() {
                    Some(Frame::Block(_)) => '}',
                    Some(Frame::Images | Frame::Type) => ')',
                    Some(Frame::Other(c)) => *c,
                    None => '\0',
                };
                if top == *c {
                    stack.pop();
                    face = face.filter(|d| *d <= stack.len());
                }
                out.push(*c);
            }
            Tok::Semi => {
                face = face.filter(|d| *d != stack.len());
                out.push(';');
            }
            _ => out.push_str(&t.raw),
        }
        i += 1;
    }
    out
}


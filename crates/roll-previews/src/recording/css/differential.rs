//! The cleaner read back by another tokenizer: `cssparser` (Servo's, in Firefox), which follows
//! CSS Syntax as a browser does. Whatever the cleaner keeps must not be, read that way, an
//! `@import`, a URL a replay may not load, `expression()`, or a property that runs code. A
//! cleaner's typical bug is reading CSS otherwise than a browser (escapes, comments, bad strings and
//! URLs, `<!--`, nesting): this finds that, over hand-written cases and a seeded recombination.

use cssparser::{ParseError, Parser, Token};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Import,
    Url,
    Expression,
    Property,
}

/// What a string directly in a function means.
#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Plain,
    /// `url("…")`, `src("…")`: the string is the URL.
    Url,
    /// `image-set("…" 1x)`: its strings are URLs, however deep, except a `type("image/png")`'s.
    Images,
}

/// Functions whose result is other tokens (a string, perhaps) a browser puts in their place.
const SUBSTITUTIONS: &[&str] = &["var", "env", "attr", "if", "inherit"];

/// The preview's own host the cleaner keeps fonts from by any URL: what's kept of a font must be
/// on it, or another site's by `https:` (roll fetches those itself when it keeps a recording).
const OWN: &str = "https://own.example";

/// A URL as a browser's URL parser has it: C0 controls and spaces trimmed, tabs and newlines gone.
fn allowed(value: &str, font: bool) -> bool {
    let v: String = value.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let v = v.to_ascii_lowercase();
    if font {
        return v.starts_with("data:font/") || v.starts_with(&format!("{OWN}/")) || v.starts_with("https:");
    }
    v.starts_with("https:") || v.starts_with("data:image/") || (v.starts_with('#') && v.len() > 1)
}

fn walk(p: &mut Parser<'_>, font: bool, ctx: Ctx, found: &mut Vec<(Kind, String)>) {
    // An `@font-face` read at this level: the next `{}` here is its body.
    let mut face = false;
    // The last ident, while only whitespace and comments follow it: before a `:`, a property.
    let mut name: Option<String> = None;
    while let Ok(tok) = p.next_including_whitespace_and_comments() {
        let tok = tok.clone();
        let mut keep_name = false;
        let mut nested: Option<(bool, Ctx)> = None;
        match &tok {
            Token::WhiteSpace(_) | Token::Comment(_) => keep_name = true,
            Token::AtKeyword(n) => {
                if n.eq_ignore_ascii_case("import") {
                    found.push((Kind::Import, format!("@{n}")));
                }
                face = n.eq_ignore_ascii_case("font-face");
            }
            Token::Semicolon => face = false,
            Token::Ident(n) => {
                name = Some(n.to_ascii_lowercase());
                keep_name = true;
            }
            Token::Colon => {
                if let Some(n) = name.as_deref().filter(|n| ["behavior", "-ms-behavior", "-moz-binding"].contains(n)) {
                    found.push((Kind::Property, n.to_string()));
                }
            }
            Token::UnquotedUrl(v) if !allowed(v, font) => found.push((Kind::Url, format!("url({v}) font={font}"))),
            Token::QuotedString(v) if ctx != Ctx::Plain && !allowed(v, font) => found.push((Kind::Url, format!("{v:?} font={font}"))),
            Token::Function(f) => {
                let f = f.to_ascii_lowercase();
                if f == "expression" {
                    found.push((Kind::Expression, f.clone()));
                }
                if ctx == Ctx::Images && SUBSTITUTIONS.contains(&f.as_str()) {
                    found.push((Kind::Url, format!("{f}() in image-set")));
                }
                let inner = match f.as_str() {
                    "url" | "src" => Ctx::Url,
                    "image-set" | "-webkit-image-set" => Ctx::Images,
                    "type" => Ctx::Plain,
                    _ if ctx == Ctx::Images => Ctx::Images,
                    _ => Ctx::Plain,
                };
                nested = Some((font, inner));
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock => nested = Some((font, ctx)),
            Token::CurlyBracketBlock => nested = Some((std::mem::take(&mut face), Ctx::Plain)),
            _ => {}
        }
        if !keep_name {
            name = None;
        }
        if let Some((font, ctx)) = nested {
            let _ = p.parse_nested_block(|p| {
                walk(p, font, ctx, found);
                Ok::<(), ParseError<()>>(())
            });
        }
    }
}

fn violations(css: &str) -> Vec<(Kind, String)> {
    let mut p = Parser::new(css);
    let mut found = Vec::new();
    walk(&mut p, false, Ctx::Plain, &mut found);
    found
}

/// The example test's inputs (`recording.rs`), and cases written for how a cleaner misreads CSS.
const HAND: &[&str] = &[
    // recording.rs's.
    r#"@import url("https://evil.example/a.css"); @\69mport "/b.css"; @IM/**/PORT "/c.css";"#,
    r#"@font-face{font-family:Own;src:url("data:font/woff2;base64,d09GMgABAAAAAA") format("woff2")}"#,
    r#"@font-face{font-family:Far;src:url(https://fonts.evil.example/far.woff2) format("woff2"),local(Far)}"#,
    r#"@font-face{font-family:Odd;src:url(data:application/x-evil;base64,AAAA)}"#,
    r#".hero{background:url("https://cdn.example/hero.png") no-repeat}.dot{background:url(data:image/png;base64,iVBORw0KGgo=)}"#,
    r#".bad{background:u\72l(javascript:alert(1));width:EXPRESSION(alert(1));-moz-BINDING:url(https://cdn.example/x.xml#x);cursor:url(http://evil.example/c.cur),auto}"#,
    r#"svg{fill:url(#grad)}"#,
    "background:url(javascript:alert(1));color:red",
    "@import url(https://evil.example/later.css); p{color:blue}",
    // Escaped at-keywords and function names.
    r"@\49 MPORT 'x.css';@i\mport 'x.css';@\000069mport 'x.css';@\69\6d port 'x.css';@imp\6F rt'x.css'",
    r"a{b:\65xpression(1);c:e\78pression(1);d:E\58PRESSION(1);e:\75 rl(http://evil.example/a.png);f:U\52L(javascript:x)}",
    r"a{be\68avior:url(#x);\-moz-binding:url(#x);-moz-b\69nding:url(#x);BEHAVIOR /**/ :url(#x);-ms-behavior:url(#x)}",
    r"@font-f\61ce{src:url(https://evil.example/f.woff2)}@FONT-FACE{src:url(https://evil.example/f.woff2)}@font\-face{src:url(https://evil.example/f.woff2)}",
    // Comments inside tokens.
    "@imp/**/ort 'x.css';a{background:ur/**/l(javascript:x);width:expr/**/ession(1);be/**/havior:url(#x)}",
    "a{background:url(/**/javascript:x)}a{background:url(/**/'javascript:x')}a{background:url(/*)*/javascript:x)}",
    "/* @import 'x.css'; */a{color:red}/* unterminated @import 'y.css';",
    // Unterminated strings and URLs, bad strings and bad URLs.
    "a{background:image-set(\"http://evil.example/x.png",
    "a{background:url(\"javascript:x\n);color:red}a{background:url(http://evil.example/x.png",
    "a{background:url(a b)c url(javascript:x)}a{background:url(a\"b)url(http://evil.example/x.png)}",
    "a{background:url(a\\)http://evil.example/x.png)}a{background:url(a(b)url(javascript:x))}",
    "a{background:url(\"x\" url(javascript:y))}a{background:url( 'javascript:x' )}",
    // `\` line continuations.
    "a{background:url(\"java\\\nscript:x\")}a{background:url(\"https:\\\n//ok.example/a.png\")}",
    "a{background:url(java\\\nscript:x)}@imp\\\nort 'x.css';a{background:image-set('http:\\\n//evil.example/a.png' 1x)}",
    // Nested `@media`, `@supports`, `@layer`, `@container`, and CSS nesting.
    "@media screen{@supports (display:grid){@layer a{@container (min-width:1px){.a{background:url(http://evil.example/x.png)}@import 'x.css';}}}}",
    "@media (x:url(javascript:y)){a{b:c}}@supports (background:url(http://evil.example/a.png)){a{b:c}}",
    ".a{&:hover{behavior:url(x.htc)} .b &{background:url(javascript:x)} & .c{@media screen{width:expression(1)}}}",
    ".a{color:red;@font-face{src:url(https://evil.example/f.woff2)}&{@import 'x.css';}}",
    // `image-set()` with strings.
    r#"a{background:image-set("http://evil.example/a.png" 1x,"https://ok.example/b.png" 2x)}"#,
    r#"a{background:-webkit-image-set('javascript:x' 1x);b:IMAGE-SET("data:text/html,x" 1x)}"#,
    r#"a{background:image-set("data:image/png;base64,AA" type("image/png") 1x,url(http://evil.example/a.png) 2x)}"#,
    r#"a{background:image-set(("http://evil.example/a.png") 1x)}a{background:image-set(image-set("javascript:x" 1x) 1x)}"#,
    r#"a{--u:"http://evil.example/a.png";background:image-set(var(--u) 1x)}"#,
    r#"a{background:image-set(if(style(--x:1):"http://evil.example/a.png";else:"https://ok.example/a.png") 1x)}"#,
    r#"a{background:image-set(attr(data-u) 1x);b:image-set(env(x) 1x)}"#,
    // `@font-face` with `src: local(), url()`.
    "@font-face{font-family:A;src:local(Foo),url(https://fonts.evil.example/f.woff2) format('woff2')}",
    "@font-face{src:local(\"x\"),url(\"data:font/woff2;base64,AA\") format(\"woff2\"),url(data:image/png;base64,AA),url(#x)}",
    "@font-face{src:src(\"https://evil.example/f.woff2\");src:url(  data:font/woff;base64,AA  )}",
    "@font-face/**/{src:url(https://evil.example/f.woff)}@font-face ({}) {src:url(https://evil.example/f.woff2)}",
    "@font-face (;) {src:url(https://evil.example/f.woff2)}@font-face [;] {src:url(https://evil.example/f.woff2)}",
    "@font-face{src:url(data:font/woff2;base64,AA);a{b:c}}@media x{@font-face{src:url(https://evil.example/f.woff2)}}",
    // A font on the preview's own host, and what only looks like one.
    "@font-face{src:url(https://own.example/f.woff2) format('woff2')}@font-face{src:url(\"https://own.example:443/a/../f.woff2\")}",
    "@font-face{src:url(https://own.example.evil.example/f.woff2)}@font-face{src:url(https://own.example@evil.example/f.woff2)}",
    "@font-face{src:url(https:\\\\own.example\\f.woff2)}@font-face{src:url(HTTPS://OWN.EXAMPLE/f.woff2)}@font-face{src:url(//own.example/f.woff2)}",
    "@font-face{src:url(\"https://own.example/__roll/x\")}@font-face{src:url(http://own.example/f.woff2)}a{background:url(https://own.example/f.woff2)}",
    // `<!--` and `-->`, and what a browser does to `\0`, `\r` and `\f`.
    "<!--url(http://evil.example/x.png)--><!--@import 'x.css';-->",
    "a{background:<!--url(javascript:x)}a{b:--><!--expression(1)}",
    "@imp\0ort 'x.css';@\r\nimport 'x.css';a{background:url(\"java\rscript:x\")}a{b:url(java\x0cscript:x)}",
    // Numbers, hashes and delimiters next to names.
    "a{b:1url(javascript:x);c:1e3url(javascript:x);d:#\\75rl(javascript:x);e:-url(javascript:x);f:--url(javascript:x)}",
    "a{b:@url(javascript:x);c:\\\nurl(javascript:x);d:+url(javascript:x);e:.5url(javascript:x)}",
    "a{b:url(  https://ok.example/a.png  );c:url( #x );d:url(HTTPS://ok.example/a.png);e:url(\"\")}",
];

/// Pieces the generator joins: the start of each thing the cleaner drops, ways to spell it, and
/// what breaks a token or a block.
const PIECES: &[&str] = &[
    "@import", "@\\69mport", "@IM\\50 ORT", "@i\\mport", "@imp", "ort", "url(", "u\\72l(", "URL(", "\\75 rl(", "src(",
    "image-set(", "-webkit-image-set(", "expression(", "e\\78pression(", "behavior", "be\\68avior", "-moz-binding",
    "\\-moz-binding", "@font-face", "@font-f\\61ce", "@media screen", "@supports (a:b)", "@layer x", "@container (width>1px)",
    "&", ".a", "{", "}", "(", ")", "[", "]", ";", ":", ",", " ", "\n", "\t", "\r", "\x0c", "\0", "\"", "'", "\\", "\\\n",
    "/*", "*/", "/**/", "<!--", "-->", "--", "-", "#", "#x", "1", "1e", ".5", "+", "@", "x", "a", "e", "u", "rl(",
    "javascript:alert(1)", "http://evil.example/x.png", "//evil.example/x", "https://ok.example/a.png",
    "data:image/png;base64,AA", "data:font/woff2;base64,AA", "data:text/html,x", "#grad", "\"https://ok.example/a.png\"",
    "'http://evil.example/x.png'", "\"data:font/woff2;base64,AA\"", "src:", "background:", "local(x)",
    "format(\"woff2\")", "var(--u)", "--u:", "type(\"image/png\")", "1x", "if(style(--x:1):", "attr(x)", "env(x)",
];

/// A small deterministic generator (xorshift64*): no `proptest` in the workspace.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn generated(seed: u64, cases: usize) -> Vec<String> {
    let mut rng = Rng(seed);
    (0..cases)
        .map(|_| {
            let mut s = String::new();
            for _ in 0..1 + rng.below(16) {
                // One piece in eight a slice of a hand-written case, so generated text keeps real context.
                if rng.below(8) == 0 {
                    let hand = HAND[rng.below(HAND.len())];
                    let chars: Vec<char> = hand.chars().collect();
                    let from = rng.below(chars.len());
                    let to = from + rng.below(chars.len() - from + 1);
                    s.extend(&chars[from..to]);
                } else {
                    s.push_str(PIECES[rng.below(PIECES.len())]);
                }
            }
            s
        })
        .collect()
}

/// A browser, reading what the cleaner keeps, finds nothing it should have left out: in the
/// hand-written cases and in 20,000 generated ones.
#[test]
fn cleaned_css_read_by_a_browsers_tokenizer_imports_loads_and_runs_nothing() {
    // The checker sees each kind in what the page sent, or it proves nothing about what's kept.
    let raw: Vec<Kind> = HAND.iter().flat_map(|c| violations(c)).map(|(k, _)| k).collect();
    for kind in [Kind::Import, Kind::Url, Kind::Expression, Kind::Property] {
        assert!(raw.contains(&kind), "the checker never finds {kind:?} in the corpus");
    }
    let mut cases: Vec<String> = HAND.iter().map(|s| s.to_string()).collect();
    cases.push(HAND.concat());
    cases.extend(generated(0x05ee_dc55, 20_000));
    let mut failures = Vec::new();
    for case in &cases {
        let out = super::sheet(case, &[OWN.to_string()]);
        let found = violations(&out);
        if !found.is_empty() {
            failures.push(format!("in:  {case:?}\nout: {out:?}\n{found:?}"));
        }
    }
    assert!(failures.is_empty(), "{} of {} cases keep what a browser reads as dropped:\n{}", failures.len(), cases.len(), failures.iter().take(12).cloned().collect::<Vec<_>>().join("\n\n"));
}

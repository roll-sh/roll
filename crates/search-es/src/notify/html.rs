//! An email's HTML body, cleaned before it's sent, as Elasticsearch's sanitizer
//! (`xpack.notification.email.html.sanitization`, on by default) cleans it: a watch renders values
//! from its payload (documents anyone who can write to the index chose) into the HTML, so only
//! formatting, tables, blocks and links survive. Scripts, styles, forms, frames, images (their
//! sources load from elsewhere), event handlers and every attribute but a few are dropped; text is
//! kept, escaped.
//!
//! The input is read by html5ever's tokenizer (the WHATWG rules, so it splits markup as a mail
//! client would) and written out again from scratch: every tag this writes is one of
//! [`ALLOWED`], with attributes from [`attribute`], their values escaped. Nothing recurses.

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use std::cell::RefCell;

/// The tags kept (Elasticsearch's default allow list: `body`, `head`, `_tables`, `_links`,
/// `_blocks` and `_formatting`, less `img`).
const ALLOWED: &[&str] = &[
    "a", "b", "big", "blockquote", "br", "caption", "center", "code", "col", "colgroup", "dd", "del", "div", "dl", "dt", "em", "font", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "ins", "li", "ol",
    "p", "pre", "s", "small", "span", "strike", "strong", "sub", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "tr", "tt", "u", "ul",
];

/// Elements dropped with everything inside them.
const DROPPED: &[&str] = &["script", "style", "title", "textarea", "xmp", "iframe", "noembed", "noframes", "noscript", "object", "embed", "template", "svg", "math", "select", "head"];

/// Void elements: never closed.
const VOID: &[&str] = &["br", "hr", "col"];

/// An attribute kept on `tag`, its value checked: a link's `href` (http, https or mailto),
/// table cells' spans, alignment, and a font's colour.
fn attribute(tag: &str, name: &str, value: &str) -> bool {
    match name {
        "href" => tag == "a" && {
            let v = value.trim_start().to_ascii_lowercase();
            v.starts_with("http://") || v.starts_with("https://") || v.starts_with("mailto:")
        },
        "colspan" | "rowspan" => matches!(tag, "td" | "th") && !value.is_empty() && value.len() <= 3 && value.bytes().all(|b| b.is_ascii_digit()),
        "align" | "valign" => matches!(value.to_ascii_lowercase().as_str(), "left" | "right" | "center" | "justify" | "top" | "middle" | "bottom"),
        "color" => tag == "font" && !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#'),
        _ => false,
    }
}

fn escape(out: &mut String, s: &str, attr: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\'' if attr => out.push_str("&#39;"),
            '\0' => {}
            c => out.push(c),
        }
    }
}

#[derive(Default)]
struct State {
    out: String,
    /// The element whose content is being dropped, and how deep it nests in itself.
    dropping: Option<(String, usize)>,
}

struct Sink(RefCell<State>);

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let mut st = self.0.borrow_mut();
        match token {
            Token::TagToken(tag) => {
                let name = tag.name.to_string().to_ascii_lowercase();
                if let Some((dropped, depth)) = st.dropping.as_mut() {
                    if *dropped == name {
                        match tag.kind {
                            TagKind::StartTag if !tag.self_closing => *depth += 1,
                            TagKind::EndTag if *depth == 0 => st.dropping = None,
                            TagKind::EndTag => *depth -= 1,
                            TagKind::StartTag => {}
                        }
                    }
                    return TokenSinkResult::Continue;
                }
                if DROPPED.contains(&name.as_str()) {
                    if tag.kind == TagKind::StartTag && !tag.self_closing {
                        st.dropping = Some((name.clone(), 0));
                        // Their contents are text to the tokenizer, as a browser reads them.
                        return match name.as_str() {
                            "script" => TokenSinkResult::RawData(RawKind::ScriptData),
                            "title" | "textarea" => TokenSinkResult::RawData(RawKind::Rcdata),
                            "style" | "xmp" | "iframe" | "noembed" | "noframes" => TokenSinkResult::RawData(RawKind::Rawtext),
                            _ => TokenSinkResult::Continue,
                        };
                    }
                    return TokenSinkResult::Continue;
                }
                if !ALLOWED.contains(&name.as_str()) {
                    return TokenSinkResult::Continue;
                }
                match tag.kind {
                    TagKind::StartTag => {
                        let mut s = format!("<{name}");
                        for a in &tag.attrs {
                            let an = a.name.local.to_string().to_ascii_lowercase();
                            if attribute(&name, &an, &a.value) {
                                s.push(' ');
                                s.push_str(&an);
                                s.push_str("=\"");
                                escape(&mut s, &a.value, true);
                                s.push('"');
                            }
                        }
                        s.push('>');
                        st.out.push_str(&s);
                    }
                    TagKind::EndTag if !VOID.contains(&name.as_str()) => {
                        st.out.push_str(&format!("</{name}>"));
                    }
                    TagKind::EndTag => {}
                }
            }
            Token::CharacterTokens(t) if st.dropping.is_none() => {
                let mut s = String::new();
                escape(&mut s, &t, false);
                st.out.push_str(&s);
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// `html` with only [`ALLOWED`] markup left.
pub fn sanitize(html: &str) -> String {
    let input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(html));
    let tok = Tokenizer::new(Sink(RefCell::new(State::default())), Default::default());
    let _ = tok.feed(&input);
    tok.end();
    std::mem::take(&mut tok.sink.0.borrow_mut().out)
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn keeps_formatting_and_drops_everything_active() {
        assert_eq!(sanitize("<b>3</b> errors<br>"), "<b>3</b> errors<br>");
        assert_eq!(sanitize(r#"<p onclick="x()">a</p><script>alert(1)</script><style>p{}</style>b"#), "<p>a</p>b");
        assert_eq!(sanitize(r#"<a href="javascript:alert(1)">x</a><a href="https://e.example/?a=1&b=2">y</a>"#), r#"<a>x</a><a href="https://e.example/?a=1&amp;b=2">y</a>"#);
        assert_eq!(sanitize(r#"<img src="https://t.example/p.gif"><iframe src="x"><b>in</b></iframe>&lt;i&gt;"#), "&lt;i&gt;");
        assert_eq!(sanitize("<script><script></script>after"), "after");
        assert_eq!(sanitize(r#"<td colspan="2" style="x">c</td>"#), r#"<td colspan="2">c</td>"#);
    }
}

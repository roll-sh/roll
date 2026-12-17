//! The page a change is about (docs/previews.md, "The page a change is about"): a path on the
//! preview's first service, said by someone who can push (`@roll preview open /checkout`) or by a
//! `Preview: /checkout` line in the change's description. Where the pull request comment's link,
//! `roll preview open` and the dashboard's Open land, and the page a screenshot run takes first.
//!
//! The path is host text: it's checked here, once, before it's kept, and it only ever follows the
//! preview's own address, so no link roll hands out leaves the preview.

/// The longest page (a `checks.pages` path's).
pub const MAX: usize = 200;

/// The most of a description's line that's read: a longer word is refused, never kept.
const LINE_MAX: usize = 256;

/// What's wrong with a page that isn't one, as the answer to whoever asked says it.
pub const RULES: &str =
    "a preview's page is a path on the preview's own address: it starts with one `/`, has no `//`, holds only letters, digits and `-._~%?=&+/` (percent-encode anything else) and is at most 200 characters";

/// `raw` as a page of the preview: `Ok(None)` for `/` (no page: the preview's own first page),
/// `Err` with why for anything that could lead off the preview's address or break a link it's
/// written into (a scheme, `//`, a backslash, a fragment, markup).
pub fn check(raw: &str) -> Result<Option<String>, String> {
    let ok = raw.starts_with('/') && !raw.contains("//") && raw.len() <= MAX && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%?=&+/".contains(&b));
    if !ok {
        let said: String = raw.chars().filter(|c| c.is_ascii_graphic() && *c != '`').take(60).collect();
        return Err(format!("`{said}` isn't a page of this preview: {RULES}."));
    }
    Ok((raw != "/").then(|| raw.to_string()))
}

/// The page a change's description names: the word after `Preview:` on the first line of its own
/// that has exactly one (`Preview: /checkout`; the key in any case), outside code. Not checked:
/// [`check`] says whether it's a page. `None`: no such line.
pub fn in_description(body: &str) -> Option<String> {
    // Most descriptions have no such line: none is parsed for its code then.
    let key = |line: &str| line.trim().get(..8).is_some_and(|k| k.eq_ignore_ascii_case("preview:"));
    if !body.lines().any(key) {
        return None;
    }
    code_review::commands::without_code(body).lines().find_map(|line| {
        let line = line.trim();
        let rest = line.get(..8).filter(|k| k.eq_ignore_ascii_case("preview:")).map(|_| line[8..].trim())?;
        let mut words = rest.split_whitespace();
        match (words.next(), words.next()) {
            (Some(word), None) => Some(word.chars().take(LINE_MAX).collect()),
            _ => None,
        }
    })
}

/// Whether a screenshot entry (`/pricing`, or `web:/pricing`) is `page` of the first service
/// (`first`: its name).
pub fn is(entry: &str, page: &str, first: Option<&str>) -> bool {
    entry == page || first.is_some_and(|f| entry.strip_prefix(f).and_then(|e| e.strip_prefix(':')) == Some(page))
}

/// `url` (a service's address) at `page`.
pub fn at(url: &str, page: &str) -> String {
    format!("{}{page}", url.trim_end_matches('/'))
}

/// `url` at `page` with the preview's link token, when it has one (`Store::view`'s `share`).
pub fn shared(url: &str, page: &str, token: Option<&str>) -> String {
    let at = at(url, page);
    match token {
        Some(t) => format!("{at}{}roll_access={t}", if page.contains('?') { '&' } else { '?' }),
        None => at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_line_names_one_page() {
        assert_eq!(in_description("Fixes the cart.\n\npreview: /checkout?step=2\n"), Some("/checkout?step=2".into()));
        assert_eq!(in_description("Preview: see the link below"), None, "prose that starts the same way");
        assert_eq!(in_description("```\nPreview: /in-code\n```\nPreview:   /real  "), Some("/real".into()));
        assert_eq!(in_description("The Preview: /inline one isn't a line of its own"), None);
        assert_eq!(shared("https://web.preview.test/", "/a?b=1", Some("tok")), "https://web.preview.test/a?b=1&roll_access=tok");
        assert_eq!(shared("https://web.preview.test", "/a", Some("tok")), "https://web.preview.test/a?roll_access=tok");
    }
}

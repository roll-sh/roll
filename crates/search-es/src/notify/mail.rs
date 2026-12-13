//! An email as it goes on the wire (RFC 5322 and MIME): addresses checked, headers that can't
//! carry another header, non-ASCII text in encoded words, bodies in base64.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// A message to write.
#[derive(Default)]
pub struct Mail {
    /// A mailbox (`addr` or `Name <addr>`).
    pub from: String,
    pub reply_to: Vec<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    /// Envelope only: never written as a header.
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: Option<String>,
    /// HTML, sanitized already ([`super::html::sanitize`]).
    pub html: Option<String>,
    /// `X-Priority` (1 highest to 5 lowest).
    pub priority: Option<u8>,
    /// `Message-ID`'s left part.
    pub id: String,
    /// `(file name, content type, bytes)`.
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

/// A mailbox's address (`addr` or `Name <addr>`), checked: no control character anywhere (a line
/// break would start another header or SMTP command), and an ASCII `local@domain` without spaces
/// or characters that would end it in a header or a command. Only this address ever goes into an
/// envelope (`MAIL FROM`, `RCPT TO`).
pub fn address(mailbox: &str) -> Result<String, String> {
    if mailbox.chars().any(char::is_control) {
        return Err(format!("[{}] isn't an email address", mailbox.chars().filter(|c| !c.is_control()).take(100).collect::<String>()));
    }
    let m = mailbox.trim();
    let addr = match (m.rfind('<'), m.ends_with('>')) {
        (Some(i), true) => &m[i + 1..m.len() - 1],
        _ => m,
    };
    let bad = || format!("[{}] isn't an email address", mailbox.chars().filter(|c| !c.is_control()).take(100).collect::<String>());
    let (local, domain) = addr.rsplit_once('@').ok_or_else(bad)?;
    let local_ok = !local.is_empty() && local.len() <= 64 && local.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b));
    let domain_ok = !domain.is_empty() && domain.len() <= 253 && domain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') && !domain.starts_with(['.', '-']);
    if !local_ok || !domain_ok {
        return Err(bad());
    }
    Ok(addr.to_string())
}

/// A mailbox as a header holds it: the display name quoted or encoded, the address checked.
fn mailbox_header(mailbox: &str) -> Result<String, String> {
    let addr = address(mailbox)?;
    let m = mailbox.trim();
    let name = match m.rfind('<') {
        Some(i) if m.ends_with('>') => m[..i].trim().trim_matches('"').trim(),
        _ => "",
    };
    if name.is_empty() {
        return Ok(addr);
    }
    let name = if name.is_ascii() && !name.chars().any(|c| c.is_control()) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        encoded_word(&name.replace(|c: char| c.is_control(), " "))
    };
    Ok(format!("{name} <{addr}>"))
}

/// Text in RFC 2047 encoded words, folded.
fn encoded_word(s: &str) -> String {
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in s.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
            chunk.clear();
        }
        chunk.push(c);
    }
    if !chunk.is_empty() || words.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
    }
    words.join("\r\n ")
}

/// Unstructured header text: line breaks and controls become spaces (no header can be added
/// through it); non-ASCII is encoded.
fn unstructured(s: &str) -> String {
    let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if clean.is_ascii() && clean.len() <= 900 { clean } else { encoded_word(&clean) }
}

fn base64_lines(b: &[u8]) -> String {
    let e = STANDARD.encode(b);
    let mut out = String::with_capacity(e.len() + e.len() / 76 * 2 + 2);
    for chunk in e.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

fn part(content_type: &str, body: &[u8], extra: &str) -> String {
    format!("Content-Type: {content_type}\r\nContent-Transfer-Encoding: base64\r\n{extra}\r\n{}", base64_lines(body))
}

fn boundary() -> String {
    format!("----=_roll_{:032x}", u128::from_be_bytes(roll_crypto::random_array()))
}

fn multipart(kind: &str, parts: &[String]) -> String {
    let b = boundary();
    let mut out = format!("Content-Type: multipart/{kind}; boundary=\"{b}\"\r\n\r\n");
    for p in parts {
        out.push_str(&format!("--{b}\r\n{p}"));
    }
    out.push_str(&format!("--{b}--\r\n"));
    out
}

/// Everything the envelope sends to: `to`, `cc` and `bcc` addresses, checked.
pub fn recipients(m: &Mail) -> Result<Vec<String>, String> {
    m.to.iter().chain(&m.cc).chain(&m.bcc).map(|r| address(r)).collect()
}

/// The message as sent.
pub fn render(m: &Mail) -> Result<String, String> {
    let mut h = String::new();
    h.push_str(&format!("Date: {}\r\n", chrono::Utc::now().to_rfc2822()));
    h.push_str(&format!("From: {}\r\n", mailbox_header(&m.from)?));
    for (name, list) in [("Reply-To", &m.reply_to), ("To", &m.to), ("Cc", &m.cc)] {
        if !list.is_empty() {
            let v: Vec<String> = list.iter().map(|x| mailbox_header(x)).collect::<Result<_, _>>()?;
            h.push_str(&format!("{name}: {}\r\n", v.join(",\r\n ")));
        }
    }
    let domain = address(&m.from)?.rsplit_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
    let id: String = m.id.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(200).collect();
    h.push_str(&format!("Message-ID: <{id}@{domain}>\r\n"));
    h.push_str(&format!("Subject: {}\r\n", unstructured(&m.subject)));
    h.push_str("MIME-Version: 1.0\r\n");
    if let Some(p) = m.priority {
        h.push_str(&format!("X-Priority: {p}\r\n"));
    }
    let text = part("text/plain; charset=UTF-8", m.text.as_deref().unwrap_or_default().as_bytes(), "");
    let body = match &m.html {
        Some(html) => multipart("alternative", &[text, part("text/html; charset=UTF-8", html.as_bytes(), "")]),
        None => text,
    };
    let body = if m.attachments.is_empty() {
        body
    } else {
        let mut parts = vec![body];
        for (name, ct, bytes) in &m.attachments {
            let name: String = name.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').take(200).collect();
            let ct: String = ct.chars().filter(|c| c.is_ascii_graphic() && *c != ';').collect();
            parts.push(part(&ct, bytes, &format!("Content-Disposition: attachment; filename=\"{name}\"\r\n")));
        }
        multipart("mixed", &parts)
    };
    Ok(format!("{h}{body}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_headers() {
        assert_eq!(address("Bob <bob@example.com>").unwrap(), "bob@example.com");
        assert_eq!(address(" ops@example.com ").unwrap(), "ops@example.com");
        for bad in ["bob", "a b@example.com", "a@exa mple.com", "a@example.com>\r\nRCPT TO:<x@y.z", "<a@b.c>x", "x\r\nRCPT TO:<v@e.example> <a@b.c>"] {
            assert!(address(bad).is_err(), "{bad}");
        }
        let m = Mail { from: "Wätcher <w@example.com>".into(), to: vec!["a@example.com".into()], bcc: vec!["hidden@example.com".into()], subject: "x\r\nBcc: evil@example.com".into(), text: Some("hi".into()), id: "a_b".into(), ..Default::default() };
        let out = render(&m).unwrap();
        assert!(out.contains("Subject: x  Bcc: evil@example.com\r\n"), "{out}");
        assert!(!out.contains("hidden@example.com"));
        assert!(out.contains("From: =?UTF-8?B?"));
        assert_eq!(recipients(&m).unwrap(), ["a@example.com", "hidden@example.com"]);
    }
}

//! What a Dockerfile makes BuildKit fetch itself, from the build daemon's own network (the
//! host's), never the build container's: an `ADD` of a URL (http, https, git, ssh) and a custom
//! frontend (`# syntax=`), which can fetch any URL. That network reaches the host's loopback,
//! private addresses and the cloud's metadata service, and no environment's egress rules apply
//! to it, so [`check_fetches`] refuses both before a build runs. A `RUN` step's own download
//! (`RUN curl …`) goes out on the build's network, under the environment's rules.
//!
//! Lines are read as BuildKit's Dockerfile parser reads them: parser directives at the top only,
//! continuations with the escape character (trailing blanks allowed) and the comment and blank
//! lines inside them dropped.

/// The Dockerfile's parser directives (`# syntax=`, `# escape=`, `# check=`) as BuildKit reads
/// them: at its top, ended by anything else (an unknown key is a comment). The `syntax` value,
/// the escape character and how many lines they took.
pub(crate) fn directives(text: &str) -> (Option<&str>, char, usize) {
    let (mut syntax, mut escape, mut n) = (None, '\\', 0);
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((k, v)) = key_value(line.trim_start().strip_prefix('#').unwrap_or("\0"), |c| c == ' ' || c == '\t') else { break };
        match k.as_str() {
            "syntax" => syntax = Some(v),
            "escape" => escape = if v == "`" { '`' } else { '\\' },
            "check" => {}
            _ => break,
        }
        n += 1;
    }
    (syntax, escape, n)
}

/// `key=value` after a comment's marker: the key a letter then letters and digits, lowercased.
fn key_value(rest: &str, blank: fn(char) -> bool) -> Option<(String, &str)> {
    let rest = rest.trim_start_matches(blank);
    let end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
    let key = &rest[..end];
    let value = rest[end..].trim_start_matches(blank).strip_prefix('=')?.trim_matches(blank);
    (key.starts_with(|c: char| c.is_ascii_alphabetic()) && !value.is_empty()).then(|| (key.to_ascii_lowercase(), value))
}

/// Its instructions, one line each: lines ending with `escape` (then blanks) joined to the next
/// without it, the comment and blank lines inside a continuation dropped, comments outside one
/// left out (BuildKit's `Parse`).
pub(crate) fn instructions(text: &str, escape: char) -> Vec<String> {
    let (mut out, mut cur) = (Vec::new(), None::<String>);
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('#') || (cur.is_some() && t.is_empty()) {
            continue;
        }
        let end = line.trim_end_matches([' ', '\t']);
        let (part, more) = match end.strip_suffix(escape) {
            Some(p) => (p, true),
            None => (line, false),
        };
        // Joined as they are, with no blank between: `http:/\` then `/x` is `http://x`.
        cur.get_or_insert_with(String::new).push_str(part);
        if !more {
            out.extend(cur.take());
        }
    }
    out.extend(cur);
    out
}

/// Refuses a Dockerfile that has BuildKit fetch something itself ([module docs](self)): an
/// `ADD` (or `ONBUILD ADD`) of a URL or of a variable (which a build argument, so a variable of
/// the environment, can make a URL), and a frontend other than Docker's own. An `ADD` of the
/// tree's files and archives, and a heredoc, stay.
pub fn check_fetches(dockerfile: &str) -> Result<(), String> {
    let text = dockerfile.trim_start_matches('\u{feff}');
    // A JSON document is a frontend's input, never a Dockerfile.
    if text.trim_start().starts_with('{') {
        return Err("the Dockerfile is JSON: a frontend's input, which roll doesn't build".into());
    }
    // Every `syntax=` comment, wherever it is and however it's marked (`#`, `//`): more than
    // BuildKit reads, so none gets past.
    for line in text.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix('#').or_else(|| t.strip_prefix("//")) else { continue };
        if let Some(("syntax", v)) = key_value(rest, char::is_whitespace).as_ref().map(|(k, v)| (k.as_str(), *v)) {
            let image = v.split_whitespace().next().unwrap_or(v);
            if !docker_frontend(image) {
                return Err(format!("# syntax={image}: a custom frontend fetches what it likes from the build server's network; roll builds with Docker's own (docker/dockerfile)"));
            }
        }
    }
    // With either escape character when the file names one: whichever BuildKit takes, every
    // instruction is read.
    let escapes: &[char] = if text.to_ascii_lowercase().contains("escape") { &['\\', '`'] } else { &['\\'] };
    for &escape in escapes {
        for line in instructions(text, escape) {
            let (word, mut rest) = split_word(&line);
            let word = if word.eq_ignore_ascii_case("ONBUILD") {
                let (w, r) = split_word(rest);
                rest = r;
                w
            } else {
                word
            };
            if word.eq_ignore_ascii_case("ADD") {
                check_add(rest)?;
            }
        }
    }
    Ok(())
}

fn split_word(line: &str) -> (&str, &str) {
    let line = line.trim_start();
    line.split_once(char::is_whitespace).unwrap_or((line, ""))
}

/// `docker/dockerfile` or `docker/dockerfile-upstream` on Docker Hub, at any tag or digest.
fn docker_frontend(image: &str) -> bool {
    let name = image.split('@').next().unwrap_or(image);
    let name = match name.rsplit_once(':') {
        Some((n, tag)) if !tag.contains('/') => n,
        _ => name,
    };
    let name = name.to_ascii_lowercase();
    let name = name.strip_prefix("docker.io/").unwrap_or(&name);
    matches!(name, "docker/dockerfile" | "docker/dockerfile-upstream")
}

const RUN_INSTEAD: &str = "download it in a RUN step instead (RUN curl -fsSLo <file> <url>), which runs on the build's own network under the environment's egress rules";

/// One `ADD`'s arguments (after the instruction): its flags, sources and destination.
fn check_add(args: &str) -> Result<(), String> {
    let refuse = |w: &str| format!("ADD {w}: BuildKit fetches an ADD's URL itself, from the build server's network, not the build's; {RUN_INSTEAD}");
    // Quotes and escapes are taken out as BuildKit expands a word: none hides a scheme.
    let bare = |w: &str| w.chars().filter(|c| !matches!(c, '"' | '\'' | '\\' | '`')).collect::<String>();
    if bare(args).contains("://") {
        return Err(refuse(args.trim()));
    }
    // Its sources, as BuildKit splits them: after the flags, the JSON form (one roll can't read
    // is refused) or words between ASCII blanks; the last is where they go.
    let rest = after_flags(args);
    let rest = rest.trim_start();
    let words: Vec<String> = if rest.starts_with('[') {
        serde_json::from_str::<Vec<String>>(rest).map_err(|_| format!("ADD {rest}: an ADD in a JSON form roll can't read"))?
    } else {
        rest.split([' ', '\t', '\x0b', '\x0c', '\r']).filter(|w| !w.is_empty()).map(str::to_string).collect()
    };
    for w in words.iter().take(words.len().saturating_sub(1)) {
        if is_url(&bare(w)) {
            return Err(refuse(w));
        }
        if w.contains('$') {
            return Err(format!("ADD {w}: a source made of a variable can be a URL, which BuildKit fetches from the build server's network; COPY a file of the tree, or {RUN_INSTEAD}"));
        }
    }
    Ok(())
}

/// What follows an instruction's flags (`--chown=…`, quoted or escaped), as BuildKit's
/// `extractBuilderFlags` reads them: a byte at a time, `--` alone ending them.
fn after_flags(line: &str) -> String {
    // Go's `unicode.IsSpace` of a byte.
    let space = |b: u8| matches!(b, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ' | 0x85 | 0xa0);
    let b = line.as_bytes();
    let (mut i, mut word) = (0, Vec::new());
    loop {
        while i < b.len() && space(b[i]) {
            i += 1;
        }
        if i >= b.len() || b[i] != b'-' || b.get(i + 1) != Some(&b'-') {
            return String::from_utf8_lossy(&b[i.min(b.len())..]).into_owned();
        }
        word.clear();
        let mut quote = None;
        while i < b.len() && (quote.is_some() || !space(b[i])) {
            match (quote, b[i]) {
                (None, q @ (b'"' | b'\'')) => quote = Some(q),
                (Some(q), c) if c == q => quote = None,
                (_, b'\\') => {
                    i += 1;
                    word.extend(b.get(i));
                }
                (_, c) => word.push(c),
            }
            i += 1;
        }
        if word == b"--" {
            return String::from_utf8_lossy(&b[i.min(b.len())..]).into_owned();
        }
    }
}

/// A URL BuildKit's `ADD` fetches: anything with a scheme, or git's `user@host:path`.
fn is_url(w: &str) -> bool {
    if w.contains("://") {
        return true;
    }
    w.split_once('@').is_some_and(|(user, rest)| !user.is_empty() && !user.contains('/') && !user.starts_with('-') && rest.split_once(':').is_some_and(|(host, _)| !host.is_empty() && !host.contains('/')))
}

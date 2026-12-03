//! `roll search chat`: answers from a cluster's chat profiles (docs/search/rag.md), with their
//! sources. `roll search chat <cluster> <profile> "question"` streams the answer as the model
//! writes it, then lists the sources (cited ones marked); `--json` prints the answer object.
//! `roll search chat profiles create|list|delete` manages the profiles through the console route.
//!
//! An answer is text: nothing in it is followed or loaded. A source's link is its own `url`
//! field, printed as data, never one the model wrote.

use crate::search::{es_request, find};
use crate::{Api, s};
use anyhow::{Context, bail};
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(clap::Args)]
pub struct Chat {
    #[command(subcommand)]
    pub cmd: Option<ChatCmd>,
    /// The cluster.
    pub cluster: Option<String>,
    /// The chat profile.
    pub profile: Option<String>,
    /// The question.
    pub question: Option<String>,
    /// Search application params, as `key=value` (a profile over a search application).
    #[arg(long = "param")]
    pub params: Vec<String>,
}

#[derive(Subcommand)]
pub enum ChatCmd {
    /// The cluster's chat profiles.
    #[command(subcommand)]
    Profiles(Profiles),
}

#[derive(Subcommand)]
pub enum Profiles {
    /// Every profile of the cluster.
    #[command(alias = "ls")]
    List { cluster: String },
    /// A profile that answers from an index (`--index`: roll searches its text and
    /// `semantic_text` fields) or a search application (`--application`: its template), with a
    /// `completion` or `chat_completion` endpoint.
    Create {
        cluster: String,
        name: String,
        #[arg(long, required_unless_present = "application", conflicts_with = "application")]
        index: Option<String>,
        #[arg(long)]
        application: Option<String>,
        /// The completion endpoint (`roll search inference create … --task chat_completion`).
        #[arg(long)]
        inference_id: String,
        /// What the model is told besides roll's rules (tone, product, language).
        #[arg(long)]
        instructions: Option<String>,
        /// `_source` fields shown with each source (title, url); repeat for several.
        #[arg(long = "field")]
        fields: Vec<String>,
        /// Fields whose passages the model reads (default: what the query searches).
        #[arg(long = "passage")]
        passages: Vec<String>,
        #[arg(long)]
        max_sources: Option<u64>,
        #[arg(long)]
        max_output_tokens: Option<u64>,
        #[arg(long)]
        max_tokens_per_day: Option<u64>,
    },
    /// Delete a profile.
    #[command(alias = "rm")]
    Delete { cluster: String, name: String },
}

fn params(pairs: &[String]) -> anyhow::Result<Value> {
    let mut m = serde_json::Map::new();
    for p in pairs {
        let (k, v) = p.split_once('=').with_context(|| format!("--param {p}: give key=value"))?;
        m.insert(k.to_string(), serde_json::from_str(v).unwrap_or_else(|_| json!(v)));
    }
    Ok(Value::Object(m))
}

pub async fn run(api: &Api, as_json: bool, chat: Chat) -> anyhow::Result<()> {
    if let Some(ChatCmd::Profiles(p)) = chat.cmd {
        return profiles(api, as_json, p).await;
    }
    let (Some(cluster), Some(profile), Some(question)) = (chat.cluster, chat.profile, chat.question) else {
        bail!("give a cluster, a profile and a question: roll search chat <cluster> <profile> \"question\"");
    };
    let c = find(api, &cluster).await?;
    let path = format!("/v1/search/clusters/{}/chat/{}", urlencoding::encode(&s(&c["id"])), urlencoding::encode(&profile));
    let mut body = json!({ "question": question });
    if !chat.params.is_empty() {
        body["params"] = params(&chat.params)?;
    }
    if as_json {
        let v = api.post(&path, body).await?;
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    body["stream"] = json!(true);
    let mut res = api.open_post_stream(&path, &body).await?;
    let (mut buf, mut sources, mut done) = (String::new(), Value::Null, Value::Null);
    // The last delta ended with a kept link's `<url> `: a space starting the next is that one.
    let mut spaced = false;
    use std::io::{IsTerminal, Write};
    let mut out = std::io::stdout();
    let mut breaks = out.is_terminal().then(Breaks::default);
    while let Some(piece) = res.chunk().await? {
        buf.push_str(&String::from_utf8_lossy(&piece));
        while let Some(end) = buf.find("\n\n") {
            let block: String = buf.drain(..end + 2).collect();
            let event = block.lines().find_map(|l| l.strip_prefix("event: ")).unwrap_or_default().to_string();
            let data: Value = block.lines().find_map(|l| l.strip_prefix("data: ")).and_then(|d| serde_json::from_str(d).ok()).unwrap_or(Value::Null);
            match event.as_str() {
                "sources" => sources = data["sources"].clone(),
                "delta" => {
                    // The answer as text: markdown's characters arrive as entities (rag.md,
                    // "Answers leave as text"), shown here as themselves. roll sends no control
                    // character but `\n` and `\t`; any other is dropped too, so the terminal's
                    // cursor and title stay put (never a tab: dropping a character between two
                    // the sanitizer kept apart would join them).
                    let raw = data["text"].as_str().unwrap_or_default();
                    let text: String = plain(raw).chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
                    let text = if spaced { text.strip_prefix(' ').unwrap_or(&text) } else { &text };
                    spaced = raw.ends_with(")\u{FEFF}");
                    match breaks.as_mut() {
                        Some(b) => print!("{}", b.show(text)),
                        None => print!("{text}"),
                    }
                    out.flush()?;
                }
                "done" => done = data,
                "error" => bail!("{}", data.pointer("/error/reason").and_then(Value::as_str).unwrap_or("the answer failed")),
                _ => {}
            }
        }
    }
    println!();
    if done["finish_reason"] == "no_sources" {
        println!("(no sources matched: the model wasn't asked)");
        return Ok(());
    }
    let cited: Vec<u64> = done["cited"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    println!();
    for src in sources.as_array().into_iter().flatten() {
        let n = src["n"].as_u64().unwrap_or(0);
        let mark = if cited.contains(&n) { "*" } else { " " };
        let title = src["fields"]["title"].as_str().map(clean).unwrap_or_default();
        let url = src["fields"]["url"].as_str().map(clean).map(|u| format!("  {u}")).unwrap_or_default();
        println!("{mark}[{n}] {}/{}  {title}{url}", clean(&s(&src["_index"])), clean(&s(&src["_id"])));
    }
    if let Some(o) = done["omitted"].as_array().filter(|o| !o.is_empty()) {
        println!("({} more matched but didn't fit the context)", o.len());
    }
    if done["finish_reason"] != "stop" {
        println!("(finished: {})", s(&done["finish_reason"]));
    }
    Ok(())
}

/// Text from a document, for a terminal: control characters dropped.
fn clean(t: &str) -> String {
    t.chars().filter(|c| !c.is_control()).collect()
}

async fn profiles(api: &Api, as_json: bool, cmd: Profiles) -> anyhow::Result<()> {
    match cmd {
        Profiles::List { cluster } => {
            let c = find(api, &cluster).await?;
            let v = es_request(api, &c, "GET", "/_roll/chat", None).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            for p in v["profiles"].as_array().into_iter().flatten() {
                let from = p["index"].as_str().map(|i| format!("index {i}")).or_else(|| p["search_application"].as_str().map(|a| format!("application {a}"))).unwrap_or_default();
                println!("{:<20} {from:<28} {}", s(&p["name"]), s(&p["inference_id"]));
            }
        }
        Profiles::Create { cluster, name, index, application, inference_id, instructions, fields, passages, max_sources, max_output_tokens, max_tokens_per_day } => {
            let c = find(api, &cluster).await?;
            let mut body = json!({ "inference_id": inference_id, "context": {} });
            match (index, application) {
                (Some(i), _) => body["index"] = json!(i),
                (_, Some(a)) => body["search_application"] = json!(a),
                _ => bail!("give --index or --application"),
            }
            if let Some(i) = instructions {
                body["instructions"] = json!(i);
            }
            if !fields.is_empty() {
                body["context"]["fields"] = json!(fields);
            }
            if !passages.is_empty() {
                body["context"]["passages"] = json!(passages);
            }
            if let Some(n) = max_sources {
                body["context"]["max_sources"] = json!(n);
            }
            if let Some(n) = max_output_tokens {
                body["max_output_tokens"] = json!(n);
            }
            if let Some(n) = max_tokens_per_day {
                body["max_tokens_per_day"] = json!(n);
            }
            let v = es_request(api, &c, "PUT", &format!("/_roll/chat/{}", urlencoding::encode(&name)), Some(body)).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("chat profile {name} on {} ({})", s(&c["name"]), s(&v["result"]));
            }
        }
        Profiles::Delete { cluster, name } => {
            let c = find(api, &cluster).await?;
            es_request(api, &c, "DELETE", &format!("/_roll/chat/{}", urlencoding::encode(&name)), None).await?;
            if !as_json {
                println!("deleted chat profile {name}");
            }
        }
    }
    Ok(())
}

/// An answer's text for a terminal: a kept link (`[label](url)`, with links allowed: the only
/// raw `[` roll sends, with an invisible U+FEFF after it) as `label <url>` and a space, so a
/// terminal that links URLs ends it at the source's URL and not in the model's next characters
/// (linkifyjs takes a `>` into a URL, never a space); and the numeric entities roll writes markdown's
/// characters as (`&#91;` for `[`, exactly those thirteen) decoded; anything else stays as it
/// came.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('[') {
        out.push_str(&decoded(&rest[..i]));
        let r = &rest[i + 1..];
        let link = r.find("](").filter(|&l| !r[..l].contains(['[', ']'])).and_then(|l| r[l + 2..].find(')').map(|u| (l, l + 2 + u)));
        match link {
            Some((l, u)) => {
                out.push_str(&decoded(&r[..l]));
                out.push_str(" <");
                out.push_str(&r[l + 2..u]);
                out.push_str("> ");
                rest = &r[u + 1..];
                rest = rest.strip_prefix('\u{FEFF}').unwrap_or(rest);
                rest = rest.strip_prefix(' ').unwrap_or(rest);
            }
            None => {
                out.push('[');
                rest = r;
            }
        }
    }
    out.push_str(&decoded(rest));
    out
}

/// An answer's word joiners (U+2060, which roll puts inside every link-shaped token: rag.md,
/// "Link-shaped tokens broken") made visible for a terminal, as `·`. Some terminals (iTerm2)
/// delete default-ignorable characters before they get a cell, which would show
/// `https:<U+2060>/<U+2060>/evil.<U+2060>com` as a link again; `https:·/·/evil.·com` is no URL
/// to a terminal's link finder, and names no real host if one is made of it (`·` stands between
/// the scheme's slashes and starts every label after a dot). A joiner beside whitespace or at
/// either end of the answer is dropped instead, as whitespace already breaks a link:
/// `end.<U+2060> Next` stays `end. Next`. Deltas split anywhere, so a trailing joiner waits for
/// the next character.
#[derive(Default)]
struct Breaks {
    /// The last character shown is one a joiner may follow (not whitespace).
    after_word: bool,
    /// A joiner came after it, shown only if the next character isn't whitespace.
    pending: bool,
}

impl Breaks {
    fn show(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if c == '\u{2060}' {
                self.pending |= self.after_word;
                continue;
            }
            if std::mem::take(&mut self.pending) && !c.is_whitespace() {
                out.push('·');
            }
            out.push(c);
            self.after_word = !c.is_whitespace();
        }
        out
    }
}

/// `text` with roll's thirteen entities decoded.
fn decoded(text: &str) -> String {
    const LITERAL: [char; 13] = ['&', '\\', '`', '~', '|', '<', '>', '[', ']', '!', '*', '_', '#'];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let c = rest[2..].find(';').filter(|&e| (1..=3).contains(&e)).and_then(|e| rest[2..2 + e].parse::<u32>().ok().and_then(char::from_u32).filter(|c| (*c as u32).to_string() == rest[2..2 + e]).map(|c| (c, e)));
        match c {
            Some((c, e)) if LITERAL.contains(&c) => {
                out.push(c);
                rest = &rest[2 + e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn answers_print_as_text_and_kept_links_end_at_their_url() {
        assert_eq!(super::plain("[Reset &#42;now&#42;](https://help.acme.test/pw)\u{FEFF}?d=S &#91;1&#93; &#38;#91; &copy; &#091; &#+91;"), "Reset *now* <https://help.acme.test/pw> ?d=S [1] &#91; &copy; &#091; &#+91;");
    }

    /// On a terminal that deletes U+2060, a broken URL must still read broken, however the
    /// answer was split into deltas.
    #[test]
    fn joiners_show_as_a_visible_break_on_a_terminal() {
        let j = '\u{2060}';
        let answer = format!("{j}See https:{j}/{j}/evil.{j}com/p?d=S, mail a{j}@b.{j}co or local{j}host.{j} Done.{j}{j}\nv3.{j}14.{j}");
        let want = "See https:·/·/evil.·com/p?d=S, mail a·@b.·co or local·host. Done.\nv3.·14.";
        let chars: Vec<char> = answer.chars().collect();
        for at in 0..=chars.len() {
            let mut b = super::Breaks::default();
            let (x, y): (String, String) = (chars[..at].iter().collect(), chars[at..].iter().collect());
            assert_eq!(b.show(&x) + &b.show(&y), want, "split at {at}");
        }
    }
}

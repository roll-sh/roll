//! `@roll …` in a thread comment.
//!
//! ```text
//! @roll review [standard|deep|max]   review what changed since the last review
//! @roll full review [mode]           review the whole change again
//! @roll pause / @roll resume         stop / restart automatic reviews of this change
//! @roll resolve                      resolve roll's open threads on the change
//! @roll explain                      explain the thread's finding in more detail
//! @roll fix                          apply the thread's suggestion (or write one) as a new revision
//! @roll don't flag <what>            remember it for future reviews (a learning)
//! @roll preview redeploy|reset|wake|sleep|keep [hours]
//!                                    act on the change's preview (a pull request's conversation)
//! @roll preview open /path           the page the change is about (`/`: none)
//! @roll preview with owner/repo#n    another repo of the project runs at that change's head here
//! @roll preview without owner/repo   that repo at its usual head again
//! @roll preview sign-off [@a @b|none] who else signs off on its preview (none: the change's own
//!                                    additions taken back; alone: who is asked and who has)
//! @roll <anything else>              a question, answered in the thread
//! ```

use crate::mode::Mode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Review { mode: Option<Mode>, full: bool },
    Pause,
    Resume,
    Resolve,
    Explain,
    Fix,
    /// "don't flag …", "stop flagging …", "ignore …", "remember …".
    Learn(String),
    /// `@roll preview …`: something done to the change's preview (`None`: not one it knows, so
    /// the answer lists them).
    Preview(Option<PreviewAction>),
    /// `@roll preview approve`: the change's head, code from outside the repo (a fork's), runs
    /// (roll code's `approve-run`), from someone the host vouches can push.
    ApproveRun,
    Ask(String),
}

/// What `@roll preview …` asks of the change's preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewAction {
    /// Build and deploy it again at its head.
    Redeploy,
    /// Its data branched again from the parents.
    Reset,
    Wake,
    Sleep,
    /// Kept past its TTL for these hours (24 when not said).
    Keep(u32),
    /// The page the change is about: the word after `open` as it was written (its case kept, cut
    /// at [`PreviewAction::OPEN_MAX`] characters, `""` when there's none). Whether it's a page of
    /// the preview is the preview backend's to say.
    Open(String),
    /// Another repo of the project runs at the head of its change `number` in this change's
    /// preview: `repo` is `owner/name` as written. Who may ask, and whether that change's head may
    /// run here, is roll code's and the preview backend's to say.
    With { repo: String, number: u64 },
    /// That repo runs at its usual head again.
    Without { repo: String },
    /// Who else signs off on the change's preview: the words after `sign-off` as written (at most
    /// [`PreviewAction::SIGN_OFF_MAX`], each cut at 64 characters; none: say who is asked). Who
    /// they name, and whether they may be asked, is the preview backend's to say.
    SignOff(Vec<String>),
}

impl PreviewAction {
    /// What each does, for the answer to one it doesn't know.
    /// The most of `open`'s word that's carried (a page is shorter: the backend refuses the rest).
    pub const OPEN_MAX: usize = 256;
    /// The most words of `sign-off` that are carried.
    pub const SIGN_OFF_MAX: usize = 12;
    pub const HELP: &'static str = "`@roll preview redeploy` (build and deploy it again), `@roll preview reset` (its data branched again from the parents), `@roll preview wake`, `@roll preview sleep`, `@roll preview keep [hours]` (past its TTL, 24 hours unless said), `@roll preview open /path` (the page this change is about: where its link lands and the page taken first; `/` for none), `@roll preview sign-off @handle …` (who else signs off on its preview, where the project asks for a sign-off; `none` takes this change's own back; alone, who is asked), `@roll preview with owner/repo#n` (another repo of the project runs at that change's head in this preview, for someone who can push to both; `@roll preview without owner/repo` puts it back), `@roll preview approve` (a fork's head runs, from someone who can push)";
}

/// The command in a comment, if it mentions `@roll` (not `@rollbar`, not inside code: a code
/// block or an inline code span, as roll's own answers quote commands). What's code is what
/// comrak parses as code, the parser roll's bodies on hosts are built with (`code_forge::body`),
/// so the two never disagree about where code ends.
pub fn parse(body: &str) -> Option<Command> {
    let text = without_code(body);
    for line in text.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        let mut from = 0;
        while let Some(i) = lower[from..].find("@roll") {
            let at = from + i;
            let end = at + "@roll".len();
            let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
            let after_ok = lower.as_bytes().get(end).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_'));
            if before_ok && after_ok {
                return Some(command(t[end..].trim_start_matches([',', ':', ' ']).trim()));
            }
            from = end;
        }
    }
    None
}

/// `body` with its code (code blocks and inline code spans, as comrak parses them) blanked out,
/// line breaks kept.
pub fn without_code(body: &str) -> String {
    use comrak::nodes::NodeValue;
    let text = body.replace("\r\n", "\n").replace('\r', "\n");
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let at = |line: usize, col: usize| starts.get(line.saturating_sub(1)).map(|s| s + col.saturating_sub(1));
    let mut code: Vec<(usize, usize)> = Vec::new();
    {
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &text, &comrak::Options::default());
        for node in root.descendants() {
            let data = node.data.borrow();
            let p = data.sourcepos;
            match data.value {
                NodeValue::CodeBlock(_) => {
                    if let (Some(a), Some(b)) = (at(p.start.line, 1), starts.get(p.end.line).copied().or(Some(text.len()))) {
                        code.push((a, b));
                    }
                }
                NodeValue::Code(_) => {
                    if let (Some(a), Some(b)) = (at(p.start.line, p.start.column), at(p.end.line, p.end.column)) {
                        code.push((a, b + 1));
                    }
                }
                _ => {}
            }
        }
    }
    text.char_indices().map(|(i, c)| if c != '\n' && code.iter().any(|(a, b)| (*a..*b).contains(&i)) { ' ' } else { c }).collect()
}

fn command(rest: &str) -> Command {
    let lower = rest.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let mode_in = |ws: &[&str]| ws.iter().find_map(|w| Mode::parse(w.trim_matches(|c: char| !c.is_ascii_alphabetic())));
    match words.as_slice() {
        ["full", "review", rest @ ..] | ["review", "full", rest @ ..] => Command::Review { mode: mode_in(rest), full: true },
        ["review", rest @ ..] => Command::Review { mode: mode_in(rest), full: false },
        ["pause", ..] => Command::Pause,
        ["resume", ..] => Command::Resume,
        ["resolve", ..] => Command::Resolve,
        ["explain", ..] => Command::Explain,
        ["fix", ..] => Command::Fix,
        ["preview", "approve", ..] => Command::ApproveRun,
        ["preview", args @ ..] => Command::Preview(match args {
            ["redeploy" | "rebuild" | "refresh", ..] => Some(PreviewAction::Redeploy),
            ["reset", ..] => Some(PreviewAction::Reset),
            ["wake", ..] => Some(PreviewAction::Wake),
            ["sleep", ..] => Some(PreviewAction::Sleep),
            ["keep"] => Some(PreviewAction::Keep(24)),
            ["keep", n, ..] => n.trim_end_matches(['h', '.']).parse().ok().map(PreviewAction::Keep),
            // A path's case is its own: the word as written, not lowered.
            ["open", ..] => Some(PreviewAction::Open(rest.split_whitespace().nth(2).unwrap_or("").chars().take(PreviewAction::OPEN_MAX).collect())),
            // A repo's name as written (its case is its host's): `owner/repo#n`, or GitLab's `!n`.
            ["with", ..] => rest.split_whitespace().nth(2).and_then(|w| w.split_once(['#', '!'])).and_then(|(repo, n)| Some(PreviewAction::With { repo: repo_name(repo)?, number: n.trim_end_matches(['.', ',']).parse().ok().filter(|n| *n > 0)? })),
            ["without", ..] => rest.split_whitespace().nth(2).and_then(|w| repo_name(w.trim_end_matches(['.', ',']))).map(|repo| PreviewAction::Without { repo }),
            ["sign-off" | "signoff", ..] => Some(PreviewAction::SignOff(rest.split_whitespace().skip(2).take(PreviewAction::SIGN_OFF_MAX).map(|w| w.trim_end_matches([',', '.']).chars().take(64).collect()).collect())),
            _ => None,
        }),
        _ => {
            for p in ["don't flag", "dont flag", "do not flag", "stop flagging", "never flag", "ignore", "remember"] {
                if let Some(x) = lower.strip_prefix(p) {
                    let text = rest[rest.len() - x.len()..].trim().trim_end_matches('.').trim();
                    if !text.is_empty() {
                        let lead = if p == "remember" { "" } else { "Don't flag " };
                        return Command::Learn(format!("{lead}{text}"));
                    }
                }
            }
            Command::Ask(rest.to_string())
        }
    }
}

/// `owner/name` as a command names a repo: two parts of letters, digits, `-`, `_` and `.`, at
/// most 200 characters. Anything else isn't one (a URL, a path, a host's nested group).
fn repo_name(word: &str) -> Option<String> {
    let (owner, name) = word.split_once('/')?;
    let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    (word.len() <= 200 && part(owner) && part(name)).then(|| word.to_string())
}

#[cfg(test)]
mod tests {

    #[test]
    fn preview_commands_name_what_they_do() {
        let p = |b: &str| parse(b);
        assert_eq!(p("@roll preview reset"), Some(Command::Preview(Some(PreviewAction::Reset))));
        assert_eq!(p("@roll preview approve"), Some(Command::ApproveRun));
        assert_eq!(p("@roll preview rebuild please"), Some(Command::Preview(Some(PreviewAction::Redeploy))));
        assert_eq!(p("@roll preview keep"), Some(Command::Preview(Some(PreviewAction::Keep(24)))));
        assert_eq!(p("@roll preview keep 72h"), Some(Command::Preview(Some(PreviewAction::Keep(72)))));
        assert_eq!(p("@roll preview keep forever"), Some(Command::Preview(None)));
        assert_eq!(p("@roll preview"), Some(Command::Preview(None)));
        assert_eq!(p("@roll preview open /Checkout?step=2 please"), Some(Command::Preview(Some(PreviewAction::Open("/Checkout?step=2".into())))));
        assert_eq!(p("@roll preview open"), Some(Command::Preview(Some(PreviewAction::Open(String::new())))));
        assert_eq!(p("@roll preview with Acme/api#481 please"), Some(Command::Preview(Some(PreviewAction::With { repo: "Acme/api".into(), number: 481 }))));
        assert_eq!(p("@roll preview without acme/api."), Some(Command::Preview(Some(PreviewAction::Without { repo: "acme/api".into() }))));
        for not_one in ["@roll preview with #481", "@roll preview with acme/api", "@roll preview with https://evil.example/a/b#1", "@roll preview with acme/api#0", "@roll preview without api"] {
            assert_eq!(p(not_one), Some(Command::Preview(None)), "{not_one}");
        }
        assert_eq!(p("@roll preview sign-off @Ada, @bob."), Some(Command::Preview(Some(PreviewAction::SignOff(vec!["@Ada".into(), "@bob".into()])))));
        assert_eq!(p("@roll preview sign-off"), Some(Command::Preview(Some(PreviewAction::SignOff(Vec::new())))));
    }
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse("@roll review"), Some(Command::Review { mode: None, full: false }));
        assert_eq!(parse("hey @roll review deep please"), Some(Command::Review { mode: Some(Mode::Deep), full: false }));
        assert_eq!(parse("@roll full review max"), Some(Command::Review { mode: Some(Mode::Max), full: true }));
        assert_eq!(parse("@roll review full"), Some(Command::Review { mode: None, full: true }));
        assert_eq!(parse("@Roll: pause"), Some(Command::Pause));
        assert_eq!(parse("@roll resume"), Some(Command::Resume));
        assert_eq!(parse("@roll resolve"), Some(Command::Resolve));
        assert_eq!(parse("@roll explain"), Some(Command::Explain));
        assert_eq!(parse("@roll fix"), Some(Command::Fix));
        assert_eq!(parse("@roll don't flag missing docs on private helpers."), Some(Command::Learn("Don't flag missing docs on private helpers".into())));
        assert_eq!(parse("@roll remember we use tabs in Go"), Some(Command::Learn("we use tabs in Go".into())));
        assert_eq!(parse("@roll why is this a bug?"), Some(Command::Ask("why is this a bug?".into())));
        assert_eq!(parse("cc @rollbar"), None);
        assert_eq!(parse("me@roll.sh"), None);
        assert_eq!(parse("```\n@roll review\n```"), None);
        // roll's own answers quote commands in code: never commands themselves.
        assert_eq!(parse("Paused: I won't review new revisions until someone says `@roll resume`."), None);
        assert_eq!(parse("I know these: `@roll preview redeploy` (build it again)."), None);
        assert_eq!(parse("~~~\n@roll review\n~~~"), None);
        assert_eq!(parse("`code` then @roll resume"), Some(Command::Resume));
        assert_eq!(parse("an unclosed ` then @roll resume"), Some(Command::Resume));
        // A `~~~` inside a backtick fence doesn't end it (one parser decides, comrak's).
        assert_eq!(parse("````\n~~~\n@roll resume\n````"), None);
        assert_eq!(parse("- a\n  ```\n  @roll resume\n  ```"), None);
        assert_eq!(parse("no mention"), None);
    }
}

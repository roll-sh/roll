//! Flows: recorded sessions as regression tests (docs/previews.md, "Flows: recorded sessions as
//! regression tests"). A team member's cleaned session replay becomes a flow's steps here, on the
//! server; an edit is held to what the recording gave; and a screenshot run is handed each flow's
//! steps up to the first one it can't replay.

use crate::recording::{FLOW_KEYS, selector_ok};
use serde::{Deserialize, Serialize};

/// The most flows a project keeps, steps in one, and checkpoints in one (docs/previews.md,
/// "Bounds": picked from a flows' run measured at 1.75 s a checkpoint).
pub const MAX_FLOWS: usize = 100;
pub const MAX_FLOW_STEPS: usize = 30;
pub const MAX_CHECKPOINTS: usize = 5;
/// The pages one flows' run takes, a hard budget: every checkpoint of its share of the flows
/// ([`shares`]), none ever cut (a screenshot run's other pages are 10, `settings::MAX_PAGES`).
/// One run is one share of one service's flows in one engine.
pub const RUN_PAGES: usize = 40;
/// The most flows' runs a preview has side by side, each on copies of its own: every share of a
/// project at its [`MAX_FLOW_PAGES`] at once (each closed share holds at least
/// `RUN_PAGES - MAX_CHECKPOINTS + 1` checkpoints, so 200 fill 6 at most).
pub const MAX_FLOW_RUNS: usize = 6;
/// How many tags a preview's flows' runs take ([`run_index`]): every share in every engine.
pub const RUN_TAGS: usize = MAX_FLOW_RUNS * (1 + FLOW_BROWSERS.len());
/// The most a screenshot run's flows take in all, every run's: a run it leaves no time to fails
/// its flows at their checkpoints, saying so (docs/previews.md, "Bounds"; about twice what a
/// project at its limits takes in every engine, side by side).
pub const FLOWS_STAGE: std::time::Duration = std::time::Duration::from_secs(600);
/// The least time left that a flows' run starts in (its copies and cold start take about 16 s).
pub const RUN_LEAST: std::time::Duration = std::time::Duration::from_secs(30);

/// Which of a preview's flows' runs a service's `share`th share takes in `engine` (`None`:
/// Chromium): 0 on, a tag (`crate::flows_run`) and copies of its own each, so they go side by side.
pub fn run_index(share: usize, engine: Option<&str>) -> usize {
    let e = engine.and_then(|e| FLOW_BROWSERS.iter().position(|b| *b == e)).map_or(0, |i| i + 1);
    share * (1 + FLOW_BROWSERS.len()) + e
}

/// The checkpoints a project's flows hold in all (a make or an edit past it is a 409): five runs'
/// worth, taken side by side in about the time one run takes (docs/previews.md, "Bounds").
pub const MAX_FLOW_PAGES: usize = 200;
/// The engines a project's flows may replay in besides Chromium (`checks.flow_browsers`), each
/// checkpoint a page of its own there (`flow:<name>.<n>@<engine>`): `webkit-phone` is WebKit at a
/// phone's size, where a step on what only a desktop's width shows fails.
pub const FLOW_BROWSERS: [&str; 3] = ["firefox", "webkit", "webkit-phone"];

/// How a run in `engine` is said: "" in Chromium, " in Firefox", " in WebKit".
pub fn in_engine(engine: Option<&str>) -> &'static str {
    match engine {
        Some("firefox") => " in Firefox",
        Some("webkit") => " in WebKit",
        Some("webkit-phone") => " in WebKit at a phone's size",
        _ => "",
    }
}

/// Which flows' run of its service each of `flows` (a screenshot run's, in the order they run)
/// takes: 0 on, a share filled in order up to [`RUN_PAGES`] checkpoints before the next starts.
/// A flow's share and the flows before it there depend only on the flows before it, so a flow
/// added, edited or taken out after it never moves it (its checkpoints' digests stay).
pub fn shares(flows: &[FlowRun]) -> Vec<usize> {
    let mut at: std::collections::HashMap<Option<&str>, (usize, usize)> = Default::default();
    flows
        .iter()
        .map(|f| {
            let (share, pages) = at.entry(f.service.as_deref()).or_insert((0, 0));
            if *pages > 0 && *pages + f.checkpoints > RUN_PAGES {
                (*share, *pages) = (*share + 1, 0);
            }
            *pages += f.checkpoints;
            *share
        })
        .collect()
}

/// The flows replayed before `flows[i]` in its run (its service's and share's, in order): what
/// the data it starts on holds, and so its checkpoints' digest.
pub fn before_in_run(flows: &[FlowRun], i: usize) -> Vec<FlowRun> {
    let shares = shares(flows);
    flows[..i].iter().zip(&shares).filter(|(g, s)| g.service == flows[i].service && **s == shares[i]).map(|(g, _)| g.clone()).collect()
}

/// How many checkpoints `steps` takes (a replay takes [`MAX_CHECKPOINTS`] at most).
pub fn checkpoints(steps: &[FlowStep]) -> usize {
    steps.iter().filter(|s| **s == FlowStep::Shot).count().min(MAX_CHECKPOINTS)
}
/// The furthest a `scroll` step goes, and the longest `wait`.
const MAX_SCROLL: u32 = 100_000;
const MAX_WAIT: u32 = 5000;
/// The longest text a `text` assertion looks for.
pub const MAX_ASSERT_TEXT: usize = 100;

/// One step of a flow: `{"click": sel}`, `{"type": [sel, text | null]}` (`null`: the value was
/// never kept), `{"press": [sel, key]}`, `{"scroll": y}`, `{"wait": ms}`, `"shot"` (a
/// checkpoint), or an assertion the team added: `{"text": words}` (visible on the page),
/// `{"present": sel}`, `{"absent": sel}`, `{"path": path}` (the page's URL path is it). A failed
/// assertion fails the flow at its step, as a step that can't run does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowStep {
    Click(String),
    Type(String, Option<String>),
    Press(String, String),
    Scroll(u32),
    Wait(u32),
    Shot,
    Text(String),
    Present(String),
    Absent(String),
    Path(String),
}

impl FlowStep {
    /// Bounded and in roll's grammar (checked when set, and again before a run).
    pub fn ok(&self) -> bool {
        match self {
            FlowStep::Click(sel) => selector_ok(sel),
            FlowStep::Type(sel, text) => selector_ok(sel) && text.as_deref().is_none_or(|t| t.len() <= 200 && !t.chars().any(char::is_control)),
            FlowStep::Press(sel, key) => selector_ok(sel) && FLOW_KEYS.contains(&key.as_str()),
            FlowStep::Scroll(y) => *y <= MAX_SCROLL,
            FlowStep::Wait(ms) => *ms <= MAX_WAIT,
            FlowStep::Shot => true,
            // Literal words, matched as words: nothing in them is run or parsed.
            FlowStep::Text(t) => !t.trim().is_empty() && t.chars().count() <= MAX_ASSERT_TEXT && !t.chars().any(char::is_control),
            FlowStep::Present(sel) | FlowStep::Absent(sel) => selector_ok(sel),
            FlowStep::Path(p) => page_ok(p),
        }
    }

    /// Whether it only looks (an assertion): added anywhere by the editor, never recorded.
    pub fn asserts(&self) -> bool {
        matches!(self, FlowStep::Text(_) | FlowStep::Present(_) | FlowStep::Absent(_) | FlowStep::Path(_))
    }

    /// What it does to the page, value aside: a click, typing or key on its element, or a scroll.
    /// Waits and checkpoints do nothing to it.
    fn action(&self) -> Option<(&'static str, &str, u32)> {
        match self {
            FlowStep::Click(sel) => Some(("click", sel, 0)),
            FlowStep::Type(sel, _) => Some(("type", sel, 0)),
            FlowStep::Press(sel, key) => Some(("press", sel, FLOW_KEYS.iter().position(|k| k == key).unwrap_or(0) as u32)),
            FlowStep::Scroll(y) => Some(("scroll", "", *y)),
            FlowStep::Wait(_) | FlowStep::Shot | FlowStep::Text(_) | FlowStep::Present(_) | FlowStep::Absent(_) | FlowStep::Path(_) => None,
        }
    }
}

/// Where a flow was made from: a kept session or a note's replay, on one of the project's
/// previews, of one repo's service. It runs only on that repo's previews, on that service (a
/// flow made before these were kept runs on every preview's first service, as it did).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowFrom {
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Made from a Playwright test (`checkout.spec.ts`) instead of a recording: its steps are the
    /// test's, and `preview` one of the previews of its repo with its service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
}

/// A flow's last run: on which preview and head, when, whether it failed and where, what each
/// checkpoint said, and what data it ran on (docs/previews.md, "On a copy of its data").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    pub preview: String,
    pub head: String,
    pub at: i64,
    /// The step it failed at, and why: none when it passed (or stopped before a value to give).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<FlowFailure>,
    pub checkpoints: Vec<CheckpointRun>,
    /// It ran on a copy of the preview's data, deleted after: what it wrote went with it.
    #[serde(default)]
    pub on_copy: bool,
    /// Why it ran on the preview's own data instead, where it did: what it wrote stays there.
    /// (Neither on a run kept before flows ran on copies.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_data: Option<String>,
    /// Its first try failed on timing, so it was replayed once more: how that try failed. With
    /// no `failed`, it passed on its second try (flaky).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<FlowFailure>,
    /// Its last [`RECENT_RUNS`] runs' outcomes on main's previews since its steps last changed,
    /// oldest first: how often it's flaky where nothing changes but the data's copy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<FlowState>,
    /// The same, of its runs on every other preview (changes' and branches'): each change's
    /// code is its own, so they're never counted with main's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_changes: Vec<FlowState>,
    /// How it went in the project's other engines (`checks.flow_browsers`), where it replayed
    /// there: the fields above are Chromium's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<EngineRun>,
    /// The same as `recent` and `recent_changes`, of its runs in each other engine: a flow
    /// flaky in WebKit isn't flaky in Chromium, so each engine's history is its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engine_recent: Vec<EngineRecent>,
    /// The flow's version its histories are of: a run of another version's steps (one that ended
    /// after an edit) counts toward none of them. 0: kept before versions were.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version: i64,
    /// Its replay failed at a page that asked to sign in (a password field shown, or a 401 or
    /// 403), on a run that was signed out: its service has no sign-in for its flows
    /// (`checks.logins`, docs/previews.md, "Signed in on every service").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_sign_in: bool,
    /// Its recording is kept (it failed on a preview that keeps them: docs/previews.md, "A failed
    /// flow's run as a replay"), read at `GET …/flows/{flow}/recording`. Read from what's kept,
    /// never stored with the run: the project's sessions' bytes may have let it go.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recording: bool,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// A flow's history in another engine than Chromium: its last [`RECENT_RUNS`] runs' outcomes
/// there on main's previews and on the others, since its steps last changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineRecent {
    pub engine: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<FlowState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_changes: Vec<FlowState>,
}

/// A flow's last run in another engine than Chromium: whether it failed there and where, and how
/// its first try failed where it was tried twice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineRun {
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<FlowFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<FlowFailure>,
}

/// How many of a flow's runs its last run's `recent` and `recent_changes` keep, each.
pub const RECENT_RUNS: usize = 20;
/// How many of main's runs of a flow's steps, none of them flaky, make a change's flake on them
/// worth saying ([`FlowResult::steady_on_main`]).
pub const STEADY_RUNS: usize = 5;
/// How many flaky runs on main, since its last clean streak and within its last [`RECENT_RUNS`],
/// put a flow in quarantine in that engine ([`quarantine`]): 3 of 20 is a flow that needs its
/// second try one run in seven, which fails both tries often enough to hold changes it has
/// nothing to do with.
pub const QUARANTINE_FLAKES: usize = 3;
/// How many runs on main in a row that passed on their first try take a flow out of quarantine:
/// the [`STEADY_RUNS`] that make a change's flake worth saying.
pub const QUARANTINE_CLEAN: usize = STEADY_RUNS;

/// Why a flow is in quarantine in an engine: `flaky` of its last `runs` on main (its runs since
/// its last clean streak, within its last [`RECENT_RUNS`]) needed a second try.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quarantine {
    pub flaky: u32,
    pub runs: u32,
}

/// Whether a flow whose runs on main in one engine went `recent` (oldest first) is in quarantine
/// there (Cypress Cloud's and Buildkite's flaky tests): [`QUARANTINE_FLAKES`] flaky runs or more
/// since its last [`QUARANTINE_CLEAN`] that passed in a row. It comes out after such a streak, and
/// a flake after it starts the count again, so one chance flake never puts it straight back.
pub fn quarantine(recent: &[FlowState]) -> Option<Quarantine> {
    let (mut from, mut clean) = (0, 0);
    for (i, s) in recent.iter().enumerate() {
        clean = if *s == FlowState::Passed { clean + 1 } else { 0 };
        if clean >= QUARANTINE_CLEAN {
            from = i + 1;
        }
    }
    let since = &recent[from..];
    let flaky = since.iter().filter(|s| **s == FlowState::Flaky).count();
    (flaky >= QUARANTINE_FLAKES).then_some(Quarantine { flaky: flaky as u32, runs: since.len() as u32 })
}

/// Where a flow's replay failed: its `step`th step (1 on, of its steps as listed, checkpoints
/// counted), and why (`click #pay: nothing matched`, `text "Order placed" isn't on the page`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowFailure {
    pub step: u32,
    pub why: String,
}

impl FlowFailure {
    /// "step 4: click #pay: nothing matched".
    pub fn said(&self) -> String {
        format!("step {}: {}", self.step, self.why)
    }

    /// The failure a checkpoint's report says, if its replay failed (not where roll stopped it
    /// before a value to give, which says only `step`).
    pub fn of(report: &crate::PageReport) -> Option<FlowFailure> {
        Some(FlowFailure { step: report.step_at?, why: report.step.clone()? })
    }
}

/// The most characters of a page's step that failed (its reason) that are kept.
pub const WHY_MAX: usize = 200;
/// The most of the path a page was at that a browser's script says, and of its own error.
const PATH_SAID: usize = 100;
const ERROR_SAID: usize = 150;

/// `why` a flow's step failed, without the words it quotes when they hold something its run types
/// (`typed`: a test account's name, a password, of whatever length): a reason is read by whoever
/// reads the change, and masks leave out what's under 6 characters. roll's own words stay, and the
/// step's number says which words they were. A reason that was cut may end inside such a word, so
/// it isn't compared: only roll's own words of it stay.
pub fn why_untyped(why: String, typed: &[&str]) -> String {
    if typed.iter().all(|t| t.trim().is_empty()) {
        return why;
    }
    // What a step on an element says after its selector (shot.js, browsers.js).
    const SAID: [&str; 6] = [
        "nothing matched",
        "nothing shown matches",
        "still shown",
        "nothing to type into",
        "its value wasn't kept; give one in the flow",
        "it isn't shown at a phone's size (390 px wide); the flow was recorded at a desktop's",
    ];
    const BROKE: &str = "the page broke while it was taken";
    let long = |s: &str, max: usize| s.encode_utf16().count() >= max;
    let mut cut = why.chars().count() >= WHY_MAX;
    let (own, quoted) = if let Some(error) = why.strip_prefix(BROKE) {
        cut |= long(error.trim_start_matches(": "), ERROR_SAID);
        (BROKE.to_string(), error)
    } else {
        let Some((kind, quoted)) = why.split_once(' ') else { return why };
        let own = match kind {
            "text" => "the text it expects isn't on the page".to_string(),
            "path" => {
                cut |= quoted.rsplit_once(": it's ").is_none_or(|(_, now)| long(now, PATH_SAID));
                "it's on another path than the one it expects".to_string()
            }
            "click" | "type" | "press" | "present" | "absent" => match SAID.iter().find(|s| quoted.strip_suffix(**s).is_some_and(|q| q.ends_with(": "))) {
                Some(said) => format!("{kind}: {said}"),
                None => format!("{kind}: it couldn't be done"),
            },
            _ => return why,
        };
        (own, quoted)
    };
    // An app may write what it was sent otherwise: in capitals, escaped in its path, or with other
    // signs between its words (`ada-lovelace`).
    let plain = percent_encoding::percent_decode_str(quoted).decode_utf8_lossy().to_lowercase();
    let quoted = quoted.to_lowercase();
    let words = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (plain_words, quoted_words) = (words(&plain), words(&quoted));
    let holds = |t: &&str| {
        let t = t.trim().to_lowercase();
        let w = words(&t);
        !t.is_empty() && (quoted.contains(&t) || plain.contains(&t) || !w.is_empty() && (quoted_words.contains(&w) || plain_words.contains(&w)))
    };
    if cut || typed.iter().any(holds) { own } else { why }
}

/// How a flow went on a change's preview, against main's replay of the same steps
/// (`visual_review.flows`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowState {
    /// Every step ran and every assertion held, to its last checkpoint.
    Passed,
    /// A step failed, where main's same steps didn't fail the same way (or main has no run of
    /// them): the change's, under review.
    Failed,
    /// It failed at the same step, the same way, on main: not the change's, and it holds nothing.
    BrokenOnMain,
    /// roll stopped it before a step it can't replay (a typed value to give): nobody's fault.
    Stopped,
    /// It failed on timing (a wait or its 20 s ran out while the page was still loading), and
    /// passed when it was replayed once more, on fresh copies: it holds nothing.
    Flaky,
    /// It failed the same way on main, at a page that asked to sign in, on a run that was signed
    /// out: its service has no sign-in for its flows (`checks.logins`). Holds nothing, as broken on
    /// main doesn't, and says what's missing.
    NeedsSignIn,
}

/// A flow's result on a change's preview (`visual_review.flows[]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowResult {
    pub name: String,
    /// The engine it replayed in, when not Chromium (`checks.flow_browsers`): each engine's
    /// replay is a result of its own, compared only with main's in the same engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    pub state: FlowState,
    /// Failed (or broken on main): where and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<FlowFailure>,
    /// Its checkpoint the failure (or the stop) shows on: its page in the visual review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// Stopped: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// Its first try failed on timing and it was replayed once more: how that try failed (flaky,
    /// or failed on both tries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<FlowFailure>,
    /// Flaky here where main never was: how many of main's runs of its steps there are (at least
    /// [`STEADY_RUNS`]), none of them flaky. Said (the change may have made it slower), never held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steady_on_main: Option<u32>,
    /// Not replayed at this head (docs/previews.md, "The flows a change touches"): nothing its run
    /// starts from changed since, so it keeps the result its checkpoints got at this head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_from: Option<String>,
    /// Not replayed at this head: why ([`KeptWhy`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_why: Option<KeptWhy>,
    /// Replayed at this head where its code might have been left out of the change: main's replay
    /// of its steps kept no coverage, because of its workers (Chromium's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed_why: Option<crate::coverage::Off>,
    /// Needs a sign-in: the service its flows run on signed out (none in `checks.logins`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// In quarantine in its engine: flaky on main often enough lately that it runs and reports
    /// but never holds the change ([`quarantine`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined: Option<Quarantine>,
}

/// Why a change's push didn't replay a flow ([`FlowResult::kept_from`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptWhy {
    /// Nothing its run starts from changed since it passed whole there (docs/previews.md, "The
    /// flows a change touches").
    Unchanged,
    /// Its service was rebuilt, but none of the files the push touches is one its run's flows ran
    /// on main, and roll could see every one (docs/previews.md, "Flows picked by what a change's
    /// code reaches").
    NotItsCode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointRun {
    /// Its page in the visual review (`flow:<name>.<n>`).
    pub page: String,
    /// The step its replay stopped at, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

impl LastRun {
    /// Its failure in `engine` (`None`: Chromium): the first checkpoint's whose replay failed (a
    /// step it stopped at that wasn't roll's stop).
    pub fn failure(pages: &[crate::ports::PageShot], of: &FlowRun, engine: Option<&str>) -> Option<FlowFailure> {
        failing(pages, of, engine).and_then(|p| FlowFailure::of(&p.report))
    }

    /// How it went, main aside: failed, stopped by roll, passed on its second try, or passed.
    pub fn outcome(&self) -> FlowState {
        self.outcome_of(&self.failed, &self.retried)
    }

    /// How it went in `engine` (`None`: Chromium), main aside.
    pub fn outcome_in(&self, engine: Option<&str>) -> FlowState {
        match engine.and_then(|e| self.engines.iter().find(|x| x.engine == e)) {
            Some(e) => self.outcome_of(&e.failed, &e.retried),
            None => self.outcome(),
        }
    }

    fn outcome_of(&self, failed: &Option<FlowFailure>, retried: &Option<FlowFailure>) -> FlowState {
        match (failed, retried) {
            (Some(_), _) => FlowState::Failed,
            // roll's stop (a value to give) is the same in every engine.
            (None, _) if self.checkpoints.iter().any(|c| c.step.is_some()) => FlowState::Stopped,
            (None, Some(_)) => FlowState::Flaky,
            (None, None) => FlowState::Passed,
        }
    }

    /// Its runs' outcomes on main's previews in `engine` (`None`: Chromium), oldest first.
    pub fn main_recent(&self, engine: Option<&str>) -> &[FlowState] {
        match engine {
            None => &self.recent,
            Some(e) => self.engine_recent.iter().find(|x| x.engine == e).map_or(&[], |x| x.recent.as_slice()),
        }
    }
}

/// `of`'s first checkpoint in `pages` in `engine` whose replay failed.
fn failing<'a>(pages: &'a [crate::ports::PageShot], of: &FlowRun, engine: Option<&str>) -> Option<&'a crate::ports::PageShot> {
    of.pages_in(engine).iter().find_map(|page| pages.iter().find(|p| p.path == *page).filter(|p| FlowFailure::of(&p.report).is_some()))
}

/// The flows of `ran` (a flows' run in `engine`, in its order) whose replay failed on timing at
/// its first failure (`timing`: a wait or its 20 s ran out while the page was still loading), each
/// with how: what a second run replays once more. A step that can't run never is.
pub fn timed_out<'a>(ran: &'a [FlowRun], pages: &[crate::ports::PageShot], engine: Option<&str>) -> Vec<(&'a FlowRun, FlowFailure)> {
    ran.iter().filter_map(|f| failing(pages, f, engine).filter(|p| p.report.timing).and_then(|p| Some((f, FlowFailure::of(&p.report)?)))).collect()
}

/// A project's flow, as the API answers it.
#[derive(Clone, Debug, Serialize)]
pub struct Flow {
    pub id: String,
    pub name: String,
    /// The page it starts on (a path of the first service's).
    pub page: String,
    pub steps: Vec<FlowStep>,
    /// The steps its recording gave: what an edit is held to.
    pub recorded: Vec<FlowStep>,
    pub from: FlowFrom,
    pub by: String,
    pub at: i64,
    pub changed_by: Option<String>,
    pub changed_at: Option<i64>,
    pub version: i64,
    /// Its typed steps still without a value.
    pub to_give: usize,
    pub last_run: Option<LastRun>,
}

impl Flow {
    /// The values given to its typed steps: masked wherever a preview's words are kept, as
    /// `checks.login`'s are (the app's code can print what it's sent).
    /// A `$NAME` says nothing by itself: what it names is masked where a run reads it.
    pub fn given(&self) -> impl Iterator<Item = String> + '_ {
        self.steps.iter().filter_map(|s| match s {
            FlowStep::Type(_, Some(v)) if crate::settings::var_ref(v).is_none() => Some(v.clone()),
            _ => None,
        })
    }

    /// Which of `services` (a preview of `repo`'s, by name, in order) it replays on: the repo and
    /// service its recording came from (a flow made before they were kept, the first). None on
    /// another repo's preview, or one without that service.
    pub fn service_in<'a>(&self, repo: &str, services: &'a [String]) -> Option<&'a str> {
        if self.from.repo.as_deref().is_some_and(|r| r != repo) {
            return None;
        }
        match self.from.service.as_deref() {
            Some(s) => services.iter().find(|x| *x == s).map(String::as_str),
            None => services.first().map(String::as_str),
        }
    }

    /// As anyone who reads the project's previews lists it: a typed step's value, when one was
    /// given, is only said to be (`{"set": true}`). The project's admins read the values with
    /// the flow itself (`GET …/flows/{flow}`).
    pub fn listed(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        for list in ["steps", "recorded"] {
            for step in v.get_mut(list).and_then(|s| s.as_array_mut()).into_iter().flatten() {
                if let Some(value) = step.get_mut("type").and_then(|t| t.get_mut(1)).filter(|v| v.is_string()) {
                    *value = serde_json::json!({ "set": true });
                }
            }
        }
        v
    }
}

/// A make, change or delete of a flow.
#[derive(Clone, Debug, Serialize)]
pub struct FlowLog {
    pub flow: String,
    pub name: String,
    pub what: String,
    pub by: String,
    pub at: i64,
    pub version: i64,
}

/// What a recording gives a flow: its page, its steps (a checkpoint at the end), and what was
/// left out, in words.
#[derive(Debug, PartialEq)]
pub struct Derived {
    pub page: String,
    pub steps: Vec<FlowStep>,
    pub said: Vec<String>,
}

/// A flow's steps read from a cleaned recording (`recording::clean`'s JSON: its selectors are in
/// roll's grammar already, checked again here). Never a typed value: every typed step comes
/// without one. A password field ends the steps.
pub fn derive(json: &str) -> Result<Derived, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("not a recording: {e}"))?;
    let page = v["path"].as_str().filter(|p| crate::settings::page_path_ok(p)).unwrap_or("/").to_string();
    let mut steps: Vec<FlowStep> = Vec::new();
    let (mut unnamed, mut said, mut cut) = (0usize, Vec::new(), false);
    for e in v["events"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let sel = e["sel"].as_str().filter(|s| selector_ok(s)).map(str::to_string);
        let step = match (e["k"].as_str(), sel) {
            (Some("click"), Some(sel)) => FlowStep::Click(sel),
            (Some("click"), None) => {
                unnamed += 1;
                continue;
            }
            // A password field, named or not (the recorder says one it couldn't name, with no
            // selector), ends the steps for good.
            (Some("input"), sel) if e["pw"].as_u64().unwrap_or(0) != 0 => {
                let field = sel.map_or_else(|| "a password field".to_string(), |sel| format!("the password field {sel}"));
                said.push(format!("it stops before {field}: signing in is checks.login's"));
                break;
            }
            // A run of keystrokes in one field is one step.
            (Some("input"), Some(sel)) if matches!(steps.last(), Some(FlowStep::Type(s, _)) if *s == sel) => continue,
            (Some("input"), Some(sel)) => FlowStep::Type(sel, None),
            (Some("key"), Some(sel)) => match e["key"].as_str().filter(|k| FLOW_KEYS.contains(k)) {
                Some(key) => FlowStep::Press(sel, key.to_string()),
                None => continue,
            },
            // The window's scrolls, the last of a run.
            (Some("scroll"), _) if e["id"].as_u64() == Some(0) => {
                let y = e["y"].as_i64().unwrap_or(0).clamp(0, MAX_SCROLL as i64) as u32;
                if let Some(FlowStep::Scroll(at)) = steps.last_mut() {
                    *at = y;
                    continue;
                }
                FlowStep::Scroll(y)
            }
            _ => continue,
        };
        if steps.len() + 1 >= MAX_FLOW_STEPS {
            cut = true;
            break;
        }
        steps.push(step);
    }
    // A scroll back to the top before anything else is the page as it loads.
    if steps.first() == Some(&FlowStep::Scroll(0)) {
        steps.remove(0);
    }
    if cut {
        said.push(format!("only its first {} steps were kept", MAX_FLOW_STEPS - 1));
    }
    if unnamed > 0 {
        said.push(format!("{unnamed} {} on something roll couldn't name {} left out", if unnamed == 1 { "click" } else { "clicks" }, if unnamed == 1 { "was" } else { "were" }));
    }
    let to_give = steps.iter().filter(|s| matches!(s, FlowStep::Type(_, None))).count();
    if to_give > 0 {
        said.push(format!("{to_give} typed {} to give: roll never keeps what was typed", if to_give == 1 { "value" } else { "values" }));
    }
    steps.push(FlowStep::Shot);
    Ok(Derived { page, steps, said })
}

/// An edit's steps, held to what the recording gave (`recorded`): every step bounded, 30 at
/// most, 1 to 3 checkpoints, and each click, typing, key and scroll one of the recording's, in
/// its order (steps may be taken out, typed values given, waits, checkpoints and assertions
/// added anywhere).
pub fn check_edit(recorded: &[FlowStep], steps: &[FlowStep]) -> Result<(), String> {
    check_steps(steps)?;
    let mut from = recorded.iter().filter_map(FlowStep::action);
    for step in steps {
        let Some(want) = step.action() else { continue };
        if !from.by_ref().any(|a| a == want) {
            return Err(format!("steps: {} isn't one of its recording's, in its order (a flow replays only what was recorded)", serde_json::to_string(step).unwrap_or_default()));
        }
    }
    Ok(())
}

/// A flow's steps as roll replays any: every step bounded and in roll's grammar (a selector the
/// recorder's), 30 at most, 1 to [`MAX_CHECKPOINTS`] checkpoints, and no assertion after the last
/// one. What an edit and a flow made from a Playwright test are held to.
pub fn check_steps(steps: &[FlowStep]) -> Result<(), String> {
    let shots = steps.iter().filter(|s| **s == FlowStep::Shot).count();
    if steps.len() > MAX_FLOW_STEPS || !(1..=MAX_CHECKPOINTS).contains(&shots) || !steps.iter().all(FlowStep::ok) {
        return Err(format!("steps: at most {MAX_FLOW_STEPS}, 1 to {MAX_CHECKPOINTS} of them checkpoints (\"shot\"), each a click, type, press, scroll or wait as the recording gave them, or an assertion: text (1 to {MAX_ASSERT_TEXT} characters), present or absent (a selector), path (a page path)"));
    }
    // The replay ends at its last checkpoint: an assertion after it would never run.
    let last = steps.iter().rposition(|s| *s == FlowStep::Shot).unwrap_or(0);
    if steps.iter().skip(last).any(FlowStep::asserts) {
        return Err("steps: an assertion after the last checkpoint never runs; put a checkpoint after it".into());
    }
    Ok(())
}

/// A page a flow starts on: a path from `/`, no query.
pub fn page_ok(page: &str) -> bool {
    crate::settings::page_path_ok(page) && !page.contains('?')
}


/// A flow checkpoint's page entry (`flow:checkout.2`, or `flow:checkout.2@firefox` in another
/// engine): its flow's name and the checkpoint.
pub fn flow_entry(e: &str) -> Option<(&str, usize)> {
    flow_key(e).map(|f| (f.name, f.k))
}

/// A flow checkpoint's page entry read whole: its flow, the checkpoint, and the engine (`None`:
/// Chromium).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowKey<'a> {
    pub name: &'a str,
    pub k: usize,
    pub engine: Option<&'a str>,
}

pub fn flow_key(e: &str) -> Option<FlowKey<'_>> {
    let rest = e.strip_prefix("flow:")?;
    let (rest, engine) = match rest.split_once('@') {
        Some((rest, b)) if FLOW_BROWSERS.contains(&b) => (rest, Some(b)),
        Some(_) => return None,
        None => (rest, None),
    };
    let (name, k) = rest.rsplit_once('.')?;
    let k: usize = k.parse().ok().filter(|k| (1..=MAX_CHECKPOINTS).contains(k))?;
    crate::settings::state_name_ok(name).then_some(FlowKey { name, k, engine })
}

/// What a screenshot run replays of a flow: its page, its steps up to the first it can't replay
/// (a typed step without a value), and why it stops there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowRun {
    pub name: String,
    pub page: String,
    pub steps: Vec<FlowStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// Its checkpoints, all of them: one cut short is taken where its replay stopped.
    pub checkpoints: usize,
    /// The service it replays on, when it isn't the preview's first (whose run it was until
    /// flows ran on every service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The flow's version these steps are (its history counts only its own version's runs).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version: i64,
}

impl FlowRun {
    /// Its checkpoints' pages in the visual review: `flow:<name>.1` on.
    pub fn pages(&self) -> Vec<String> {
        self.pages_in(None)
    }

    /// Its checkpoints' pages in `engine` (`None`: Chromium; `flow:<name>.1@firefox` on).
    pub fn pages_in(&self, engine: Option<&str>) -> Vec<String> {
        let at = engine.map(|b| format!("@{b}")).unwrap_or_default();
        (1..=self.checkpoints).map(|k| format!("flow:{}.{k}{at}", self.name)).collect()
    }

    /// What its `k`th checkpoint's picture shows, as a digest: its page and the steps replayed
    /// up to it (where it stops short, why), the flows replayed before it in the same run (`before`,
    /// whole: the data it starts on is what they left), whether it ran on a copy of the data, and
    /// the engine (`None`: Chromium, whose digests stay as they were before other engines).
    /// A change's checkpoint is compared only with main's of the same digest; a step edited after
    /// it, a flow renamed, or one before it added, edited or taken out, isn't the change's.
    pub fn digest(&self, k: usize, before: &[FlowRun], on_copy: bool, engine: Option<&str>) -> String {
        use roll_crypto::sha2::Digest as _;
        let mut shots = 0;
        let upto: Vec<&FlowStep> = self
            .steps
            .iter()
            .take_while(|s| {
                if **s == FlowStep::Shot {
                    shots += 1;
                }
                shots < k
            })
            .collect();
        let stop = (shots < k).then_some(self.stop.as_deref()).flatten();
        let earlier: Vec<_> = before.iter().map(|f| (&f.page, &f.steps, &f.stop, f.checkpoints)).collect();
        let json = match engine {
            None => serde_json::to_string(&(&self.page, upto, stop, earlier, on_copy)),
            Some(b) => serde_json::to_string(&(&self.page, upto, stop, earlier, on_copy, b)),
        };
        hex::encode(&roll_crypto::sha2::Sha256::digest(json.unwrap_or_default().as_bytes())[..12])
    }

    pub fn of(name: &str, page: &str, steps: &[FlowStep]) -> FlowRun {
        FlowRun::replayed(name, page, steps, true)
    }

    /// As [`FlowRun::of`], for a preview that isn't given the flows' values (`given`: false, a
    /// fork's: its code would get what's typed, as `checks.login` signs a fork's run in with
    /// nothing): it stops before a typed step with a value too.
    pub fn replayed(name: &str, page: &str, steps: &[FlowStep], given: bool) -> FlowRun {
        let mut run = FlowRun { name: name.to_string(), page: page.to_string(), steps: Vec::new(), stop: None, checkpoints: checkpoints(steps), service: None, version: 0 };
        for s in steps.iter().filter(|s| s.ok()) {
            match s {
                FlowStep::Type(sel, None) => run.stop = Some(format!("type {sel}: its value wasn't kept; give one in the flow")),
                FlowStep::Type(sel, Some(_)) if !given => run.stop = Some(format!("type {sel}: a fork's preview isn't given the flow's values")),
                _ => {}
            }
            if run.stop.is_some() {
                break;
            }
            run.steps.push(s.clone());
        }
        run
    }

    /// Where its `k`th checkpoint is in its steps as listed (1 on, checkpoints counted): the step a
    /// checkpoint that wasn't taken fails at.
    pub fn checkpoint_step(&self, k: usize) -> u32 {
        let mut shots = 0;
        for (i, s) in self.steps.iter().enumerate() {
            if *s == FlowStep::Shot {
                shots += 1;
                if shots == k {
                    return i as u32 + 1;
                }
            }
        }
        // Past where it stops (a value to give): its stop.
        self.steps.len() as u32 + 1
    }
}

/// Each flow's result on a change's preview, from its checkpoints' pages (`flow:<name>.<n>`, as
/// [`crate::store::Store::page_checks`] reads them), by name and engine (each engine's replay a
/// result of its own, Chromium's first): failed at its first checkpoint whose replay failed, unless
/// main's replay of the same steps in the same engine failed there at the same step the same way
/// (broken on main); stopped where roll stopped it; flaky where it passed on a second try after
/// failing on timing; else passed.
pub fn results(pages: &[crate::PageCheck]) -> Vec<FlowResult> {
    type ByFlow<'a> = std::collections::BTreeMap<(&'a str, Option<&'a str>), Vec<(usize, &'a crate::PageCheck)>>;
    let mut by: ByFlow = Default::default();
    for p in pages {
        if let Some(f) = flow_key(&p.path) {
            by.entry((f.name, f.engine)).or_default().push((f.k, p));
        }
    }
    by.into_iter()
        .map(|((name, engine), mut checkpoints)| {
            checkpoints.sort_by_key(|(k, _)| *k);
            let failing = checkpoints.iter().find_map(|(_, p)| Some((p, FlowFailure { step: p.step_at?, why: p.step.clone()? })));
            let stopped = checkpoints.iter().find(|(_, p)| p.step.is_some());
            // Every checkpoint of a flow tried twice says so: the second try's pictures.
            let retried = checkpoints.iter().find_map(|(_, p)| p.retried.clone());
            // Not replayed at this head: its checkpoints are an earlier head's.
            let kept_from = checkpoints.iter().find_map(|(_, p)| p.kept_from.clone());
            let result = |state, failed, page, stop, retried| FlowResult { name: name.to_string(), engine: engine.map(str::to_string), state, failed, page, stop, retried, steady_on_main: None, kept_from: kept_from.clone(), kept_why: kept_from.as_ref().map(|_| KeptWhy::Unchanged), replayed_why: None, sign_in: None, quarantined: None };
            match (failing, stopped) {
                (Some((p, failure)), _) => {
                    let on_main = p.against.as_ref().and_then(|a| a.flow_main.as_ref()).is_some_and(|main| main.as_ref() == Some(&failure));
                    // Main's same failure at a sign-in, signed out: what's missing is a sign-in.
                    let state = match (on_main, p.signin) {
                        (true, true) => FlowState::NeedsSignIn,
                        (true, false) => FlowState::BrokenOnMain,
                        (false, _) => FlowState::Failed,
                    };
                    result(state, Some(failure), Some(p.path.clone()), None, retried)
                }
                (None, Some((_, p))) => result(FlowState::Stopped, None, Some(p.path.clone()), p.step.clone(), retried),
                (None, None) if retried.is_some() => result(FlowState::Flaky, None, None, None, retried),
                (None, None) => result(FlowState::Passed, None, None, None, None),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    /// What a flow types is in no reason it failed for, however short it is (a mask leaves out
    /// under 6 characters); a reason without it stays as it was.
    #[test]
    fn a_reason_never_quotes_what_its_flow_types() {
        let typed = ["ada", "1234", "Ada Lovelace", ""];
        for (why, said) in [
            ("text \"Welcome, Ada\" isn't on the page", "the text it expects isn't on the page"),
            ("path is /u/ada: it's /login", "it's on another path than the one it expects"),
            ("path is /orders: it's /u/1234", "it's on another path than the one it expects"),
            ("path is /orders: it's /u/ada%20lovelace", "it's on another path than the one it expects"),
            ("present [title=\"ada: hi\"]: nothing shown matches", "present: nothing shown matches"),
            ("text \"Order placed\" isn't on the page", "text \"Order placed\" isn't on the page"),
            ("path is /orders: it's /cart", "path is /orders: it's /cart"),
            ("click #pay: nothing matched", "click #pay: nothing matched"),
            ("its 20 s were up", "its 20 s were up"),
            ("path is /orders: it's /u/ada-lovelace", "it's on another path than the one it expects"),
            ("the page broke while it was taken: no page at /u/ada", "the page broke while it was taken"),
            ("the page broke while it was taken: Target closed", "the page broke while it was taken: Target closed"),
        ] {
            assert_eq!(super::why_untyped(why.into(), &typed), said);
        }
        // Cut, a reason may end inside what was typed: none of its words stay.
        let kept = |why: String| why.chars().take(super::WHY_MAX).collect::<String>();
        let long = "x".repeat(190);
        assert_eq!(super::why_untyped(kept(format!("click #{long}ada: nothing matched")), &["adalovelace"]), "click: it couldn't be done");
        assert_eq!(super::why_untyped(kept(format!("text \"{long}adalovelace\" isn't on the page")), &["adalovelace"]), "the text it expects isn't on the page");
        assert_eq!(super::why_untyped(format!("path is /u: it's /{}ada", "x".repeat(96)), &["adalovelace"]), "it's on another path than the one it expects");
    }

    /// A password field the recorder couldn't name still ends a flow there (signing in is
    /// `checks.login`'s): the cleaner keeps it unnamed, and nothing after it is a step.
    #[test]
    fn an_unnamed_password_field_ends_the_flow() {
        let rec = serde_json::json!({ "v": 1, "path": "/login", "at": 3000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" }] },
            { "k": "click", "t": 500, "x": 1, "y": 1, "sel": "#user" },
            // As the recorder sends one it can't name, and as a recorder that sent words would.
            { "k": "input", "t": 1000, "sel": "", "pw": 1 },
            { "k": "input", "t": 1100, "sel": "[aria-label=\"secret\"]", "pw": 1 },
            { "k": "click", "t": 2000, "x": 1, "y": 1, "sel": "#after-the-password" },
        ] });
        let json = crate::recording::clean(rec.to_string().as_bytes(), None, &[], false).unwrap();
        let d = super::derive(&json).unwrap();
        assert_eq!(d.steps, vec![super::FlowStep::Click("#user".into()), super::FlowStep::Shot]);
        assert!(d.said.iter().any(|s| s.contains("a password field")), "{:?}", d.said);
    }

    /// The team adds assertions anywhere in a flow's steps, but each stays bounded: literal
    /// words of 100 characters at most, a selector in the recorder's grammar, a page path.
    #[test]
    fn assertions_go_anywhere_and_stay_bounded() {
        use super::FlowStep::*;
        let recorded = vec![Click("#add".into()), Click("#pay".into()), Shot];
        let mut steps = vec![Present("#add".into()), Click("#add".into()), Text("Added to cart".into()), Click("#pay".into()), Absent("[data-testid=\"error\"]".into()), Path("/orders".into()), Shot];
        assert_eq!(super::check_edit(&recorded, &steps), Ok(()));
        for bad in [Text("x".repeat(101)), Text("   ".into()), Text("line\nbreak".into()), Present("[onclick=\"alert(1)\"]".into()), Absent("div:has(script)".into()), Path("/orders?x=1".into()), Path("https://elsewhere.dev/".into())] {
            steps[2] = bad.clone();
            assert!(super::check_edit(&recorded, &steps).is_err(), "{bad:?}");
        }
    }

    /// A service's flows are shared out in order, each run up to its page budget, so a flow's run
    /// and the flows before it there (its digest) never move for a flow added after it; another
    /// service's flows never share a run with them.
    #[test]
    fn flows_share_out_in_order_and_a_later_flow_never_moves_an_earlier_one() {
        use super::{FlowRun, FlowStep::Shot, MAX_CHECKPOINTS, MAX_FLOW_PAGES, MAX_FLOW_RUNS, RUN_PAGES};
        let flow = |n: usize, shots: usize, svc: Option<&str>| FlowRun { service: svc.map(str::to_string), ..FlowRun::of(&format!("f{n}"), "/", &vec![Shot; shots]) };
        // A project at its limits, its flows of 4 checkpoints and one of 5 among them.
        let mut flows: Vec<FlowRun> = (0..MAX_FLOW_PAGES / 4 - 1).map(|n| flow(n, if n == 7 { MAX_CHECKPOINTS } else { 4 }, None)).collect();
        let shares = super::shares(&flows);
        let runs = shares.iter().max().unwrap() + 1;
        assert!(runs <= MAX_FLOW_RUNS, "{runs} runs");
        for s in 0..runs {
            let pages: usize = flows.iter().zip(&shares).filter(|(_, x)| **x == s).map(|(f, _)| f.checkpoints).sum();
            assert!(pages <= RUN_PAGES, "share {s}: {pages}");
        }
        assert!(shares.windows(2).all(|w| w[0] <= w[1]), "in order: {shares:?}");
        let before = super::before_in_run(&flows, 12);
        flows.push(flow(999, 1, None));
        flows.insert(20, flow(998, 1, Some("api")));
        assert_eq!(super::shares(&flows)[..12], shares[..12]);
        assert_eq!(super::before_in_run(&flows, 12), before);
        assert!(super::before_in_run(&flows, 21).iter().all(|f| f.service.is_none()), "another service's flow is never before it");
    }

    /// Whoever reads the project's previews lists its flows without the values given to their
    /// typed steps: only that one is set.
    #[test]
    fn a_listed_flow_says_a_given_value_is_set_without_it() {
        use super::FlowStep::*;
        let from = super::FlowFrom { preview: "pv_1".into(), repo: None, service: None, session: None, note: None, spec: None };
        let steps = vec![Type("#email".into(), Some("ada@example.com".into())), Type("#name".into(), None), Shot];
        let flow = super::Flow { id: "pvf_1".into(), name: "checkout".into(), page: "/".into(), recorded: steps.clone(), steps, from, by: "ada".into(), at: 0, changed_by: None, changed_at: None, version: 2, to_give: 1, last_run: None };
        let listed = flow.listed();
        assert!(!listed.to_string().contains("ada@example.com"), "{listed}");
        assert_eq!(listed["steps"], serde_json::json!([{ "type": ["#email", { "set": true }] }, { "type": ["#name", null] }, "shot"]));
    }
}

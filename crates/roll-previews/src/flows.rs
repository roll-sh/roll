//! Flows: recorded sessions as regression tests (docs/previews.md, "Flows: recorded sessions as
//! regression tests"). A team member's cleaned session replay becomes a flow's steps here, on the
//! server; an edit is held to what the recording gave; and a screenshot run is handed each flow's
//! steps up to the first one it can't replay.

use crate::recording::{FLOW_KEYS, selector_ok};
use serde::{Deserialize, Serialize};

/// The most flows a project keeps, steps in one, and checkpoints in one.
pub const MAX_FLOWS: usize = 5;
pub const MAX_FLOW_STEPS: usize = 30;
pub const MAX_CHECKPOINTS: usize = 3;
/// The furthest a `scroll` step goes, and the longest `wait`.
const MAX_SCROLL: u32 = 100_000;
const MAX_WAIT: u32 = 5000;

/// One step of a flow: `{"click": sel}`, `{"type": [sel, text | null]}` (`null`: the value was
/// never kept), `{"press": [sel, key]}`, `{"scroll": y}`, `{"wait": ms}`, or `"shot"` (a
/// checkpoint).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowStep {
    Click(String),
    Type(String, Option<String>),
    Press(String, String),
    Scroll(u32),
    Wait(u32),
    Shot,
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
        }
    }

    /// What it does to the page, value aside: a click, typing or key on its element, or a scroll.
    /// Waits and checkpoints do nothing to it.
    fn action(&self) -> Option<(&'static str, &str, u32)> {
        match self {
            FlowStep::Click(sel) => Some(("click", sel, 0)),
            FlowStep::Type(sel, _) => Some(("type", sel, 0)),
            FlowStep::Press(sel, key) => Some(("press", sel, FLOW_KEYS.iter().position(|k| k == key).unwrap_or(0) as u32)),
            FlowStep::Scroll(y) => Some(("scroll", "", *y)),
            FlowStep::Wait(_) | FlowStep::Shot => None,
        }
    }
}

/// Where a flow was made from: a kept session or a note's replay, on one of the project's previews.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowFrom {
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A flow's last run: on which preview and head, when, and what each checkpoint said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    pub preview: String,
    pub head: String,
    pub at: i64,
    pub checkpoints: Vec<CheckpointRun>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointRun {
    /// Its page in the visual review (`flow:<name>.<n>`).
    pub page: String,
    /// The step its replay stopped at, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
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
            (Some("input"), Some(sel)) if e["pw"].as_u64().unwrap_or(0) != 0 => {
                said.push(format!("it stops before the password field {sel}: signing in is github.login's"));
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
/// its order (steps may be taken out, typed values given, waits and checkpoints added).
pub fn check_edit(recorded: &[FlowStep], steps: &[FlowStep]) -> Result<(), String> {
    let shots = steps.iter().filter(|s| **s == FlowStep::Shot).count();
    if steps.len() > MAX_FLOW_STEPS || !(1..=MAX_CHECKPOINTS).contains(&shots) || !steps.iter().all(FlowStep::ok) {
        return Err(format!("steps: at most {MAX_FLOW_STEPS}, 1 to {MAX_CHECKPOINTS} of them checkpoints (\"shot\"), each a click, type, press, scroll or wait as the recording gave them"));
    }
    let mut from = recorded.iter().filter_map(FlowStep::action);
    for step in steps {
        let Some(want) = step.action() else { continue };
        if !from.by_ref().any(|a| a == want) {
            return Err(format!("steps: {} isn't one of its recording's, in its order (a flow replays only what was recorded)", serde_json::to_string(step).unwrap_or_default()));
        }
    }
    Ok(())
}


/// A flow checkpoint's page entry (`flow:checkout.2`): its flow's name and the checkpoint.
pub fn flow_entry(e: &str) -> Option<(&str, usize)> {
    let (name, k) = e.strip_prefix("flow:")?.rsplit_once('.')?;
    let k: usize = k.parse().ok().filter(|k| (1..=MAX_CHECKPOINTS).contains(k))?;
    crate::settings::state_name_ok(name).then_some((name, k))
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
}

impl FlowRun {
    /// Its checkpoints' pages in the visual review: `flow:<name>.1` on.
    pub fn pages(&self) -> Vec<String> {
        (1..=self.checkpoints).map(|k| format!("flow:{}.{k}", self.name)).collect()
    }

    pub fn of(name: &str, page: &str, steps: &[FlowStep]) -> FlowRun {
        let checkpoints = steps.iter().filter(|s| **s == FlowStep::Shot).count().min(MAX_CHECKPOINTS);
        let mut run = FlowRun { name: name.to_string(), page: page.to_string(), steps: Vec::new(), stop: None, checkpoints };
        for s in steps.iter().filter(|s| s.ok()) {
            if let FlowStep::Type(sel, None) = s {
                run.stop = Some(format!("type {sel}: its value wasn't kept; give one in the flow"));
                break;
            }
            run.steps.push(s.clone());
        }
        run
    }
}


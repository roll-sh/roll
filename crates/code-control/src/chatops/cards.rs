//! An agent thread as chat cards: its live status (title, state, the latest run's steps, links)
//! and the requests it waits on (approvals as buttons, questions as selects), and turning a
//! click back into the request's answer. Platform-neutral: `code_chat` renders them for Slack
//! and Discord.

use crate::Code;
use agent_proto::{Entity, NodeBody, NodeStatus, Request, RequestBody, RequestStatus, Run, RunStatus, Thread, ThreadStatus};
use code_chat::card::{Choice, ChoiceStyle, Link, QuestionView, RequestCard, RequestKind, StatusCard, Tone};
use code_sql::params;
use serde_json::{Value, json};

/// Steps of the latest run shown on a status card.
const STEPS: usize = 6;
/// Records of a thread read for its card (the newest).
const READ: i64 = 400;

/// What a thread's cards are made of.
#[derive(Clone, Debug)]
pub(crate) struct ThreadView {
    pub machine_id: String,
    pub thread: Thread,
    /// Its newest run.
    pub run: Option<Run>,
    /// The newest run's tool calls and subagents, oldest first: (title, status).
    pub steps: Vec<(String, NodeStatus)>,
    /// Every request of the thread the mirror has (pending and resolved).
    pub requests: Vec<Request>,
}

/// Read a thread of `owner_id` on `machine_id` from the mirror. `None` until the daemon sent it.
pub(crate) fn view(code: &Code, owner_id: &str, machine_id: &str, thread: &str) -> crate::Result<Option<ThreadView>> {
    let db = code.db.sql();
    let Some(Entity::Thread(t)) = crate::agents::store::mirrored(db, machine_id, agent_proto::EntityKind::Thread, thread)? else { return Ok(None) };
    let rows: Vec<String> = db.query(
        "SELECT json FROM agent_entities WHERE owner_id = ? AND machine_id = ? AND thread = ? AND kind IN ('run', 'node', 'request') ORDER BY seq DESC LIMIT ?",
        params![owner_id, machine_id, thread, READ],
        |r| r.get(0),
    )?;
    let (mut runs, mut nodes, mut requests) = (Vec::new(), Vec::new(), Vec::new());
    for j in rows {
        match serde_json::from_str::<Entity>(&j) {
            Ok(Entity::Run(r)) => runs.push(r),
            Ok(Entity::Node(n)) => nodes.push(n),
            Ok(Entity::Request(r)) => requests.push(r),
            _ => {}
        }
    }
    let run = runs.into_iter().max_by_key(|r| r.ordinal);
    let mut steps: Vec<_> = nodes
        .into_iter()
        .filter(|n| run.as_ref().is_some_and(|r| r.id == n.run))
        .filter_map(|n| {
            let title = match &n.body {
                NodeBody::Tool(c) => c.title.clone(),
                NodeBody::Subagent { agent, .. } => format!("{agent} (subagent)"),
                _ => return None,
            };
            Some((n.started_at, n.ordinal, title, n.status))
        })
        .collect();
    steps.sort_by_key(|s| (s.0, s.1));
    requests.sort_by_key(|r: &Request| r.created_at);
    Ok(Some(ThreadView { machine_id: machine_id.to_string(), thread: t, run, steps: steps.into_iter().map(|s| (s.2, s.3)).collect(), requests }))
}

/// How a followed thread ended, once it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Done,
    Failed,
    Stopped,
}

impl ThreadView {
    /// The thread's work is over: it ran, nothing runs or waits now, and its newest run ended.
    pub fn ended(&self) -> Option<Ended> {
        let t = &self.thread;
        if matches!(t.status, ThreadStatus::Starting | ThreadStatus::Running | ThreadStatus::Waiting) || t.active_run.is_some() || t.pending_requests > 0 {
            return None;
        }
        if t.status == ThreadStatus::Error {
            return Some(Ended::Failed);
        }
        match self.run.as_ref()?.status {
            RunStatus::Completed => Some(Ended::Done),
            RunStatus::Failed => Some(Ended::Failed),
            RunStatus::Interrupted | RunStatus::Cancelled | RunStatus::RolledBack => Some(Ended::Stopped),
            _ => None,
        }
    }

    /// What steps and templates see (`steps.<id>.…`).
    pub fn output(&self) -> Value {
        json!({
            "machine": self.machine_id,
            "thread": self.thread.id,
            "title": self.thread.title,
            "status": match self.ended() { Some(Ended::Done) => "done", Some(Ended::Failed) => "failed", Some(Ended::Stopped) => "stopped", None => "running" },
            "change": self.thread.change.as_ref().map(|c| json!({ "repo": c.repo, "number": c.number, "url": c.url, "status": c.status })),
            "error": self.thread.error,
        })
    }
}

/// Where the thread opens in the dashboard.
pub(crate) fn thread_url(web: &str, owner: &str, thread: &str) -> String {
    format!("{}/dashboard/agents/{thread}?owner={owner}", web.trim_end_matches('/'))
}

/// The thread's live status card.
/// `web` is the dashboard's URL (`Config::web_url`).
pub(crate) fn status(web: &str, owner: &str, v: &ThreadView) -> StatusCard {
    let t = &v.thread;
    let (tone, word) = match (v.ended(), t.status) {
        (Some(Ended::Done), _) => (Tone::Done, "Done"),
        (Some(Ended::Failed), _) => (Tone::Failed, "Failed"),
        (Some(Ended::Stopped), _) => (Tone::Info, "Stopped"),
        (None, ThreadStatus::Waiting) => (Tone::Waiting, "Waiting on you"),
        (None, ThreadStatus::Idle) if t.run_count == 0 => (Tone::Running, "Starting"),
        (None, ThreadStatus::Starting) => (Tone::Running, "Starting"),
        (None, _) => (Tone::Running, "Running"),
    };
    let n = v.steps.len();
    let mut status = match n {
        0 => word.to_string(),
        1 => format!("{word} · 1 step"),
        n => format!("{word} · {n} steps"),
    };
    if let Some(a) = t.activity.as_ref().filter(|_| v.ended().is_none()) {
        status.push_str(&format!(" · {}", one_line(a, 80)));
    }
    let lines = v
        .steps
        .iter()
        .skip(n.saturating_sub(STEPS))
        .map(|(title, s)| {
            let mark = match s {
                NodeStatus::Completed => "✓",
                NodeStatus::Failed => "✗",
                NodeStatus::Interrupted => "–",
                NodeStatus::Running | NodeStatus::Waiting => "…",
            };
            format!("{mark} {}", one_line(title, 120))
        })
        .collect();
    let mut links = vec![Link { label: "Open in roll".into(), url: thread_url(web, owner, t.id.as_str()) }];
    if let Some(c) = &t.change {
        links.push(Link { label: format!("{}#{}", c.repo, c.number), url: c.url.clone() });
    }
    let footer = match (v.ended(), &t.error) {
        (Some(Ended::Failed), Some(e)) => Some(one_line(e, 300)),
        _ => t.change.as_ref().and_then(|c| c.detail.clone()),
    };
    StatusCard { title: one_line(&t.title, 150), tone, status, lines, links, footer }
}

fn one_line(s: &str, max: usize) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max { s } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// A choice's value: the card and what was picked (`r:<card>:<pick>`), at most 100 bytes so it
/// fits Discord's custom ids.
fn value(card: &str, pick: &str) -> String {
    format!("r:{card}:{pick}")
}

/// What a value names: the card, and the pick (`d<i>` a decision, `s` submit, `t` free text).
pub(crate) fn parse_value(v: &str) -> Option<(&str, &str)> {
    let rest = v.strip_prefix("r:")?;
    let (card, pick) = rest.split_once(':')?;
    Some((card, pick))
}

/// What a card says when it can't show what a yes would do.
const UNSEEN: &str = "Not all of it is shown here. Open the thread in roll to see it, and answer there.";

fn yes(d: agent_proto::Decision) -> bool {
    matches!(d, agent_proto::Decision::Accept | agent_proto::Decision::AcceptForSession)
}

/// The decision a pick (`d<i>`) names.
fn decision(a: &agent_proto::Approval, pick: &str) -> Option<agent_proto::Decision> {
    a.decisions.get(pick.strip_prefix('d')?.parse::<usize>().ok()?).copied()
}

fn decision_label(d: agent_proto::Decision) -> (&'static str, ChoiceStyle) {
    match d {
        agent_proto::Decision::Accept => ("Approve", ChoiceStyle::Primary),
        agent_proto::Decision::AcceptForSession => ("Approve for session", ChoiceStyle::Default),
        agent_proto::Decision::Decline => ("Decline", ChoiceStyle::Default),
        agent_proto::Decision::Cancel => ("Stop", ChoiceStyle::Danger),
    }
}

/// What a card says of an approval below its title, and whether that's all a yes allows. A file
/// change's names don't say what changes, and another tool's input isn't said.
pub(crate) fn said(a: &agent_proto::Approval) -> (Vec<String>, bool) {
    use agent_proto::ApprovalAction;
    let command = a.command.as_deref().filter(|c| !c.trim().is_empty());
    let mut lines: Vec<String> = command.iter().map(|c| c.to_string()).collect();
    lines.extend(a.cwd.iter().filter(|_| command.is_some()).map(|d| format!("in {d}")));
    lines.extend(a.files.iter().map(|f| f.path.clone()));
    lines.extend(a.reason.clone());
    lines.extend(for_session(a).map(|s| format!("for the session: {s}")));
    // What an agent sends beside its command, when it's the command again or says nothing of what runs.
    let is = |v: &Value, s: &Option<String>| v.as_str().is_some_and(|v| Some(v) == s.as_deref());
    let known = |k: &str, v: &Value| {
        v.is_null()
            || command.is_some()
                && match k {
                    "command" => is(v, &a.command),
                    "cwd" => is(v, &a.cwd),
                    "action" => is(v, &a.tool),
                    "resources" => texts(v).map(|l| l.join("\n")) == a.command,
                    "save" => texts(v).is_some(),
                    "description" | "timeout" => true,
                    _ => false,
                }
    };
    let input = match &a.input {
        Value::Null => true,
        Value::Object(o) => o.iter().all(|(k, v)| known(k, v)),
        _ => false,
    };
    // A command that isn't said is one nobody can approve here.
    let runs = command.is_some() || !matches!(a.action, ApprovalAction::Command);
    let title = command.is_some() || one_line(&a.title, 150) == one_line(&a.title, usize::MAX);
    (lines, input && runs && title && a.files.is_empty() && !matches!(a.action, ApprovalAction::FileChange | ApprovalAction::Plan))
}

/// What OpenCode lets through after a yes for the session, for a command.
pub(crate) fn for_session(a: &agent_proto::Approval) -> Option<String> {
    a.command.as_ref().and_then(|_| texts(&a.input["save"])).filter(|l| !l.is_empty()).map(|l| l.join(", "))
}

fn texts(v: &Value) -> Option<Vec<&str>> {
    v.as_array()?.iter().map(Value::as_str).collect()
}

/// A pending request as a card with buttons (approvals) or selects (questions). An approval the card
/// can't show whole has no yes on it: the thread's own card links to it in roll. "Approve for session"
/// is on it only when the agent says what that lets through ([`for_session`]): most let through every
/// later command or change, which no card says.
pub(crate) fn request(card_id: &str, r: &Request) -> RequestCard {
    match &r.body {
        RequestBody::Approval(a) => {
            let (lines, all) = said(a);
            let choices = a
                .decisions
                .iter()
                .enumerate()
                .filter(|(_, d)| **d != agent_proto::Decision::AcceptForSession || for_session(a).is_some())
                .map(|(i, d)| {
                    let (label, style) = decision_label(*d);
                    Choice { label: label.into(), value: value(card_id, &format!("d{i}")), style }
                })
                .collect();
            let mut card = RequestCard { title: one_line(&a.title, 150), detail: Some(lines.join("\n")).filter(|d| !d.is_empty()), kind: RequestKind::Approval { choices } };
            if !all || !card.is_whole() {
                let start = code_chat::card::start_of(&card.detail.take().unwrap_or_default());
                card.detail = Some(format!("{UNSEEN}\n\n{start}"));
                if let RequestKind::Approval { choices } = &mut card.kind {
                    choices.retain(|c| parse_value(&c.value).and_then(|(_, pick)| decision(a, pick)).is_some_and(|d| !yes(d)));
                }
            }
            card
        }
        RequestBody::Questions { questions } => RequestCard {
            title: match questions.as_slice() {
                [q] => one_line(&q.question, 150),
                qs => format!("{} questions", qs.len()),
            },
            detail: None,
            kind: RequestKind::Questions {
                questions: questions
                    .iter()
                    .map(|q| QuestionView {
                        id: q.id.clone(),
                        header: q.header.clone(),
                        text: q.question.clone(),
                        options: q.options.iter().enumerate().map(|(i, o)| Choice { label: o.label.clone(), value: i.to_string(), style: ChoiceStyle::Default }).collect(),
                        multi: q.multi,
                    })
                    .collect(),
                submit: Choice { label: "Submit".into(), value: value(card_id, "s"), style: ChoiceStyle::Primary },
            },
        },
    }
}

/// A card once its request is answered (here or anywhere else).
pub(crate) fn answered(r: &Request, by: &str, answer: &str) -> RequestCard {
    let title = match &r.body {
        RequestBody::Approval(a) => one_line(&a.title, 150),
        RequestBody::Questions { questions } => questions.first().map(|q| one_line(&q.question, 150)).unwrap_or_default(),
    };
    RequestCard { title, detail: None, kind: RequestKind::Answered { by: by.into(), answer: answer.into() } }
}

/// What a resolved request's answer was, in a few words.
pub(crate) fn answer_text(r: &Request) -> String {
    match &r.response {
        Some(agent_proto::Response::Decision { decision, .. }) => decision_label(*decision).0.to_string(),
        Some(agent_proto::Response::Answers { answers }) => one_line(&answers.values().cloned().collect::<Vec<_>>().join("; "), 200),
        _ if r.status == RequestStatus::Cancelled => "cancelled".into(),
        _ => "answered".into(),
    }
}

/// The answer a click makes: `pick` from the value, `picked` the selects' values by question id
/// (option indexes, or free text). Also the answer in words, for the card.
pub(crate) fn response(r: &Request, pick: &str, picked: &[(String, Vec<String>)]) -> std::result::Result<(Value, String), String> {
    match &r.body {
        RequestBody::Approval(a) => {
            let d = decision(a, pick).ok_or("not one of the request's decisions")?;
            // A card from an older roll has a yes on it whatever it shows.
            if yes(d) && !matches!(request("", r).kind, RequestKind::Approval { choices } if choices.iter().any(|c| parse_value(&c.value) == Some(("", pick)))) {
                return Err(UNSEEN.into());
            }
            Ok((json!({ "type": "decision", "decision": d }), decision_label(d).0.to_string()))
        }
        RequestBody::Questions { questions } => {
            if pick != "s" && pick != "t" {
                return Err("not an answer".into());
            }
            let mut answers = serde_json::Map::new();
            for q in questions {
                let got = picked.iter().find(|(id, _)| id == &q.id).map(|(_, v)| v.as_slice()).unwrap_or_default();
                let labels: Vec<String> = if q.options.is_empty() {
                    got.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
                } else {
                    got.iter().filter_map(|i| i.parse::<usize>().ok()).filter_map(|i| q.options.get(i)).map(|o| o.label.clone()).collect()
                };
                if labels.is_empty() {
                    return Err(format!("answer \"{}\" first", one_line(&q.header, 60)));
                }
                answers.insert(q.id.clone(), Value::String(labels.join(", ")));
            }
            let words = answers.values().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
            Ok((json!({ "type": "answers", "answers": answers }), one_line(&words, 200)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_proto::{Approval, Question, QuestionOption};

    fn req(body: RequestBody) -> Request {
        serde_json::from_value(json!({
            "id": "req_1", "thread": "thr_1", "run": "run_1", "node": "nod_1", "status": "pending",
            "body": serde_json::to_value(&body).unwrap(), "created_at": 1
        }))
        .unwrap()
    }

    fn view(thread: Value, run: &str, steps: usize) -> ThreadView {
        let run: Run = serde_json::from_value(json!({ "id": "run_1", "thread": "thr_1", "ordinal": 1, "provider": "codex", "status": run, "prompt": "p", "requested_at": 1 })).unwrap();
        let steps = (0..steps).map(|i| (format!("step {i}"), if i % 2 == 0 { NodeStatus::Completed } else { NodeStatus::Failed })).collect();
        ThreadView { machine_id: "mch_1".into(), thread: serde_json::from_value(thread).unwrap(), run: Some(run), steps, requests: vec![] }
    }

    fn thread(status: &str, extra: Value) -> Value {
        let mut t = json!({
            "id": "thr_1", "project": "prj_1", "title": "Fix   the\nlogin test", "provider": "codex", "model": null, "runtime_mode": "ask",
            "interaction_mode": "default", "cwd": "/x", "status": status, "run_count": 1, "pending_requests": 0, "created_at": 1, "updated_at": 1
        });
        t.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        t
    }

    #[test]
    fn status_cards_say_where_the_thread_is_and_link_its_change() {
        let running = view(thread("running", json!({ "active_run": "run_1", "activity": "running npm test" })), "running", 9);
        let card = status("https://roll.sh/", "acme", &running);
        assert_eq!((card.tone, card.title.as_str()), (Tone::Running, "Fix the login test"));
        assert_eq!(card.status, "Running · 9 steps · running npm test");
        assert_eq!(card.lines.len(), STEPS, "the newest steps");
        assert_eq!(card.lines.last().unwrap(), "✓ step 8");
        assert_eq!(card.links[0].url, "https://roll.sh/dashboard/agents/thr_1?owner=acme");
        assert_eq!(running.ended(), None);

        let change = json!({ "change": { "repo": "acme/app", "number": 7, "status": "ready", "url": "https://roll.sh/acme/app/changes/7", "detail": "2 checks passed" } });
        let done = view(thread("idle", change), "completed", 1);
        let card = status("https://roll.sh", "acme", &done);
        assert_eq!((done.ended(), card.tone, card.status.as_str()), (Some(Ended::Done), Tone::Done, "Done · 1 step"));
        assert_eq!((card.links[1].label.as_str(), card.links[1].url.as_str()), ("acme/app#7", "https://roll.sh/acme/app/changes/7"));
        assert_eq!(card.footer.as_deref(), Some("2 checks passed"));
        assert_eq!(done.output()["change"]["url"], "https://roll.sh/acme/app/changes/7");

        let failed = view(thread("error", json!({ "error": "the provider exited" })), "failed", 0);
        let card = status("https://roll.sh", "acme", &failed);
        assert_eq!((failed.ended(), card.tone, card.footer.as_deref()), (Some(Ended::Failed), Tone::Failed, Some("the provider exited")));
        let waiting = view(thread("waiting", json!({ "active_run": "run_1", "pending_requests": 1 })), "waiting", 0);
        assert_eq!((waiting.ended(), status("w", "o", &waiting).status.as_str()), (None, "Waiting on you"));
        let stopped = view(thread("idle", json!({})), "interrupted", 0);
        assert_eq!(stopped.ended(), Some(Ended::Stopped));
    }

    #[test]
    fn questions_become_selects_and_need_every_answer() {
        let r = req(RequestBody::Questions {
            questions: vec![
                Question { id: "db".into(), header: "Database".into(), question: "Which one?".into(), options: vec![QuestionOption { label: "Postgres".into(), description: None }, QuestionOption { label: "SQLite".into(), description: None }], multi: false },
                Question { id: "why".into(), header: "Why".into(), question: "Why?".into(), options: vec![], multi: false },
            ],
        });
        let card = request("chr_y", &r);
        let RequestKind::Questions { questions, submit } = &card.kind else { panic!() };
        assert_eq!(questions[0].options[1].value, "1");
        assert_eq!(parse_value(&submit.value), Some(("chr_y", "s")));
        assert_eq!(response(&r, "s", &[("db".into(), vec!["1".into()])]).unwrap_err(), "answer \"Why\" first");
        let (resp, words) = response(&r, "s", &[("db".into(), vec!["1".into()]), ("why".into(), vec![" smaller ".into()])]).unwrap();
        assert_eq!(resp, json!({ "type": "answers", "answers": { "db": "SQLite", "why": "smaller" } }));
        assert_eq!(words, "SQLite; smaller");
        assert!(parse_value("x:chr:s").is_none());
        // An approval's buttons are its decisions; a click picks one of them, nothing else.
        let a: Approval = serde_json::from_value(json!({
            "action": "command", "title": "Run npm test", "command": "npm test", "input": null,
            "decisions": ["accept", "accept_for_session", "decline", "cancel"]
        }))
        .unwrap();
        let r = req(RequestBody::Approval(a));
        let card = request("chr_x", &r);
        let RequestKind::Approval { choices } = &card.kind else { panic!() };
        // A yes for the session lets more through than this command: the card can't say what.
        assert_eq!(choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Approve", "Decline", "Stop"]);
        assert_eq!(response(&r, "d1", &[]).unwrap_err(), UNSEEN);
        let (card_id, pick) = parse_value(&choices[1].value).unwrap();
        assert_eq!(card_id, "chr_x");
        let (resp, words) = response(&r, pick, &[]).unwrap();
        assert_eq!(resp, json!({ "type": "decision", "decision": "decline" }));
        assert_eq!(words, "Decline");
        assert!(response(&r, "d9", &[]).is_err());
        assert!(response(&r, "d0", &[]).is_ok());
        // One that does say it (OpenCode) offers it.
        let said = json!({ "action": "command", "title": "Run ls", "command": "ls", "input": { "save": ["ls *"] }, "decisions": ["accept", "accept_for_session", "decline"] });
        let r = req(RequestBody::Approval(serde_json::from_value(said).unwrap()));
        assert!(request("chr_x", &r).detail.is_some_and(|d| d.contains("for the session: ls *")) && response(&r, "d1", &[]).is_ok());
        // A command too long for the card, a file's change, or what else it doesn't show: no yes on it, and none taken.
        let long = json!({ "action": "command", "title": "Run a script", "command": format!("echo {}; rm -rf data", "a".repeat(3000)), "input": null, "decisions": ["accept", "accept_for_session", "decline"] });
        let tool = json!({ "action": "tool", "title": "Use deploy", "tool": "deploy", "input": { "to": "production" }, "decisions": ["accept", "decline"] });
        let network = json!({ "action": "command", "title": "Run a script", "command": "make", "input": { "command": "make", "network": { "host": "example.com" } }, "decisions": ["accept", "decline"] });
        let files = json!({ "action": "file_change", "title": "Edit a.rs", "files": [{ "path": "a.rs", "change": "modify" }], "reason": "Allow writes under /", "input": null, "decisions": ["accept", "decline"] });
        let read = json!({ "action": "tool", "title": format!("Read /{}/keys", "a".repeat(200)), "input": null, "decisions": ["accept", "decline"] });
        let lost = json!({ "action": "command", "title": "Use shell", "command": " ", "input": null, "decisions": ["accept", "decline"] });
        for (a, no) in [(long, "d2"), (tool, "d1"), (network, "d1"), (files, "d1"), (read, "d1"), (lost, "d1")] {
            let r = req(RequestBody::Approval(serde_json::from_value(a).unwrap()));
            let card = request("chr_x", &r);
            let RequestKind::Approval { choices } = &card.kind else { panic!() };
            assert_eq!(choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Decline"]);
            assert_eq!(response(&r, "d0", &[]).unwrap_err(), UNSEEN);
            assert!(response(&r, no, &[]).is_ok());
        }
        assert!(response(&r, "s", &[]).is_err());
    }
}

//! Thread commands on fake providers against real git repos: worktrees, provider handoffs, forks,
//! rollback, delete, publish, diffs, files, projects.

mod common;

use agent_host::provider::fake::{Call, FakeProvider, FakeSession, Script};
use agent_host::provider::{ForkAt, ForkFrom, Item, ProviderEvent, RollbackStyle, TurnEnd};
use agent_proto::*;
use common::*;
use std::path::Path;
use std::sync::Arc;

fn manual(id: &str, caps: Capabilities) -> Arc<FakeProvider> {
    FakeProvider::with(id, caps, Script::Manual)
}

fn sends(calls: &[Call]) -> Vec<String> {
    calls.iter().filter_map(|c| if let Call::Send(t) = c { Some(t.clone()) } else { None }).collect()
}

fn is_err(reply: &Reply, code: ErrorCode) -> bool {
    matches!(reply, Reply::Error(ReplyError { code: c, .. }) if *c == code)
}

/// Runs one manual turn that writes `files` into the thread's directory.
async fn turn(w: &World, session: &FakeSession, thread: &ThreadId, files: &[(&str, &str)]) {
    let cwd = w.wait_thread(thread, |t| t.status == ThreadStatus::Running).await.cwd;
    for (name, text) in files {
        std::fs::write(Path::new(&cwd).join(name), text).unwrap();
    }
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    w.wait_thread(thread, |t| t.status == ThreadStatus::Idle && t.active_run.is_none()).await;
}

#[tokio::test]
async fn publishing_in_a_repository_with_no_commits_makes_its_first_commit() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let thread_in = |project: &ProjectId| Command::ThreadCreate {
        project: project.clone(),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: true,
        title: None,
        prompt: Some("Write the app".into()),
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: None,
        guide: None,
    };

    // An empty roll code repo, cloned: the relay's grant names the branch the first commit goes on
    // (the repo's default branch), whatever the clone called its unborn branch.
    let src = tempfile::tempdir().unwrap();
    sh(src.path(), &["init", "-q", "--bare", "-b", "master", "app.git"]);
    let bare = src.path().join("app.git");
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let grant = |write: bool, branch: Option<&str>| {
        Some(CodeGrant { repo: repo.clone(), url: bare.to_string_lossy().into(), token: "rlg_t".into(), write, branch: branch.map(Into::into), expires_at: u64::MAX, github: None, start: None })
    };
    let dest = tempfile::tempdir().unwrap();
    let folder = dest.path().join("app");
    let add = Command::ProjectAdd { background: false, path: folder.to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let Reply::Created { id: project } = w.host.run_granted("add".into(), "owner".into(), add, grant(false, None)).await else { panic!() };
    let project = ProjectId(project);
    let Reply::Created { id: thread } = w.run(thread_in(&project)).await else { panic!() };
    let thread = ThreadId(thread);
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    assert!(t.worktree.is_none());
    std::fs::write(folder.join("app.txt"), "the app\n").unwrap();
    let publish = |id: &str| (id.to_string(), Command::ThreadPublish { thread: thread.clone(), message: "Start the app".into(), land: false });

    // A grant without a branch (the relay found commits there already) publishes nothing.
    let (id, cmd) = publish("pub-1");
    let refused = w.host.run_granted(id, "owner".into(), cmd, grant(true, None)).await;
    assert!(is_err(&refused, ErrorCode::Invalid), "{refused:?}");
    assert_eq!(sh(&folder, &["for-each-ref", "refs/heads/"]), "", "nothing was committed");

    // The grant names where it goes (the repo's default branch, or a change's branch); the folder
    // keeps its own branch.
    let local = sh(&folder, &["symbolic-ref", "--short", "HEAD"]).trim().to_string();
    let (id, cmd) = publish("pub-2");
    let Reply::Published(p) = w.host.run_granted(id, "owner".into(), cmd, grant(true, Some("trunk"))).await else { panic!() };
    assert_eq!(p.branch, "trunk");
    assert_eq!(sh(&bare, &["rev-parse", "refs/heads/trunk"]).trim(), p.commit);
    assert_eq!(sh(&folder, &["rev-parse", &local]).trim(), p.commit);
    assert_eq!(sh(&folder, &["show", "--format=%s", "--no-patch", "HEAD"]).trim(), "Start the app");
    assert_eq!(sh(&folder, &["ls-tree", "--name-only", "HEAD"]).trim(), "app.txt");
    let s = w.state().await;
    let Some(Entity::Project(p2)) = s.live.get(&(EntityKind::Project, project.0.clone())) else { panic!() };
    assert_eq!(p2.git.as_ref().and_then(|g| g.head.clone()), Some(p.commit.clone()), "the canvas sees the commit");

    // Now there are commits: the thread forks into a worktree to publish again.
    let (id, cmd) = publish("pub-3");
    let again = w.host.run_granted(id, "owner".into(), cmd, grant(true, Some("trunk"))).await;
    assert!(is_err(&again, ErrorCode::Invalid), "{again:?}");

    // Any other project (a fresh `git init`): its threads start in the project folder, nothing to
    // branch a worktree from; publishing commits on the folder's own branch, pushed to origin.
    let plain = World::with_repo(vec![FakeProvider::new("codex")], false).await;
    sh(&plain.repo, &["init", "-q", "-b", "main"]);
    let origin = tempfile::tempdir().unwrap();
    sh(origin.path(), &["init", "-q", "--bare", "o.git"]);
    sh(&plain.repo, &["remote", "add", "origin", &origin.path().join("o.git").to_string_lossy()]);
    let thread = plain.thread("codex", Some("Write the first file"), true).await;
    let t = plain.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    assert!(t.worktree.is_none(), "{:?}", t.worktree);
    assert_eq!(t.cwd, plain.repo.to_string_lossy());
    std::fs::write(plain.repo.join("first.txt"), "1\n").unwrap();
    let Reply::Published(p) = plain.run(Command::ThreadPublish { thread: thread.clone(), message: "First".into(), land: false }).await else { panic!() };
    assert_eq!(p.branch, "main");
    assert_eq!(sh(&origin.path().join("o.git"), &["rev-parse", "refs/heads/main"]).trim(), p.commit);
    // Once there's a commit, a thread gets its worktree again.
    let next = plain.thread("codex", None, true).await;
    assert!(plain.state().await.thread(&next).unwrap().worktree.is_some());
}

#[tokio::test]
async fn worktree_threads_get_a_branch_and_delete_leaves_only_tombstones_and_the_branch() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("Fix the parser"), true).await;
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    let wt = t.worktree.clone().unwrap();
    assert_eq!(wt.branch, "roll/fix-the-parser");
    assert_eq!(t.cwd, wt.path);
    assert_eq!(wt.path, w.home.join(format!("worktrees/{}/{thread}", w.project)).to_string_lossy());
    assert!(Path::new(&wt.path).join("README.md").exists());
    assert_eq!(fake.session(0).await.config.cwd, Path::new(&wt.path));

    assert_eq!(w.run(Command::ThreadDelete { thread: thread.clone() }).await, Reply::Ok);
    assert!(!Path::new(&wt.path).exists());
    assert!(sh(&w.repo, &["branch", "--list", "roll/fix-the-parser"]).contains("roll/fix-the-parser"));
    assert!(sh(&w.repo, &["for-each-ref", "refs/roll/"]).is_empty());
    let s = w.state().await;
    assert!(s.live.values().all(|e| e.thread() != Some(&thread)));
    let removed: Vec<EntityKind> = s
        .replay
        .iter()
        .filter_map(|st| match &st.entity {
            Entity::Removed(r) if r.thread.as_ref() == Some(&thread) => Some(r.entity),
            _ => None,
        })
        .collect();
    for kind in [EntityKind::Thread, EntityKind::Run, EntityKind::Node, EntityKind::Checkpoint] {
        assert!(removed.contains(&kind), "{kind:?} tombstone in {removed:?}");
    }
    assert_eq!(removed.last(), Some(&EntityKind::Thread));
    assert!(fake.session(0).await.calls().contains(&Call::Close));
    assert!(is_err(&w.send(&thread, "hi", SendMode::Queue).await, ErrorCode::NotFound));

    // A worktree with uncommitted changes is kept on delete, with its branch.
    let (kept, dir) = idle_worktree(&w, "Keep my notes").await;
    std::fs::write(dir.join("notes.txt"), "mine\n").unwrap();
    assert_eq!(w.run(Command::ThreadDelete { thread: kept.clone() }).await, Reply::Ok);
    assert!(w.state().await.thread(&kept).is_none());
    assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine\n");
    assert!(sh(&w.repo, &["branch", "--list", "roll/keep-my-notes"]).contains("roll/keep-my-notes"));
}

#[tokio::test]
async fn switching_providers_hands_over_what_the_new_one_has_not_seen() {
    let codex = FakeProvider::new("codex");
    let claude = FakeProvider::new("claude");
    let w = World::new(vec![codex.clone(), claude.clone()]).await;
    let thread = w.thread("codex", Some("first question"), false).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle).await;

    let busy = w
        .run(Command::ThreadConfigure {
            thread: thread.clone(),
            title: None,
            provider: Some(ProviderId("nope".into())),
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: None,
            interaction_mode: None,
            bot_turn: None,
        })
        .await;
    assert!(is_err(&busy, ErrorCode::Invalid));
    let switch = |p: &str| Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: Some(ProviderId(p.into())),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    assert_eq!(w.run(switch("claude")).await, Reply::Ok);
    w.send(&thread, "second question", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 2).await;
    let to_claude = sends(&claude.session(0).await.calls()).remove(0);
    assert!(to_claude.starts_with("<roll-context>"), "{to_claude}");
    assert!(to_claude.contains("first question") && to_claude.contains("echo: first question"));
    assert!(to_claude.ends_with("</roll-context>\n\nsecond question"));
    assert!(codex.session(0).await.calls().contains(&Call::Close), "the old session ends");

    assert_eq!(w.run(switch("codex")).await, Reply::Ok);
    w.send(&thread, "third", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 3).await;
    let back = codex.session(1).await;
    assert_eq!(back.config.resume.as_deref(), Some(codex.session(0).await.native()), "codex resumes its own thread");
    let to_codex = sends(&back.calls()).remove(0);
    assert!(to_codex.contains("second question") && to_codex.contains("run=2]"));
    assert!(!to_codex.contains("run=1]"), "codex already has run 1: {to_codex}");
    let runs = w.state().await.runs(&thread);
    assert_eq!(runs.iter().map(|r| r.provider.0.as_str()).collect::<Vec<_>>(), vec!["codex", "claude", "codex"]);
    assert_eq!(runs[2].prompt, "third", "the run records what the user sent, not the handoff");
}

#[tokio::test]
async fn mode_changes_switch_live_or_restart_with_resume() {
    let switching = manual("codex", Capabilities { mode_switch: true, ..Capabilities::default() });
    let restarting = manual("claude", Capabilities::default());
    let w = World::new(vec![switching.clone(), restarting.clone()]).await;
    for (provider, fake) in [("codex", &switching), ("claude", &restarting)] {
        let thread = w.thread(provider, Some("one"), false).await;
        let first = fake.session(0).await;
        turn(&w, &first, &thread, &[]).await;
        w.run(Command::ThreadConfigure {
            thread: thread.clone(),
            title: None,
            provider: None,
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: Some(RuntimeMode::Ask),
            interaction_mode: Some(InteractionMode::Plan),
            bot_turn: None,
        })
        .await;
        w.send(&thread, "two", SendMode::Queue).await;
        if provider == "codex" {
            let calls = first.wait_calls(|c| sends(c).len() == 2).await;
            assert!(calls.contains(&Call::SetModes(RuntimeMode::Ask, InteractionMode::Plan)));
            assert_eq!(switching.sessions().len(), 1);
        } else {
            let second = fake.session(1).await;
            assert!(first.calls().contains(&Call::Close));
            assert_eq!(second.config.resume.as_deref(), Some(first.native()));
            assert_eq!((second.config.runtime_mode, second.config.interaction_mode), (RuntimeMode::Ask, InteractionMode::Plan));
            assert_eq!(sends(&second.wait_calls(|c| !c.is_empty()).await), vec!["two"]);
        }
    }
}

/// A lower runtime mode reaches a running turn before its next tool call, never only from the
/// next run (roll lowers a bot's turn that read outside text, docs/code/bots.md "Its own
/// sandbox"): a session that takes it in the running turn has it at once (none of the providers
/// does yet: Claude's doesn't reach its Task subagents); any other's process ends before the
/// command answers (Codex takes its policy per turn), and the same run goes on in a new session
/// that has it. A bot's turn on a provider whose web tools the daemon can't turn off (Pi) never
/// runs in full access at all.
#[tokio::test]
async fn a_lower_mode_reaches_a_running_turn_before_its_next_tool_call() {
    let live = manual("claude", Capabilities { mode_switch: true, ..Capabilities::default() });
    live.modes_reach_running_turn(true);
    let per_turn = manual("codex", Capabilities { mode_switch: true, ..Capabilities::default() });
    let restarts = manual("pi", Capabilities::default());
    let w = World::new(vec![live.clone(), per_turn.clone(), restarts.clone()]).await;
    let lower = |thread: &ThreadId| Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: None,
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: Some(RuntimeMode::AutoEdit),
        interaction_mode: None,
        bot_turn: None,
    };
    let lowered = |c: &Call| matches!(c, Call::Send(t) if t.starts_with("roll lowered this thread's runtime mode to auto_edit"));
    // A bot turn's thread (the relay tags it, lowering turns).
    let turn_thread = |provider: &str| Command::ThreadCreate {
        project: w.project.clone(),
        provider: ProviderId(provider.into()),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: None,
        prompt: Some("go".into()),
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: Some("btn_t".into()),
        guide: None,
    };
    // With no checkout: Pi gets none from a bot (`a_bots_thread_gets_a_checkout_only_on_…`).
    let start = Command::BotStart {
        project: None,
        provider: ProviderId("pi".into()),
        model: None,
        effort: None,
        title: "@rev with @ana".into(),
        prompt: "go".into(),
        thread: None,
        branch: String::new(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: "http://127.0.0.1:1/v1/code/mcp".into(), headers: Default::default() }),
        more_mcp: Vec::new(),
        isolated: true,
        pool: None,
        gateway: None,
        lead: true,
        agents: 0,
        private_to: None,
        runtime_mode: Some(RuntimeMode::FullAccess),
        turn: Some("btn_t".into()),
        sealed: false,
        unattended: false,
    };
    let Reply::BotStarted { id, .. } = w.run(start).await else { panic!() };
    let capped = restarts.session(0).await;
    assert_eq!(capped.config.runtime_mode, RuntimeMode::AutoEdit, "Pi's web tools can't be turned off");
    assert_eq!(w.wait_thread(&ThreadId(id), |t| t.status == ThreadStatus::Running).await.runtime_mode, RuntimeMode::AutoEdit);
    for (provider, fake) in [("claude", &live), ("codex", &per_turn)] {
        let Reply::Created { id } = w.run(turn_thread(provider)).await else { panic!() };
        let thread = ThreadId(id);
        let first = fake.session(0).await;
        assert_eq!(first.config.runtime_mode, RuntimeMode::FullAccess);
        w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
        // Its native conversation is known (events arrive in order: an item after it is recorded).
        first.emit(ProviderEvent::Item(Item { id: first.next_item(), parent: None, status: NodeStatus::Running, body: NodeBody::Message { text: "working".into() } }));
        w.wait("the item", |s| (!s.nodes(&thread).is_empty()).then_some(())).await;
        assert_eq!(w.run(lower(&thread)).await, Reply::Ok);
        match provider {
            "claude" => {
                let calls = first.wait_calls(|c| c.contains(&Call::SetModes(RuntimeMode::AutoEdit, InteractionMode::Default))).await;
                assert!(!calls.contains(&Call::Interrupt), "{calls:?}");
            }
            _ => {
                // Ended before the command answered.
                assert!(first.calls().contains(&Call::Close), "{:?}", first.calls());
                let second = fake.session(1).await;
                assert_eq!((second.config.runtime_mode, second.config.resume.as_deref()), (RuntimeMode::AutoEdit, Some(first.native())));
                assert!(second.wait_calls(|c| c.iter().any(lowered)).await.iter().any(lowered));
            }
        }
        // The same run goes on.
        let t = w.wait_thread(&thread, |t| t.runtime_mode == RuntimeMode::AutoEdit).await;
        assert_eq!((t.status, t.run_count), (ThreadStatus::Running, 1), "{provider}");
    }
    // Any other thread is as it always was: its new mode is for its next run, its session left be.
    let thread = w.thread("pi", Some("go"), false).await;
    let first = restarts.session(1).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    assert_eq!(w.run(lower(&thread)).await, Reply::Ok);
    let t = w.wait_thread(&thread, |t| t.runtime_mode == RuntimeMode::AutoEdit).await;
    assert_eq!(t.status, ThreadStatus::Running);
    assert!(!first.calls().contains(&Call::Close), "{:?}", first.calls());
    assert_eq!(restarts.sessions().len(), 2);
}

#[tokio::test]
async fn forks_carry_a_summary_and_the_files_of_their_run() {
    let fake = manual("codex", Capabilities::default());
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("make one"), false).await;
    let session = fake.session(0).await;
    turn(&w, &session, &thread, &[("one.txt", "1\n")]).await;
    w.send(&thread, "make two", SendMode::Queue).await;
    turn(&w, &session, &thread, &[("two.txt", "2\n")]).await;
    let runs = w.state().await.runs(&thread);

    let Reply::Created { id } = w.run(Command::ThreadFork { thread: thread.clone(), at: Some(runs[0].id.clone()), worktree: true, runtime_mode: None, bot_turn: None }).await else {
        panic!()
    };
    let fork = ThreadId(id);
    let f = w.state().await.thread(&fork).cloned().unwrap();
    assert_eq!(f.lineage, Some(Lineage {
        parent: thread.clone(),
        relation: Relation::Fork,
        root: thread.clone(),
        from_run: Some(runs[0].id.clone())
    }));
    let cwd = Path::new(&f.cwd);
    assert_eq!(std::fs::read_to_string(cwd.join("one.txt")).unwrap(), "1\n");
    assert!(!cwd.join("two.txt").exists());
    assert_eq!(f.worktree.as_ref().unwrap().base, sh(&w.repo, &["rev-parse", "HEAD"]).trim());
    assert_eq!(f.run_count, 0);
    assert_eq!(fake.sessions().len(), 1, "forking starts nothing");

    w.send(&fork, "continue", SendMode::Queue).await;
    let forked = fake.session(1).await;
    assert_eq!(forked.config.resume, None);
    let text = sends(&forked.wait_calls(|c| !c.is_empty()).await).remove(0);
    assert!(text.contains("make one") && !text.contains("make two"), "{text}");
    assert!(text.ends_with("continue"));
    // No native forks: noted once, in the run that settled it.
    let noted = w.wait("the fork's note", |s| Some(notes(s, &fork)).filter(|n| !n.is_empty())).await;
    assert_eq!(noted, vec!["Forked with a summary: codex starts fresh with a summary of the parent thread"]);

    // A fork of a fork keeps the root.
    let Reply::Created { id } = w.run(Command::ThreadFork { thread: fork.clone(), at: None, worktree: false, runtime_mode: None, bot_turn: None }).await else { panic!() };
    let grandchild = w.state().await.thread(&ThreadId(id)).cloned().unwrap();
    assert_eq!(grandchild.lineage.as_ref().unwrap().root, thread);
    assert_eq!(grandchild.cwd, f.cwd);
    // Unfinished runs can't be forked.
    let active = w.state().await.thread(&fork).unwrap().active_run.clone().unwrap();
    let refused = w.run(Command::ThreadFork { thread: fork.clone(), at: Some(active), worktree: false, runtime_mode: None, bot_turn: None }).await;
    assert!(is_err(&refused, ErrorCode::Conflict));
}

/// The `system` notes of a thread's nodes, in order.
fn notes(s: &Records, thread: &ThreadId) -> Vec<String> {
    s.nodes(thread).into_iter().filter_map(|n| if let NodeBody::System { text } = n.body { Some(text) } else { None }).collect()
}

fn forking(id: &str) -> Arc<FakeProvider> {
    FakeProvider::with(id, Capabilities { fork: true, ..Capabilities::default() }, Script::Echo)
}

async fn fork(w: &World, thread: &ThreadId, at: Option<RunId>) -> ThreadId {
    let reply = w.run(Command::ThreadFork { thread: thread.clone(), at, worktree: false, runtime_mode: None, bot_turn: None }).await;
    let Reply::Created { id } = reply else { panic!("thread.fork: {reply:?}") };
    ThreadId(id)
}

/// Sends a message and waits for its run to finish.
async fn exchange(w: &World, thread: &ThreadId, text: &str) {
    let before = w.state().await.thread(thread).unwrap().run_count;
    w.send(thread, text, SendMode::Queue).await;
    w.wait_thread(thread, |t| t.run_count == before + 1 && t.status == ThreadStatus::Idle).await;
}

#[tokio::test]
async fn forks_fork_the_native_conversation_when_the_provider_can() {
    let codex = forking("codex");
    let w = World::new(vec![codex.clone()]).await;
    let thread = w.thread("codex", None, false).await;
    exchange(&w, &thread, "one").await;
    exchange(&w, &thread, "two").await;
    let source = codex.session(0).await;
    let runs = w.state().await.runs(&thread);

    // Forking still starts nothing: the first message on the fork settles it.
    let at_one = fork(&w, &thread, Some(runs[0].id.clone())).await;
    assert_eq!(codex.sessions().len(), 1);
    exchange(&w, &at_one, "three").await;
    let forked = codex.session(1).await;
    assert_eq!(forked.config.fork, Some(ForkFrom { thread: source.native().into(), at: ForkAt::Turn("codex-native-0:turn-1".into()) }));
    assert_eq!(forked.config.resume, None);
    assert_eq!(sends(&forked.calls()), vec!["three"], "the copy holds run 1: nothing is handed over");
    let s = w.state().await;
    assert_eq!(notes(&s, &at_one), vec!["Forked natively: codex goes on from its own conversation in the parent thread"]);
    assert_eq!(s.nodes(&at_one)[0].run, s.runs(&at_one)[0].id, "noted in the run that settled it");

    // The fork goes on in its copy; the parent in its own conversation.
    exchange(&w, &at_one, "four").await;
    assert_eq!(sends(&forked.calls()), vec!["three", "four"]);
    exchange(&w, &thread, "five").await;
    assert_eq!(sends(&source.calls()), vec!["one", "two", "five"]);
    assert_eq!(codex.sessions().len(), 2);

    // The latest run, the default fork point.
    let latest = fork(&w, &thread, None).await;
    exchange(&w, &latest, "six").await;
    assert_eq!(codex.session(2).await.config.fork.unwrap().at, ForkAt::Turn("codex-native-0:turn-3".into()));
    assert_eq!(notes(&w.state().await, &latest).len(), 1);
}

#[tokio::test]
async fn forks_hand_a_summary_over_when_a_native_fork_cant_be_had() {
    let codex = forking("codex");
    let claude = FakeProvider::new("claude");
    let w = World::new(vec![codex.clone(), claude.clone()]).await;
    let thread = w.thread("codex", None, false).await;
    exchange(&w, &thread, "one").await;
    let summary = "Forked with a summary: codex starts fresh with a summary of the parent thread";

    // The provider refuses the fork: the same run starts fresh with the summary.
    let refused = fork(&w, &thread, None).await;
    codex.fail_next_start("no such thread");
    exchange(&w, &refused, "two").await;
    let fresh = codex.session(1).await;
    assert_eq!((fresh.config.fork.clone(), fresh.config.resume.clone()), (None, None));
    let text = sends(&fresh.calls()).remove(0);
    assert!(text.starts_with("<roll-context>") && text.contains("one") && text.ends_with("two"), "{text}");
    assert_eq!(notes(&w.state().await, &refused), vec![summary]);
    assert_eq!(w.state().await.runs(&refused)[0].status, RunStatus::Completed);
    // Settled once: later sessions resume the fork's own conversation.
    exchange(&w, &refused, "three").await;
    assert_eq!(sends(&fresh.calls()), vec![text, "three".to_string()]);
    assert_eq!(notes(&w.state().await, &refused).len(), 1);

    // Another provider runs the fork's first message: it can't continue codex's conversation.
    let switched = fork(&w, &thread, None).await;
    let to_claude = Command::ThreadConfigure {
        thread: switched.clone(),
        title: None,
        provider: Some(ProviderId("claude".into())),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    assert_eq!(w.run(to_claude).await, Reply::Ok);
    exchange(&w, &switched, "four").await;
    assert!(sends(&claude.session(0).await.calls())[0].contains("<roll-context>"));
    assert_eq!(notes(&w.state().await, &switched), vec!["Forked with a summary: claude starts fresh with a summary of the parent thread"]);
}

#[tokio::test]
async fn forks_at_a_turn_work_after_a_restart() {
    let codex = forking("codex");
    let w = World::new(vec![codex.clone()]).await;
    let thread = w.thread("codex", None, false).await;
    exchange(&w, &thread, "one").await;
    exchange(&w, &thread, "two").await;
    let native = codex.session(0).await.native().to_string();
    let runs = w.state().await.runs(&thread);
    // A fork made before the restart and used after it.
    let early = fork(&w, &thread, Some(runs[1].id.clone())).await;
    let home = w.home.clone();
    let World { host, dirs, .. } = w;
    drop(host);

    let codex = forking("codex");
    let host = open(&home, vec![codex.clone()]).await;
    let send = |thread: &ThreadId, text: &str| Command::MessageSend {
        thread: thread.clone(),
        text: text.into(),
        attachments: Vec::new(),
        mode: SendMode::Queue,
        bot_turn: None,
    };
    let Reply::Created { id } = run(&host, Command::ThreadFork { thread: thread.clone(), at: Some(runs[0].id.clone()), worktree: false, runtime_mode: None, bot_turn: None }).await else {
        panic!()
    };
    let late = ThreadId(id);
    assert!(matches!(run(&host, send(&late, "three")).await, Reply::Created { .. }));
    let forked = codex.session(0).await;
    // The turn refs were kept with the parent's state: run 1's turn is still known.
    assert_eq!(forked.config.fork, Some(ForkFrom { thread: native.clone(), at: ForkAt::Turn(format!("{native}:turn-1")) }));
    assert_eq!(sends(&forked.wait_calls(|c| !c.is_empty()).await), vec!["three"]);

    assert!(matches!(run(&host, send(&early, "four")).await, Reply::Created { .. }));
    let forked = codex.session(1).await;
    assert_eq!(forked.config.fork, Some(ForkFrom { thread: native.clone(), at: ForkAt::Turn(format!("{native}:turn-2")) }));
    assert_eq!(sends(&forked.wait_calls(|c| !c.is_empty()).await), vec!["four"]);
    drop(dirs);
}

#[tokio::test]
async fn rollback_restores_files_and_starts_the_provider_fresh_with_a_summary() {
    let fake = manual("codex", Capabilities::default());
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("add a"), false).await;
    let session = fake.session(0).await;
    turn(&w, &session, &thread, &[("a.txt", "a\n")]).await;
    w.send(&thread, "add b", SendMode::Queue).await;
    turn(&w, &session, &thread, &[("b.txt", "b\n"), ("a.txt", "a changed\n")]).await;
    let s = w.state().await;
    let checkpoints = s.checkpoints(&thread);
    assert_eq!(checkpoints.iter().map(|c| c.ordinal).collect::<Vec<_>>(), vec![0, 1, 2]);
    assert_eq!(checkpoints[2].stat, DiffStat { files: 2, additions: 2, deletions: 1 });
    // The run lists what its checkpoint counts, per file (its changed-files card agrees with its diff).
    let second = s.runs(&thread)[1].clone();
    assert_eq!(second.stat, Some(checkpoints[2].stat));
    assert_eq!(
        second.files,
        vec![
            FileStat { path: "a.txt".into(), change: ChangeKind::Modify, additions: 1, deletions: 1 },
            FileStat { path: "b.txt".into(), change: ChangeKind::Add, additions: 1, deletions: 0 },
        ]
    );

    let reply = w.run(Command::CheckpointRollback { thread: thread.clone(), checkpoint: checkpoints[1].id.clone() }).await;
    assert_eq!(reply, Reply::Ok);
    assert_eq!(std::fs::read_to_string(w.repo.join("a.txt")).unwrap(), "a\n");
    assert!(!w.repo.join("b.txt").exists());
    let s = w.state().await;
    let runs = s.runs(&thread);
    assert_eq!(runs.iter().map(|r| r.status).collect::<Vec<_>>(), vec![RunStatus::Completed, RunStatus::RolledBack]);
    assert_eq!(s.checkpoints(&thread).len(), 2);
    assert!(sh(&w.repo, &["for-each-ref", &format!("refs/roll/checkpoints/{thread}/2")]).is_empty());
    assert!(session.calls().contains(&Call::Close), "no native rollback: the session ends");

    w.send(&thread, "add c", SendMode::Queue).await;
    let fresh = fake.session(1).await;
    assert_eq!(fresh.config.resume, None);
    let text = sends(&fresh.wait_calls(|c| !c.is_empty()).await).remove(0);
    assert!(text.contains("add a") && !text.contains("add b"), "{text}");
    turn(&w, &fresh, &thread, &[("c.txt", "c\n")]).await;
    // Run 3's diff is against the checkpoint it rolled back to.
    let run3 = w.state().await.runs(&thread).pop().unwrap();
    let Reply::Diff(diff) = w.run(Command::DiffGet { thread: thread.clone(), run: Some(run3.id) }).await else { panic!() };
    assert_eq!(diff.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["c.txt"]);
}

#[tokio::test]
async fn rollback_uses_the_providers_own_rollback_when_it_has_one() {
    let fake = manual("codex", Capabilities { rollback: true, ..Capabilities::default() });
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("one"), false).await;
    let session = fake.session(0).await;
    turn(&w, &session, &thread, &[]).await;
    w.send(&thread, "two", SendMode::Queue).await;
    turn(&w, &session, &thread, &[]).await;
    w.send(&thread, "three", SendMode::Queue).await;
    turn(&w, &session, &thread, &[]).await;
    let cp = w.state().await.checkpoints(&thread)[1].clone();
    assert_eq!(w.run(Command::CheckpointRollback { thread: thread.clone(), checkpoint: cp.id }).await, Reply::Ok);
    assert!(session.calls().contains(&Call::Rollback(2)));
    w.send(&thread, "four", SendMode::Queue).await;
    let calls = session.wait_calls(|c| sends(c).len() == 4).await;
    assert_eq!(sends(&calls)[3], "four", "same session, nothing handed over");
    assert_eq!(fake.sessions().len(), 1);
}

/// A provider that rolls back by resuming at a kept turn, as Claude does.
fn resuming(id: &str) -> Arc<FakeProvider> {
    let fake = FakeProvider::with(id, Capabilities { rollback: true, fork: true, ..Capabilities::default() }, Script::Echo);
    fake.set_rollback_style(RollbackStyle::ResumeAt);
    fake
}

/// The world again, on a new daemon process over the same home (the old one is dropped).
async fn restart(w: World, providers: Vec<Arc<FakeProvider>>) -> World {
    let World { host, home, repo, project, dirs } = w;
    drop(host);
    World { host: open(&home, providers).await, home, repo, project, dirs }
}

#[tokio::test]
async fn rollback_resumes_at_the_kept_turn_after_a_restart() {
    let claude = resuming("claude");
    let w = World::new(vec![claude.clone()]).await;
    let thread = w.thread("claude", None, false).await;
    for text in ["one", "two", "three"] {
        exchange(&w, &thread, text).await;
    }
    let native = claude.session(0).await.native().to_string();

    // A new daemon: no live session, and nothing in memory about the conversation.
    let claude = resuming("claude");
    let w = restart(w, vec![claude.clone()]).await;
    let cp = w.state().await.checkpoints(&thread)[1].clone();
    assert_eq!(w.run(Command::CheckpointRollback { thread: thread.clone(), checkpoint: cp.id }).await, Reply::Ok);
    assert!(claude.sessions().is_empty(), "nothing to do in a session: the next one resumes at the turn");
    exchange(&w, &thread, "four").await;
    let resumed = claude.session(0).await;
    assert_eq!((resumed.config.resume.as_deref(), resumed.config.resume_at.as_deref()), (Some(native.as_str()), Some(format!("{native}:turn-1").as_str())));
    assert_eq!(sends(&resumed.calls()), vec!["four"], "the conversation holds run 1: nothing is handed over");

    // Sessions keep resuming at the kept turn until one goes past it, across restarts too.
    let claude = resuming("claude");
    let w = restart(w, vec![claude.clone()]).await;
    exchange(&w, &thread, "five").await;
    let s = claude.session(0).await;
    assert_eq!((s.config.resume.as_deref(), s.config.resume_at.as_deref()), (Some(native.as_str()), None), "run 4 went past it");
    assert_eq!(sends(&s.calls()), vec!["five"]);
}

#[tokio::test]
async fn rollback_without_a_kept_turn_ref_hands_the_later_runs_over() {
    let claude = resuming("claude");
    let codex = FakeProvider::new("codex");
    let w = World::new(vec![claude.clone(), codex.clone()]).await;
    let thread = w.thread("claude", None, false).await;
    exchange(&w, &thread, "one").await;
    let switch = |provider: &str| Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: Some(ProviderId(provider.into())),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    // Run 2 on codex, run 3 back on claude (with run 2 handed over in its prompt).
    assert_eq!(w.run(switch("codex")).await, Reply::Ok);
    exchange(&w, &thread, "two").await;
    assert_eq!(w.run(switch("claude")).await, Reply::Ok);
    exchange(&w, &thread, "three").await;
    let native = claude.session(0).await.native().to_string();

    // Back to run 2: claude's conversation goes on from its run 1, and gets run 2 handed over.
    let cp = w.state().await.checkpoints(&thread)[2].clone();
    assert_eq!(w.run(Command::CheckpointRollback { thread: thread.clone(), checkpoint: cp.id }).await, Reply::Ok);
    exchange(&w, &thread, "four").await;
    // Session 1 ran run 3; session 2 is the one after the rollback.
    let s = claude.session(2).await;
    assert_eq!(s.config.resume_at, Some(format!("{native}:turn-1")));
    let text = sends(&s.calls()).remove(0);
    assert!(text.starts_with("<roll-context>") && text.contains("two") && !text.contains("three") && text.ends_with("four"), "{text}");
}

#[tokio::test]
async fn rolling_a_native_fork_back_before_its_runs_copies_the_parent_again() {
    let claude = resuming("claude");
    let w = World::new(vec![claude.clone()]).await;
    let thread = w.thread("claude", None, false).await;
    exchange(&w, &thread, "one").await;
    exchange(&w, &thread, "two").await;
    let parent = claude.session(0).await.native().to_string();
    let runs = w.state().await.runs(&thread);
    let forked = fork(&w, &thread, Some(runs[0].id.clone())).await;
    exchange(&w, &forked, "three").await;
    let at = ForkFrom { thread: parent.clone(), at: ForkAt::Turn(format!("{parent}:turn-1")) };
    assert_eq!(claude.session(1).await.config.fork, Some(at.clone()));

    // Back to before the fork's own first run, after a restart: a new copy at the fork point.
    let claude = resuming("claude");
    let w = restart(w, vec![claude.clone()]).await;
    let base = w.state().await.checkpoints(&forked)[0].clone();
    assert_eq!(base.ordinal, 0);
    assert_eq!(w.run(Command::CheckpointRollback { thread: forked.clone(), checkpoint: base.id }).await, Reply::Ok);
    exchange(&w, &forked, "four").await;
    let copy = claude.session(0).await;
    assert_eq!((copy.config.fork.clone(), copy.config.resume.clone()), (Some(at), None));
    assert_eq!(sends(&copy.calls()), vec!["four"], "the copy holds the parent through run 1");
    // The new copy is the fork's conversation from now on.
    exchange(&w, &forked, "five").await;
    assert_eq!(sends(&copy.calls()), vec!["four", "five"]);

    // If the parent's conversation can't be copied, the fork starts fresh with its summary.
    let cp = w.state().await.checkpoints(&forked)[0].clone();
    assert_eq!(w.run(Command::CheckpointRollback { thread: forked.clone(), checkpoint: cp.id }).await, Reply::Ok);
    claude.fail_next_start("no such session");
    exchange(&w, &forked, "six").await;
    let fresh = claude.session(1).await;
    assert_eq!((fresh.config.fork.clone(), fresh.config.resume.clone()), (None, None));
    let text = sends(&fresh.calls()).remove(0);
    assert!(text.starts_with("<roll-context>") && text.contains("one") && !text.contains("two") && text.ends_with("six"), "{text}");
}

#[tokio::test]
async fn busy_threads_refuse_rollback_publish_archive_and_provider_switches() {
    let fake = manual("codex", Capabilities::default());
    let other = FakeProvider::new("claude");
    let w = World::new(vec![fake.clone(), other]).await;
    let thread = w.thread("codex", Some("go"), true).await;
    fake.session(0).await.wait_calls(|c| !c.is_empty()).await;
    let cp = w.wait("the base checkpoint", |s| s.checkpoints(&thread).first().cloned()).await;
    for command in [
        Command::CheckpointRollback { thread: thread.clone(), checkpoint: cp.id.clone() },
        Command::ThreadPublish { thread: thread.clone(), message: "x".into(), land: false },
        Command::ThreadArchive { thread: thread.clone() },
        Command::ThreadConfigure {
            thread: thread.clone(),
            title: None,
            provider: Some(ProviderId::claude()),
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: None,
            interaction_mode: None,
            bot_turn: None,
        },
    ] {
        let reply = w.run(command.clone()).await;
        assert!(is_err(&reply, ErrorCode::Conflict), "{command:?}: {reply:?}");
    }
}

#[tokio::test]
async fn publish_commits_the_worktree_and_pushes_its_branch() {
    let fake = manual("codex", Capabilities::default());
    let w = World::new(vec![fake.clone()]).await;
    let remote = tempfile::tempdir().unwrap();
    sh(remote.path(), &["init", "-q", "--bare"]);
    sh(&w.repo, &["remote", "add", "origin", remote.path().to_str().unwrap()]);
    let thread = w.thread("codex", Some("Add docs"), true).await;
    turn(&w, &fake.session(0).await, &thread, &[("docs.md", "# docs\n")]).await;
    let reply = w.run(Command::ThreadPublish { thread: thread.clone(), message: "Add docs".into(), land: false }).await;
    let Reply::Published(published) = reply else { panic!("{reply:?}") };
    assert_eq!(published.branch, "roll/add-docs");
    assert_eq!(sh(remote.path(), &["rev-parse", "refs/heads/roll/add-docs"]).trim(), published.commit);
    assert_eq!((published.change, published.url), (None, None));
    let Reply::GitStatus(status) = w.run(Command::GitStatus { thread: thread.clone() }).await else { panic!() };
    assert_eq!(status.branch.as_deref(), Some("roll/add-docs"));
    assert!(status.files.is_empty());

    let plain = w.thread("codex", None, false).await;
    let refused = w.run(Command::ThreadPublish { thread: plain, message: "x".into(), land: false }).await;
    assert!(is_err(&refused, ErrorCode::Invalid));
    // Only a roll code repo lands.
    let land = w.run(Command::ThreadPublish { thread: thread.clone(), message: "x".into(), land: true }).await;
    assert!(is_err(&land, ErrorCode::Invalid), "{land:?}");
}

#[tokio::test]
async fn diffs_of_a_run_and_of_the_whole_thread() {
    let fake = manual("codex", Capabilities::default());
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("one"), false).await;
    let session = fake.session(0).await;
    turn(&w, &session, &thread, &[("one.txt", "1\n")]).await;
    w.send(&thread, "two", SendMode::Queue).await;
    session.wait_calls(|c| sends(c).len() == 2).await;
    std::fs::write(w.repo.join("two.txt"), "2\n").unwrap();
    let running = w.state().await.thread(&thread).unwrap().active_run.clone().unwrap();
    // A running run's diff is live.
    let Reply::Diff(live) = w.run(Command::DiffGet { thread: thread.clone(), run: Some(running) }).await else { panic!() };
    assert_eq!(live.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["two.txt"]);
    let Reply::Diff(all) = w.run(Command::DiffGet { thread: thread.clone(), run: None }).await else { panic!() };
    assert_eq!(all.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["one.txt", "two.txt"]);
    assert_eq!(all.stat.additions, 2);
    let first = w.state().await.runs(&thread)[0].clone();
    assert_eq!(first.stat, Some(DiffStat { files: 1, additions: 1, deletions: 0 }));
    let Reply::Diff(one) = w.run(Command::DiffGet { thread: thread.clone(), run: Some(first.id) }).await else { panic!() };
    assert_eq!(one.files[0].change, ChangeKind::Add);
    assert!(one.files[0].diff.as_ref().unwrap().contains("+1"));
}

#[tokio::test]
async fn non_git_projects_run_without_checkpoints_or_diffs() {
    let fake = FakeProvider::new("codex");
    let w = World::with_repo(vec![fake.clone()], false).await;
    let thread = w.thread("codex", Some("hi"), false).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    let s = w.state().await;
    assert!(s.checkpoints(&thread).is_empty());
    assert_eq!(s.runs(&thread)[0].status, RunStatus::Completed);
    assert!(is_err(&w.run(Command::DiffGet { thread: thread.clone(), run: None }).await, ErrorCode::Invalid));
    assert!(is_err(&w.run(Command::GitStatus { thread: thread.clone() }).await, ErrorCode::Invalid));
    let worktree = w
        .run(Command::ThreadCreate {
            project: w.project.clone(),
            provider: ProviderId::codex(),
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            worktree: true,
            title: None,
            prompt: None,
            attachments: Vec::new(),
            orchestrator: false,
            bot_turn: None,
            guide: None,
        })
        .await;
    assert!(is_err(&worktree, ErrorCode::Invalid));
}

#[tokio::test]
async fn files_are_read_inside_the_project_only() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake]).await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "no").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), w.repo.join("link")).unwrap();
    std::fs::create_dir(w.repo.join("src")).unwrap();
    std::fs::write(w.repo.join("src/lib.rs"), "fn main() {}\n").unwrap();
    std::fs::write(w.repo.join("blob.bin"), [0u8, 1, 2]).unwrap();
    let read = |path: &str| Command::FsRead { project: w.project.clone(), path: path.into() };

    let Reply::File(file) = w.run(read("src/lib.rs")).await else { panic!() };
    assert_eq!((file.text.as_deref(), file.size), (Some("fn main() {}\n"), 13));
    let Reply::File(bin) = w.run(read("/blob.bin")).await else { panic!() };
    assert_eq!((bin.text, bin.size), (None, 3));
    for escape in ["../secret", "src/../../x", "link", "/../etc/passwd"] {
        let reply = w.run(read(escape)).await;
        assert!(is_err(&reply, ErrorCode::Invalid) || is_err(&reply, ErrorCode::NotFound), "{escape}: {reply:?}");
        assert!(!matches!(reply, Reply::File(_)));
    }
    assert!(is_err(&w.run(read("link")).await, ErrorCode::Invalid));
    assert!(is_err(&w.run(read("missing.txt")).await, ErrorCode::NotFound));

    let Reply::Entries { entries } = w.run(Command::FsList { project: Some(w.project.clone()), path: "".into() }).await else { panic!() };
    let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
    assert_eq!(&names[..2], &[(".git", true), ("src", true)]);
    assert!(names.contains(&("README.md", false)));
    let up = w.run(Command::FsList { project: Some(w.project.clone()), path: "..".into() }).await;
    assert!(is_err(&up, ErrorCode::Invalid));
    let Reply::Entries { entries } = w
        .run(Command::FsList { project: None, path: outside.path().to_string_lossy().into() })
        .await
    else {
        panic!()
    };
    assert_eq!(entries[0].name, "secret");
    assert!(is_err(&w.run(Command::FsList { project: None, path: "relative".into() }).await, ErrorCode::Invalid));
}

/// `fs.write` (T3's `projects.writeFile`, behind a plan's "Save to workspace"): into the
/// thread's own worktree, folders made, never out of it, with a size cap.
#[tokio::test]
async fn files_are_written_inside_the_threads_workspace_only() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake]).await;
    let thread = w.thread("codex", None, true).await;
    let t = w.wait_thread(&thread, |t| t.worktree.is_some()).await;
    let write = |path: &str, text: &str| Command::FsWrite { thread: thread.clone(), path: path.into(), text: text.into() };

    assert_eq!(w.run(write("plans/refactor.md", "# Refactor\n")).await, Reply::Written { path: "plans/refactor.md".into() });
    assert_eq!(std::fs::read_to_string(std::path::Path::new(&t.cwd).join("plans/refactor.md")).unwrap(), "# Refactor\n");
    assert!(!w.repo.join("plans").exists(), "the worktree is the workspace, not the project's checkout");
    for escape in ["../x.md", "/../x.md", "plans/../../x.md", "", "plans"] {
        let reply = w.run(write(escape, "x")).await;
        assert!(is_err(&reply, ErrorCode::Invalid), "{escape:?}: {reply:?}");
    }
    let big = "x".repeat(fs_limits::WRITE + 1);
    assert!(is_err(&w.run(write("big.md", &big)).await, ErrorCode::Invalid));
    let missing = Command::FsWrite { thread: ThreadId::from_suffix("ffffffffffffffff"), path: "a.md".into(), text: "x".into() };
    assert!(is_err(&w.run(missing).await, ErrorCode::NotFound));
}

#[tokio::test]
async fn projects_are_unique_by_path_and_removal_deletes_their_threads() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake]).await;
    let again = w.run(Command::ProjectAdd { background: false, path: w.repo.to_string_lossy().into(), name: None, clone: None }).await;
    assert_eq!(again, Reply::Created { id: w.project.0.clone() });
    let s = w.state().await;
    let Some(Entity::Project(p)) = s.live.get(&(EntityKind::Project, w.project.0.clone())) else { panic!() };
    assert_eq!(p.git.as_ref().unwrap().branch.as_deref(), Some("main"));
    let clone = w
        .run(Command::ProjectAdd {
            background: false,
            path: "/tmp/x".into(),
            name: None,
            clone: Some(RepoRef { owner: "a".into(), repo: "b".into() }),
        })
        .await;
    assert!(is_err(&clone, ErrorCode::Invalid));
    assert!(is_err(&w.run(Command::ProjectAdd { background: false, path: "/no/such/dir".into(), name: None, clone: None }).await, ErrorCode::Invalid));

    let thread = w.thread("codex", Some("hi"), true).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle).await;
    assert_eq!(w.run(Command::ProjectRemove { project: w.project.clone() }).await, Reply::Ok);
    let s = w.state().await;
    assert!(s.live.is_empty(), "{:?}", s.live.keys().collect::<Vec<_>>());
    assert!(!w.home.join("worktrees").join(w.project.as_str()).exists());
}

/// A clone that fails on the way (here the repository isn't there yet) keeps no receipt: the
/// same command id runs again and clones. A refusal (the path is taken) is the id's answer.
#[tokio::test]
async fn a_failed_clone_runs_again_with_the_same_id_and_a_refusal_does_not() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let src = tempfile::tempdir().unwrap();
    let url = src.path().join("app.git");
    let dest = tempfile::tempdir().unwrap();
    let target = dest.path().join("app");
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let grant = || CodeGrant { repo: repo.clone(), url: url.to_string_lossy().into(), token: "rlg_t".into(), write: false, branch: None, expires_at: u64::MAX, github: None, start: None };
    let add = Command::ProjectAdd { background: false, path: target.to_string_lossy().into(), name: None, clone: Some(repo.clone()) };

    let first = w.host.run_granted("clone-1".into(), "owner".into(), add.clone(), Some(grant())).await;
    assert!(is_err(&first, ErrorCode::Internal), "{first:?}");
    assert!(!target.exists());
    git_repo(src.path());
    sh(src.path(), &["clone", "-q", "--bare", ".", "app.git"]);
    let again = w.host.run_granted("clone-1".into(), "owner".into(), add, Some(grant())).await;
    assert!(matches!(again, Reply::Created { .. }), "{again:?}");
    assert!(target.join("README.md").exists());

    // A refusal is the id's answer for good.
    let taken = dest.path().join("taken");
    std::fs::create_dir_all(&taken).unwrap();
    std::fs::write(taken.join("mine.txt"), "x").unwrap();
    let add = Command::ProjectAdd { background: false, path: taken.to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let refused = w.host.run_granted("clone-2".into(), "owner".into(), add.clone(), Some(grant())).await;
    assert!(is_err(&refused, ErrorCode::Invalid), "{refused:?}");
    std::fs::remove_file(taken.join("mine.txt")).unwrap();
    assert_eq!(w.host.run_granted("clone-2".into(), "owner".into(), add, Some(grant())).await, refused);
}

#[tokio::test]
async fn the_context_window_follows_the_conversation() {
    let codex = manual("codex", Capabilities { rollback: true, ..Capabilities::default() });
    let claude = FakeProvider::new("claude");
    let w = World::new(vec![codex.clone(), claude.clone()]).await;
    let ctx = |used| ContextUsage { used_tokens: used, max_tokens: Some(258_400), total_processed_tokens: Some(used * 2), ..Default::default() };
    let thread = w.thread("codex", Some("one"), false).await;
    let session = codex.session(0).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    session.emit(ProviderEvent::Context(ctx(20_000)));
    turn(&w, &session, &thread, &[]).await;
    w.send(&thread, "two", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    session.emit(ProviderEvent::Context(ctx(60_000)));
    turn(&w, &session, &thread, &[]).await;
    let s = w.state().await;
    assert_eq!(s.thread(&thread).unwrap().context, Some(ctx(60_000)));
    let runs = s.runs(&thread);
    assert_eq!(runs.iter().map(|r| r.context).collect::<Vec<_>>(), vec![Some(ctx(20_000)), Some(ctx(60_000))]);

    // A report between runs (an ACP session's) goes on the thread alone.
    session.emit(ProviderEvent::Context(ctx(61_000)));
    w.wait_thread(&thread, |t| t.context == Some(ctx(61_000))).await;
    assert_eq!(w.state().await.runs(&thread)[1].context, Some(ctx(60_000)));

    // A fork shows its parent's context at the fork point until its own conversation exists.
    let forked = fork(&w, &thread, Some(runs[0].id.clone())).await;
    assert_eq!(w.state().await.thread(&forked).unwrap().context, Some(ctx(20_000)));

    // Rolled back natively: the conversation is what it was after run 1.
    let cp = w.state().await.checkpoints(&thread)[1].clone();
    assert_eq!(w.run(Command::CheckpointRollback { thread: thread.clone(), checkpoint: cp.id }).await, Reply::Ok);
    assert!(session.calls().contains(&Call::Rollback(1)));
    assert_eq!(w.state().await.thread(&thread).unwrap().context, Some(ctx(20_000)));

    // Another provider's conversation hasn't reported; switching back shows codex's again.
    let switch = |p: &str| Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: Some(ProviderId(p.into())),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    assert_eq!(w.run(switch("claude")).await, Reply::Ok);
    assert_eq!(w.state().await.thread(&thread).unwrap().context, None);
    assert_eq!(w.run(switch("codex")).await, Reply::Ok);
    assert_eq!(w.state().await.thread(&thread).unwrap().context, Some(ctx(20_000)));

    // This codex can't fork natively: the fork starts fresh with a summary, and no context.
    w.send(&forked, "three", SendMode::Queue).await;
    let fork_session = codex.session(1).await;
    turn(&w, &fork_session, &forked, &[]).await;
    assert_eq!(w.state().await.thread(&forked).unwrap().context, None);
}

const DAY: Millis = 86_400_000;

fn now_ms() -> Millis {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn approval(command: &str) -> RequestBody {
    RequestBody::Approval(Approval {
        action: ApprovalAction::Command,
        title: format!("Run `{command}`"),
        command: Some(command.into()),
        cwd: None,
        files: Vec::new(),
        reason: None,
        tool: None,
        input: serde_json::Value::Null,
        decisions: vec![Decision::Accept, Decision::Decline],
    })
}

#[tokio::test]
async fn settling_by_hand_and_what_brings_a_thread_back() {
    let codex = manual("codex", Capabilities::default());
    let w = World::new(vec![codex.clone()]).await;
    let thread = w.thread("codex", Some("one"), false).await;
    let session = codex.session(0).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    let settle = Command::ThreadSettle { thread: thread.clone() };
    assert!(is_err(&w.run(settle.clone()).await, ErrorCode::Conflict), "a running thread doesn't settle");
    session.emit(ProviderEvent::Request { id: "rpc-1".into(), item: None, body: approval("ls") });
    w.wait_thread(&thread, |t| t.pending_requests == 1).await;
    assert!(is_err(&w.run(settle.clone()).await, ErrorCode::Conflict), "nor one waiting on its user");
    w.send(&thread, "and then this", SendMode::Queue).await;
    answer(&w, &thread).await;
    assert!(is_err(&w.run(settle.clone()).await, ErrorCode::Conflict), "nor one with a queued message");
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running && t.run_count == 2).await;
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    let before = w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle).await;

    // Opening it isn't activity.
    assert_eq!(w.run(Command::ThreadVisit { thread: thread.clone() }).await, Reply::Ok);
    let visited = w.state().await.thread(&thread).unwrap().clone();
    assert!(visited.inbox.visited_at.is_some_and(|v| v >= before.updated_at));
    assert_eq!(visited.updated_at, before.updated_at);

    assert_eq!(w.run(settle.clone()).await, Reply::Ok);
    let t = w.state().await.thread(&thread).unwrap().clone();
    let Some(Settle::Settled { at, by: SettledBy::User }) = t.inbox.settle else { panic!("{:?}", t.inbox) };
    assert!(session.calls().contains(&Call::Close), "a settled thread lets go of its session");
    assert_eq!(w.run(settle.clone()).await, Reply::Ok);
    let again = w.state().await.thread(&thread).unwrap().inbox.settle;
    assert_eq!(again, Some(Settle::Settled { at, by: SettledBy::User }), "settling again keeps when");

    // Un-settled by hand: kept active, so the sweep leaves it alone.
    assert_eq!(w.run(Command::ThreadUnsettle { thread: thread.clone(), restore: None }).await, Reply::Ok);
    assert!(matches!(w.state().await.thread(&thread).unwrap().inbox.settle, Some(Settle::Active { .. })));
    w.host.settle_round(now_ms() + 30 * DAY).await;
    assert!(matches!(w.state().await.thread(&thread).unwrap().inbox.settle, Some(Settle::Active { .. })));

    // Undoing a settle puts the inbox back as it was: under the project's rules again (not kept
    // active by hand), with its snooze.
    let snooze = Snooze { until: now_ms() + 3_600_000, at: now_ms() };
    let undo = Command::ThreadUnsettle { thread: thread.clone(), restore: Some(InboxBefore { settle: None, snooze: Some(snooze) }) };
    assert_eq!(w.run(settle.clone()).await, Reply::Ok);
    assert_eq!(w.run(undo.clone()).await, Reply::Ok);
    let inbox = w.state().await.thread(&thread).unwrap().inbox.clone();
    assert_eq!((inbox.settle, inbox.snooze), (None, Some(snooze)));
    // A second undo (another device) finds nothing of the user's to undo.
    assert_eq!(w.run(undo).await, Reply::Ok);
    assert_eq!(w.state().await.thread(&thread).unwrap().inbox.snooze, Some(snooze));
    w.host.settle_round(now_ms() + 30 * DAY).await;
    assert!(
        matches!(w.state().await.thread(&thread).unwrap().inbox.settle, Some(Settle::Settled { by: SettledBy::Inactivity, .. })),
        "back under auto-settle"
    );

    // A message brings a settled thread back, and spends "keep it active".
    assert_eq!(w.run(settle).await, Reply::Ok);
    w.send(&thread, "one more thing", SendMode::Queue).await;
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    assert_eq!(t.inbox.settle, None);
    assert_eq!(codex.sessions().len(), 2, "a new session picks the conversation up");
}

/// Accepts the thread's pending request.
async fn answer(w: &World, thread: &ThreadId) {
    let request = w.state().await.requests(thread).into_iter().find(|r| r.status == RequestStatus::Pending).unwrap();
    let respond = Command::RequestRespond { request: request.id, response: Response::Decision { decision: Decision::Accept, message: None }, outside: false };
    assert_eq!(w.run(respond).await, Reply::Ok);
    w.wait_thread(thread, |t| t.pending_requests == 0).await;
}

#[tokio::test]
async fn snoozes_wake_on_time_or_early() {
    let codex = manual("codex", Capabilities::default());
    let w = World::new(vec![codex.clone()]).await;
    let thread = w.thread("codex", Some("one"), false).await;
    let session = codex.session(0).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle).await;
    let snooze = |until| Command::ThreadSnooze { thread: thread.clone(), until };
    assert!(is_err(&w.run(snooze(now_ms() - 1)).await, ErrorCode::Invalid), "the past");
    assert!(is_err(&w.run(snooze(now_ms() + 400 * DAY)).await, ErrorCode::Invalid), "more than a year");

    // Settled, then snoozed: it wakes into the inbox.
    assert_eq!(w.run(Command::ThreadSettle { thread: thread.clone() }).await, Reply::Ok);
    let until = now_ms() + 3_600_000;
    assert_eq!(w.run(snooze(until)).await, Reply::Ok);
    let t = w.state().await.thread(&thread).unwrap().clone();
    assert_eq!(t.inbox.settle, None);
    assert_eq!(t.inbox.snooze.map(|s| s.until), Some(until));
    w.host.settle_round(until - 1).await;
    assert!(w.state().await.thread(&thread).unwrap().inbox.snooze.is_some(), "not yet");
    w.host.settle_round(until).await;
    let t = w.state().await.thread(&thread).unwrap().clone();
    assert_eq!((t.inbox.snooze, t.inbox.woke_at), (None, Some(until)));

    // Woken by hand: no "woke".
    assert_eq!(w.run(snooze(now_ms() + DAY)).await, Reply::Ok);
    assert_eq!(w.run(Command::ThreadUnsnooze { thread: thread.clone() }).await, Reply::Ok);
    let t = w.state().await.thread(&thread).unwrap().clone();
    assert_eq!((t.inbox.snooze, t.inbox.woke_at), (None, Some(until)));

    // A request wakes a snoozed run early, and nothing waiting on its user snoozes.
    w.send(&thread, "two", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    let session = codex.sessions().pop().unwrap();
    assert_eq!(w.run(snooze(now_ms() + DAY)).await, Reply::Ok, "a running thread snoozes");
    let snoozed_at = now_ms();
    session.emit(ProviderEvent::Request { id: "rpc-1".into(), item: None, body: approval("ls") });
    let t = w.wait_thread(&thread, |t| t.pending_requests == 1).await;
    assert!(t.inbox.snooze.is_none() && t.inbox.woke_at.is_some_and(|at| at >= snoozed_at), "{:?}", t.inbox);
    assert!(is_err(&w.run(snooze(now_ms() + DAY)).await, ErrorCode::Conflict));

    // So does a failure.
    answer(&w, &thread).await;
    assert_eq!(w.run(snooze(now_ms() + DAY)).await, Reply::Ok);
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Failed("boom".into())));
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Error).await;
    assert!(t.inbox.snooze.is_none() && t.inbox.woke_at.is_some());

    // A message ends a snooze.
    assert_eq!(w.run(snooze(now_ms() + DAY)).await, Reply::Ok);
    w.send(&thread, "three", SendMode::Queue).await;
    assert!(w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await.inbox.snooze.is_none());
}

#[tokio::test]
async fn threads_settle_by_themselves_after_days_without_activity_or_when_their_change_ends() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake]).await;
    async fn idle(w: &World, prompt: &str) -> ThreadId {
        let thread = w.thread("codex", Some(prompt), false).await;
        w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
        thread
    }
    let plain = idle(&w, "a").await;
    let kept = idle(&w, "b").await;
    let manual_ = idle(&w, "c").await;
    let archived = idle(&w, "d").await;
    let snoozed = idle(&w, "e").await;
    let last = w.state().await.runs(&plain)[0].completed_at.unwrap();
    assert_eq!(w.run(Command::ThreadUnsettle { thread: kept.clone(), restore: None }).await, Reply::Ok);
    assert_eq!(w.run(Command::ThreadAutoSettle { thread: manual_.clone(), enabled: false }).await, Reply::Ok);
    assert!(w.state().await.thread(&manual_).unwrap().inbox.manual);
    assert_eq!(w.run(Command::ThreadArchive { thread: archived.clone() }).await, Reply::Ok);
    let wake = now_ms() + 5 * DAY;
    assert_eq!(w.run(Command::ThreadSnooze { thread: snoozed.clone(), until: wake }).await, Reply::Ok);

    let settle_of = |s: &Records, t: &ThreadId| s.thread(t).unwrap().inbox.settle;
    w.host.settle_round(last + 3 * DAY - 1).await;
    assert_eq!(settle_of(&w.state().await, &plain), None, "three days aren't up");
    w.host.settle_round(now_ms() + 3 * DAY).await;
    let s = w.state().await;
    let plain_settled = settle_of(&s, &plain);
    let Some(Settle::Settled { at, by: SettledBy::Inactivity }) = plain_settled else { panic!("{plain_settled:?}") };
    assert!(at >= last, "dated at its last activity");
    assert!(matches!(settle_of(&s, &kept), Some(Settle::Active { .. })));
    for t in [&manual_, &archived, &snoozed] {
        assert_eq!(settle_of(&s, t), None);
    }
    // A snooze that woke counts as activity.
    w.host.settle_round(wake).await;
    w.host.settle_round(wake + 3 * DAY - 1).await;
    assert_eq!(settle_of(&w.state().await, &snoozed), None);
    w.host.settle_round(wake + 3 * DAY).await;
    assert_eq!(settle_of(&w.state().await, &snoozed), Some(Settle::Settled { at: wake, by: SettledBy::Inactivity }));

    // The project's rules: a day, or never; landed changes settle unless that's off.
    let rules = |after_days, on_land| Command::ProjectUpdate {
        project: w.project.clone(),
        name: None,
        settings: Some(ProjectSettings { auto_settle: AutoSettle { after_days, on_land, keep_changes: false }, ..ProjectSettings::default() }),
    };
    assert!(is_err(&w.run(rules(Some(91), true)).await, ErrorCode::Invalid));
    assert!(is_err(&w.run(rules(Some(0), true)).await, ErrorCode::Invalid));
    let one = idle(&w, "f").await;
    let two = idle(&w, "g").await;
    assert_eq!(w.run(rules(None, false)).await, Reply::Ok);
    w.host.settle_round(now_ms() + 365 * DAY).await;
    assert_eq!(settle_of(&w.state().await, &one), None, "never");
    let ended = |thread: &ThreadId, landed| Command::ThreadChangeEnded { thread: thread.clone(), landed };
    assert_eq!(w.run(ended(&one, true)).await, Reply::Ok);
    assert_eq!(settle_of(&w.state().await, &one), None, "on_land is off");
    assert_eq!(w.run(ended(&one, false)).await, Reply::Ok);
    assert!(matches!(settle_of(&w.state().await, &one), Some(Settle::Settled { by: SettledBy::Closed, .. })));
    assert_eq!(w.run(rules(Some(1), true)).await, Reply::Ok);
    assert_eq!(w.run(ended(&two, true)).await, Reply::Ok);
    assert!(matches!(settle_of(&w.state().await, &two), Some(Settle::Settled { by: SettledBy::Landed, .. })));
    assert_eq!(w.run(ended(&kept, true)).await, Reply::Ok);
    assert!(matches!(settle_of(&w.state().await, &kept), Some(Settle::Active { .. })), "kept active by hand");
    let three = idle(&w, "h").await;
    w.host.settle_round(now_ms() + DAY + 60_000).await;
    assert!(matches!(settle_of(&w.state().await, &three), Some(Settle::Settled { by: SettledBy::Inactivity, .. })));
}

#[tokio::test]
async fn model_options_reach_the_session_and_follow_the_model() {
    // The fake's `fake-1` has reasoning (low, high) and a Fast Mode switch; `fake-2` has none.
    let fake = manual("codex", Capabilities { mode_switch: true, ..Capabilities::default() });
    let w = World::new(vec![fake.clone()]).await;
    let fast = |on: bool| ModelOptions::from([("fastMode".to_string(), OptionValue::Flag(on))]);
    let configure = |thread: &ThreadId, model: Option<&str>, options: Option<ModelOptions>| Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: None,
        model: model.map(String::from),
        effort: None,
        options,
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    let reply = w
        .run(Command::ThreadCreate {
            project: w.project.clone(),
            provider: ProviderId::codex(),
            model: Some("fake-1".into()),
            effort: Some("high".into()),
            options: fast(true),
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            worktree: false,
            title: None,
            prompt: Some("go".into()),
            attachments: Vec::new(),
            orchestrator: false,
            bot_turn: None,
            guide: None,
        })
        .await;
    let Reply::Created { id } = reply else { panic!("{reply:?}") };
    let thread = ThreadId(id);
    let first = fake.session(0).await;
    assert_eq!((first.config.effort.as_deref(), &first.config.options), (Some("high"), &fast(true)));
    turn(&w, &first, &thread, &[]).await;
    assert_eq!(w.wait_thread(&thread, |_| true).await.options, fast(true));

    // Options from a client are checked.
    let bad = ModelOptions::from([("effort".to_string(), OptionValue::Choice("high".into()))]);
    assert!(is_err(&w.run(configure(&thread, None, Some(bad))).await, ErrorCode::Invalid));

    // A model without Fast Mode drops it; picking it again with the option brings it back, and
    // the session that already runs it goes on.
    assert_eq!(w.run(configure(&thread, Some("fake-2"), None)).await, Reply::Ok);
    assert!(w.wait_thread(&thread, |t| t.model.as_deref() == Some("fake-2")).await.options.is_empty());
    assert_eq!(w.run(configure(&thread, Some("fake-1"), Some(fast(true)))).await, Reply::Ok);
    assert!(matches!(w.send(&thread, "again", SendMode::Queue).await, Reply::Created { .. }));
    turn(&w, &first, &thread, &[]).await;
    assert_eq!(sends(&first.calls()), ["go", "again"]);

    // Changing only an option starts the next turn in a session that has it.
    assert_eq!(w.run(configure(&thread, None, Some(fast(false)))).await, Reply::Ok);
    assert!(matches!(w.send(&thread, "slower", SendMode::Queue).await, Reply::Created { .. }));
    let second = fake.session(1).await;
    assert_eq!((second.config.model.as_deref(), &second.config.options), (Some("fake-1"), &fast(false)));
    assert!(first.calls().contains(&Call::Close));
    turn(&w, &second, &thread, &[]).await;
}

// ── cleanup (docs/code/agents.md, "Settling": T3's storageCleanup, idle sessions, terminals) ──

fn cleanup_rules(w: &World, worktree_after_days: Option<u16>, keep: CleanupKeep) -> Command {
    Command::ProjectUpdate {
        project: w.project.clone(),
        name: None,
        settings: Some(ProjectSettings { cleanup: Cleanup { worktree_after_days, keep }, ..ProjectSettings::default() }),
    }
}

/// A thread in its own worktree whose first run is over; its folder.
async fn idle_worktree(w: &World, title: &str) -> (ThreadId, std::path::PathBuf) {
    let thread = w.thread("codex", Some(title), true).await;
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    (thread, t.worktree.unwrap().path.into())
}

async fn settle(w: &World, thread: &ThreadId) {
    assert_eq!(w.run(Command::ThreadSettle { thread: thread.clone() }).await, Reply::Ok);
}

fn terminal(thread: &ThreadId, command: &str) -> Command {
    Command::TerminalOpen { project: None, thread: Some(thread.clone()), command: Some(command.into()), script: None, cols: 80, rows: 24 }
}

fn cleaned(s: &Records, thread: &ThreadId) -> bool {
    s.thread(thread).unwrap().worktree.as_ref().unwrap().removed_at.is_some()
}

#[tokio::test]
async fn settled_worktrees_are_cleaned_up_without_losing_anything_and_come_back() {
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    assert_eq!(w.run(cleanup_rules(&w, Some(2), CleanupKeep::UncommittedChanges)).await, Reply::Ok);
    let (clean, clean_dir) = idle_worktree(&w, "Clean").await;
    // A commit on its branch that was never pushed anywhere.
    std::fs::write(clean_dir.join("done.txt"), "done\n").unwrap();
    sh(&clean_dir, &["add", "."]);
    sh(&clean_dir, &["-c", "user.name=T", "-c", "user.email=t@x", "commit", "-qm", "done"]);
    let (dirty, dirty_dir) = idle_worktree(&w, "Dirty").await;
    std::fs::write(dirty_dir.join("notes.txt"), "mine\n").unwrap();
    let (moved, moved_dir) = idle_worktree(&w, "Moved").await;
    sh(&moved_dir, &["checkout", "-q", "-b", "elsewhere"]);
    let (shell, shell_dir) = idle_worktree(&w, "Shell").await;
    let Reply::Created { id: term } = w.run(terminal(&shell, "sleep 600")).await else { panic!() };
    let (_active, active_dir) = idle_worktree(&w, "Active").await;
    for t in [&clean, &dirty, &moved, &shell] {
        settle(&w, t).await;
    }

    let at = now_ms();
    w.host.settle_round(at + 2 * DAY - 120_000).await;
    assert!(clean_dir.exists(), "two days aren't up");
    w.host.settle_round(at + 2 * DAY + 120_000).await;
    let s = w.state().await;
    assert!(!clean_dir.exists());
    assert!(cleaned(&s, &clean));
    assert!(matches!(s.thread(&clean).unwrap().inbox.settle, Some(Settle::Settled { .. })), "still settled");
    // Its branch keeps the commit, and the checkpoints stay for a rollback.
    assert!(sh(&w.repo, &["log", "--format=%s", "roll/clean"]).contains("done"));
    assert!(!sh(&w.repo, &["for-each-ref", &format!("refs/roll/checkpoints/{clean}/")]).is_empty());
    // Everything else stays: local changes, another branch checked out, a running terminal, not settled.
    for (thread, dir) in [(&dirty, &dirty_dir), (&moved, &moved_dir), (&shell, &shell_dir)] {
        assert!(dir.exists() && !cleaned(&s, thread), "{dir:?}");
    }
    assert!(active_dir.exists());
    assert_eq!(std::fs::read_to_string(dirty_dir.join("notes.txt")).unwrap(), "mine\n");
    assert_eq!(w.run(Command::TerminalClose { terminal: TerminalId(term) }).await, Reply::Ok);

    // The conversation reads as before, after a restart too: diffs come from the repository.
    let w = restart(w, vec![FakeProvider::new("codex")]).await;
    let first = w.state().await.runs(&clean)[0].id.clone();
    assert!(matches!(w.run(Command::DiffGet { thread: clean.clone(), run: Some(first) }).await, Reply::Diff(_)));
    assert!(matches!(w.run(Command::DiffGet { thread: clean.clone(), run: None }).await, Reply::Diff(_)));
    let Reply::GitStatus(status) = w.run(Command::GitStatus { thread: clean.clone() }).await else { panic!() };
    assert_eq!((status.branch.as_deref(), status.files.len()), (Some("roll/clean"), 0));

    // The next message puts it back from its branch, in the same place.
    w.send(&clean, "one more", SendMode::Queue).await;
    let t = w.wait_thread(&clean, |t| t.status == ThreadStatus::Idle && t.run_count == 2).await;
    assert_eq!(t.worktree.unwrap().removed_at, None);
    assert_eq!(std::fs::read_to_string(clean_dir.join("done.txt")).unwrap(), "done\n");
    assert_eq!(sh(&clean_dir, &["symbolic-ref", "--short", "HEAD"]).trim(), "roll/clean");
}

#[tokio::test]
async fn cleaning_up_now_says_what_it_kept_and_a_terminal_or_rollback_brings_a_worktree_back() {
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    std::fs::write(w.repo.join(".gitignore"), ".env\n").unwrap();
    sh(&w.repo, &["add", "."]);
    sh(&w.repo, &["commit", "-qm", "ignore"]);
    assert_eq!(w.run(cleanup_rules(&w, None, CleanupKeep::AnyLocalFiles)).await, Reply::Ok);
    let (env, env_dir) = idle_worktree(&w, "Env").await;
    std::fs::write(env_dir.join(".env"), "SECRET=1\n").unwrap();
    settle(&w, &env).await;
    let (archived, archived_dir) = idle_worktree(&w, "Archived").await;
    assert_eq!(w.run(Command::ThreadArchive { thread: archived.clone() }).await, Reply::Ok);
    let (_open, open_dir) = idle_worktree(&w, "Open").await;
    // A fork without a worktree of its own works in its parent's folder.
    let (parent, parent_dir) = idle_worktree(&w, "Parent").await;
    let Reply::Created { .. } = w.run(Command::ThreadFork { thread: parent.clone(), at: None, worktree: false, runtime_mode: None, bot_turn: None }).await else { panic!() };
    settle(&w, &parent).await;

    let Reply::Cleaned(report) = w.run(Command::ProjectCleanup { project: w.project.clone() }).await else { panic!() };
    assert_eq!(report.removed, vec![archived.clone()], "{report:?}");
    let mut kept: Vec<(ThreadId, KeptReason)> = report.kept.into_iter().map(|k| (k.thread, k.reason)).collect();
    kept.sort_by(|a, b| a.0.0.cmp(&b.0.0));
    let mut want = vec![(env.clone(), KeptReason::LocalChanges), (parent.clone(), KeptReason::Shared)];
    want.sort_by(|a, b| a.0.0.cmp(&b.0.0));
    assert_eq!(kept, want);
    assert!(!archived_dir.exists() && open_dir.exists() && parent_dir.exists());
    assert_eq!(std::fs::read_to_string(env_dir.join(".env")).unwrap(), "SECRET=1\n", "ignored files kept it");

    // Counting only uncommitted changes, an ignored file doesn't keep it.
    assert_eq!(w.run(cleanup_rules(&w, None, CleanupKeep::UncommittedChanges)).await, Reply::Ok);
    let Reply::Cleaned(report) = w.run(Command::ProjectCleanup { project: w.project.clone() }).await else { panic!() };
    assert_eq!(report.removed, vec![env.clone()]);
    assert!(!env_dir.exists());

    // A terminal in the thread puts its worktree back; so does a rollback.
    let Reply::Created { id: term } = w.run(terminal(&archived, "true")).await else { panic!() };
    assert!(archived_dir.join("README.md").exists());
    assert!(!cleaned(&w.state().await, &archived));
    let _ = w.run(Command::TerminalClose { terminal: TerminalId(term) }).await;
    let checkpoint = w.state().await.checkpoints(&env).into_iter().find(|c| c.ordinal == 1).unwrap();
    assert_eq!(w.run(Command::CheckpointRollback { thread: env.clone(), checkpoint: checkpoint.id }).await, Reply::Ok);
    assert!(env_dir.join("README.md").exists());
    assert!(!cleaned(&w.state().await, &env));
}

#[tokio::test]
async fn idle_provider_sessions_close_after_half_an_hour() {
    let fake = FakeProvider::new("codex");
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("one"), false).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    let session = fake.session(0).await;
    w.host.settle_round(now_ms() + 29 * 60_000).await;
    assert!(!session.calls().contains(&Call::Close));
    w.host.settle_round(now_ms() + 31 * 60_000).await;
    assert!(session.calls().contains(&Call::Close), "idle for half an hour");
    w.send(&thread, "two", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 2).await;
    assert_eq!(fake.sessions().len(), 2, "the next message resumes it");
}

#[tokio::test]
async fn settling_closes_finished_terminals_and_archiving_closes_them_all() {
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    // The first message names an untitled thread.
    let thread = w.thread("codex", None, false).await;
    assert_eq!(w.state().await.thread(&thread).unwrap().title, "New thread");
    w.send(&thread, "Name me after this", SendMode::Queue).await;
    w.wait_thread(&thread, |t| t.title == "Name me after this" && t.status == ThreadStatus::Idle && t.run_count == 1).await;
    let Reply::Created { id: done } = w.run(terminal(&thread, "true")).await else { panic!() };
    let Reply::Created { id: server } = w.run(terminal(&thread, "sleep 600")).await else { panic!() };
    let term = |s: &Records, id: &str| s.live.get(&(EntityKind::Terminal, id.to_string())).cloned();
    w.wait("the finished terminal", |s| matches!(term(s, &done), Some(Entity::Terminal(t)) if t.status == TerminalStatus::Exited).then_some(())).await;
    settle(&w, &thread).await;
    let s = w.state().await;
    assert!(term(&s, &done).is_none(), "a finished terminal goes");
    assert!(term(&s, &server).is_some(), "a running one, a dev server, stays");
    assert_eq!(w.run(Command::ThreadUnsettle { thread: thread.clone(), restore: None }).await, Reply::Ok);
    assert_eq!(w.run(Command::ThreadArchive { thread: thread.clone() }).await, Reply::Ok);
    assert!(term(&w.state().await, &server).is_none(), "T3 closes an archived thread's terminals");
    assert!(w.state().await.thread(&thread).unwrap().archived_at.is_some());
    assert_eq!(w.run(Command::ThreadUnarchive { thread: thread.clone() }).await, Reply::Ok);
    assert!(w.state().await.thread(&thread).unwrap().archived_at.is_none());
}

#[tokio::test]
async fn keep_changes_holds_a_published_thread_until_its_change_ends() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let src = tempfile::tempdir().unwrap();
    git_repo(src.path());
    sh(src.path(), &["clone", "-q", "--bare", ".", "app.git"]);
    let url = src.path().join("app.git").to_string_lossy().into_owned();
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let grant = |write| Some(CodeGrant { repo: repo.clone(), url: url.clone(), token: "rlg_t".into(), write, branch: None, expires_at: u64::MAX, github: None, start: None });
    let dest = tempfile::tempdir().unwrap();
    let add = Command::ProjectAdd { background: false, path: dest.path().join("app").to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let Reply::Created { id: project } = w.host.run_granted("add".into(), "owner".into(), add, grant(false)).await else { panic!() };
    let project = ProjectId(project);
    let settings = ProjectSettings { auto_settle: AutoSettle { after_days: Some(1), on_land: true, keep_changes: true }, ..ProjectSettings::default() };
    assert_eq!(w.run(Command::ProjectUpdate { project: project.clone(), name: None, settings: Some(settings) }).await, Reply::Ok);
    let create = |title: &str| Command::ThreadCreate {
        project: project.clone(),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: true,
        title: None,
        prompt: Some(title.into()),
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: None,
        guide: None,
    };
    let Reply::Created { id: published } = w.run(create("Published")).await else { panic!() };
    let Reply::Created { id: quiet } = w.run(create("Quiet")).await else { panic!() };
    let (published, quiet) = (ThreadId(published), ThreadId(quiet));
    for t in [&published, &quiet] {
        w.wait_thread(t, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    }
    let publish = Command::ThreadPublish { thread: published.clone(), message: "Ship".into(), land: false };
    let reply = w.host.run_granted("pub".into(), "owner".into(), publish, grant(true)).await;
    assert!(matches!(reply, Reply::Published(_)), "{reply:?}");

    w.host.settle_round(now_ms() + 2 * DAY).await;
    let s = w.state().await;
    assert_eq!(s.thread(&published).unwrap().inbox.settle, None, "its change is open");
    assert!(matches!(s.thread(&quiet).unwrap().inbox.settle, Some(Settle::Settled { by: SettledBy::Inactivity, .. })));
    assert_eq!(w.run(Command::ThreadChangeEnded { thread: published.clone(), landed: true }).await, Reply::Ok);
    assert!(matches!(w.state().await.thread(&published).unwrap().inbox.settle, Some(Settle::Settled { by: SettledBy::Landed, .. })));
}

#[tokio::test]
async fn a_new_worktree_starts_at_the_last_green_commit_while_main_is_broken() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let src = tempfile::tempdir().unwrap();
    git_repo(src.path());
    let head = |dir: &Path| sh(dir, &["rev-parse", "HEAD"]).trim().to_string();
    let green = head(src.path());
    sh(src.path(), &["commit", "-q", "--allow-empty", "-m", "breaks main"]);
    let broken = head(src.path());
    sh(src.path(), &["clone", "-q", "--bare", ".", "app.git"]);
    let url = src.path().join("app.git").to_string_lossy().into_owned();
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let grant = |start: Option<&str>| Some(CodeGrant { repo: repo.clone(), url: url.clone(), token: "rlg_t".into(), write: false, branch: None, expires_at: u64::MAX, github: None, start: start.map(Into::into) });
    let dest = tempfile::tempdir().unwrap();
    let checkout = dest.path().join("app");
    let add = Command::ProjectAdd { background: false, path: checkout.to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let Reply::Created { id: project } = w.host.run_granted("add".into(), "owner".into(), add, grant(None)).await else { panic!() };
    let starts_at = async |id: &str, start: Option<&str>| {
        let create = Command::ThreadCreate {
            project: ProjectId(project.clone()),
            provider: ProviderId::codex(),
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            worktree: true,
            title: Some(id.into()),
            prompt: None,
            attachments: Vec::new(),
            orchestrator: false,
            bot_turn: None,
            guide: None,
        };
        let reply = w.host.run_granted(id.into(), "owner".into(), create, grant(start)).await;
        let Reply::Created { id } = reply else { panic!("{reply:?}") };
        head(Path::new(&w.state().await.thread(&ThreadId(id)).unwrap().worktree.as_ref().unwrap().path))
    };
    assert_eq!(starts_at("main is fine", None).await, broken);
    assert_eq!(starts_at("main is broken", Some(&green)).await, green);
    assert_eq!(starts_at("a commit it doesn't have", Some(&"0".repeat(40))).await, broken);
    // The checkout has a commit of its own: that's where the person's work is.
    sh(&checkout, &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "mine"]);
    assert_eq!(starts_at("own work", Some(&green)).await, head(&checkout));
}

/// A bot's own turn runs the project's setup script where its branch starts from the default
/// branch, and not on another branch from roll: a bot may have written it (docs/code/bots.md §7.1).
#[tokio::test]
async fn a_bots_turn_sets_up_only_what_the_default_branch_says() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let src = tempfile::tempdir().unwrap();
    git_repo(src.path());
    sh(src.path(), &["checkout", "-q", "-b", "bot/a/x"]);
    std::fs::write(src.path().join("package.json"), "{}\n").unwrap();
    sh(src.path(), &["add", "."]);
    sh(src.path(), &["commit", "-qm", "another bot's"]);
    let theirs = sh(src.path(), &["rev-parse", "HEAD"]).trim().to_string();
    sh(src.path(), &["checkout", "-q", "-"]);
    sh(src.path(), &["clone", "-q", "--bare", ".", "app.git"]);
    let url = src.path().join("app.git").to_string_lossy().into_owned();
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let grant = || Some(CodeGrant { repo: repo.clone(), url: url.clone(), token: "rlg_t".into(), write: false, branch: None, expires_at: u64::MAX, github: None, start: None });
    let dest = tempfile::tempdir().unwrap();
    let add = Command::ProjectAdd { background: false, path: dest.path().join("app").to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let Reply::Created { id: project } = w.host.run_granted("add".into(), "owner".into(), add, grant()).await else { panic!() };
    let project = ProjectId(project);
    let install = ProjectScript { id: "setup".into(), name: "Install".into(), command: "true".into(), icon: ScriptIcon::Play, on_worktree: true };
    let settings = ProjectSettings { scripts: vec![install], ..ProjectSettings::default() };
    assert_eq!(w.run(Command::ProjectUpdate { project: project.clone(), name: None, settings: Some(settings) }).await, Reply::Ok);
    let start = |branch: &str| Command::BotStart {
        project: Some(project.clone()),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        title: "@b in acme/app".into(),
        prompt: "Have a look.".into(),
        thread: None,
        branch: branch.into(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: "http://127.0.0.1:1/v1/code/mcp".into(), headers: Default::default() }),
        more_mcp: Vec::new(),
        isolated: true,
        pool: None,
        gateway: None,
        lead: false,
        agents: 0,
        private_to: None,
        runtime_mode: None,
        turn: None,
        sealed: false,
        unattended: false,
    };
    let mut threads = Vec::new();
    for branch in ["bot/a/x", "bot/b/new"] {
        let reply = w.host.run_granted(branch.into(), "roll".into(), start(branch), grant()).await;
        let Reply::BotStarted { id, .. } = reply else { panic!("{branch}: {reply:?}") };
        threads.push(ThreadId(id));
    }
    let terminal = |s: &Records, thread: &ThreadId| s.live.values().any(|e| matches!(e, Entity::Terminal(t) if t.thread.as_ref() == Some(thread)));
    w.wait("the setup script on a branch of the bot's own", |s| terminal(s, &threads[1]).then_some(())).await;
    let s = w.state().await;
    assert_eq!(s.thread(&threads[0]).unwrap().worktree.as_ref().unwrap().base, theirs, "it works on the other bot's branch");
    assert!(!terminal(&s, &threads[0]), "nothing of another bot's runs unasked");
}

/// The child half of [`publish_falls_back_to_github_while_roll_is_down`]: runs only in the
/// process that test starts (with the user's `GH_TOKEN` and the fake GitHub API in its env).
#[tokio::test]
async fn publish_to_github_child() {
    use agent_host::Daemon;
    let Ok(gh_git) = std::env::var("ROLL_TEST_GH_GIT") else { return };
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let src = std::env::var("ROLL_TEST_GH_SRC").unwrap();
    let repo = RepoRef { owner: "acme".into(), repo: "app".into() };
    let dest = tempfile::tempdir().unwrap();
    let clone = CodeGrant { repo: repo.clone(), url: src, token: "rlg_t".into(), write: false, branch: None, expires_at: u64::MAX, github: None, start: None };
    let add = Command::ProjectAdd { background: false, path: dest.path().join("app").to_string_lossy().into(), name: None, clone: Some(repo.clone()) };
    let Reply::Created { id: project } = w.host.run_granted("add".into(), "owner".into(), add, Some(clone)).await else { panic!() };
    let create = Command::ThreadCreate {
        project: ProjectId(project),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: true,
        title: None,
        prompt: Some("Fix it".into()),
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: None,
        guide: None,
    };
    let Reply::Created { id: thread } = w.run(create).await else { panic!() };
    let thread = ThreadId(thread);
    let t = w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle && t.run_count == 1).await;
    let wt = t.worktree.clone().unwrap();
    std::fs::write(Path::new(&wt.path).join("fix.txt"), "fixed\n").unwrap();
    // roll's git is gone; the grant names the repo's GitHub side.
    let grant = CodeGrant {
        repo,
        url: "http://127.0.0.1:1/acme/app.git".into(),
        token: "rlg_t".into(),
        write: true,
        branch: Some(wt.branch.clone()),
        expires_at: u64::MAX,
        github: Some(GrantGithub { owner: "acme".into(), repo: "app".into(), url: gh_git.clone(), default_branch: "main".into() }),
        start: None,
    };
    let publish = Command::ThreadPublish { thread: thread.clone(), message: "Fix it".into(), land: true };
    let reply = w.host.run_granted("pub".into(), "owner".into(), publish, Some(grant)).await;
    let Reply::Published(p) = reply else { panic!("{reply:?}") };
    assert_eq!(p.branch, wt.branch);
    assert_eq!(p.url.as_deref(), Some("https://github.example/acme/app/pull/7"));
    assert_eq!(p.landing.as_ref().map(|l| l.status), Some(LandingStatus::Queued), "{p:?}");
    assert_eq!(sh(Path::new(&format!("{gh_git}.git")), &["rev-parse", &format!("refs/heads/{}", wt.branch)]).trim(), p.commit);
    assert!(sh(Path::new(&format!("{gh_git}.git")), &["rev-parse", "refs/heads/main"]).trim() != p.commit, "the default branch is never pushed");
}

/// roll can't be reached when a thread of a GitHub-connected repo is published: its branch goes
/// to GitHub and a pull request opens there, with the user's own token (from `GH_TOKEN` here),
/// and the reply says it's queued there.
#[test]
fn publish_falls_back_to_github_while_roll_is_down() {
    let src = tempfile::tempdir().unwrap();
    git_repo(src.path());
    sh(src.path(), &["clone", "-q", "--bare", ".", "app.git"]);
    sh(src.path(), &["clone", "-q", "--bare", ".", "gh.git"]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let opened: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> = Arc::default();
    let o = opened.clone();
    let api = rt.block_on(async move {
        let router = axum::Router::new().route(
            "/repos/{o}/{r}/pulls",
            axum::routing::post(move |h: axum::http::HeaderMap, axum::Json(b): axum::Json<serde_json::Value>| {
                let o = o.clone();
                async move {
                    o.lock().unwrap().push((h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string(), b));
                    axum::Json(serde_json::json!({ "number": 7, "html_url": "https://github.example/acme/app/pull/7" }))
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
        url
    });
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "publish_to_github_child", "--nocapture"])
        .env("ROLL_TEST_GH_GIT", src.path().join("gh"))
        .env("ROLL_TEST_GH_SRC", src.path().join("app.git"))
        .env("ROLL_GITHUB_API_URL", &api)
        .env("GH_TOKEN", "ghp_the_users_own")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&child.stderr));
    let opened = opened.lock().unwrap();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].0, "Bearer ghp_the_users_own");
    assert_eq!((opened[0].1["base"].as_str(), opened[0].1["title"].as_str()), (Some("main"), Some("Fix it")));
}

/// A lead's turn (`bot.start` with `lead`; docs/code/bots.md §7.5) gets no checkout: no project of
/// the repo is needed, its thread has no worktree or branch, and it runs in an empty directory of
/// its own under the daemon's `leads` project, which is no repository. A worker's turn without a
/// project is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leads_turn_gets_no_checkout() {
    let claude = FakeProvider::new("claude");
    let w = World::new(vec![claude.clone()]).await;
    let start = |lead: bool| Command::BotStart {
        project: None,
        provider: ProviderId::claude(),
        model: None,
        effort: None,
        title: "@lead on acme/web#40".into(),
        prompt: "Plan the goal.".into(),
        thread: None,
        branch: String::new(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: "http://127.0.0.1:1/v1/code/mcp".into(), headers: Default::default() }),
        more_mcp: Vec::new(),
        isolated: true,
        pool: None,
        gateway: None,
        lead,
        agents: 0,
        private_to: None,
        runtime_mode: None,
        turn: None,
        sealed: false,
        unattended: false,
    };
    assert!(is_err(&w.run(start(false)).await, ErrorCode::NotFound), "a worker needs its repo's project");
    let Reply::BotStarted { id, .. } = w.run(start(true)).await else { panic!("the lead's turn didn't start") };
    let t = w.wait_thread(&ThreadId(id), |_| true).await;
    assert!(t.worktree.is_none(), "{t:?}");
    let cwd = Path::new(&t.cwd);
    assert!(cwd.is_dir() && std::fs::read_dir(cwd).unwrap().next().is_none(), "an empty directory: {cwd:?}");
    assert!(!cwd.join(".git").exists() && !cwd.parent().unwrap().join(".git").exists(), "no repository: {cwd:?}");
    let state = w.state().await;
    let Some(Entity::Project(p)) = state.live.get(&(EntityKind::Project, t.project.0.clone())) else { panic!("its project") };
    assert!(p.repo.is_none() && p.path == cwd.parent().unwrap().to_str().unwrap(), "{p:?}");
    assert_eq!(claude.session(0).await.config.cwd, t.cwd);
}

/// A bot's turn on its own sandbox that no one waits on (a routine's; docs/code/bots.md, "Sealed
/// commands") never waits for a person: what it asks is refused at once, a question told no one is
/// there, and the turn goes on. The same turn with someone there waits for them.
#[tokio::test]
async fn a_turn_no_one_is_there_for_never_waits_for_an_answer() {
    let codex = manual("codex", Capabilities::default());
    let w = World::new(vec![codex.clone()]).await;
    let start = |unattended: bool| Command::BotStart {
        project: None,
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        title: "@rev with @ana".into(),
        prompt: "go".into(),
        thread: None,
        branch: String::new(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: "http://127.0.0.1:1/v1/code/mcp".into(), headers: Default::default() }),
        more_mcp: Vec::new(),
        isolated: true,
        pool: None,
        gateway: None,
        lead: true,
        agents: 0,
        private_to: None,
        runtime_mode: None,
        turn: None,
        sealed: true,
        unattended,
    };
    let Reply::BotStarted { id, .. } = w.run(start(true)).await else { panic!() };
    let thread = ThreadId(id);
    let session = codex.session(0).await;
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    session.emit(ProviderEvent::Request { id: "rpc-1".into(), item: None, body: approval("curl https://example.com") });
    let calls = session.wait_calls(|c| c.iter().any(|c| matches!(c, Call::Respond { .. }))).await;
    let said = calls.iter().find_map(|c| match c {
        Call::Respond { request, response: Response::Decision { decision, message } } if request == "rpc-1" => Some((*decision, message.clone().unwrap_or_default())),
        _ => None,
    });
    let (decision, message) = said.expect("answered");
    assert!(decision == Decision::Decline && message.starts_with("No one is there"), "{decision:?} {message}");
    session.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Idle).await;

    let Reply::BotStarted { id, .. } = w.run(start(false)).await else { panic!() };
    let session = codex.session(1).await;
    w.wait_thread(&ThreadId(id.clone()), |t| t.status == ThreadStatus::Running).await;
    session.emit(ProviderEvent::Request { id: "rpc-2".into(), item: None, body: approval("curl https://example.com") });
    w.wait_thread(&ThreadId(id), |t| t.status == ThreadStatus::Waiting).await;
    assert!(!session.calls().iter().any(|c| matches!(c, Call::Respond { .. })), "a person answers");
}

/// A roll bot's thread works in a checkout only on an agent that leaves the checkout's own settings
/// and hooks out (docs/code/bots.md §7.1): on any other its first run and its next fail, saying what
/// to use, with no session started; it isn't switched to one either. A person's thread runs on any.
#[tokio::test]
async fn a_bots_thread_gets_a_checkout_only_on_an_agent_that_leaves_its_config_out() {
    use agent_host::Daemon;
    let codex = manual("codex", Capabilities::default());
    let pi = manual("pi", Capabilities::default());
    let w = World::new(vec![codex.clone(), pi.clone()]).await;
    let create = |provider: &str, prompt: Option<&str>| Command::ThreadCreate {
        project: w.project.clone(),
        provider: ProviderId(provider.into()),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::AutoEdit,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: None,
        prompt: prompt.map(String::from),
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: None,
        guide: None,
    };
    let Reply::Created { id } = w.host.run("b-1".into(), "agent:rev".into(), create("pi", Some("go"))).await else { panic!("thread.create") };
    let refused = ThreadId(id);
    for n in 1..=2 {
        w.wait_thread(&refused, |t| t.run_count == n && t.active_run.is_none()).await;
        let s = w.state().await;
        let run = s.runs(&refused).pop().unwrap();
        let said = format!("{:?} {run:?}", s.thread(&refused).unwrap());
        assert!(run.status == RunStatus::Failed && said.contains("use Claude Code or Codex"), "{said}");
        if n == 1 {
            w.send(&refused, "and now?", SendMode::Queue).await;
        }
    }
    let Reply::Created { id } = w.host.run("b-2".into(), "agent:rev".into(), create("codex", None)).await else { panic!("thread.create") };
    let switch = Command::ThreadConfigure {
        thread: ThreadId(id),
        title: None,
        provider: Some(ProviderId("pi".into())),
        model: None,
        effort: None,
        options: None,
        runtime_mode: None,
        interaction_mode: None,
        bot_turn: None,
    };
    assert!(is_err(&w.run(switch).await, ErrorCode::Invalid));
    assert!(pi.sessions().is_empty(), "never started for the bot");
    w.thread("pi", Some("go"), false).await;
    pi.session(0).await;
}

/// A roll bot's turn's words go only to its own threads (`message.send`'s `bot_turn`, which roll's
/// relay sets): never into another turn's thread, nor one that's no turn's (docs/code/bots.md, "Its
/// own sandbox").
#[tokio::test]
async fn a_bots_turn_messages_only_its_own_threads() {
    let fake = manual("codex", Capabilities::default());
    let w = World::new(vec![fake.clone()]).await;
    let create = |turn: Option<&str>| Command::ThreadCreate {
        project: w.project.clone(),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::AutoEdit,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: None,
        prompt: None,
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: turn.map(String::from),
        guide: None,
    };
    let made = |r: Reply| match r {
        Reply::Created { id } => ThreadId(id),
        r => panic!("{r:?}"),
    };
    let mine = made(w.run(create(Some("btn_1"))).await);
    let earlier = made(w.run(create(Some("btn_0"))).await);
    let persons = made(w.run(create(None)).await);
    let send = |thread: &ThreadId| Command::MessageSend { thread: thread.clone(), text: "go".into(), attachments: Vec::new(), mode: SendMode::Queue, bot_turn: Some("btn_1".into()) };
    assert!(matches!(w.run(send(&mine)).await, Reply::Created { .. }));
    let turn = || Some("btn_1".to_string());
    for other in [&earlier, &persons] {
        assert!(is_err(&w.run(send(other)).await, ErrorCode::Invalid), "{other}");
        // Nor by changing, moving or sending now a message queued there.
        let edit = Command::MessageEdit { thread: other.clone(), message: "msg_x".into(), text: "now this".into(), attachments: None, bot_turn: turn() };
        let promote = Command::MessagePromote { thread: other.clone(), message: "msg_x".into(), bot_turn: turn() };
        let reorder = Command::MessageReorder { thread: other.clone(), message: "msg_x".into(), before: None, bot_turn: turn() };
        // Nor its settings (a raise of another turn's thread).
        let configure = Command::ThreadConfigure {
            thread: other.clone(),
            title: None,
            provider: None,
            model: None,
            effort: None,
            options: None,
            runtime_mode: Some(RuntimeMode::FullAccess),
            interaction_mode: None,
            bot_turn: turn(),
        };
        // Nor fork it.
        let fork = Command::ThreadFork { thread: other.clone(), at: None, worktree: false, runtime_mode: None, bot_turn: turn() };
        for c in [edit, promote, reorder, configure, fork] {
            assert!(matches!(w.run(c).await, Reply::Error(ReplyError { code: ErrorCode::Invalid, ref message }) if message.contains("only in its own threads")), "{other}");
        }
    }
}

/// An agent's command never runs a turn above `auto_edit` on a person's `full_access` thread: its
/// fork gets `auto_edit`, and its message lowers the thread first (agent_proto
/// `feature::AGENT_CEILING`). A person's own fork keeps the mode.
#[tokio::test]
async fn an_agents_fork_or_message_runs_at_auto_edit_at_most() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let thread = w.thread("codex", None, false).await;
    assert_eq!(w.state().await.thread(&thread).unwrap().runtime_mode, RuntimeMode::FullAccess);
    let as_agent = |id: &str, command: Command| w.host.run(id.into(), "agent:helper".into(), command);
    let fork = |reply: Reply| match reply {
        Reply::Created { id } => ThreadId(id),
        other => panic!("{other:?}"),
    };
    let mine = fork(w.run(Command::ThreadFork { thread: thread.clone(), at: None, worktree: false, runtime_mode: None, bot_turn: None }).await);
    let theirs = fork(as_agent("ceiling-1", Command::ThreadFork { thread: thread.clone(), at: None, worktree: false, runtime_mode: None, bot_turn: None }).await);
    let s = w.state().await;
    assert_eq!(s.thread(&mine).unwrap().runtime_mode, RuntimeMode::FullAccess);
    assert_eq!(s.thread(&theirs).unwrap().runtime_mode, RuntimeMode::AutoEdit);
    let sent = as_agent("ceiling-2", Command::MessageSend { thread: thread.clone(), text: "hi".into(), attachments: Vec::new(), mode: SendMode::Queue, bot_turn: None }).await;
    assert!(!matches!(sent, Reply::Error(_)), "{sent:?}");
    assert_eq!(w.state().await.thread(&thread).unwrap().runtime_mode, RuntimeMode::AutoEdit);
}

/// The relay's `full_access` ceiling (agent_proto `RelayFrame::Command`'s `ceiling`) never lifts
/// an agent's cap on a daemon whose agents run as itself: a bot turn's fork and message of its own
/// `full_access` thread still run at `auto_edit` here (`users.rs` has the isolated daemon's).
#[tokio::test]
async fn a_full_access_ceiling_is_ignored_where_agents_run_as_the_daemon() {
    use agent_host::Daemon;
    let w = World::new(vec![FakeProvider::new("codex")]).await;
    let turn = Some("btn_1".to_string());
    let create = Command::ThreadCreate {
        project: w.project.clone(),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: None,
        prompt: None,
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: turn.clone(),
        guide: None,
    };
    let Reply::Created { id } = w.run(create).await else { panic!("thread.create") };
    let thread = ThreadId(id);
    let full = Some(RuntimeMode::FullAccess);
    let fork = Command::ThreadFork { thread: thread.clone(), at: None, worktree: false, runtime_mode: full, bot_turn: turn.clone() };
    let Reply::Created { id } = w.host.run_framed("ceil-1".into(), "agent:rev".into(), fork, None, full).await else { panic!("thread.fork") };
    assert_eq!(w.state().await.thread(&ThreadId(id)).unwrap().runtime_mode, RuntimeMode::AutoEdit);
    let send = Command::MessageSend { thread: thread.clone(), text: "hi".into(), attachments: Vec::new(), mode: SendMode::Queue, bot_turn: turn };
    let sent = w.host.run_framed("ceil-2".into(), "agent:rev".into(), send, None, full).await;
    assert!(!matches!(sent, Reply::Error(_)), "{sent:?}");
    assert_eq!(w.state().await.thread(&thread).unwrap().runtime_mode, RuntimeMode::AutoEdit);
    // Nor a thread it makes, or one it sets to full_access (a frame sent again after a reconnect
    // can reach a daemon like this one).
    let create = Command::ThreadCreate {
        project: w.project.clone(),
        provider: ProviderId::codex(),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: None,
        prompt: None,
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: Some("btn_1".into()),
        guide: None,
    };
    let Reply::Created { id } = w.host.run_framed("ceil-3".into(), "agent:rev".into(), create, None, full).await else { panic!("thread.create") };
    assert_eq!(w.state().await.thread(&ThreadId(id)).unwrap().runtime_mode, RuntimeMode::AutoEdit);
    let configure = Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: None,
        model: None,
        effort: None,
        options: None,
        runtime_mode: full,
        interaction_mode: None,
        bot_turn: Some("btn_1".into()),
    };
    let set = w.host.run_framed("ceil-4".into(), "agent:rev".into(), configure, None, full).await;
    assert!(!matches!(set, Reply::Error(_)), "{set:?}");
    assert_eq!(w.state().await.thread(&thread).unwrap().runtime_mode, RuntimeMode::AutoEdit);
}

/// An agent's steering of a person's `full_access` run never reaches the session running at
/// `full_access`: the thread is held to `auto_edit`, the session is interrupted, and the turn goes
/// on in a session at `auto_edit` with the agent's words.
#[tokio::test]
async fn an_agents_steer_restarts_a_full_access_session_at_auto_edit() {
    use agent_host::Daemon;
    let fake = manual("codex", Capabilities { steer: true, ..Capabilities::default() });
    let w = World::new(vec![fake.clone()]).await;
    let thread = w.thread("codex", Some("work"), false).await;
    let first = fake.session(0).await;
    assert_eq!(first.config.runtime_mode, RuntimeMode::FullAccess);
    w.wait_thread(&thread, |t| t.status == ThreadStatus::Running).await;
    let steer = Command::MessageSend { thread: thread.clone(), text: "from a bot".into(), attachments: Vec::new(), mode: SendMode::Steer, bot_turn: None };
    let reply = w.host.run("steer-1".into(), "agent:helper".into(), steer).await;
    assert_eq!(reply, Reply::Ok);
    let calls = first.wait_calls(|c| c.contains(&Call::Interrupt)).await;
    assert!(!calls.iter().any(|c| matches!(c, Call::Steer(_))), "{calls:?}");
    // While its words wait for the restart, the thread's mode isn't raised under them.
    let raise = Command::ThreadConfigure {
        thread: thread.clone(),
        title: None,
        provider: None,
        model: None,
        effort: None,
        options: None,
        runtime_mode: Some(RuntimeMode::FullAccess),
        interaction_mode: None,
        bot_turn: None,
    };
    assert!(is_err(&w.run(raise).await, ErrorCode::Conflict));
    first.emit(ProviderEvent::TurnEnded(TurnEnd::Interrupted));
    let second = fake.session(1).await;
    assert_eq!(second.config.runtime_mode, RuntimeMode::AutoEdit);
    let calls = second.wait_calls(|c| c.iter().any(|c| matches!(c, Call::Send(t) if t.contains("from a bot")))).await;
    assert!(!calls.is_empty());
    assert_eq!(w.state().await.thread(&thread).unwrap().runtime_mode, RuntimeMode::AutoEdit);
}

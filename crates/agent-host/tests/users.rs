//! Two users (docs/code/agents.md, "Two users"; `agent_host::user`): what agents run can't read
//! the daemon's data and still works in its worktree. It needs to switch users, so it runs as
//! root (roll's sandbox image, a container) and says it skipped anywhere else.

mod common;

use agent_host::provider::fake::FakeProvider;
use agent_host::user::{self, Agent};
use agent_host::{Daemon, Outbound};
use agent_proto::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

const AGENT: u32 = 61_001;

fn chown_r(path: &Path, uid: u32) {
    let out = std::process::Command::new("chown").arg("-R").arg(format!("{uid}:{uid}")).arg(path).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn agents_cant_read_the_daemons_data_and_still_work_in_their_worktree() {
    // SAFETY: a plain getter.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("skipped: switching users needs root (run it in a container)");
        return;
    }
    let base = tempfile::tempdir().unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = base.path().join("agent");
    std::fs::create_dir(&home).unwrap();
    chown_r(&home, AGENT);
    user::install(Agent { name: "agent".into(), uid: AGENT, gid: AGENT, home: home.clone(), shell: "/bin/sh".into() }).unwrap();
    // The daemon's own variables never reach an agent.
    // SAFETY: set before anything this test starts reads the environment.
    unsafe { std::env::set_var("ROLL_AGENT_TOKEN", "rlm_secret") };

    let repo = home.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    chown_r(&repo, AGENT);
    let data = base.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("config.toml"), "[delegation]\nmax_depth = 3\n").unwrap();
    let host = open(&data, vec![FakeProvider::new("codex")]).await;
    assert_eq!(std::fs::metadata(&data).unwrap().mode() & 0o777, 0o700);
    let Reply::Created { id } = run(&host, Command::ProjectAdd { background: false, path: repo.to_string_lossy().into(), name: None, clone: None }).await else {
        panic!("project.add")
    };
    let project = ProjectId(id);

    // A thread's worktree is made by git as the agent, under its home.
    let reply = run(&host, Command::ThreadCreate {
        project: project.clone(),
        provider: ProviderId("codex".into()),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::AutoEdit,
        interaction_mode: InteractionMode::Default,
        worktree: true,
        title: Some("two users".into()),
        prompt: None,
        attachments: Vec::new(),
        orchestrator: false,
    })
    .await;
    let Reply::Created { id } = reply else { panic!("thread.create: {reply:?}") };
    let thread = ThreadId(id);
    let s = state(&host).await;
    let worktree = std::path::PathBuf::from(&s.thread(&thread).unwrap().worktree.as_ref().unwrap().path);
    assert!(worktree.starts_with(&home), "{} is under the agent's home", worktree.display());
    assert_eq!(std::fs::metadata(&worktree).unwrap().uid(), AGENT);

    // A terminal there (as every provider is started: `user::confine`) is the agent: it can't
    // read the store (the seal key and sealed endpoint keys are in it) or the config, and it
    // works in its worktree.
    let mut rx = host.subscribe();
    let db = data.join("agent.db");
    let script = format!(
        "id -u; cat {db} >/dev/null 2>&1 && echo DB-READ || echo DB-DENIED; cat {cfg} >/dev/null 2>&1 && echo CFG-READ || echo CFG-DENIED; \
         echo x >> {db} 2>/dev/null && echo DB-WRITTEN || echo DB-UNWRITTEN; echo ${{ROLL_AGENT_TOKEN:-NO-TOKEN}}; \
         echo hi > made.txt && git add made.txt && git -c user.name=a -c user.email=a@a commit -qm made && echo COMMITTED; echo DONE",
        db = db.display(),
        cfg = data.join("config.toml").display(),
    );
    let Reply::Created { id: term } = run(&host, Command::TerminalOpen { project: Some(project.clone()), thread: Some(thread.clone()), command: Some(script), script: None, cols: 80, rows: 24 }).await else {
        panic!("terminal.open")
    };
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !seen.contains("DONE") {
        let event = tokio::time::timeout_at(deadline, rx.recv()).await.unwrap_or_else(|_| panic!("the terminal said {seen:?}")).unwrap();
        if let Outbound::Delta(Delta::Terminal { terminal, data }) = event
            && terminal.as_str() == term
        {
            seen.push_str(&String::from_utf8_lossy(&B64.decode(data).unwrap()));
        }
    }
    for line in [&AGENT.to_string()[..], "DB-DENIED", "CFG-DENIED", "DB-UNWRITTEN", "NO-TOKEN", "COMMITTED"] {
        assert!(seen.contains(line), "{line} in {seen:?}");
    }
    assert_eq!(std::fs::metadata(worktree.join("made.txt")).unwrap().uid(), AGENT);

    // The daemon's checkpoints work in the agent's repository, and leave no private index behind.
    let tree = agent_host::git::capture(&worktree, "refs/roll/checkpoints/two-users/1", "checkpoint").await.unwrap();
    assert_eq!(tree.len(), 40);
    let dot_git = std::fs::read_to_string(worktree.join(".git")).unwrap();
    let git_dir = dot_git.trim().strip_prefix("gitdir: ").unwrap();
    let leftovers: Vec<_> = std::fs::read_dir(git_dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("roll-index-")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // A file saved from the canvas is the agent's too.
    agent_host::fs::write(&worktree, "notes/plan.md", "# plan\n").await.unwrap();
    assert_eq!(std::fs::metadata(worktree.join("notes/plan.md")).unwrap().uid(), AGENT);
}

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
        bot_turn: None,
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

/// `user::enter` in a process of its own: this binary again, running only [`enter_child`], which
/// says what it became. The root step execs this program again (it lands in `enter_child` too).
fn enter_in_child(env: &[(&str, &str)], drop_setuid: bool) -> String {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "enter_child", "--nocapture", "--test-threads", "1"]).env("ROLL_USERS_TEST_CHILD", "1").env_remove("ROLL_AGENT_RUN_AS");
    if drop_setuid {
        cmd.env("USERS_TEST_DROP_SETUID", "1");
    }
    let out = cmd.envs(env.iter().copied()).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// Only as [`enter_in_child`]'s process: `user::enter`, then what this process is.
#[test]
fn enter_child() {
    if std::env::var_os("ROLL_USERS_TEST_CHILD").is_none() {
        return;
    }
    if std::env::var_os("USERS_TEST_DROP_SETUID").is_some() {
        // A root without CAP_SETUID and CAP_SETGID (a container that took them away), the whole
        // process: out of the bounding set (needs CAP_SETPCAP), then this program again.
        for cap in [6, 7] {
            // SAFETY: prctl with integer arguments.
            assert_eq!(unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }, 0, "the test container needs CAP_SETPCAP");
        }
        use std::os::unix::process::CommandExt;
        let e = std::process::Command::new(std::env::current_exe().unwrap()).args(std::env::args_os().skip(1)).env_remove("USERS_TEST_DROP_SETUID").exec();
        panic!("{e}");
    }
    if std::env::var_os("USERS_TEST_BOUND_KILL").is_some() {
        // CAP_KILL out of this thread's bounding set only: still permitted, so the drop goes
        // ahead and fails after the uid changed (keeping it across exec needs it in the bounding set).
        // SAFETY: prctl with integer arguments.
        assert_eq!(unsafe { libc::prctl(libc::PR_CAPBSET_DROP, 5 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }, 0);
    }
    match user::enter() {
        Err(e) => println!("REFUSED {e:#}"),
        Ok(()) => {
            // This thread's: libtest's main thread isn't where `enter` ran (in `roll` it's the only one).
            let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
            for line in status.lines().filter(|l| ["Uid:", "CapInh:", "CapPrm:", "CapEff:", "CapAmb:", "NoNewPrivs:"].iter().any(|p| l.starts_with(p))) {
                println!("{}", line.split_whitespace().take(2).collect::<Vec<_>>().join(" "));
            }
            println!("ISOLATED {}", user::features().iter().any(|f| f == feature::ISOLATED));
            println!("TENANT {:?} OWN {:?}", user::env_var("USERS_TEST_TENANT"), std::env::var("USERS_TEST_TENANT").ok());
            println!("HOME {:?} DATA {:?}", std::env::var("HOME").ok(), agent_host::config::default_home().ok());
            let memfds = std::fs::read_dir("/proc/self/fd").unwrap().flatten().filter(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.to_string_lossy().contains("roll-tenant-env"))).count();
            println!("MEMFDS {memfds}");
        }
    }
}

fn useradd(args: &[&str]) {
    let out = std::process::Command::new("useradd").args(args).output().unwrap();
    assert!(out.status.success() || String::from_utf8_lossy(&out.stderr).contains("already exists"), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Whatever goes wrong, `roll agent up` ends as the daemon's user with no capability, or
/// doesn't start; never root. Two users only on a home it lays out itself; an older one stays
/// one user. The container's env reaches agents, not the daemon.
#[test]
fn the_daemon_drops_to_its_user_and_only_a_fresh_home_gets_two() {
    // SAFETY: a plain getter.
    if unsafe { libc::geteuid() } != 0 || std::env::var_os("ROLL_USERS_TEST_CHILD").is_some() {
        eprintln!("skipped: switching users needs root (run it in a container)");
        return;
    }
    // No such agent user: the daemon's user (`nobody` here), nothing kept, no new privileges.
    let out = enter_in_child(&[("ROLL_AGENT_RUN_AS", "no-such-user-roll"), ("ROLL_AGENT_DAEMON_USER", "nobody"), ("USERS_TEST_TENANT", "t")], false);
    for want in ["Uid: 65534", "CapInh: 0000000000000000", "CapPrm: 0000000000000000", "CapEff: 0000000000000000", "CapAmb: 0000000000000000", "NoNewPrivs: 1", "ISOLATED false", "TENANT Some(\"t\") OWN None"] {
        assert!(out.contains(want), "{want} in {out}");
    }
    // Root that can't drop: it doesn't start.
    let out = enter_in_child(&[("ROLL_AGENT_RUN_AS", "nobody"), ("ROLL_AGENT_DAEMON_USER", "nobody")], true);
    assert!(out.contains("REFUSED") && !out.contains("Uid:"), "{out}");

    // Real users only in a throwaway container (it writes /etc/passwd).
    if std::env::var_os("ROLL_USERS_TEST_CONTAINER").is_none() {
        eprintln!("skipped the layouts: set ROLL_USERS_TEST_CONTAINER=1 in a throwaway container");
        return;
    }
    let base = tempfile::tempdir().unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = base.path().join("rolltest");
    useradd(&["-m", "-d", home.to_str().unwrap(), "-u", "61010", "-U", "rolltest"]);
    useradd(&["-M", "-d", home.join("agent").to_str().unwrap(), "-u", "61011", "-U", "agenttest"]);
    let made_now = |data: &Path, layout: &str| {
        enter_in_child(
            &[("ROLL_AGENT_RUN_AS", "agenttest"), ("ROLL_AGENT_DAEMON_USER", "rolltest"), ("ROLL_AGENT_HOME", data.to_str().unwrap()), ("ROLL_AGENT_LAYOUT", layout), ("USERS_TEST_TENANT", "t")],
            false,
        )
    };
    let run = |data: &Path| made_now(data, "two-users");
    // A home roll didn't make for two users (no ROLL_AGENT_LAYOUT from the control plane) stays
    // one user, even fresh.
    let unmarked = home.join("unmarked");
    assert!(made_now(&unmarked, "").contains("ISOLATED false"));
    // A fresh home: two users, the three capabilities (KILL, SETGID, SETUID) and no more.
    let fresh = home.join("fresh");
    let out = run(&fresh);
    for want in ["Uid: 61010", "CapInh: 0000000000000000", "CapPrm: 00000000000000e0", "CapEff: 00000000000000e0", "CapAmb: 0000000000000000", "NoNewPrivs: 1", "ISOLATED true", "TENANT Some(\"t\") OWN None"] {
        assert!(out.contains(want), "{want} in {out}");
    }
    // Its marker is the agent user's (no single `roll` could have made it) in roll's 0700 directory.
    assert_eq!(std::fs::metadata(fresh.join(user::LAYOUT_FILE)).unwrap().uid(), 61011);
    assert_eq!(std::fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);
    // And it stays two users.
    assert!(run(&fresh).contains("ISOLATED true"));
    // A drop that fails after the uid changed: the daemon's user with its own home and data
    // directory, nothing kept, the handed-over env's memfd closed.
    let out = enter_in_child(&[("ROLL_AGENT_RUN_AS", "agenttest"), ("ROLL_AGENT_DAEMON_USER", "rolltest"), ("USERS_TEST_BOUND_KILL", "1"), ("HOME", "/root")], false);
    let data = home.join(".local/share/roll/agent");
    for want in [
        "Uid: 61010".to_string(),
        "CapPrm: 0000000000000000".into(),
        "CapAmb: 0000000000000000".into(),
        "NoNewPrivs: 1".into(),
        "ISOLATED false".into(),
        format!("HOME Some({:?}) DATA Some({data:?})", home.to_str().unwrap()),
        "MEMFDS 0".into(),
    ] {
        assert!(out.contains(&want), "{want} in {out}");
    }
    // A marker an older image's single user wrote (its own file): one user.
    let forged = home.join("forged");
    std::fs::create_dir(&forged).unwrap();
    std::fs::write(forged.join(user::LAYOUT_FILE), std::fs::read(fresh.join(user::LAYOUT_FILE)).unwrap()).unwrap();
    chown_r(&forged, 61010);
    assert!(run(&forged).contains("ISOLATED false"));
    // A two-user home whose boot can't switch users (the drop fails part-way) doesn't start: its
    // marker and data stay, and the next boot that can is two users again.
    std::fs::write(fresh.join("agent.db"), "kept").unwrap();
    let out = enter_in_child(
        &[("ROLL_AGENT_RUN_AS", "agenttest"), ("ROLL_AGENT_DAEMON_USER", "rolltest"), ("ROLL_AGENT_HOME", fresh.to_str().unwrap()), ("ROLL_AGENT_LAYOUT", "two-users"), ("USERS_TEST_BOUND_KILL", "1")],
        false,
    );
    assert!(out.contains("REFUSED") && !out.contains("ISOLATED"), "{out}");
    assert_eq!(std::fs::metadata(fresh.join(user::LAYOUT_FILE)).unwrap().uid(), 61011);
    assert!(run(&fresh).contains("ISOLATED true"));
    assert_eq!(std::fs::read_to_string(fresh.join("agent.db")).unwrap(), "kept");
    // An older image's home: one user, nothing kept, nothing in it changed.
    let old = home.join("old");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("agent.db"), "").unwrap();
    chown_r(&old, 61010);
    let out = run(&old);
    for want in ["Uid: 61010", "CapPrm: 0000000000000000", "CapEff: 0000000000000000", "CapAmb: 0000000000000000", "NoNewPrivs: 1", "ISOLATED false"] {
        assert!(out.contains(want), "{want} in {out}");
    }
    assert!(!old.join(user::LAYOUT_FILE).exists());
}

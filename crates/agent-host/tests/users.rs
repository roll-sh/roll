//! Two users (docs/code/agents.md, "Two users"; `agent_host::user`): what agents run can't read
//! the daemon's data and still works in its worktree. It needs to switch users, so it runs as
//! root (roll's sandbox image, a container) and says it skipped anywhere else.
#![cfg(target_os = "linux")]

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
        guide: None,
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
    // Acting as the agent leaves the daemon's own supplementary groups behind: a file only one of
    // them may read stays closed. This thread gets one (the raw call changes this thread alone).
    const GROUP: libc::gid_t = 61_077;
    let set = |groups: &[libc::gid_t]| {
        // SAFETY: the pointer and length describe `groups`.
        assert_eq!(unsafe { libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) }, 0, "{}", std::io::Error::last_os_error());
    };
    set(&[GROUP]);
    let file = base.path().join("group-only");
    std::fs::write(&file, "the daemon's group's").unwrap();
    std::os::unix::fs::chown(&file, Some(0), Some(GROUP)).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o040)).unwrap();
    let read = user::as_agent(|| std::fs::read(&file));
    assert!(read.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied), "{read:?}");
    let mut back = [0 as libc::gid_t; 4];
    // SAFETY: a buffer of 4 entries.
    assert_eq!(unsafe { libc::getgroups(4, back.as_mut_ptr()) }, 1, "its groups are back after");
    assert_eq!(back[0], GROUP);
    set(&[]);

    // A file saved from the canvas is the agent's too.
    agent_host::fs::write(&worktree, "notes/plan.md", "# plan\n").await.unwrap();
    assert_eq!(std::fs::metadata(worktree.join("notes/plan.md")).unwrap().uid(), AGENT);

    // Here (agents run as their own user) a bot's turn runs at the relay's ceiling in its own
    // threads: its fork and message of its `full_access` thread stay `full_access` when the frame
    // says so (agent_proto `RelayFrame::Command`'s `ceiling`, #3116); without it they're held to
    // `auto_edit`, as is any agent's command in a thread that isn't the turn's.
    let turn = Some("btn_1".to_string());
    let Reply::Created { id } = run(&host, Command::ThreadCreate {
        project: project.clone(),
        provider: ProviderId("codex".into()),
        model: None,
        effort: None,
        options: Default::default(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        worktree: false,
        title: Some("a bot's turn".into()),
        prompt: None,
        attachments: Vec::new(),
        orchestrator: false,
        bot_turn: turn.clone(),
        guide: None,
    })
    .await
    else {
        panic!("thread.create")
    };
    let own = ThreadId(id);
    let full = Some(RuntimeMode::FullAccess);
    let mode = async |t: &str| state(&host).await.thread(&ThreadId(t.into())).unwrap().runtime_mode;
    let fork = |bot_turn: Option<String>| Command::ThreadFork { thread: own.clone(), at: None, worktree: false, runtime_mode: full, bot_turn };
    let Reply::Created { id: kept } = host.run_framed("fork-1".into(), "agent:rev".into(), fork(turn.clone()), None, full).await else { panic!("fork") };
    assert_eq!(mode(&kept).await, RuntimeMode::FullAccess);
    let Reply::Created { id: held } = host.run_framed("fork-2".into(), "agent:rev".into(), fork(turn.clone()), None, None).await else { panic!("fork") };
    assert_eq!(mode(&held).await, RuntimeMode::AutoEdit);
    // A thread it makes: full_access with the ceiling, auto_edit without.
    let create = |bot_turn: Option<String>| Command::ThreadCreate {
        project: project.clone(),
        provider: ProviderId("codex".into()),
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
        bot_turn,
        guide: None,
    };
    let Reply::Created { id: made } = host.run_framed("make-1".into(), "agent:rev".into(), create(turn.clone()), None, full).await else { panic!("create") };
    assert_eq!(mode(&made).await, RuntimeMode::FullAccess);
    let Reply::Created { id: made } = host.run_framed("make-2".into(), "agent:rev".into(), create(turn.clone()), None, None).await else { panic!("create") };
    assert_eq!(mode(&made).await, RuntimeMode::AutoEdit);
    let send = Command::MessageSend { thread: own.clone(), text: "go on".into(), attachments: Vec::new(), mode: SendMode::Queue, bot_turn: turn };
    assert!(!matches!(host.run_framed("send-1".into(), "agent:rev".into(), send, None, full).await, Reply::Error(_)));
    assert_eq!(mode(own.as_str()).await, RuntimeMode::FullAccess);
    // A person's `full_access` thread: no turn of the sender's, so the ceiling doesn't lift it.
    let send = Command::MessageSend { thread: thread.clone(), text: "hi".into(), attachments: Vec::new(), mode: SendMode::Queue, bot_turn: None };
    run(&host, Command::ThreadConfigure { thread: thread.clone(), title: None, provider: None, model: None, effort: None, options: None, runtime_mode: full, interaction_mode: None, bot_turn: None }).await;
    assert!(!matches!(host.run_framed("send-2".into(), "agent:rev".into(), send, None, full).await, Reply::Error(_)));
    assert_eq!(mode(thread.as_str()).await, RuntimeMode::AutoEdit);

    // A registry package's install runs as the agent, in a staging folder of its own with none of
    // the daemon's variables, and the daemon publishes what came out into its tools folder (#3114).
    let fake_bin = base.path().join("fake-bin");
    std::fs::create_dir(&fake_bin).unwrap();
    let npm = format!(
        "#!/bin/sh\np=\"$npm_config_prefix\"; m=\"$p/lib/node_modules/tiny-npm\"\nmkdir -p \"$m\" \"$p/bin\"\n\
         printf '{{\"name\":\"tiny-npm\",\"version\":\"1.0.0\",\"bin\":{{\"tiny-npm\":\"cli.js\"}}}}' > \"$m/package.json\"\n\
         {{ id -u; cat {db} >/dev/null 2>&1 && echo DB-READ || echo DB-DENIED; echo ${{ROLL_AGENT_TOKEN:-NO-TOKEN}}; pwd; }} > \"$m/ran.txt\"\n\
         printf '#!/bin/sh\\necho tiny\\n' > \"$m/cli.js\"; chmod 4755 \"$m/cli.js\"\n\
         ln -s ../lib/node_modules/tiny-npm/cli.js \"$p/bin/tiny-npm\"\n",
        db = data.join("agent.db").display(),
    );
    std::fs::write(fake_bin.join("npm"), npm).unwrap();
    std::fs::set_permissions(fake_bin.join("npm"), std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: nothing else this test runs reads PATH meanwhile.
    unsafe { std::env::set_var("PATH", format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default())) };
    let index = r#"{ "version": "1.0.0", "agents": [{ "id": "tiny-npm", "name": "Tiny npm", "version": "1.0.0", "distribution": { "npx": { "package": "tiny-npm@1.0.0" } } }] }"#;
    let index = agent_host::registry::index::parse(index, None).unwrap();
    let config = agent_host::config::Config::load_from(data.clone()).unwrap();
    let registry = agent_host::registry::Registry::new(&config);
    let installed = registry.install(&index.agents[0]).await.unwrap();
    let tools = config.acp_dir();
    assert!(installed.command.starts_with(&tools), "{}", installed.command.display());
    assert_eq!(std::fs::read_link(&installed.command).unwrap(), Path::new("../lib/node_modules/tiny-npm/cli.js"));
    let published = installed.command.parent().unwrap().parent().unwrap().join("lib/node_modules/tiny-npm");
    let ran = std::fs::read_to_string(published.join("ran.txt")).unwrap();
    let staged = home.join(".cache/roll/acp-staging");
    for line in [&AGENT.to_string()[..], "DB-DENIED", "NO-TOKEN", &staged.to_string_lossy()] {
        assert!(ran.contains(line), "{line} in {ran:?}");
    }
    // The daemon's, never the agent's to change; executable without its setuid bit.
    let cli = std::fs::metadata(published.join("cli.js")).unwrap();
    // SAFETY: a plain getter.
    assert_eq!((cli.uid(), cli.mode() & 0o7777), (unsafe { libc::geteuid() }, 0o755));
    // The staging folder goes once the install is done.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(&staged).unwrap().next().is_some() {
        assert!(tokio::time::Instant::now() < deadline, "the staging folder stayed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The pool's management key goes only to a listener of the daemon's own user: something the
    // agent listens with on the proxy's port gets nothing (#3115).
    let serve = |listener: std::net::TcpListener| {
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut s, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf)).await {
                    Ok(Ok(n)) if n > 0 => got.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            if !got.is_empty() {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\n\r\n{\"files\":[]}").await;
            }
            String::from_utf8_lossy(&got).into_owned()
        })
    };
    let key = zeroize::Zeroizing::new("rmk_secret".to_string());
    // A process of the agent's listening on the port: it says its port, then what it heard.
    let squatter = "import socket\ns = socket.socket()\ns.bind(('127.0.0.1', 0))\ns.listen()\nprint(s.getsockname()[1], flush=True)\n\
                    c, _ = s.accept()\nc.settimeout(2)\ngot = b''\ntry:\n    while b'\\r\\n\\r\\n' not in got:\n        d = c.recv(4096)\n        if not d: break\n        got += d\n\
                    except OSError: pass\nprint(repr(got), flush=True)\n";
    let mut cmd = std::process::Command::new("python3");
    cmd.arg("-c").arg(squatter).stdout(std::process::Stdio::piped());
    user::confine(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut out, &mut line).unwrap();
    let port: u16 = line.trim().parse().unwrap();
    // This process plays the proxy the daemon started.
    let me = Some(std::process::id());
    let called = agent_host::pool::Management::new(port, key.clone(), me).unwrap().call::<agent_host::pool::Credentials>(agent_host::pool::Call::Credentials).await;
    assert!(called.as_ref().is_err_and(|e| e.to_string().contains("something other than the pool's proxy")), "{:?}", called.map(|_| ()));
    let mut heard = String::new();
    std::io::BufRead::read_line(&mut out, &mut heard).unwrap();
    assert_eq!(heard.trim(), "b''", "the agent's listener heard nothing");
    child.wait().unwrap();
    // The daemon's own user, but not the proxy process: nothing either.
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let heard = serve(other);
    let mut sleeper = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let called = agent_host::pool::Management::new(port, key.clone(), Some(sleeper.id())).unwrap().call::<agent_host::pool::Credentials>(agent_host::pool::Call::Credentials).await;
    assert!(called.as_ref().is_err_and(|e| e.to_string().contains("something other than the pool's proxy")), "{:?}", called.map(|_| ()));
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    assert_eq!(heard.await.unwrap(), "", "a listener the proxy doesn't hold heard nothing");
    // No proxy running: nothing.
    let none = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = none.local_addr().unwrap().port();
    let called = agent_host::pool::Management::new(port, key.clone(), None).unwrap().call::<agent_host::pool::Credentials>(agent_host::pool::Call::Credentials).await;
    assert!(called.is_err());
    drop(none);
    let own = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = own.local_addr().unwrap().port();
    let heard = serve(own);
    let called = agent_host::pool::Management::new(port, key, me).unwrap().call::<agent_host::pool::Credentials>(agent_host::pool::Call::Credentials).await;
    assert!(called.is_ok(), "{:?}", called.map(|_| ()));
    assert!(heard.await.unwrap().contains("Bearer rmk_secret"));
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

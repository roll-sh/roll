//! A repo's own Dockerfile built in real Docker, on a builder of its own
//! (docs/previews.md, "A repo's own Dockerfile"; `roll_previews::image_builder`). Skips without
//! Docker or without the image its proxy runs in (previews' screenshot image), unless
//! `ROLL_PREVIEWS_BROWSER_REQUIRED` is set. Everything it makes is named `roll-test-…` and
//! removed at its end, passed or not.

use code_preview::Isolation;
use code_preview::docker::{self, Docker, docker as cli};
use futures::FutureExt;
use roll_previews::image_builder::{BUILDER_PIDS, Builders, Config};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const BASE: &str = "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

/// Whether Docker and the proxy's image are here.
fn docker_or_skip() -> bool {
    let image = roll_previews::runtime::SCREENSHOT_IMAGE;
    let here = std::process::Command::new("docker").args(["image", "inspect", "-f", "ok", image]).output().is_ok_and(|o| o.status.success());
    assert!(here || std::env::var_os("ROLL_PREVIEWS_BROWSER_REQUIRED").is_none(), "docker or {image} isn't here");
    if !here {
        eprintln!("skipping: docker or {image} isn't here");
    }
    here
}

/// A Dockerfile is built on a BuildKit of its project's own, held to its limits, into the image
/// a kept build has (its name and labels), from a copy of its context in which a link stays a
/// link; a start from it runs the image's own command in the image's own directory (or `run`
/// there). The builder is on a network of its own with no address of the host's, alone there
/// with the proxy, its one way out: the proxy refuses a private address and a port that isn't
/// 443 or 80, so neither a step nor BuildKit's own fetch reaches this host; a closed build's
/// steps reach nothing at all; nothing of this host's images is a base (another preview's kept
/// build). An image past its bound is never kept, a build that writes more than a build may (or
/// under the node's free space floor) is stopped, and the builder and its network go with its
/// build. A cache's name is made with the node's secret.
#[tokio::test(flavor = "multi_thread")]
async fn a_dockerfile_is_built_on_a_builder_of_its_own_into_the_kept_image() {
    if !docker_or_skip() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let id = docker::random_suffix();
    let config = |dir: &str| Config {
        prefix: format!("roll-test-{id}"),
        dir: Some(home.path().join(dir)),
        networks: roll_previews::runtime::RuntimeConfig::default().networks,
        proxy_image: roll_previews::runtime::SCREENSHOT_IMAGE.into(),
        memory_mb: 512,
        cpus: 1.0,
        cache_gb: 1,
        free_disk_min: 1 << 30,
        disk_floor: 256 << 20,
        build_disk_max: 64 << 20,
        usage_every: Duration::from_secs(1),
    };
    let builders = Builders::new(config("builds"));
    let of = |revision: &str| code_preview::BuildRef { change: format!("test-{id}"), service: "web".into(), revision: revision.into() };
    let image = docker::build_image(&of("r1"));
    let body = async {
        // A cache's name: the same for the same repo, a fork's preview's its own, and nothing
        // another node's secret would make.
        let ns = builders.cache_ns("prj_1", "acme/web", None).unwrap();
        assert_eq!(ns, builders.cache_ns("prj_1", "acme/web", None).unwrap());
        assert_ne!(ns, builders.cache_ns("prj_1", "acme/web", Some("pv_fork")).unwrap());
        assert_ne!(ns, Builders::new(config("other")).cache_ns("prj_1", "acme/web", None).unwrap(), "made with the node's secret, not of ids alone");

        builders.room().await.unwrap();
        let scratch = builders.scratch().unwrap();
        let tree = scratch.path().join("tree");
        std::fs::create_dir_all(tree.join("site")).unwrap();
        std::fs::write(tree.join("site/index.html"), "from the Dockerfile's image\n").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", tree.join("host")).unwrap();
        let context = scratch.path().join("context");
        docker::copy_context(&tree, &context, 1 << 20).unwrap();
        assert!(std::fs::symlink_metadata(context.join("host")).unwrap().file_type().is_symlink(), "a link is copied as a link, never followed");
        assert!(docker::copy_context(&tree, &scratch.path().join("small"), 4).unwrap_err().to_string().contains("its build context is larger than"));

        let builder = builders.start("prj_1", false).await.unwrap();
        let container = format!("buildx_buildkit_{}0", builder.name);
        let limits = cli(&["inspect", "-f", "{{.HostConfig.Memory}} {{.HostConfig.CpuQuota}} {{.HostConfig.PidsLimit}}", &container]).await.unwrap();
        assert_eq!(limits, format!("{} 100000 {BUILDER_PIDS}", 512u64 << 20), "its memory, CPU and process limits");
        // Its own network: internal, no address of the host's, and only it and the proxy there.
        let (network, proxy_name) = (format!("{}-net", builder.name), builders.proxy_name().unwrap());
        let on = cli(&["network", "inspect", "-f", "{{.Internal}}|{{json .IPAM.Config}}|{{range .Containers}}{{.Name}} {{end}}", &network]).await.unwrap();
        let mut there: Vec<&str> = on.rsplit('|').next().unwrap().split_whitespace().collect();
        there.sort_unstable();
        let mut wanted = [container.as_str(), proxy_name.as_str()];
        wanted.sort_unstable();
        assert!(on.starts_with("true|") && !on.contains("Gateway") && there == wanted, "{on}");
        // The proxy is on that network and on the proxies' way out, and routes nothing between
        // them: forwarding is off in it.
        let sysctls = cli(&["inspect", "-f", "{{json .HostConfig.Sysctls}}", &proxy_name]).await.unwrap();
        assert!(sysctls.contains("\"net.ipv4.ip_forward\":\"0\""), "{sysctls}");
        // Its way out is never Docker's default network: a bridge where no container reaches
        // another, so nothing else on the host can use a preview's proxy.
        let out = docker::WAY_OUT;
        let nets = cli(&["inspect", "-f", "{{range $n, $c := .NetworkSettings.Networks}}{{$n}} {{end}}", &proxy_name]).await.unwrap();
        let mut nets: Vec<&str> = nets.split_whitespace().collect();
        nets.sort_unstable();
        let mut wanted = [network.as_str(), out];
        wanted.sort_unstable();
        assert_eq!(nets, wanted, "the builder's network and the way out, not `bridge`");
        let icc = cli(&["network", "inspect", "-f", "{{index .Options \"com.docker.network.bridge.enable_icc\"}}", out]).await.unwrap();
        assert_eq!(icc, "false");
        // This host as a container reaches it: Docker's default bridge's gateway.
        let host = cli(&["network", "inspect", "bridge", "-f", "{{(index .IPAM.Config 0).Gateway}}"]).await.unwrap();

        // A listener on this host, as the daemon's own BuildKit (or a builder with a route to the
        // host) would reach it.
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let (port, reached) = (listener.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
        let count = reached.clone();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let args = [("ROLL_LAYERS".to_string(), ns.clone())];
        let build = |revision: &str, text: String, closed: bool, max_bytes: u64| {
            let (of, context, dockerfile, args, builder) = (of(revision), context.clone(), scratch.path().join(format!("Dockerfile.{revision}")), args.clone(), builder.clone());
            std::fs::write(&dockerfile, text).unwrap();
            async move {
                let tail = Arc::new(parking_lot::Mutex::new(docker::Tail::new(64 << 10)));
                let b = code_preview::ImageBuild { of: &of, builder: Some(&builder), context: &context, dockerfile: &dockerfile, args: &args, closed, timeout: Duration::from_secs(180), max_bytes };
                let ran = Docker.build_image(&b, tail.clone()).await;
                let said = tail.lock().text();
                (ran, said)
            }
        };
        // Its steps reach the proxy (their way out), which refuses this host's private address;
        // nothing was given but roll's own argument.
        let proxy = builder.proxy.trim_start_matches("http://").replace(':', " ");
        let own = format!("FROM {BASE}\nARG ROLL_LAYERS\nWORKDIR /srv\nCOPY site .\nRUN nc -w 5 {proxy} </dev/null && echo layers=$ROLL_LAYERS > built.txt\nRUN wget -q -T 5 -O /dev/null http://{host}/ && exit 9 || true\nCMD [\"cat\", \"index.html\", \"built.txt\"]\n");
        let (ran, said) = build("r1", own.clone(), false, 1 << 30).await;
        assert_eq!(ran.unwrap(), 0, "{said}");
        assert!(Docker.has_build(&of("r1")).await);
        let labels = cli(&["image", "inspect", "--format", "{{index .Config.Labels \"sh.roll.code\"}} {{index .Config.Labels \"sh.roll.code.change\"}} {{index .Config.Labels \"sh.roll.code.revision\"}}", &image]).await.unwrap();
        assert_eq!(labels, format!("preview-image test-{id} r1"));
        // As a preview's containers are: on a network of its own.
        let preview = format!("roll-test-{id}-own");
        let net = code_preview::Isolation::network(&Docker, &preview, false).await.unwrap();
        let job = |name: &str, run: &str| code_preview::Job {
            kind: code_preview::Kind::Check,
            name: name.to_string(),
            image: String::new(),
            run: run.to_string(),
            env: Vec::new(),
            memory_mb: 128,
            cpus: 0.5,
            port: None,
            change: None,
            deadline: Duration::from_secs(60),
            cache: None,
            network: net.clone(),
            hardened: false,
            disk_bytes: None,
            keep: false,
            own_image: true,
        };
        for (run, want) in [("", format!("from the Dockerfile's image\nlayers={ns}")), ("pwd", "/srv".to_string())] {
            let name = format!("roll-test-{id}-own-{}", docker::random_suffix());
            Docker.create(&job(&name, run), &of("r1")).await.unwrap();
            let out = Arc::new(parking_lot::Mutex::new(docker::Tail::new(4096)));
            let code = Docker.attach(&name, out.clone()).await.unwrap();
            Docker.remove(&name).await;
            assert_eq!((code, out.lock().text()), (0, want), "run {run:?}");
        }
        code_preview::Isolation::remove_network(&Docker, &preview).await;
        // A closed build's steps have no route at all, not even to the proxy.
        let (ran, said) = build("r2", format!("FROM {BASE}\nRUN nc -w 5 {proxy} </dev/null && exit 9 || true\n"), true, 1 << 30).await;
        assert_eq!(ran.unwrap(), 0, "{said}");
        // What BuildKit fetches itself never reaches this host: it goes to the proxy, which
        // refuses the port (not 443 or 80), as it refused the step's private address above.
        let (ran, said) = build("r3", format!("FROM {BASE}\nADD http://{host}:{port}/x /x\n"), false, 1 << 30).await;
        assert!(ran.unwrap() != 0 && reached.load(Ordering::SeqCst) == 0 && !Docker.has_build(&of("r3")).await, "{} connections: {said}", reached.load(Ordering::SeqCst));
        let refused = cli(&["logs", &proxy_name]).await.unwrap();
        let refused: Vec<&str> = refused.lines().filter(|l| l.starts_with("refused ")).collect();
        assert!(refused.contains(&format!("refused {host} private").as_str()) && refused.contains(&format!("refused {host}").as_str()), "{refused:?}");
        // Another preview's kept build, on this host only: never a base.
        let (ran, said) = build("r4", format!("FROM {image}\nRUN true\n"), false, 1 << 30).await;
        assert!(ran.unwrap() != 0 && !Docker.has_build(&of("r4")).await, "{said}");
        // The first build again, past what an image may be: not kept, under any name.
        let (ran, _) = build("r5", own, false, 1).await;
        assert!(ran.unwrap_err().to_string().contains("more than a preview's image may be") && !Docker.has_build(&of("r5")).await);
        let left = cli(&["image", "ls", "--format", "{{.Repository}}:{{.Tag}}", "--filter", &format!("label=sh.roll.code.change=test-{id}")]).await.unwrap();
        assert!(left.lines().all(|i| i == image || i == docker::build_image(&of("r2"))), "only kept builds are left: {left}");
        assert_eq!(left.lines().count(), 2, "{left}");
        // A build that writes more than a build may is stopped while it runs, and so is one on a
        // node whose free space is under its floor (here: a floor nothing has).
        let (of6, dockerfile) = (of("r6"), scratch.path().join("Dockerfile.r6"));
        std::fs::write(&dockerfile, format!("FROM {BASE}\nRUN dd if=/dev/zero of=/big bs=1M count=200 && sleep 40\n")).unwrap();
        let b = code_preview::ImageBuild { of: &of6, builder: Some(&builder), context: &context, dockerfile: &dockerfile, args: &args, closed: true, timeout: Duration::from_secs(180), max_bytes: 1 << 30 };
        let wrote = builders.guard(Some(&builder), Docker.build_image(&b, Arc::new(parking_lot::Mutex::new(docker::Tail::new(4096)))), || false).await.unwrap_err().to_string();
        assert!(wrote.contains("it wrote more than the 64 MiB an image build may"), "{wrote}");
        let full = Builders::new(Config { disk_floor: u64::MAX, ..config("builds") });
        let low = full.guard(Some(&builder), async { tokio::time::sleep(Duration::from_secs(20)).await; Ok(0) }, || false).await.unwrap_err().to_string();
        assert!(low.contains("under the") && low.contains("an image build may leave"), "{low}");
        builders.stop(&builder).await;
        assert!(cli(&["inspect", "-f", "{{.Id}}", &container]).await.is_err() && cli(&["network", "inspect", "-f", "{{.Id}}", &network]).await.is_err(), "the builder and its network go with its build");
    };
    let outcome = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    for revision in ["r1", "r2", "r3", "r4", "r5", "r6"] {
        Docker.remove_build(&docker::build_image(&of(revision))).await;
    }
    builders.remove_all().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

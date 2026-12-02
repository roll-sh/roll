//! Cloud Native Buildpacks (`builder = "buildpacks"`), as Heroku, Fly and Cloud Run build a tree
//! nothing else describes: the builder image's buildpacks detect and build it.
//!
//! There's no `pack` and no Docker socket. `pack build` drives the lifecycle in containers it
//! starts on a Docker daemon, and its exporter writes the image to that daemon or to a registry.
//! Instead, the generated Dockerfile runs the lifecycle's `detector` and `builder` phases in a
//! `RUN` step on the builder image, and a last stage on the run image does the exporter's work:
//! it takes the app, its launch layers and the launcher. The build is an ordinary BuildKit build,
//! like every generated Dockerfile's, on every `Builder`. It has the same sandbox, the same
//! network (a closed environment's goes through its proxy), the variables as BuildKit secrets,
//! the same tag and labels, and the same scan. Nothing is cached between builds but BuildKit's
//! layers: the lifecycle's cache is the exporter's to save.
//!
//! roll runs every command in an instance with `sh` (a start command, a cron's, pre-deploy, a
//! shell). In the image, `sh` on the PATH is a script that runs it through the launcher, so it
//! gets the buildpacks' PATH and variables as their processes do.

use crate::df::Df;
use crate::{Commands, DEFAULT_PORT, Error, Overrides, Plan, Provider, Tree};
use std::collections::BTreeMap;

/// The default builder: Heroku's (Ubuntu 24.04, amd64 and arm64). It holds the buildpacks Heroku
/// runs: Node.js, Python, Ruby, Go, Java, Scala, PHP, .NET and a Procfile. Fly launches with
/// it too, and it reads a Procfile as Heroku does. It's pinned by its index's digest, so a build
/// only changes when roll moves it.
pub const BUILDER: &str = "heroku/builder:24@sha256:c9d2766ecbac8d51ddc4c33eab1ba9db5db1697e9ae348f13a6a1e1670334ae3";

/// [`BUILDER`]'s run image (its `stack.runImage`), pinned the same way.
pub const RUN_IMAGE: &str = "heroku/heroku:24@sha256:991546264150af5cdd8fe5ea0513b61f0775f26c59977b938ac98fce0340eac2";

/// The platform API the phases and the launcher speak (lifecycle 0.17 and later).
const PLATFORM_API: &str = "0.12";

/// An image reference a setting names, as it goes in a `FROM` line: `name[:tag][@digest]`,
/// nothing else, from a public registry and never one of roll apps' own ([`crate::check_base`]).
pub fn check_image(what: &str, image: &str) -> Result<(), String> {
    let ok = !image.is_empty()
        && image.len() <= 255
        && !image.starts_with(['-', '.', '/', ':', '@'])
        && image.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b));
    if !ok {
        return Err(format!("{what} is an image reference (name[:tag][@sha256:…]: letters, digits and . _ - / : @; at most 255)"));
    }
    crate::check_base(what, image)
}

pub(crate) fn plan(tree: &dyn Tree, o: &Overrides, procfile: &BTreeMap<String, String>) -> Result<Plan, Error> {
    let invalid = |e: String| Error::Invalid { file: "the build settings".into(), reason: e };
    let builder = o.builder_image.as_deref().unwrap_or(BUILDER);
    check_image("builder_image", builder).map_err(invalid)?;
    let run = match (&o.builder_image, &o.run_image) {
        (_, Some(r)) => r.as_str(),
        (None, None) => RUN_IMAGE,
        (Some(b), None) => b.as_str(),
    };
    check_image("run_image", run).map_err(invalid)?;
    // A cron names none: its own command runs (`sh -c`), so it takes the default one, if any.
    let process = o.process.as_deref();
    let mut notes = vec![format!("builder: buildpacks: {builder}'s buildpacks detect and build the tree (the lifecycle runs as a build step, with no Docker socket)")];
    if o.builder_image.is_some() && o.run_image.is_none() {
        notes.push(format!("the app runs on {builder} itself: set run_image to its run image for a smaller image"));
    } else {
        notes.push(format!("the app runs on {run}"));
    }
    for (what, set) in [("install", &o.install), ("build", &o.build)] {
        if set.is_some() {
            notes.push(format!("the {what} command is ignored: the buildpacks decide how to build"));
        }
    }
    match &o.start {
        Some(start) => notes.push(format!("start is set in the service: {start} runs instead of the buildpacks' processes")),
        None => notes.push(match process {
            Some(p) => format!("start: the buildpacks' {p} process, or their default one"),
            None => "start: the buildpacks' default process, if any (a cron runs its own command)".into(),
        }),
    }
    for (what, on) in [("packages", !o.packages.is_empty()), ("otel", o.otel), ("profiling", o.profiling)] {
        if on {
            notes.push(format!("{what}: not added to a buildpacks build (Heroku's builder installs .deb packages from project.toml's [com.heroku.buildpacks.deb-packages])"));
        }
    }
    let c = Commands { install: None, build: None, start: o.start.as_deref(), custom_install: false, env: &o.build_env, files: &o.build_files };
    let dockerfile = dockerfile(builder, run, process, &c);
    // Heroku's release phase, for the web service, as for a tree roll builds itself.
    let release = procfile.get("release").filter(|_| process == Some("web")).cloned();
    if let Some(cmd) = &release {
        notes.push(format!("pre-deploy: the Procfile's release: {cmd}"));
    }
    let mut uses = Vec::new();
    for (store, why) in crate::uses(tree) {
        uses.push(store);
        notes.push(format!("{why}: it uses {}", store.label()));
    }
    let variables = match crate::expects::expected(tree) {
        Some((file, names)) => {
            notes.push(format!("{file} names {} variable(s) it expects", names.len()));
            names
        }
        None => Vec::new(),
    };
    Ok(Plan {
        provider: Provider::Buildpacks,
        framework: None,
        language_version: None,
        install: None,
        build: None,
        start: o.start.clone(),
        port: DEFAULT_PORT,
        dockerfile,
        notes,
        spa: false,
        uses,
        variables,
        release,
        suggest: Default::default(),
        crons: Vec::new(),
        functions: Vec::new(),
        edge: Vec::new(),
        otel: None,
        profiler: None,
        next_cache: false,
        source_maps: false,
    })
}

/// What in the tree says it's built with buildpacks, for the detection error to suggest them.
pub(crate) fn hint(tree: &dyn Tree) -> Option<&'static str> {
    let app_json = || crate::text(tree, "app.json").is_some_and(|t| t.contains("\"buildpacks\""));
    if tree.exists("project.toml") {
        Some("project.toml: a Cloud Native Buildpacks project")
    } else if tree.exists(".buildpacks") || app_json() {
        Some("Heroku buildpacks named")
    } else if tree.exists("Procfile") {
        Some("a Procfile, as buildpacks read")
    } else {
        None
    }
}

/// A shell variable's name, as the platform's `env/<NAME>` file takes it.
fn shell_name(k: &str) -> bool {
    k.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn dockerfile(builder: &str, run: &str, process: Option<&str>, c: &Commands<'_>) -> String {
    let mut df = Df::new(c);
    df.from(builder, Some("build"));
    // As the builder's user, which owns /workspace and /layers.
    let mut s = String::from("set -eu\nmkdir -p /tmp/roll-out/workspace /tmp/roll-out/layers /tmp/roll-cnb/process /tmp/roll-cnb/roll\ncp -a /roll-source/. /workspace/\n");
    // The build's variables, where the lifecycle hands a platform's to buildpacks
    // (`<platform>/env/<NAME>`): a directory removed before the step ends, so in no layer. A
    // variable kept as a file is at its path instead.
    s.push_str("P=$(mktemp -d)\ntrap 'rm -rf \"$P\"' EXIT\nmkdir \"$P/env\"\n");
    for k in c.env.iter().filter(|k| shell_name(k) && !c.files.iter().any(|(n, _)| n == *k)) {
        s.push_str(&format!("printf %s \"${k}\" > \"$P/env/{k}\"\n"));
    }
    // The run image's target, as the lifecycle's analyzer would have read it: the same distro as
    // the builder's.
    s.push_str(&format!(
        r#"if [ -r /etc/os-release ]; then . /etc/os-release; fi
case "$(uname -m)" in x86_64) arch=amd64;; aarch64) arch=arm64;; *) arch=$(uname -m);; esac
printf '[run-image]\n  reference = "%s"\n  image = "%s"\n  [run-image.target]\n    os = "linux"\n    arch = "%s"\n    [run-image.target.distro]\n      name = "%s"\n      version = "%s"\n' '{run}' '{run}' "$arch" "${{ID:-}}" "${{VERSION_ID:-}}" > /layers/analyzed.toml
export CNB_PLATFORM_API={PLATFORM_API}
/cnb/lifecycle/detector -platform "$P"
/cnb/lifecycle/builder -platform "$P"
"#
    ));
    // What the exporter puts in an image: the launch layers and the launch SBOM.
    s.push_str(
        r#"for t in /layers/*/*.toml; do d=${t%.toml}; [ -d "$d" ] || continue; grep -Eq '^[[:space:]]*launch[[:space:]]*=[[:space:]]*true' "$t" || rm -rf "$d"; done
rm -rf /layers/sbom/build /layers/sbom/cache /layers/*.toml
types=$(sed -n 's/^ *type = "\([A-Za-z0-9._-]*\)"$/\1/p' /layers/config/metadata.toml)
for t in $types; do ln -s /cnb/lifecycle/launcher "/tmp/roll-cnb/process/$t"; done
"#,
    );
    // The launcher takes its process from the name it's run by (`/cnb/process/web`).
    // A cron with neither builds anyway: what it runs is its own command.
    if c.start.is_none() {
        let none = match process {
            Some(p) => format!(r#"echo "the buildpacks made no {p} process and no default one (they made: ${{types:-none}}): set the start command" >&2; exit 1"#),
            None => r#"echo "the buildpacks made no default process (they made: ${types:-none}): a cron runs its own command"; want="#.into(),
        };
        s.push_str(&format!(
            r#"want={}
[ -n "$want" ] && [ -e "/tmp/roll-cnb/process/$want" ] || want=$(sed -n 's/^buildpack-default-process-type = "\([A-Za-z0-9._-]*\)"$/\1/p' /layers/config/metadata.toml)
if [ -z "$want" ] || [ ! -e "/tmp/roll-cnb/process/$want" ]; then {none}; fi
if [ -n "$want" ]; then echo "it runs the buildpacks' $want process"; printf '#!/bin/sh\nexec /cnb/process/%s "$@"\n' "$want" > /tmp/roll-cnb/roll/start
else printf '#!/bin/sh\necho "no process to start: a cron runs its own command" >&2\nexit 1\n' > /tmp/roll-cnb/roll/start; fi
chmod 755 /tmp/roll-cnb/roll/start
"#,
            process.unwrap_or("")
        ));
    }
    // Moved, not copied (they're this step's own files): owned by the builder's user, as the
    // exporter leaves them.
    s.push_str(r#"for d in workspace layers; do for f in /$d/* /$d/.[!.]* /$d/..?*; do if [ -e "$f" ] || [ -L "$f" ]; then mv "$f" /tmp/roll-out/$d/; fi; done; done"#);
    df.run_mounted("--mount=type=bind,target=/roll-source ", &[], &s);
    df.from(run, None);
    df.line("COPY --from=build /cnb/lifecycle/launcher /cnb/lifecycle/launcher");
    df.line("COPY --from=build --chown=0:0 /tmp/roll-cnb/ /cnb/");
    df.line("COPY --chmod=755 <<'ROLL' /cnb/roll/sh");
    df.line("#!/bin/sh");
    df.line("# roll runs its commands with sh: through the launcher, once, they get what the buildpacks set.");
    df.line("case \":$PATH:\" in *:/layers/*) exec /bin/sh \"$@\";; esac");
    df.line("exec /cnb/lifecycle/launcher -- /bin/sh \"$@\"");
    df.line("ROLL");
    df.line("COPY --from=build /tmp/roll-out/ /");
    df.line(&format!("ENV CNB_PLATFORM_API={PLATFORM_API} CNB_LAYERS_DIR=/layers CNB_APP_DIR=/workspace PATH=/cnb/roll:/cnb/process:/cnb/lifecycle:$PATH PORT={DEFAULT_PORT}"));
    df.line("WORKDIR /workspace");
    df.line(&format!("EXPOSE {DEFAULT_PORT}"));
    match c.start {
        Some(start) => df.line(&format!("ENTRYPOINT [\"sh\", \"-c\", {}]", crate::df::json(&crate::df::exec(start)))),
        None => df.line("ENTRYPOINT [\"/cnb/roll/start\"]"),
    }
    df.finish()
}

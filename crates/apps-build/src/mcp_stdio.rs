//! The image of a stdio MCP server that roll's MCP gateway runs on roll apps (docs/mcp.md, "stdio
//! servers"): what runs (a container image pinned by digest, or a package at an exact version) and
//! the Dockerfile that builds it behind roll's bridge (`crates/roll-mcp-bridge`).
//!
//! The Dockerfile is roll's, never the operator's, and it passes the checks every build's does
//! ([`crate::check_base`], [`crate::check_fetches`]): public base images pinned by digest, no
//! `ADD <url>`. A package is installed in a `RUN` step (through the build's egress proxy, on a
//! closed environment's builder), at the version given and no other: there's never a `latest`, a
//! tag or a range. The bridge is compiled from its one std-only source file in a stage of its own,
//! so nothing unpinned is fetched to make it.
//!
//! A package's dependencies are frozen ([`Install`]): its first build resolves them and keeps
//! the lockfile (npm's `package-lock.json`, uv's hashed requirements), which the build writes to
//! [`PACKAGES_FILE`] for roll's bridge to answer; later builds install exactly that lockfile
//! (`npm ci`, `uv pip sync --require-hashes`). An npm build stops on an invalid registry
//! signature or attestation (`npm audit signatures`); a missing signature is only counted.
//! [`installed`] reads what a build recorded.

use serde::Serialize;
use serde_json::Value;

/// The bridge's source in the tree beside the Dockerfile (`roll_mcp_bridge::FILE`).
pub const BRIDGE_FILE: &str = "roll-mcp-bridge.rs";
/// Where the bridge listens (`PORT`, which roll apps sets to the service's port).
pub const PORT: u16 = 8080;
pub const ARGS_MAX: usize = 32;
pub const ARG_MAX: usize = 1024;

/// What compiles the bridge: `rustc` with musl, so it's static and runs in any image.
const RUST: &str = "rust:1.99-alpine@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383";
/// What an npm package runs on (`npx`).
const NODE: &str = "node:24-bookworm-slim@sha256:f3690d9da7fcdea20facb2f14f08cbd0f6e442164d8b4bae44f11e850597b48f";
/// What a PyPI package runs on (`uvx`).
const UV: &str = "ghcr.io/astral-sh/uv:python3.13-bookworm-slim@sha256:531f855bda2c73cd6ef67d56b733b357cea384185b3022bd09f05e002cd144ca";

/// Where a package's build writes what it installed (`roll_mcp_bridge::PACKAGES_FILE`, which
/// the bridge answers): `{manager, lock, provenance, missing_signatures?}`.
pub const PACKAGES_FILE: &str = "/opt/roll/packages.json";
/// The most a lockfile may be: one over it isn't kept, and the next build resolves again.
pub const LOCK_MAX: usize = 4 << 20;
/// The most packages one lockfile may name.
pub const PACKAGES_MAX: usize = 10_000;
/// npm's lockfile, and uv's hashed requirements, in the tree and the image.
pub const NPM_LOCK: &str = "package-lock.json";
pub const PYPI_LOCK: &str = "requirements.txt";
/// roll's scripts that check and record what a build installed ([`PACKAGES_FILE`]).
const NPM_SCRIPT: (&str, &str) = ("roll-mcp-packages.js", include_str!("mcp_stdio/packages.js"));
const PYPI_SCRIPT: (&str, &str) = ("roll-mcp-packages.py", include_str!("mcp_stdio/packages.py"));

/// How a package's build installs its dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install<'a> {
    /// Resolved now (its first build, `refresh: true`, a new package or version). `nonce` is in
    /// the resolving step, so a builder's cache never answers it with an older resolution.
    Fresh { nonce: &'a str },
    /// Exactly the lockfile an earlier build kept.
    Locked(&'a str),
}

/// What runs, as the operator named it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Run {
    /// A container image pinned by digest (`ghcr.io/github/github-mcp-server@sha256:…`); its
    /// arguments are the whole command, since the bridge takes the image's entrypoint.
    Image(String),
    /// `npm:<name>@<version>`, run with `npx`.
    Npm { name: String, version: String },
    /// `pypi:<name>==<version>`, run with `uvx`.
    Pypi { name: String, version: String },
}

impl Run {
    /// A container image, which must be pinned by digest and come from a public registry.
    pub fn image(image: &str) -> Result<Run, String> {
        let image = image.trim();
        let digest = image.split_once("@sha256:").map(|(_, d)| d);
        let ok = !image.is_empty() && image.len() <= 255 && !image.starts_with('-') && image.bytes().all(|b| b.is_ascii_graphic());
        if !ok || !digest.is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())) {
            return Err("stdio.image is an image pinned by digest (name@sha256:<64 hex>): a tag can move".into());
        }
        crate::check_base("stdio.image", image)?;
        Ok(Run::Image(image.to_string()))
    }

    /// A package at an exact version: `npm:@scope/name@1.2.3` or `pypi:name==1.2.3`.
    pub fn package(spec: &str) -> Result<Run, String> {
        let spec = spec.trim();
        if let Some(rest) = spec.strip_prefix("npm:") {
            // The version follows the last `@` that isn't the scope's.
            let (name, version) = match rest.rfind('@').filter(|i| *i > 0) {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => return Err(format!("stdio.package {spec:?} names no version: npm:<name>@<exact version>")),
            };
            if !npm_name(name) {
                return Err(format!("stdio.package: {name:?} isn't an npm package's name"));
            }
            if !semver(version) {
                return Err(format!("stdio.package: {version:?} isn't an exact version (1.2.3): never a tag, a range or latest"));
            }
            return Ok(Run::Npm { name: name.into(), version: version.into() });
        }
        if let Some(rest) = spec.strip_prefix("pypi:") {
            let Some((name, version)) = rest.split_once("==") else { return Err(format!("stdio.package {spec:?} names no version: pypi:<name>==<exact version>")) };
            if !pypi_name(name) {
                return Err(format!("stdio.package: {name:?} isn't a PyPI package's name"));
            }
            if !pep440(version) {
                return Err(format!("stdio.package: {version:?} isn't an exact version (1.2.3): never a range or a wildcard"));
            }
            return Ok(Run::Pypi { name: name.into(), version: version.into() });
        }
        Err("stdio.package is npm:<name>@<version> or pypi:<name>==<version>".into())
    }

    /// As it was named: the image, or the package with its registry.
    pub fn named(&self) -> String {
        match self {
            Run::Image(i) => i.clone(),
            Run::Npm { name, version } => format!("npm:{name}@{version}"),
            Run::Pypi { name, version } => format!("pypi:{name}=={version}"),
        }
    }
}

/// The server's arguments: at most [`ARGS_MAX`], each at most [`ARG_MAX`] bytes, no control
/// characters. An image's are its whole command, so it has at least one.
pub fn check_args(run: &Run, args: &[String]) -> Result<(), String> {
    if args.len() > ARGS_MAX {
        return Err(format!("stdio.args: at most {ARGS_MAX}"));
    }
    if let Some(a) = args.iter().find(|a| a.len() > ARG_MAX || a.chars().any(char::is_control)) {
        return Err(format!("stdio.args: {:?} is over {ARG_MAX} bytes or holds a control character", a.chars().take(64).collect::<String>()));
    }
    if matches!(run, Run::Image(_)) && args.first().is_none_or(|a| a.trim().is_empty()) {
        return Err("stdio.args: an image's are its whole command (the program first), since roll's bridge takes its entrypoint".into());
    }
    Ok(())
}

/// The Dockerfile: the bridge compiled in a stage of its own, then the server's image (or a
/// runtime with the package installed, as `install` says) with the bridge as its entrypoint,
/// running the server. Its tree is this and [`files`].
pub fn dockerfile(run: &Run, args: &[String], install: Install) -> String {
    let (from, install, command): (&str, String, Vec<String>) = match run {
        Run::Image(image) => (image, String::new(), Vec::new()),
        Run::Npm { name, version } => {
            let (copy, resolve) = match install {
                Install::Fresh { nonce } => (String::new(), format!("ROLL_RESOLVE={nonce} npm install")),
                Install::Locked(_) => (format!(" {NPM_LOCK}"), "npm ci".into()),
            };
            (
                NODE,
                // No package's install scripts run, at the build or after (npx): MCP servers
                // published to npm need none, and a dependency's would run code nobody reviewed.
                // `npm audit signatures` exits 1 on a missing signature too: roll's script reads
                // its answer and stops only on an invalid one.
                format!(
                    "WORKDIR /opt/mcp\n\
                     ENV npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false npm_config_ignore_scripts=true\n\
                     COPY package.json{copy} {script} /opt/mcp/\n\
                     RUN {resolve} --ignore-scripts --no-audit\n\
                     RUN (npm audit signatures --json --include-attestations > /tmp/roll-signatures.json || true) && node {script} /tmp/roll-signatures.json {PACKAGES_FILE} && rm -f /tmp/roll-signatures.json {script}\n",
                    script = NPM_SCRIPT.0
                ),
                vec!["npx".into(), "--offline".into(), "--yes".into(), format!("{name}@{version}")],
            )
        }
        Run::Pypi { name, .. } => {
            let resolve = match install {
                Install::Fresh { nonce } => format!("COPY requirements.in {script} /opt/mcp/\nRUN ROLL_RESOLVE={nonce} uv pip compile requirements.in --generate-hashes --no-header -o {PYPI_LOCK}\n", script = PYPI_SCRIPT.0),
                Install::Locked(_) => format!("COPY {PYPI_LOCK} {script} /opt/mcp/\n", script = PYPI_SCRIPT.0),
            };
            (
                UV,
                // Exactly the hashed requirements, in a venv of their own: the command is the
                // package's own (what `uvx <name>` runs), and nothing is fetched once it's built.
                "WORKDIR /opt/mcp\nENV UV_CACHE_DIR=/opt/mcp/cache UV_PYTHON_DOWNLOADS=never\n".to_string()
                    + &resolve
                    + &format!(
                        "RUN uv venv /opt/mcp/venv && uv pip sync --python /opt/mcp/venv/bin/python --require-hashes {PYPI_LOCK} && python3 {script} {PYPI_LOCK} {PACKAGES_FILE} && rm -rf /opt/mcp/cache {script} && chmod -R a+rX /opt/mcp /opt/roll\n",
                        script = PYPI_SCRIPT.0
                    ),
                vec![format!("/opt/mcp/venv/bin/{name}")],
            )
        }
    };
    let entry: Vec<String> = ["/usr/local/bin/roll-mcp-bridge".to_string(), "--".into()].into_iter().chain(command).chain(args.iter().cloned()).collect();
    format!(
        "# A stdio MCP server behind roll's bridge (docs/mcp.md, \"stdio servers\"), written by roll.\n\
         FROM {RUST} AS bridge\n\
         COPY {BRIDGE_FILE} /src/{BRIDGE_FILE}\n\
         RUN rustc --edition 2024 -O -C target-feature=+crt-static -o /roll-mcp-bridge /src/{BRIDGE_FILE}\n\
         \n\
         FROM {from}\n\
         {install}\
         COPY --from=bridge /roll-mcp-bridge /usr/local/bin/roll-mcp-bridge\n\
         ENV PORT={PORT}\n\
         EXPOSE {PORT}\n\
         ENTRYPOINT {}\n\
         CMD []\n",
        serde_json::to_string(&entry).expect("strings")
    )
}

/// The files of its tree besides the Dockerfile and the bridge: for a package, what it installs
/// (npm's `package.json`, written by roll; the lockfile when it's [`Install::Locked`], or uv's
/// one requirement when it's resolved now) and roll's script that records what was installed.
pub fn files(run: &Run, install: Install) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match run {
        Run::Image(_) => return out,
        Run::Npm { name, version } => {
            let pkg = serde_json::json!({ "name": "roll-mcp-server", "version": "0.0.0", "private": true, "dependencies": { name: version } });
            out.push(("package.json", format!("{pkg:#}\n")));
            if let Install::Locked(lock) = install {
                out.push((NPM_LOCK, lock.to_string()));
            }
            out.push((NPM_SCRIPT.0, NPM_SCRIPT.1.to_string()));
        }
        Run::Pypi { name, version } => {
            match install {
                Install::Fresh { .. } => out.push(("requirements.in", format!("{name}=={version}\n"))),
                Install::Locked(lock) => out.push((PYPI_LOCK, lock.to_string())),
            }
            out.push((PYPI_SCRIPT.0, PYPI_SCRIPT.1.to_string()));
        }
    }
    out
}

/// One package a build installed: its name (PyPI's normalized), its version, what pins its bytes
/// (npm's `integrity`, or the requirement's sorted hashes) and whether its registry has
/// provenance for it (`None`: unknown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
    #[serde(skip)]
    pub pinned: String,
    pub provenance: Option<bool>,
}

/// What a build installed ([`PACKAGES_FILE`]): its lockfile, whole, and the packages it names.
#[derive(Clone, Debug)]
pub struct Installed {
    pub lock: String,
    pub packages: Vec<Package>,
    /// The packages npm found no registry signature for (`name@version`): shown, never refused.
    pub missing_signatures: Vec<String>,
}

/// What a build of `run` recorded ([`PACKAGES_FILE`], as the bridge answers it): its lockfile is
/// parsed here, never taken from the record's word, and each package's provenance looked up in
/// it. An image records nothing.
pub fn installed(run: &Run, record: &[u8]) -> Result<Installed, String> {
    let v: Value = serde_json::from_slice(record).map_err(|e| format!("what the build recorded isn't JSON: {e}"))?;
    let manager = match run {
        Run::Image(_) => return Err("an image's build installs nothing".into()),
        Run::Npm { .. } => "npm",
        Run::Pypi { .. } => "pypi",
    };
    if v["manager"].as_str() != Some(manager) {
        return Err(format!("the build recorded {}'s packages, not {manager}'s", v["manager"]));
    }
    let lock = v["lock"].as_str().ok_or("the build recorded no lockfile")?;
    if lock.len() > LOCK_MAX {
        return Err(format!("its lockfile is over {} MiB", LOCK_MAX >> 20));
    }
    let mut packages = match run {
        Run::Npm { .. } => npm_packages(lock)?,
        _ => pypi_packages(lock)?,
    };
    if packages.is_empty() {
        return Err("its lockfile names no package".into());
    }
    let provenance = v["provenance"].as_object();
    for p in &mut packages {
        p.provenance = provenance.map(|m| m.get(&format!("{}@{}", p.name, p.version)).and_then(Value::as_bool).unwrap_or(false));
    }
    let missing_signatures = v["missing_signatures"].as_array().into_iter().flatten().filter_map(Value::as_str).take(PACKAGES_MAX).map(str::to_string).collect();
    Ok(Installed { lock: lock.to_string(), packages, missing_signatures })
}

/// npm's lockfile (version 2 or 3): every installed package under `node_modules`, by its name
/// and version, once.
fn npm_packages(lock: &str) -> Result<Vec<Package>, String> {
    let v: Value = serde_json::from_str(lock).map_err(|e| format!("its package-lock.json isn't JSON: {e}"))?;
    let all = v["packages"].as_object().ok_or("its package-lock.json has no packages (lockfileVersion 2 or later)")?;
    let mut out: Vec<Package> = Vec::new();
    for (at, p) in all {
        let Some(i) = at.rfind("node_modules/") else { continue };
        if p["link"].as_bool() == Some(true) {
            continue;
        }
        let name = p["name"].as_str().unwrap_or(&at[i + "node_modules/".len()..]);
        let Some(version) = p["version"].as_str() else { continue };
        out.push(Package { name: name.into(), version: version.into(), pinned: p["integrity"].as_str().unwrap_or_default().into(), provenance: None });
        if out.len() > PACKAGES_MAX {
            return Err(format!("its lockfile names over {PACKAGES_MAX} packages"));
        }
    }
    out.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    out.dedup_by(|a, b| a.name == b.name && a.version == b.version);
    Ok(out)
}

/// uv's hashed requirements (`uv pip compile --generate-hashes`): each `name==version` with its
/// hashes, a requirement's lines joined; comments and options aside.
fn pypi_packages(lock: &str) -> Result<Vec<Package>, String> {
    let joined = lock.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut out: Vec<Package> = Vec::new();
    for line in joined.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('-')) {
        let req = line.split([';', ' ', '\t']).next().unwrap_or_default();
        let Some((name, version)) = req.split_once("==") else { return Err(format!("its requirements pin {req:?} to no exact version")) };
        let name = name.split('[').next().unwrap_or_default();
        if !pypi_name(name) || !pep440(version) {
            return Err(format!("its requirements name {req:?}, which isn't a package at an exact version"));
        }
        let mut hashes: Vec<&str> = line.split_whitespace().filter_map(|w| w.strip_prefix("--hash=")).collect();
        if hashes.is_empty() {
            return Err(format!("its requirements pin {name} to no hash"));
        }
        hashes.sort_unstable();
        out.push(Package { name: normalized(name), version: version.into(), pinned: hashes.join(","), provenance: None });
        if out.len() > PACKAGES_MAX {
            return Err(format!("its requirements name over {PACKAGES_MAX} packages"));
        }
    }
    out.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    Ok(out)
}

/// PEP 503's form of a name: lowercase, each run of `-`, `_` and `.` one `-`.
fn normalized(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// What changed from `before` to `after`: packages added, removed, and at another version.
pub fn changes(before: &[Package], after: &[Package]) -> Value {
    use std::collections::BTreeMap;
    let versions = |ps: &[Package]| {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in ps {
            m.entry(p.name.clone()).or_default().push(p.version.clone());
        }
        m
    };
    let (was, now) = (versions(before), versions(after));
    let (mut added, mut removed, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for (name, to) in &now {
        match was.get(name) {
            None => to.iter().for_each(|v| added.push(serde_json::json!({ "name": name, "version": v }))),
            Some(from) if from != to => changed.push(serde_json::json!({ "name": name, "from": from.join(", "), "to": to.join(", ") })),
            Some(_) => {}
        }
    }
    for (name, from) in &was {
        if !now.contains_key(name) {
            from.iter().for_each(|v| removed.push(serde_json::json!({ "name": name, "version": v })));
        }
    }
    serde_json::json!({ "added": added, "removed": removed, "changed": changed })
}

/// npm's rules for a name: lowercase, URL-safe, at most 214, `@scope/` optional.
fn npm_name(name: &str) -> bool {
    let part = |p: &str| !p.is_empty() && !p.starts_with('.') && !p.starts_with('_') && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_' | b'~'));
    let ok = match name.strip_prefix('@') {
        Some(scoped) => scoped.split_once('/').is_some_and(|(s, n)| part(s) && part(n)),
        None => part(name),
    };
    ok && name.len() <= 214
}

/// An exact semantic version: `MAJOR.MINOR.PATCH`, a pre-release and build allowed.
fn semver(v: &str) -> bool {
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => (&v[..i], &v[i..]),
        None => (v, ""),
    };
    let nums: Vec<&str> = core.split('.').collect();
    nums.len() == 3 && nums.iter().all(|n| !n.is_empty() && n.len() <= 16 && n.bytes().all(|b| b.is_ascii_digit())) && rest.len() <= 128 && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
}

/// PyPI's rules for a name (PEP 508): letters, digits, `.`, `_`, `-`, starting and ending with a
/// letter or digit.
fn pypi_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty() && name.len() <= 128 && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')) && b[0].is_ascii_alphanumeric() && b[b.len() - 1].is_ascii_alphanumeric()
}

/// One exact PEP 440 version (`1.2.3`, `2.0.0rc1`, `1.0.post1`): it starts with a digit, and
/// has no wildcard, comparison or range.
fn pep440(v: &str) -> bool {
    !v.is_empty() && v.len() <= 64 && v.as_bytes()[0].is_ascii_digit() && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'!' | b'+' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an exact version or a digest is taken, and what's written passes every build's checks.
    #[test]
    fn only_pinned_servers_and_their_dockerfile_passes_the_build_checks() {
        for bad in ["npm:@scope/pkg", "npm:pkg@latest", "npm:pkg@^1.2.3", "npm:pkg@1.2", "npm:Pkg@1.2.3", "npm:pkg@1.2.3 && curl", "pypi:pkg>=1.0", "pypi:pkg==1.*", "pypi:pkg", "pip:pkg==1", "pkg@1.2.3"] {
            assert!(Run::package(bad).is_err(), "{bad}");
        }
        for bad in ["ghcr.io/github/github-mcp-server:latest", "ghcr.io/x/y@sha256:abc", "10.0.0.1:5000/x@sha256:0000000000000000000000000000000000000000000000000000000000000000", "roll-apps-svc_x@sha256:0000000000000000000000000000000000000000000000000000000000000000"] {
            assert!(Run::image(bad).is_err(), "{bad}");
        }
        let npm = Run::package("npm:@modelcontextprotocol/server-github@2025.4.8").unwrap();
        assert_eq!(npm, Run::Npm { name: "@modelcontextprotocol/server-github".into(), version: "2025.4.8".into() });
        let image = Run::image("ghcr.io/github/github-mcp-server@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef").unwrap();
        assert!(check_args(&image, &[]).is_err(), "an image's command is named");
        assert!(check_args(&npm, &["--x\u{1b}".into()]).is_err());
        let fresh = Install::Fresh { nonce: "n0nce" };
        for (run, args, install) in [
            (npm.clone(), vec!["--read-only".to_string(), "it's \"quoted\"".into()], fresh),
            (npm, vec![], Install::Locked("{}")),
            (Run::package("pypi:mcp-server-time==2025.9.25").unwrap(), vec![], fresh),
            (Run::package("pypi:mcp-server-time==2025.9.25").unwrap(), vec![], Install::Locked("x==1")),
            (image, vec!["/server/github-mcp-server".into(), "stdio".into()], fresh),
        ] {
            check_args(&run, &args).unwrap();
            let df = dockerfile(&run, &args, install);
            crate::check_fetches(&df).unwrap();
            for i in crate::build_images(&df) {
                crate::check_base("FROM", &i).unwrap();
                assert!(i.contains("@sha256:"), "{i} is pinned");
            }
            let entry = df.lines().find_map(|l| l.strip_prefix("ENTRYPOINT ")).unwrap();
            let entry: Vec<String> = serde_json::from_str(entry).unwrap();
            assert_eq!(&entry[..2], ["/usr/local/bin/roll-mcp-bridge", "--"]);
            assert_eq!(&entry[entry.len() - args.len()..], &args[..], "{df}");
            // Every file a COPY names is in the tree.
            let tree: Vec<&str> = files(&run, install).iter().map(|(n, _)| *n).collect();
            for l in df.lines().filter_map(|l| l.strip_prefix("COPY ")).filter(|l| !l.starts_with("--from") && !l.contains(BRIDGE_FILE)) {
                let named: Vec<&str> = l.split_whitespace().collect();
                assert!(named[..named.len() - 1].iter().all(|n| tree.contains(n)), "{l}: {tree:?}");
            }
        }
    }

    /// A package's later builds install exactly the lockfile its first kept, and only a fresh
    /// resolve runs past a builder's cache; an npm build checks signatures.
    #[test]
    fn a_kept_lockfile_is_installed_exactly() {
        let npm = Run::package("npm:@acme/tracker-mcp@1.4.2").unwrap();
        let fresh = dockerfile(&npm, &[], Install::Fresh { nonce: "k1" });
        assert!(fresh.contains("RUN ROLL_RESOLVE=k1 npm install --ignore-scripts") && !fresh.contains(NPM_LOCK), "{fresh}");
        let locked = dockerfile(&npm, &[], Install::Locked("{}"));
        assert!(locked.contains(&format!("COPY package.json {NPM_LOCK} ")) && locked.contains("RUN npm ci --ignore-scripts") && !locked.contains("npm install"), "{locked}");
        for df in [&fresh, &locked] {
            assert!(df.contains("npm audit signatures --json --include-attestations") && df.contains(PACKAGES_FILE), "{df}");
        }
        assert_eq!(files(&npm, Install::Locked("the lock")).iter().find(|(n, _)| *n == NPM_LOCK).map(|(_, t)| t.as_str()), Some("the lock"));
        let pkg: Value = serde_json::from_str(&files(&npm, Install::Locked("")).iter().find(|(n, _)| *n == "package.json").unwrap().1).unwrap();
        assert_eq!(pkg["dependencies"]["@acme/tracker-mcp"], "1.4.2", "the exact version");
        let py = Run::package("pypi:mcp-server-time==2025.9.25").unwrap();
        let fresh = dockerfile(&py, &[], Install::Fresh { nonce: "k2" });
        assert!(fresh.contains("RUN ROLL_RESOLVE=k2 uv pip compile requirements.in --generate-hashes"), "{fresh}");
        let locked = dockerfile(&py, &[], Install::Locked("x==1"));
        assert!(!locked.contains("uv pip compile") && locked.contains("uv pip sync --python /opt/mcp/venv/bin/python --require-hashes requirements.txt"), "{locked}");
    }

    /// What a build recorded: its lockfile's packages (npm's, and uv's hashed requirements, as
    /// recorded from each tool), each with its provenance, and what changed between two.
    #[test]
    fn what_a_build_installed_and_what_changed() {
        let npm = Run::package("npm:@acme/tracker-mcp@1.4.2").unwrap();
        let lock = serde_json::json!({ "name": "roll-mcp-server", "lockfileVersion": 3, "requires": true, "packages": {
            "": { "name": "roll-mcp-server", "dependencies": { "@acme/tracker-mcp": "1.4.2" } },
            "node_modules/@acme/tracker-mcp": { "version": "1.4.2", "integrity": "sha512-a" },
            "node_modules/zod": { "version": "3.25.76", "integrity": "sha512-z" },
            "node_modules/@acme/tracker-mcp/node_modules/zod": { "version": "4.0.1", "integrity": "sha512-y" },
            "node_modules/local": { "link": true, "resolved": "../local" },
        } });
        let record = serde_json::json!({ "manager": "npm", "lock": lock.to_string(), "provenance": { "@acme/tracker-mcp@1.4.2": true }, "missing_signatures": ["zod@4.0.1"] });
        let got = installed(&npm, record.to_string().as_bytes()).unwrap();
        let named: Vec<(String, String, Option<bool>)> = got.packages.iter().map(|p| (p.name.clone(), p.version.clone(), p.provenance)).collect();
        assert_eq!(named, [("@acme/tracker-mcp".into(), "1.4.2".into(), Some(true)), ("zod".into(), "3.25.76".into(), Some(false)), ("zod".into(), "4.0.1".into(), Some(false))]);
        assert_eq!(got.missing_signatures, ["zod@4.0.1"]);
        let unknown = serde_json::json!({ "manager": "npm", "lock": lock.to_string(), "provenance": null });
        assert!(installed(&npm, unknown.to_string().as_bytes()).unwrap().packages.iter().all(|p| p.provenance.is_none()), "an npm that can't say");
        assert!(installed(&npm, br#"{"manager":"pypi","lock":"x==1 --hash=sha256:00"}"#).is_err(), "another manager's");

        // As `uv pip compile --generate-hashes --no-header` writes them.
        let reqs = "anyio==4.9.0 \\\n    --hash=sha256:aa \\\n    --hash=sha256:bb\n    # via\n    #   mcp\nMCP_Server.Time==2025.9.25 \\\n    --hash=sha256:cc\n    # via -r requirements.in\ncolorama==0.4.6 ; sys_platform == 'win32' \\\n    --hash=sha256:dd\n";
        let py = Run::package("pypi:mcp-server-time==2025.9.25").unwrap();
        let record = serde_json::json!({ "manager": "pypi", "lock": reqs, "provenance": { "mcp-server-time@2025.9.25": true } });
        let got = installed(&py, record.to_string().as_bytes()).unwrap();
        let named: Vec<(&str, &str, &str, Option<bool>)> = got.packages.iter().map(|p| (p.name.as_str(), p.version.as_str(), p.pinned.as_str(), p.provenance)).collect();
        assert_eq!(named, [("anyio", "4.9.0", "sha256:aa,sha256:bb", Some(false)), ("colorama", "0.4.6", "sha256:dd", Some(false)), ("mcp-server-time", "2025.9.25", "sha256:cc", Some(true))]);
        let unhashed = serde_json::json!({ "manager": "pypi", "lock": "anyio==4.9.0\n" });
        assert!(installed(&py, unhashed.to_string().as_bytes()).is_err(), "a requirement without a hash isn't a lockfile");

        let mut after = got.packages.clone();
        after.retain(|p| p.name != "colorama");
        after[0].version = "4.10.0".into();
        after.push(Package { name: "httpx".into(), version: "0.28.1".into(), pinned: String::new(), provenance: None });
        assert_eq!(
            changes(&got.packages, &after),
            serde_json::json!({ "added": [{ "name": "httpx", "version": "0.28.1" }], "removed": [{ "name": "colorama", "version": "0.4.6" }], "changed": [{ "name": "anyio", "from": "4.9.0", "to": "4.10.0" }] })
        );
    }

    /// roll's npm script, on what `npm audit signatures --json --include-attestations` answers
    /// (recorded from npm 11): an invalid signature stops the build, a missing one doesn't, an
    /// audit that answered nothing stops it, and provenance is recorded.
    #[test]
    fn an_npm_build_stops_on_an_invalid_signature_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(NPM_LOCK), r#"{"lockfileVersion":3,"packages":{}}"#).unwrap();
        std::fs::write(dir.path().join(NPM_SCRIPT.0), NPM_SCRIPT.1).unwrap();
        let run = |audit: &str| {
            std::fs::write(dir.path().join("audit.json"), audit).unwrap();
            let out = dir.path().join("roll/packages.json");
            let _ = std::fs::remove_file(&out);
            let status = std::process::Command::new("node").arg(NPM_SCRIPT.0).arg("audit.json").arg(&out).current_dir(dir.path()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().expect("node");
            (status.success(), std::fs::read_to_string(&out).ok())
        };
        let invalid = r#"{"invalid":[{"code":"EINTEGRITYSIGNATURE","name":"zod","version":"3.25.76","location":"node_modules/zod"}],"missing":[]}"#;
        assert_eq!(run(invalid), (false, None));
        let missing = r#"{"invalid":[],"missing":[{"name":"zod","version":"3.25.76"}],"verified":[{"name":"@acme/tracker-mcp","version":"1.4.2","attestations":{"url":"https://registry.npmjs.org/-/npm/v1/attestations/@acme/tracker-mcp@1.4.2","provenance":{"predicateType":"https://slsa.dev/provenance/v1"}}}]}"#;
        let (ok, record) = run(missing);
        let record: Value = serde_json::from_str(&record.expect("recorded")).unwrap();
        assert!(ok);
        assert_eq!(record["provenance"], serde_json::json!({ "@acme/tracker-mcp@1.4.2": true }));
        assert_eq!(record["missing_signatures"], serde_json::json!(["zod@3.25.76"]));
        assert_eq!(run("npm error code ECONNREFUSED"), (false, None));
    }
}

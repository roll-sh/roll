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

use serde::Serialize;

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
/// runtime with the package installed) with the bridge as its entrypoint, running the server.
pub fn dockerfile(run: &Run, args: &[String]) -> String {
    let (from, install, command): (&str, String, Vec<String>) = match run {
        Run::Image(image) => (image, String::new(), Vec::new()),
        Run::Npm { name, version } => (
            NODE,
            // No package's install scripts run, at the build or after (npx): MCP servers published
            // to npm need none, and a dependency's would run code nobody reviewed.
            format!("WORKDIR /opt/mcp\nENV npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false npm_config_ignore_scripts=true\nRUN npm init -y >/dev/null && npm install --ignore-scripts --save-exact '{name}@{version}'\n"),
            vec!["npx".into(), "--offline".into(), "--yes".into(), format!("{name}@{version}")],
        ),
        Run::Pypi { name, version } => (
            UV,
            "ENV UV_TOOL_DIR=/opt/mcp/tools UV_TOOL_BIN_DIR=/opt/mcp/bin UV_CACHE_DIR=/opt/mcp/cache UV_PYTHON_DOWNLOADS=never\n".to_string()
                + &format!("RUN uv tool install '{name}=={version}' && chmod -R a+rX /opt/mcp\nENV UV_OFFLINE=1\n"),
            vec!["uvx".into(), format!("{name}=={version}")],
        ),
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
        for (run, args) in [(npm, vec!["--read-only".to_string(), "it's \"quoted\"".into()]), (Run::package("pypi:mcp-server-time==2025.9.25").unwrap(), vec![]), (image, vec!["/server/github-mcp-server".into(), "stdio".into()])] {
            check_args(&run, &args).unwrap();
            let df = dockerfile(&run, &args);
            crate::check_fetches(&df).unwrap();
            for i in crate::build_images(&df) {
                crate::check_base("FROM", &i).unwrap();
                assert!(i.contains("@sha256:"), "{i} is pinned");
            }
            let entry = df.lines().find_map(|l| l.strip_prefix("ENTRYPOINT ")).unwrap();
            let entry: Vec<String> = serde_json::from_str(entry).unwrap();
            assert_eq!(&entry[..2], ["/usr/local/bin/roll-mcp-bridge", "--"]);
            assert_eq!(&entry[entry.len() - args.len()..], &args[..], "{df}");
        }
    }
}

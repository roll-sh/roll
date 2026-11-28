//! Continuous profiling with no code (Cloud Profiler's agents, Pyroscope's): `run.profiling`
//! adds the language's profiler to a generated Dockerfile, pinned, and the plan says which
//! (`Plan::profiler`). It does nothing on its own: apps-control starts it with the instances,
//! beside `ROLL_PROFILE_URL` (where it pushes pprof profiles), as the OpenTelemetry agents.
//!
//! - Node: Datadog's `@datadog/pprof` (V8's sampling CPU and heap profilers, prebuilt for glibc
//!   and musl) in `/opt/roll-profiler`, outside the app's `node_modules`, and roll's push loop
//!   ([`NODE_AGENT`]) at [`NODE_START`], started by `NODE_OPTIONS=--require …`: each minute a
//!   CPU profile (wall and CPU time, sampled every 10 ms) and a heap profile (in-use memory,
//!   sampled every 512 KiB) go to roll.
//! - Python (3.10 and later: the package has no build for an older one, so an older app builds
//!   without it and the plan says so): Grafana's `pyroscope-io` (py-spy's sampler, in process) in
//!   the app's own virtualenv, and a `sitecustomize` at [`PYTHON_PATH`] that starts it when
//!   that's on `PYTHONPATH`, then runs the next `sitecustomize` (OpenTelemetry's, the app's). It
//!   pushes CPU profiles to Pyroscope's push API, which roll answers.
//!
//! Go, Rust, Java and the others have no profiler roll can start without code (Go's runtime and
//! a Rust binary profile only from inside); they're said and left alone, as is the tree's own
//! Dockerfile. docs/apps/README.md, "Profiling", has the few lines each needs.

use crate::Provider;

/// The Node package, pinned.
pub const NODE_PACKAGE: &str = "@datadog/pprof@5.20.1";
/// What `NODE_OPTIONS` requires to start it.
pub const NODE_START: &str = "/opt/roll-profiler/start.js";
/// roll's push loop for Node: never throws into the app, sends nothing without
/// `ROLL_PROFILE_URL`, and stays out of package managers' own processes (`npm start`'s npm).
pub const NODE_AGENT: &str = r#"// roll's continuous profiler (run.profiling): @datadog/pprof's CPU and heap profiles, pushed
// to ROLL_PROFILE_URL each minute.
"use strict";
(() => {
  const url = process.env.ROLL_PROFILE_URL;
  if (!url || globalThis.__rollProfiler) return;
  if (/node_modules\/(npm|corepack|yarn|pnpm)\//.test(process.argv[1] || "")) return;
  let wt;
  try { wt = require("worker_threads"); } catch (_) {}
  if (wt && !wt.isMainThread) return;
  globalThis.__rollProfiler = true;
  let pprof;
  try {
    pprof = require("/opt/roll-profiler/node_modules/@datadog/pprof");
    // CPU time is collected per context: without withContexts, start() throws.
    pprof.time.start({ intervalMicros: 10000, durationMillis: 60000, withContexts: true, collectCpuTime: true });
    pprof.heap.start(512 * 1024, 64);
  } catch (e) {
    console.error("roll: the profiler didn't start: " + (e && e.message));
    return;
  }
  const q = new URLSearchParams({ deployment: process.env.ROLL_DEPLOYMENT || "", instance: process.env.ROLL_INSTANCE || "" });
  const target = new URL(url);
  const http = require(target.protocol === "https:" ? "https" : "http");
  const send = (body) => new Promise((done) => {
    const req = http.request(target.href + "?" + q, { method: "POST", headers: { "content-type": "application/octet-stream", "content-length": body.length }, timeout: 10000 }, (res) => { res.resume(); res.on("end", done); });
    req.on("error", done);
    req.on("timeout", () => req.destroy());
    req.end(body);
  });
  const tick = async () => {
    try { await send(await pprof.encode(pprof.time.stop(true))); } catch (_) {}
    try { await send(await pprof.encode(pprof.heap.profile())); } catch (_) {}
  };
  setInterval(() => { tick().catch(() => {}); }, 60000).unref();
})();
"#;

/// The Python package, pinned.
pub const PYTHON_PACKAGE: &str = "pyroscope-io==1.4.0";
/// The oldest Python it installs on.
const PYTHON_OLDEST: (u32, u32) = (3, 10);
/// The directory whose `sitecustomize` starts it (in the virtualenv the image copies).
pub const PYTHON_PATH: &str = "/opt/venv/roll-profiler";
/// That `sitecustomize`.
pub const PYTHON_AGENT: &str = r#"# roll's continuous profiler (run.profiling): Pyroscope's agent, pushing CPU profiles to
# ROLL_PROFILE_URL each minute; then the next sitecustomize on the path.
import os
import sys


def _roll_profiler():
    url = os.environ.get("ROLL_PROFILE_URL")
    if not url:
        return
    try:
        import pyroscope

        tags = {k: v for k, v in (("roll_deployment", os.environ.get("ROLL_DEPLOYMENT", "")), ("roll_instance", os.environ.get("ROLL_INSTANCE", ""))) if v}
        pyroscope.configure(application_name=os.environ.get("ROLL_SERVICE", "app"), server_address=url, tags=tags, oncpu=True, gil_only=False, upload_interval=60)
    except Exception as e:  # never into the app
        print("roll: the profiler didn't start: %s" % e, file=sys.stderr)


_roll_profiler()
_here = os.path.dirname(os.path.abspath(__file__))
_path = sys.path
_self = sys.modules.pop("sitecustomize", None)
sys.path = [p for p in _path if os.path.abspath(p or os.curdir) != _here]
try:
    import sitecustomize  # noqa: F401
except ModuleNotFoundError as e:
    if e.name != "sitecustomize":
        raise
finally:
    sys.path = _path
    # With no next one (or one that failed), this module is sitecustomize again: the import
    # that is running it looks its name up when it returns.
    if _self is not None:
        sys.modules.setdefault("sitecustomize", _self)
"#;

/// The Python a `FROM python:3.9-slim` line's image has (none for another image).
fn python_of(from: &str) -> Option<(u32, u32)> {
    let tag = from.split_whitespace().skip(1).find(|t| !t.starts_with("--"))?.rsplit('/').next()?.strip_prefix("python:")?;
    let mut parts = tag.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// `dockerfile` with the profiler installed, and which one; or why not.
pub fn add(dockerfile: &str, provider: Provider) -> Result<(String, &'static str), String> {
    let lines: Vec<&str> = dockerfile.lines().collect();
    let last_from = lines.iter().rposition(|l| l.trim_start().to_ascii_uppercase().starts_with("FROM ")).ok_or("no FROM")?;
    // An older Python builds as it would without `run.profiling`: the install would fail it.
    if provider == Provider::Python
        && let Some((major, minor)) = python_of(lines[last_from]).filter(|v| *v < PYTHON_OLDEST)
    {
        return Err(format!("profiling: no profiler for Python {major}.{minor} ({PYTHON_PACKAGE} needs {}.{} or later)", PYTHON_OLDEST.0, PYTHON_OLDEST.1));
    }
    let (at, step, kind) = match provider {
        // In the image that runs, as root, before it drops to the app's user.
        Provider::Node => (last_from + 1, format!("RUN npm install --prefix /opt/roll-profiler --no-audit --no-fund --omit=dev {NODE_PACKAGE}\nCOPY <<'ROLL_PROFILER' {NODE_START}\n{NODE_AGENT}ROLL_PROFILER"), "node"),
        // In the build stage's virtualenv (the image copies /opt/venv), with uv's installer when
        // it has no pip, as the OpenTelemetry agent.
        Provider::Python => (
            last_from,
            format!(
                "RUN if /opt/venv/bin/python -m pip --version >/dev/null 2>&1; then /opt/venv/bin/python -m pip install --no-cache-dir {PYTHON_PACKAGE}; else uv pip install --python /opt/venv/bin/python {PYTHON_PACKAGE}; fi\nCOPY <<'ROLL_PROFILER' {PYTHON_PATH}/sitecustomize.py\n{PYTHON_AGENT}ROLL_PROFILER"
            ),
            "python",
        ),
        other => return Err(format!("profiling: no profiler roll starts without code for {other:?} yet (one that pushes pprof to ROLL_PROFILE_URL still sends to roll)")),
    };
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    out.insert(at, step);
    let mut text = out.join("\n");
    if dockerfile.ends_with('\n') {
        text.push('\n');
    }
    Ok((text, kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profiler_goes_where_the_language_runs_it() {
        let node = "FROM node:22 AS build\nRUN npm ci\nFROM node:22-slim\nWORKDIR /app\nUSER app\nCMD [\"node\", \"a.js\"]\n";
        let (df, kind) = add(node, Provider::Node).unwrap();
        assert_eq!(kind, "node");
        assert!(df.contains(&format!("FROM node:22-slim\nRUN npm install --prefix /opt/roll-profiler --no-audit --no-fund --omit=dev {NODE_PACKAGE}\nCOPY <<'ROLL_PROFILER' {NODE_START}\n")), "{df}");
        assert!(df.contains("})();\nROLL_PROFILER\nWORKDIR /app"), "{df}");
        let py = "FROM python:3.12 AS build\nRUN pip install -r requirements.txt\nFROM python:3.12-slim\nCOPY --from=build /opt/venv /opt/venv\n";
        let (df, kind) = add(py, Provider::Python).unwrap();
        assert_eq!(kind, "python");
        assert!(df.contains(&format!("requirements.txt\nRUN if /opt/venv/bin/python -m pip --version >/dev/null 2>&1; then /opt/venv/bin/python -m pip install --no-cache-dir {PYTHON_PACKAGE};")), "{df}");
        assert!(df.contains(&format!("COPY <<'ROLL_PROFILER' {PYTHON_PATH}/sitecustomize.py\n")), "{df}");
        assert!(add(node, Provider::Go).is_err());
        // An older Python than the package installs on builds without it, and says so.
        let old = add(&py.replace("3.12", "3.9"), Provider::Python).unwrap_err();
        assert!(old.contains("Python 3.9") && old.contains("3.10 or later"), "{old}");
        assert!(add(&py.replace("3.12", "3.10"), Provider::Python).is_ok());
        // A plan with run.profiling says which, and its Dockerfile has it.
        let app = crate::tests::tree(&[("package.json", r#"{"scripts": {"start": "node a.js"}}"#)]);
        let plan = crate::plan(&app, &crate::Overrides { profiling: true, ..Default::default() }).unwrap();
        assert_eq!(plan.profiler.as_deref(), Some("node"), "{:?}", plan.notes);
        assert!(plan.dockerfile.contains(NODE_PACKAGE), "{}", plan.dockerfile);
        assert_eq!(crate::plan(&app, &crate::Overrides::default()).unwrap().profiler, None);
    }
}

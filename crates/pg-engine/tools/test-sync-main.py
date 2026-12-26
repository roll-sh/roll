#!/usr/bin/env python3
"""sync-main.py on a throwaway repository: a change on both sides, a file deleted on one, a conflict, what
main leaves out, a dependency main lacks, another crate's features. python3 crates/pg-engine/tools/test-sync-main.py"""
import os, shutil, subprocess, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ENGINE = "docs/postgres-architecture-strategy"
E = "crates/pg-engine"
CRATE = '[package]\nname = "{}"\nversion = "0.1.0"\nedition = "2024"\n\n[dependencies]\n{}'
ROOT = '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n\n[workspace.dependencies]\nutil = {{ path = "crates/util" }}\npg-engine = {{ path = "crates/pg-engine" }}\n{}'
BARE = "docker rm " + "-f "  # (In two, so that main's rule doesn't find it here.)
LISTED = "never crates/pg-engine/results\ndiffers crates/pg-engine/src/own.rs\ndiffers crates/pg-engine/src/gone.rs\n"


class Repo(unittest.TestCase):
    def setUp(s):
        s.t = tempfile.mkdtemp(prefix="test-sync-main-")
        s.addCleanup(shutil.rmtree, s.t)
        s.env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null", "TMPDIR": s.t, "CARGO_NET_OFFLINE": "true",
                 **{f"GIT_{w}_{k}": v for w in ("AUTHOR", "COMMITTER") for k, v in (("NAME", "t"), ("EMAIL", "t@example.com"))}}
        s.d = s.t + "/work"
        s.sh("git", "init", "-q", "--bare", "-b", "main", s.t + "/origin", cwd=s.t)
        s.sh("git", "init", "-q", "-b", "main", s.d, cwd=s.t)
        s.git("remote", "add", "origin", s.t + "/origin")
        s.write({"Cargo.toml": ROOT.format(""), "crates/svc/Cargo.toml": CRATE.format("svc", "util.workspace = true\n"), "crates/svc/src/lib.rs": "",
                 "crates/util/Cargo.toml": CRATE.format("util", ""), "crates/util/src/lib.rs": "", ".gitignore": "target\n"})
        for c in ("pg-engine", "pg-snowball", "pg-icu"):
            s.write({f"crates/{c}/Cargo.toml": CRATE.format(c, ""), f"crates/{c}/src/lib.rs": "// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\n// 9\n"})
        s.write({"crates/roll-tls/Cargo.toml": CRATE.format("roll-tls", ""), "crates/roll-tls/src/lib.rs": '// if ["ring::default_provider()"].iter().any(|p| line.contains(p))\n',
                 "crates/roll-crypto/Cargo.toml": CRATE.format("roll-crypto", ""), "crates/roll-crypto/src/lib.rs": "", "crates/roll-crypto/src/tests.rs": '// const NAMES: &[&str] = &["md5::", "sha1::"];\n// name == "pg-engine"\n',
                 "scripts/docker-rm-volumes.mjs": 'import { execFileSync as x } from "node:child_process";\ntry { console.log(x("grep", ["-rn", "BARE", "crates"], { encoding: "utf8" })); process.exitCode = 1; } catch {}\n'.replace("BARE", BARE)})
        s.write({"vendor/crossbeam-skiplist/lib.rs": "", f"{E}/tools/main-differs.txt": LISTED, f"{E}/results/log": "big", f"{E}/src/a.rs": "a\n", f"{E}/src/b.rs": "b\n",
                 f"{E}/src/own.rs": "one\ntwo\nthree\nfour\nfive\nsix\nseven\n", f"{E}/src/gone.rs": "gone\n"})
        s.sh("cargo", "generate-lockfile", "--offline")
        s.commit("the start")
        s.git("branch", ENGINE)
        s.first = s.git("rev-parse", "HEAD")
        # What main has differently: no results, no gone.rs, an own.rs of its own.
        s.git("rm", "-r", "-q", f"{E}/results", f"{E}/src/gone.rs")
        s.write({f"{E}/src/own.rs": "one\ntwo\nthree\nfour\nfive\nsix\nSEVEN on main\n", f"{E}/.main-sync": s.first + "\n"})
        s.commit("Add the engine")
        s.push()

    def sh(s, *a, cwd=None, rc=0):
        r = subprocess.run(a, cwd=cwd or s.d, env=s.env, capture_output=True, text=True)
        s.assertEqual(r.returncode, rc, f"{a}\n{r.stdout}\n{r.stderr}")
        return (r.stdout + r.stderr).strip() if a[0] != "git" else r.stdout.strip()

    def git(s, *a):
        return s.sh("git", *a)

    def write(s, files):
        for p, body in files.items():
            os.makedirs(os.path.dirname(f"{s.d}/{p}") or s.d, exist_ok=True)
            with open(f"{s.d}/{p}", "w") as f:
                f.write(body)

    def commit(s, msg):
        s.git("add", "-A")
        s.git("commit", "-q", "-m", msg)

    def push(s):
        s.git("push", "-q", "origin", "main", ENGINE)

    def on(s, branch, msg, files=(), rm=()):
        s.git("checkout", "-q", branch)
        s.write(dict(files))
        if rm:
            s.git("rm", "-q", *rm)
        s.commit(msg)
        s.push()
        return s.git("rev-parse", "HEAD")

    def sync(s, *a, rc=0, path=None):
        if path:
            s.env = {**s.env, "PATH": path + ":" + os.environ["PATH"]}
        return s.sh(sys.executable, HERE + "/sync-main.py", *a, rc=rc)

    def show(s, rev, p):
        r = subprocess.run(["git", "show", f"{rev}:{p}"], cwd=s.d, capture_output=True, text=True)
        return r.stdout if r.returncode == 0 else None

    def land(s, branch, into):
        s.git("fetch", "-q", "origin")
        s.git("checkout", "-q", into)
        s.git("cherry-pick", f"origin/{into}..origin/{branch}")
        s.push()

    def made(s, out):
        return [w for l in out.split("\n") if "pushed: " in l for w in [l.split("pushed: ")[1].split()[0]]][0]

    def test_both_ways(s):
        s.on(ENGINE, "engine: new b, a.rs goes", {f"{E}/src/b.rs": "b2\n", f"{E}/src/own.rs": "ONE on the branch\ntwo\nthree\nfour\nfive\nsix\nseven\n", f"{E}/results/log2": "x"}, rm=[f"{E}/src/a.rs"])
        fix = s.on("main", "Fix the engine on main", {f"{E}/src/lib.rs": "// 1 fixed\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\n// 9\n", f"{E}/src/new.rs": "n\n", "crates/svc/src/lib.rs": "// svc\n"})
        s.assertIn("Fix the engine on main", s.sync("status"))
        s.assertIn("Fix the engine on main", s.sync("forward", rc=3))
        before = s.git("ls-remote", "origin", ENGINE, "main")
        cand = s.made(s.sync("back", "--push"))
        s.assertEqual(before, s.git("ls-remote", "origin", ENGINE, "main"), "back moves neither branch")
        s.git("fetch", "-q", "origin")
        s.assertEqual(s.show(f"origin/{cand}", f"{E}/src/new.rs"), "n\n")
        s.assertEqual(s.show(f"origin/{cand}", "crates/svc/src/lib.rs"), "", "only the engine's directories come back")
        s.assertIsNone(s.show(f"origin/{cand}", f"{E}/.main-sync"))
        s.assertIn(f"Main-Commit: {fix}", s.git("log", "-1", "--format=%B", f"origin/{cand}"))
        s.sync("forward", rc=3)  # (Made, but not landed.)
        s.assertIn("there already", s.sync("back", "--push", rc=1))
        s.land(cand, ENGINE)
        head = s.git("rev-parse", ENGINE)
        out = s.sync("forward", "--push")
        new = "origin/" + s.made(out)
        s.git("fetch", "-q", "origin")
        s.assertEqual(s.git("rev-list", "--count", f"origin/main..{new}"), "1")
        s.assertIsNone(s.show(new, f"{E}/src/a.rs"), "deleted on the branch")
        s.assertIsNone(s.show(new, f"{E}/src/gone.rs"), "stays out of main")
        s.assertIsNone(s.show(new, f"{E}/results/log2"), "never goes to main")
        s.assertEqual(s.show(new, f"{E}/src/own.rs"), "ONE on the branch\ntwo\nthree\nfour\nfive\nsix\nSEVEN on main\n")
        s.assertEqual((s.show(new, f"{E}/src/b.rs"), s.show(new, f"{E}/src/new.rs"), s.show(new, "crates/svc/src/lib.rs")), ("b2\n", "n\n", "// svc\n"))
        s.assertEqual(s.show(new, f"{E}/.main-sync").split()[0], head)
        body = s.git("log", "-1", "--format=%B", new)
        s.assertIn("- engine: new b, a.rs goes", body)
        s.assertIn(f"Engine-Commit: {head}", body)
        brought = s.git("rev-parse", "--short=10", ENGINE)
        for where in (out, body):
            s.assertRegex(where, rf"Fix the engine on main: taken over by {brought}(\n|$)")
        # Landed as a squash commit: nothing more to do either way.
        s.git("checkout", "-q", "main")
        s.git("cherry-pick", new)
        s.git("commit", "-q", "--amend", "-m", "squashed (#1)")
        s.push()
        s.assertIn("nothing on main", s.sync("back"))
        s.assertIn("main has the branch's engine", s.sync("forward"))

    def test_conflicts_stop(s):
        s.on(ENGINE, "engine: b", {f"{E}/src/b.rs": "the branch's\n"})
        s.on("main", "main: b", {f"{E}/src/b.rs": "main's\n"})
        out = s.sync("back", "--push", rc=2)
        s.assertIn(f"{E}/src/b.rs", out)
        s.assertNotIn("cand/", s.git("ls-remote", "origin"))

    def test_conflict_in_a_file_of_mains_own(s):
        s.on(ENGINE, "engine: own", {f"{E}/src/own.rs": "one\ntwo\nthree\nfour\nfive\nsix\nseven, changed\n"})
        s.assertIn(f"{E}/src/own.rs", s.sync("forward", "--push", rc=2))
        s.assertNotIn("pg-engine-main", s.git("ls-remote", "origin"))

    def test_mains_own_version_isnt_brought_back(s):
        s.on("main", "main: its own, and b", {f"{E}/src/own.rs": "only main's\n", f"{E}/src/b.rs": "b3\n"})
        out = s.sync("back", "--push")
        s.assertIn("not brought back", out)
        s.git("fetch", "-q", "origin")
        cand = "origin/" + s.made(out)
        s.assertEqual((s.show(cand, f"{E}/src/b.rs"), s.show(cand, f"{E}/src/own.rs").split("\n")[0]), ("b3\n", "one"))

    def test_what_only_mains_list_names_stays_there(s):
        s.on(ENGINE, "engine: own.rs is the same on both again", {f"{E}/tools/main-differs.txt": LISTED.replace(f"differs {E}/src/own.rs\n", ""), f"{E}/src/own.rs": "anew\n"})
        s.on("main", "main: its own once more", {f"{E}/src/own.rs": "only main's\n"})
        s.assertIn("nothing on main", s.sync("back"))
        new = "origin/" + s.made(s.sync("forward", "--push"))
        s.git("fetch", "-q", "origin")
        s.assertEqual(s.show(new, f"{E}/src/own.rs"), "anew\n")

    def test_the_same_fix_on_both_sides_is_landed(s):
        s.on("main", "main: b, and svc", {f"{E}/src/b.rs": "fixed\n", "crates/svc/src/lib.rs": "// svc\n"})
        s.on(ENGINE, "engine: b, and more", {f"{E}/src/b.rs": "fixed\n", f"{E}/src/more.rs": "m\n"})
        s.assertIn("nothing on main", s.sync("back", "--push"))
        out = s.sync("forward", "--push")
        s.assertIn("main: b, and svc: the branch has the same change", out)
        new = "origin/" + s.made(out)
        s.git("fetch", "-q", "origin")
        s.assertEqual((s.show(new, f"{E}/src/b.rs"), s.show(new, f"{E}/src/more.rs")), ("fixed\n", "m\n"))
        s.assertEqual(s.git("worktree", "list").count("sync-main-look"), 0)

    def test_a_file_made_on_both_sides_stays_mains(s):
        s.on(ENGINE, "engine: a README", {f"{E}/README.md": "the branch's\n", f"{E}/tools/main-differs.txt": LISTED + f"differs {E}/README.md\n"})
        s.on("main", "main: a README", {f"{E}/README.md": "main's\n"})
        out = s.sync("forward", "--push")
        s.assertIn(f"main: a README: in main's own version only; main's own version stays in {E}/README.md", out)
        new = "origin/" + s.made(out)
        s.git("fetch", "-q", "origin")
        s.assertEqual(s.show(new, f"{E}/README.md"), "main's\n")

    def test_a_fix_the_branch_changed_again_is_named(s):
        s.on("main", "main: b", {f"{E}/src/b.rs": "main's\n"})
        s.land(s.made(s.sync("back", "--push")), ENGINE)
        s.on(ENGINE, "engine: b otherwise", {f"{E}/src/b.rs": "otherwise\n"})
        s.assertRegex(s.sync("forward", "--push"), r"main: b: taken over by \w+; CHANGED on the branch since")

    def test_mains_rules_about_sources(s):
        s.on(ENGINE, "engine: what is allowed", {f"{E}/src/b.rs": "use md5::Digest;\n// ring::default_provider()\n#[cfg(test)]\nmod t { ring::default_provider() }\n"})
        s.assertIn("main's rules about sources hold", s.sync("forward"))
        for what, files in (("b.rs:1: ring::default_provider()", {f"{E}/src/b.rs": "ring::default_provider();\n"}), ("lib.rs:1: md5::", {"crates/pg-icu/src/lib.rs": "md5::x\n"}), (BARE + "x", {f"{E}/tools/x.sh": BARE + "x\n"})):
            s.on(ENGINE, "engine: " + what, files)
            s.assertIn(what, s.sync("forward", "--push", rc=5))
            s.git("revert", "--no-edit", "HEAD")
            s.push()
        s.on("main", "main: another test", {"crates/roll-tls/src/lib.rs": "// nothing\n"})
        s.on(ENGINE, "engine: b", {f"{E}/src/b.rs": "b3\n"})
        s.assertIn("aren't where they were", s.sync("forward", rc=1))

    def test_a_dependency_main_lacks(s):
        s.on(ENGINE, "engine: needs extra", {"Cargo.toml": ROOT.format('extra = { path = "vendor/extra" }\n'), "vendor/crossbeam-skiplist/extra/Cargo.toml": CRATE.format("extra", ""), "vendor/crossbeam-skiplist/extra/src/lib.rs": "",
            f"{E}/Cargo.toml": CRATE.format("pg-engine", "extra.workspace = true\n")})
        s.git("checkout", "-q", ENGINE)
        s.write({"Cargo.toml": ROOT.format('extra = { path = "vendor/crossbeam-skiplist/extra" }\n')})
        s.commit("engine: where it is")
        s.push()
        new = s.made(s.sync("forward", "--push"))
        s.git("fetch", "-q", "origin")
        s.assertIn("extra = {", s.show(f"origin/{new}", "Cargo.toml"))
        s.assertIn('name = "extra"', s.show(f"origin/{new}", "Cargo.lock"))

    def test_another_crates_features_would_change(s):
        s.on(ENGINE, "engine: b", {f"{E}/src/b.rs": "b2\n"})
        real = shutil.which("cargo")
        os.makedirs(s.t + "/bin")
        with open(s.t + "/bin/cargo", "w") as f:  # (A cargo that sees another tree for svc once the engine has changed.)
            f.write(f'#!/bin/sh\n"{real}" "$@" || exit\n[ "$1 $6" = "tree svc" ] && grep -q b2 {E}/src/b.rs && echo "util feature more"\nexit 0\n')
        os.chmod(s.t + "/bin/cargo", 0o755)
        out = s.sync("forward", "--push", rc=4, path=s.t + "/bin")
        s.assertIn("svc", out)
        s.assertNotIn("util,", out)
        s.assertNotIn("pg-engine-main", s.git("ls-remote", "origin"))


if __name__ == "__main__":
    unittest.main()

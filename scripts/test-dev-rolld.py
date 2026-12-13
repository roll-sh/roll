"""Verify daemon reuse and invalidation across two disposable worktrees."""
import fcntl
import os
import runpy
import subprocess
import sys
import tempfile
from pathlib import Path

script = Path(__file__).with_name("dev-rolld.py").resolve()


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    first, second = root / "one", root / "two"
    subprocess.run(["git", "init", "-q", first], check=True)
    (first / "crates").mkdir()
    (first / "crates/example.rs").write_text("one")
    subprocess.run(["git", "add", "."], cwd=first, check=True)
    subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.org",
                    "commit", "-qm", "fixture"], cwd=first, check=True)
    subprocess.run(["git", "worktree", "add", "-q", "--detach", second], cwd=first, check=True)

    # Report the same artifact shape as Cargo without compiling roll.
    cargo = root / "cargo"
    cargo.write_text("""#!/bin/sh
set -eu
mkdir -p target/debug
echo build >> ../builds
rm -f target/debug/rolld
cat > target/debug/rolld <<'END'
#!/bin/sh
echo "$@"
END
chmod +x target/debug/rolld
echo '{"target":{"name":"rolld"},"executable":"target/debug/rolld"}'
""")
    cargo.chmod(0o755)
    env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}")
    env.pop("ROLL_COMPACT_TOOLCHAIN", None)
    env.pop("ROLL_DEV_COMPACT", None)
    # Simulate both kinds of machine without downloading a Rust toolchain.
    rustup = root / "rustup"
    rustup.write_text("""#!/bin/sh
set -eu
case "$1" in
    which)
        test "$RUSTUP_AUTO_INSTALL" = 0
        test "$3" = nightly
        test "$HAS_NIGHTLY" = yes ;;
    run)
        test "$2" = nightly
        shift 2
        exec "$@" ;;
    *) exit 2 ;;
esac
""")
    rustup.chmod(0o755)

    def automatic(tree, *args, **settings):
        return subprocess.check_output(
            ["bash", script.with_name("dev-compact.sh"), "--auto", *args],
            cwd=tree, env=dict(env, ORIGIN=str(tree), **settings), text=True, timeout=15,
        ).strip()

    def launch(tree, *args):
        result = subprocess.check_output([sys.executable, script, *args, "postgres", "--version"],
                                         cwd=tree, env=env, text=True)
        assert result.strip() == "--products postgres --version"
        return len((root / "builds").read_text().splitlines())

    assert launch(first) == 1
    assert automatic(first, "postgres", "--version", HAS_NIGHTLY="no") == "--products postgres --version"
    assert automatic(first, "--products", "redis", HAS_NIGHTLY="yes", ROLL_DEV_COMPACT="0") == "--products redis"
    assert (first / automatic(first, "--warm", HAS_NIGHTLY="no")).is_file()
    assert not (root / ".cache/roll-dev").exists()
    (second / "dashboard.ts").touch()
    env["CARGO_BUILD_JOBS"] = "10"
    assert launch(second) == 1
    assert not (second / "target").exists()
    (second / "crates/example.rs").write_text("two")
    assert launch(second) == 2
    (second / "crates/new.rs").touch()
    assert launch(second) == 3
    assert launch(second, "--refresh") == 4
    env["RUSTFLAGS"] = "-Cstrip=symbols"
    assert launch(second) == 5
    env["CARGO_UNSTABLE_EMBED_METADATA"] = "false"
    assert launch(second) == 6
    assert len(list((first / ".git/roll-dev").glob("rolld-*"))) == 1

    # The compact runner builds in a single private workspace, even when
    # editing in a checkout with no local Cargo output.
    env.update(HOME=str(root), RUSTUP_HOME=str(Path.home() / ".rustup"))
    env.pop("ROLL_COMPACT_INCREMENTAL", None)
    cargo.write_text("""#!/bin/sh
set -eu
test "$PWD" != "$ORIGIN"
test -f crates/example.rs
echo "$*" > "$HOME/compact-args"
echo "$PWD" >> "$HOME/compact-builds"
mkdir -p ../target/debug
bin="$PWD/../target/debug/rolld"
rm -f "$bin"
printf '#!/bin/sh\\necho "%s $(pwd)"\\n' "$(cat crates/example.rs)" > "$bin"
chmod +x "$bin"
printf '{"target":{"name":"rolld"},"executable":"%s"}\\n' "$bin"
""")
    def compact(tree, *args):
        return subprocess.check_output(
            ["bash", script.with_name("dev-compact.sh"), *args], cwd=tree,
            env=dict(env, ORIGIN=str(tree), HAS_NIGHTLY="yes"), text=True, timeout=15,
        ).strip()

    built = Path(automatic(first, "--warm", HAS_NIGHTLY="yes"))
    assert built.is_file()
    assert (root / ".cache/roll-dev") in built.parents
    assert automatic(first, "postgres", HAS_NIGHTLY="yes") == f"one {first}"
    with (built.parent / "lock").open("a") as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        assert compact(first, "run", "postgres") == f"one {first}"
    assert compact(first, "run", "postgres") == f"one {first}"
    snapshot = Path((root / "compact-builds").read_text().strip())
    assert not (snapshot / "crates/example.rs").samefile(first / "crates/example.rs")
    assert compact(second, "run", "postgres") == f"two {second}"
    assert (snapshot / "crates/new.rs").exists()
    assert compact(first, "run", "postgres") == f"one {first}"
    assert not (snapshot / "crates/new.rs").exists()
    assert (root / "compact-builds").read_text().splitlines() == [str(snapshot)] * 3
    assert (second / "crates/example.rs").read_text() == "two"
    flags = (root / "compact-args").read_text()
    for package in ("rolld", "pg-control", "code-preview", "roll-previews"):
        assert f"--config profile.dev.package.{package}.incremental=true" in flags
    env["ROLL_COMPACT_INCREMENTAL"] = "0"
    assert compact(first, "run", "postgres") == f"one {first}"
    assert "incremental=true" not in (root / "compact-args").read_text()
    assert len((root / "compact-builds").read_text().splitlines()) == 4

    # A dependency change leaves older Cargo units beside the current graph.
    # Two live feature sets, a build script and unrelated files must survive.
    debug = root / "private/debug"
    def artifact(package, n, filename):
        unit = debug / "build" / package / f"{n:016x}"
        (unit / "out").mkdir(parents=True)
        (unit / "fingerprint").mkdir()
        path = unit / "out" / filename
        path.touch()
        return path

    libs = [artifact("demo", i, f"libdemo-{i:016x}.rlib") for i in range(3)]
    native = artifact("demo", 3, "generated.rs")
    previous = artifact("rolld", 0, "rolld")
    current = artifact("rolld", 1, "rolld")
    os.link(current, debug / "rolld")
    incremental = debug / "incremental"
    old = incremental / "rolld-0000000000000-main"
    new = incremental / "rolld-0000000000001-main"
    old.mkdir(parents=True)
    os.utime(old, (10, 10))
    new.mkdir()
    (incremental / "keep").touch()
    prune = runpy.run_path(str(script))["prune_compact"]
    prune(debug, debug / "rolld", libs[1:])
    assert not libs[0].exists() and not previous.exists() and not old.exists()
    assert all(p.exists() for p in [*libs[1:], native, current, new, incremental / "keep"])

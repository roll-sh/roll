#!/usr/bin/env python3
"""tools/dist.sh's cache of dist binaries, with stand-ins for cargo and rustc (no compiler runs):
a build is kept under a key of what it was made from and the same build asked for again, from
any worktree, is copied; another source, flag, compiler or argument is another build; two calls
at once build once; a failed build keeps nothing; the cache stays under its size, the binaries
used longest ago going first; the worktree's index is left as it is.

    python3 crates/pg-engine/tools/test-dist.py
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

TOOLS = Path(__file__).resolve().parent

CARGO = """#!/bin/sh
# Stand-in cargo: one line a call in $STUB_LOG, then "the binary", made of what it was built from.
echo "build $RUSTFLAGS | $*" >>"$STUB_LOG"
sleep "${STUB_SLEEP:-0}"
[ "${STUB_RC:-0}" = 0 ] || exit "$STUB_RC"
out=${CARGO_TARGET_DIR:-$PWD/target}/dist
mkdir -p "$out"
{ echo "engine $(cat crates/pg-engine/src/lib.rs) flags=$RUSTFLAGS n=$(wc -l <"$STUB_LOG")"; head -c "${STUB_BYTES:-10}" /dev/zero; } >"$out/roll-engine"
"""

RUSTC = """#!/bin/sh
echo "rustc ${STUB_RUSTC:-1.0.0}"
echo "host: x86_64-unknown-linux-gnu"
"""


def git(root, *args):
    subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True)


def worktree(base, name):
    """A repository laid out as the real one, with the tools under test."""
    root = base / name
    tools = root / "crates/pg-engine/tools"
    tools.mkdir(parents=True)
    for f in ("dist.sh", "dist-flags.sh", "heavy.sh"):
        shutil.copy(TOOLS / f, tools / f)
        (tools / f).chmod(0o755)
    (root / "crates/pg-engine/src").mkdir()
    (root / "crates/pg-engine/src/lib.rs").write_text("v1\n")
    (root / "Cargo.toml").write_text("[workspace]\n")
    (root / "Cargo.lock").write_text("lock\n")
    (root / "README.md").write_text("docs\n")
    (root / ".gitignore").write_text("target\n")
    git(root, "init", "-q")
    git(root, "add", "-A")
    git(root, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "one")
    return root


def main():
    with tempfile.TemporaryDirectory(prefix="dist-check-") as directory:
        base = Path(directory)
        home = base / "home"
        (home / ".cargo/bin").mkdir(parents=True)
        for name, text in (("cargo", CARGO), ("rustc", RUSTC)):
            (home / ".cargo/bin" / name).write_text(text)
            (home / ".cargo/bin" / name).chmod(0o755)
        log = base / "builds.log"
        log.write_text("")
        cache = base / "cache"
        lock = base / "machine-lock"
        Path(str(lock) + ".slots").write_text("1\n")
        env = {k: v for k, v in os.environ.items() if not k.startswith(("CARGO", "RUST", "DIST", "PG_ICU"))}
        env.update(HOME=str(home), STUB_LOG=str(log), DIST_CACHE=str(cache), HEAVY_LOCK=str(lock),
                   HEAVY_MIN_FREE_GB="0", PATH=f"{home}/.cargo/bin:{env['PATH']}")
        a, b = worktree(base, "a"), worktree(base, "b")

        def builds():
            return len(log.read_text().splitlines())

        def dist(root, *args, rc=0, timeout=60, **more):
            out = root / "target/dist/roll-engine"
            if out.exists():
                out.unlink()
            p = subprocess.run(["sh", str(root / "crates/pg-engine/tools/dist.sh"), *args], env=dict(env, **more),
                               capture_output=True, text=True, timeout=timeout)
            assert p.returncode == rc, f"exit {p.returncode}, wanted {rc}:\n{p.stdout}{p.stderr}"
            return out.read_bytes() if out.exists() else None

        def index(root):
            return hashlib.sha256((root / ".git/index").read_bytes()).hexdigest()

        # A first build is built and kept; the same build from another worktree is copied.
        before = index(a)
        first = dist(a)
        assert builds() == 1 and first.startswith(b"engine v1"), (builds(), first)
        assert len([d for d in cache.iterdir() if d.is_dir()]) == 1, list(cache.iterdir())
        assert index(a) == before, "the worktree's index changed"
        assert dist(b) == first and builds() == 1, "the same sources in another worktree: copied"
        # (Copied without a heavy slot: with the machine's one slot held, a copy still returns.)
        slot = Path(str(lock))
        slot.mkdir()
        (slot / "pid").write_text(f"{os.getpid()}\n")
        assert dist(a, timeout=20) == first and builds() == 1, "a copy takes no slot"
        shutil.rmtree(slot)
        # Other flags, another compiler, other arguments: other builds, each kept.
        flagged = dist(a, RUSTFLAGS="-Cx=1")
        assert builds() == 2 and b"flags=-Cx=1" in flagged, flagged
        assert dist(b, RUSTFLAGS="-Cx=1") == flagged and builds() == 2
        dist(a, STUB_RUSTC="1.0.1")
        assert builds() == 3, "another rustc: built"
        dist(a, "--features", "f")
        assert builds() == 4, "other cargo arguments: built"
        dist(a, PG_ICU_DISABLE="1")
        assert builds() == 5, "a build without ICU: built"
        # A change in the working tree, uncommitted, is another build; undone, the first one again.
        (a / "crates/pg-engine/src/lib.rs").write_text("v2\n")
        assert dist(a).startswith(b"engine v2") and builds() == 6
        (a / "crates/pg-engine/src/lib.rs").write_text("v1\n")
        assert dist(a) == first and builds() == 6, "the change undone: the first build, copied"
        (a / "crates/pg-engine/src/new.rs").write_text("untracked\n")
        dist(a)
        assert builds() == 7, "an untracked source file: built"
        (a / "crates/pg-engine/src/new.rs").unlink()
        # (What isn't the build's doesn't count: the docs at the root.)
        (a / "README.md").write_text("other docs\n")
        assert dist(a) == first and builds() == 7, "docs outside the build: copied"
        assert index(a) == before and not subprocess.run(
            ["git", "-C", str(a), "diff", "--cached", "--quiet"]).returncode, "the worktree's index changed"
        # Never from the cache: a build with a profile, a build told where to go, DIST_CACHE=off.
        for more in ({"RUSTFLAGS": "-Cprofile-use=/tmp/p"}, {"DIST_CACHE": "off"}):
            dist(a, **more)
            n = builds()
            dist(a, **more)
            assert builds() == n + 1, f"{more}: built every time"
        n = builds()
        for _ in range(2):
            subprocess.run(["sh", str(a / "crates/pg-engine/tools/dist.sh"), "--target-dir", str(base / "elsewhere")],
                           env=env, check=True, capture_output=True, timeout=60)
        assert builds() == n + 2, "--target-dir: built every time"
        # A build that fails keeps nothing, and the next call builds.
        (a / "crates/pg-engine/src/lib.rs").write_text("v3\n")
        n = builds()
        dist(a, rc=101, STUB_RC="101")
        assert builds() == n + 1
        assert dist(a).startswith(b"engine v3") and builds() == n + 2, "after a failed build: built"
        # The same build asked for twice at once: built once, both get it.
        (a / "crates/pg-engine/src/lib.rs").write_text("v4\n")
        (b / "crates/pg-engine/src/lib.rs").write_text("v4\n")
        n = builds()
        Path(str(lock) + ".slots").write_text("2\n")
        both = [subprocess.Popen(["sh", str(r / "crates/pg-engine/tools/dist.sh")], env=dict(env, STUB_SLEEP="1"),
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for r in (a, b)]
        assert [p.wait(timeout=60) for p in both] == [0, 0]
        assert builds() == n + 1, f"two calls at once: {builds() - n} builds"
        outs = [(r / "target/dist/roll-engine").read_bytes() for r in (a, b)]
        assert outs[0] == outs[1] and outs[0].startswith(b"engine v4"), outs
        # The cache stays under its size: the binaries used longest ago go, a used one stays.
        shutil.rmtree(cache)
        size = dict(STUB_BYTES="300000", DIST_CACHE_MAX_KB="800")
        keys = []
        for v in ("s1", "s2"):
            (a / "crates/pg-engine/src/lib.rs").write_text(v + "\n")
            dist(a, **size)
            (new,) = {d.name for d in cache.iterdir() if d.is_dir()} - set(keys)
            keys.append(new)
            time.sleep(1.1)
        (a / "crates/pg-engine/src/lib.rs").write_text("s1\n")
        n = builds()
        dist(a, **size)  # (s1 used again: s2 is now the one used longest ago)
        assert builds() == n
        time.sleep(1.1)
        (a / "crates/pg-engine/src/lib.rs").write_text("s3\n")
        dist(a, **size)
        left = {d.name for d in cache.iterdir() if d.is_dir()}
        assert keys[0] in left and keys[1] not in left and len(left) == 2, (keys, left)
        assert (cache / keys[0] / "meta").read_text().startswith("built "), "meta"
    print("ok")


if __name__ == "__main__":
    sys.exit(main())

"""Report Cargo output across worktrees. Only --clean removes idle debug builds."""
import argparse
import fcntl
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from dev_cache import compact_workspace


def library_dirs(profile):
    deps = profile / "deps"
    if deps.is_dir() and not deps.is_symlink() and (profile / ".fingerprint").is_dir():
        yield deps
    # Newer Cargo stores each unit's output alongside its fingerprint.
    for out in profile.glob("build/*/" + "[0-9a-f]" * 16 + "/out"):
        if out.is_dir() and out.resolve() == out and (out.parent / "fingerprint").is_dir():
            yield out


def builds(extra):
    entries = subprocess.check_output(["git", "worktree", "list", "--porcelain", "-z"])
    targets = {}
    for entry in entries.split(b"\0"):
        if entry.startswith(b"worktree "):
            root = Path(os.fsdecode(entry[9:]))
            for target in (root / "target", *root.glob("target-*"), root / ".test-build/target"):
                if target.is_dir() and target.resolve() == target:
                    targets[target] = root
    for path in [compact_workspace() / "target", *extra]:
        targets.setdefault(path.resolve(), None)
    for target, root in targets.items():
        for lock in target.glob("*/.cargo-lock"):
            profile = lock.parent
            if profile.is_symlink() or lock.is_symlink() or not lock.is_file():
                continue
            dirs = list(library_dirs(profile))
            if not dirs:
                continue
            # Maintenance understands only the classic deps/ layout. Never
            # remove a build/ directory that also holds newer Cargo's outputs.
            editable = (profile.name == "debug" and target.parent == root
                        and dirs == [profile / "deps"] and not (profile / ".fingerprint").is_symlink())
            yield profile, root if editable else None, dirs


def library_bytes(dirs):
    sizes = {".rlib": 0, ".rmeta": 0}
    for directory in dirs:
        for path in directory.iterdir():
            if path.suffix in sizes:
                sizes[path.suffix] += path.lstat().st_blocks * 512
    return sizes[".rlib"], sizes[".rmeta"]


def compress_libraries(debug, opened):
    # APFS decompresses these transparently, including mmap by rustc. Work
    # on a disposable clone one file at a time and verify it before publishing.
    saved = count = 0
    with tempfile.TemporaryDirectory(dir=debug.parent) as tmp:
        staged = Path(tmp) / "library"
        for path in (debug / "deps").iterdir():
            if path in opened or not re.fullmatch(r"lib[\w-]+-[0-9a-f]{16}\.(rlib|rmeta)", path.name):
                continue
            before = path.lstat()
            if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                    or before.st_flags & stat.UF_COMPRESSED or before.st_size < 1024**2):
                continue
            subprocess.run(["cp", "-cp", path, staged], check=True)
            # -n skips afsctool's in-memory verification. cmp streams it instead.
            subprocess.run(["afsctool", "-cnL", "-T", "LZFSE", staged], check=True)
            after = staged.stat()
            if after.st_blocks >= before.st_blocks or not after.st_flags & stat.UF_COMPRESSED:
                staged.unlink()
                continue
            subprocess.run(["cmp", "-s", path, staged], check=True)
            if path.lstat().st_ctime_ns != before.st_ctime_ns:
                raise SystemExit(f"file changed during compression: {path}")
            os.utime(staged, ns=(before.st_atime_ns, before.st_mtime_ns))
            staged.replace(path)
            count += 1
            saved += (before.st_blocks - after.st_blocks) * 512
            if count % 100 == 0:
                print(f"  {count} files compressed, {saved / 2**30:.2f} GiB saved", flush=True)
    return f"{count} file{'s' if count != 1 else ''} compressed, {saved / 2**30:.2f} GiB saved"


def maintain(debug, cutoff, opened, compress):
    # Cargo locks the build, but the gates execute binaries after cargo exits.
    if not compress and any(path == debug or debug in path.parents for path in opened):
        return "in use"
    if any(any(debug.parent.glob(pattern)) for pattern in (".hold*", ".keep*", "keepalive")):
        return "held"
    with ExitStack() as locks:
        for path in debug.glob(".cargo*lock"):
            if path.is_symlink() or not path.is_file():
                return "unexpected lock"
            lock = locks.enter_context(path.open("r+b"))
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return "building"
        root = debug.parent.parent
        if subprocess.check_output(["git", "-C", root, "--literal-pathspecs", "ls-files", "--", debug.relative_to(root)]):
            return "tracked files"
        if compress:
            return compress_libraries(debug, opened)
        # Include nested output and warm checks that only update a fingerprint.
        for directory, dirs, files in os.walk(debug):
            if ".roll" in dirs or ".git" in dirs or any(f.endswith((".log", ".db", ".sqlite", ".sqlite3", ".jsonl")) for f in files):
                return "local data"
            if os.stat(directory).st_mtime >= cutoff:
                return "recent"
            for name in files:
                if os.lstat(os.path.join(directory, name)).st_mtime >= cutoff:
                    return "recent"

        # Keep the lock files in place. Only remove top-level binaries and
        # libraries when Cargo's matching dep-info file names that exact output.
        for info in debug.glob("*.d"):
            if info.is_symlink() or not info.is_file():
                continue
            for output in (info.with_suffix(""), info.with_suffix(".rlib")):
                if output.is_file() and not output.is_symlink():
                    prefix = os.fsencode(output) + b": "
                    with info.open("rb") as dep:
                        matches = dep.read(len(prefix)) == prefix
                    if matches:
                        output.unlink()
                        info.unlink()
                        break
        for name in (".fingerprint", "incremental", "build", "examples", "deps"):
            path = debug / name
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path)
        return "cleared"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, action="append", default=[],
                        help="also report an external Cargo target directory (repeatable)")
    actions = parser.add_mutually_exclusive_group()
    actions.add_argument("--compress", action="store_true", help="compress this checkout’s Rust libraries on APFS (needs afsctool)")
    actions.add_argument("--clean", action="store_true", help="clear debug builds idle for at least 24 hours")
    args = parser.parse_args()
    opened = set()
    if args.compress and (sys.platform != "darwin" or not shutil.which("afsctool")):
        parser.error("--compress requires macOS and afsctool (brew install afsctool)")
    if args.clean or args.compress:
        files = subprocess.check_output(["lsof", "-nP", "-u", str(os.getuid()), "-Fn"])
        opened = {Path(os.fsdecode(line[1:])) for line in files.splitlines() if line.startswith(b"n/")}
    cutoff = time.time() - 86400
    total = libraries = metadata = incremental = 0
    incomplete = False
    for profile, root, dirs in builds(args.target_dir):
        # A concurrent link or clean can remove a file while du walks the tree.
        # Keep reporting other worktrees and never clean a partial inventory.
        result = subprocess.run(["du", "-k", "-d", "1", profile], capture_output=True)
        if result.returncode:
            incomplete = True
            reason = os.fsdecode(result.stderr).partition("\n")[0] or "du failed"
            print(f"   skipped  {profile}  {reason}", flush=True)
            continue
        rows = result.stdout.splitlines()
        size = int(rows[-1].split()[0])
        try:
            rlib, rmeta = library_bytes(dirs)
        except FileNotFoundError:
            incomplete = True
            print(f"   skipped  {profile}  changed during scan", flush=True)
            continue
        total += size
        incremental += sum(int(row.split()[0]) for row in rows if row.endswith(b"/incremental"))
        libraries += rlib
        metadata += rmeta
        status = ""
        if root is None:
            status = "report only"
        elif args.clean or (args.compress and root == Path.cwd()):
            status = maintain(profile, cutoff, opened, args.compress)
        print(f"{size / 2**20:7.2f} GiB  {profile}  {status}".rstrip(), flush=True)
    when = " before cleanup" if args.clean else " before compression" if args.compress else ""
    print(("At least " if incomplete else "") + f"{total / 2**20:.2f} GiB of Cargo output{when}")
    print(f"  includes {libraries / 2**30:.2f} GiB of compiled libraries (.rlib)"
          f" and {metadata / 2**30:.2f} GiB of metadata (.rmeta)")
    print(f"  includes {incremental / 2**20:.2f} GiB of incremental compilation data")
    cache = Path(os.fsdecode(subprocess.check_output(["git", "rev-parse", "--git-common-dir"]).strip())) / "roll-dev"
    for binary in cache.glob("rolld-" + "[0-9a-f]" * 64):
        try:
            size = binary.stat().st_size
        except FileNotFoundError:  # replaced by a newer build
            continue
        print(f"{size / 2**20:.0f} MiB shared dev:rolld executable (may also be linked in a checkout)")


if __name__ == "__main__":
    main()

"""Run a local rolld, sharing one finished executable across matching worktrees."""
import errno
import fcntl
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

from dev_cache import compact_workspace


# Resolve the same features as the product gates. Adding the CLI changes e.g.
# zeroize's features, otherwise Cargo rebuilds its dependents after the first
# gate. Only link the daemon here.
BUILD = ["cargo", "build", "--locked", "-p", "rolld", "-p", "roll-cli", "--bin", "rolld"]
# Editing pg-control also recompiles both preview crates on the way to rolld.
# Keep incremental objects for that path once per repo, never for the full graph.
INCREMENTAL = ("rolld", "pg-control", "code-preview", "roll-previews")


def prune_snapshot(snapshot, names):
    # Only the builder's private copy is synchronized. A file can become
    # a directory on another branch (or vice versa).
    files = {snapshot / os.fsdecode(name) for name in names}
    directories = {parent for path in files for parent in path.parents}
    for path in sorted(snapshot.rglob("*"), reverse=True):
        if path.is_symlink():
            raise SystemExit(f"unexpected symlink in the build cache: {path}")
        if path.is_dir():
            if path not in directories:
                path.rmdir()
        elif path not in files:
            path.unlink()


def source_key(command, snapshot=None):
    # Include edits and new files, vendored libraries, build.rs inputs and embedded
    # assets. A dashboard-only change needn't invalidate the daemon.
    paths = subprocess.check_output([
        "git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
        "--", "Cargo.toml", "Cargo.lock", ".cargo", "crates", "vendor",
    ])
    digest = hashlib.sha256(subprocess.check_output(["rustc", "-vV"]))
    digest.update(json.dumps(command).encode())
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    configs = [cargo_home, *(parent / ".cargo" for parent in Path.cwd().parents)]
    for directory in configs:
        for name in ("config", "config.toml"):
            path = directory / name
            if path.is_file():
                digest.update(hashlib.sha256(path.read_bytes()).digest())
    for key, value in sorted(os.environ.items()):
        if key in ("CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"):
            continue
        if key.startswith(("CARGO_PROFILE_", "CARGO_TARGET_", "CARGO_BUILD_", "CARGO_ENCODED_RUSTFLAGS",
                           "CARGO_UNSTABLE_", "RUSTFLAGS", "RUSTC", "CC", "CFLAGS", "CXX", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET")):
            digest.update(os.fsencode(f"{key}={value}\0"))
    names = sorted(set(paths.split(b"\0")) - {b""})
    if snapshot:
        prune_snapshot(snapshot, names)
    for name in names:
        try:
            if snapshot and not stat.S_ISREG(os.lstat(name).st_mode):
                raise SystemExit(f"shared builds require regular files: {os.fsdecode(name)}")
            with open(name, "rb") as f:
                data = f.read()
        except FileNotFoundError:  # an unstaged deletion
            if snapshot:
                (snapshot / os.fsdecode(name)).unlink(missing_ok=True)
            continue
        digest.update(name + b"\0")
        digest.update(hashlib.sha256(data).digest())
        if snapshot:
            dest = snapshot / os.fsdecode(name)
            if dest.is_file() and dest.read_bytes() == data:
                continue
            dest.parent.mkdir(parents=True, exist_ok=True)
            # A fresh mtime also invalidates build.rs directory inputs.
            with tempfile.NamedTemporaryFile(dir=snapshot, delete=False) as staged:
                staged.write(data)
            os.replace(staged.name, dest)
    return digest.hexdigest()


def prune_compact(debug, binary, libraries):
    """Keep the current graph in the private nightly target. Caller holds the lock."""
    if debug.resolve() != debug or binary != debug / "rolld":
        return
    # Cargo can use several feature sets of one library in the same build.
    # Keep every unit it reported, including fresh ones. Leave build scripts,
    # native outputs and unrecognized Cargo layouts alone.
    active = {path.parent.parent for path in libraries if path.parent.name == "out"
              and path.parent.parent.parent.parent == debug / "build"}
    for package in {unit.parent for unit in active}:
        for unit in package.iterdir():
            if unit in active or not re.fullmatch("[0-9a-f]{16}", unit.name):
                continue
            if (unit.resolve() == unit and (unit / "fingerprint").is_dir()
                    and any((unit / "out").glob(f"lib*-{unit.name}.rlib"))):
                shutil.rmtree(unit)

    # Cargo reports the top-level executable, a hard link to its unit.
    executables = [p for p in (debug / "build/rolld").glob("*/out/rolld")
                   if re.fullmatch("[0-9a-f]{16}", p.parent.parent.name)
                   and p.resolve() == p and (p.parent.parent / "fingerprint").is_dir()]
    if any(p.samefile(binary) for p in executables):
        for path in executables:
            if not path.samefile(binary):
                shutil.rmtree(path.parent.parent)

    # rustc keys these by a separate hash. Retain the most recently written
    # session for each of the four incremental targets.
    for package in INCREMENTAL:
        name = package.replace("-", "_")
        sessions = [p for p in (debug / "incremental").glob(f"{name}-*-main")
                    if re.fullmatch(f"{name}-[0-9a-z]{{13}}-main", p.name)
                    and p.resolve() == p and p.is_dir()]
        for old in sorted(sessions, key=lambda p: p.stat().st_mtime_ns, reverse=True)[1:]:
            shutil.rmtree(old)


def build(command, workspace, lock):
    # Use Cargo's reported artifact even with a custom target directory.
    command = [*command, "--message-format=json-render-diagnostics"]
    if workspace:
        command.extend(["--target-dir", str(workspace / "target")])
    result = subprocess.run(command, cwd=workspace / "src" if workspace else None,
                            pass_fds=(lock.fileno(),), stdout=subprocess.PIPE)
    if result.returncode:
        raise SystemExit(result.returncode)
    binary = None
    libraries = []
    for line in result.stdout.splitlines():
        item = json.loads(line)
        libraries.extend(Path(f) for f in item.get("filenames", []) if f.endswith(".rlib"))
        if item.get("executable") and item["target"]["name"] == "rolld":
            binary = Path(item["executable"])
    if binary is None:
        raise SystemExit("cargo didn't report a rolld executable")
    if workspace:
        prune_compact(workspace / "target/debug", binary, libraries)
    return binary


def main():
    args = sys.argv[1:]
    shared = args[:1] == ["--shared"]
    if shared or args[:1] == ["--local"]:
        args.pop(0)
        if args[:1] not in (["run"], ["warm"]):
            raise SystemExit("expected run or warm")
        warm = args.pop(0) == "warm"
    else:
        warm = False
    if warm and args:
        raise SystemExit("usage: pnpm dev:rolld --warm")
    refresh = args[:1] == ["--refresh"]
    if refresh:
        args.pop(0)
    if not args and not warm:
        raise SystemExit("usage: pnpm dev:rolld --warm | [--refresh] <products> [rolld flags]")
    # Accept both the product shorthand and an unmodified rolld argument list.
    if args[:1] == ["--"]:
        args.pop(0)
    elif args and not args[0].startswith("-"):
        args.insert(0, "--products")
    if subprocess.check_output(["git", "rev-parse", "--show-prefix"]).strip():
        raise SystemExit("Run the daemon launcher at the repository root so all build inputs are visible.")
    os.environ.setdefault("ROLL_PG_LEARN_AT_START", "0")
    os.environ.setdefault("TOKIO_WORKER_THREADS", "2")
    command = BUILD.copy()
    if not shared:
        cache = Path(os.fsdecode(subprocess.check_output(["git", "rev-parse", "--git-common-dir"]).strip())) / "roll-dev"
    else:
        incremental = os.environ.get("ROLL_COMPACT_INCREMENTAL", "1")
        if incremental not in ("0", "1"):
            raise SystemExit("ROLL_COMPACT_INCREMENTAL must be 0 or 1")
        if incremental == "1":
            for package in INCREMENTAL:
                command.extend(["--config", f"profile.dev.package.{package}.incremental=true"])
        cache = compact_workspace()
        if cache.resolve() != cache or any((cache / name).is_symlink() for name in ("src", "target", "lock")):
            raise SystemExit(f"refusing a symlinked build workspace: {cache}")
    cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    # Only builders need to wait. A different branch can be compiling for
    # minutes while the last published daemon still matches this checkout.
    with (cache / "lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if shared and not warm and not refresh:
                # Publication is atomic. If the builder removed the previous
                # name before exec, recheck all inputs after acquiring the lock.
                binary = cache / f"rolld-{source_key(command)}"
                try:
                    os.execv(binary, ["rolld", *args])
                except FileNotFoundError:
                    pass
            fcntl.flock(lock, fcntl.LOCK_EX)
        key = source_key(command)
        binary = cache / f"rolld-{key}"
        if refresh or not binary.is_file():
            if shared:
                snapshot = cache / "src"
                snapshot.mkdir(mode=0o700, exist_ok=True)
                if key != source_key(command, snapshot):
                    raise SystemExit("Rust inputs changed while preparing the build. Run again.")
            built = build(command, cache if shared else None, lock)
            if key != source_key(command):
                raise SystemExit("Rust inputs changed during the build. Run again to pick up the edits.")
            with tempfile.TemporaryDirectory(dir=cache) as tmp:
                staged = Path(tmp) / "rolld"
                try:
                    os.link(built, staged)
                except OSError as error:
                    if error.errno != errno.EXDEV:
                        raise
                    shutil.copy2(built, staged)
                staged.replace(binary)
            for previous in cache.glob("rolld-" + "[0-9a-f]" * 64):
                if previous != binary:
                    previous.unlink()
        else:
            print("rolld: reusing the matching development build", file=sys.stderr)
        if warm:
            print(binary)
            return
        os.execv(binary, ["rolld", *args])


if __name__ == "__main__":
    main()

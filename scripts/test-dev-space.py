"""Exercise the cleanup command against disposable Cargo output."""
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

script = Path(__file__).with_name("dev-space.py").resolve()


def run(*args):
    return subprocess.check_output([sys.executable, script, *args], text=True)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    os.chdir(root)
    subprocess.run(["git", "init", "-q"], check=True)
    old = time.time() - 2 * 86400
    builds = {}
    for kind in ("idle", "open", "recent", "tracked", "data", "held"):
        debug = root / ("target" if kind == "idle" else f"target-{kind}") / "debug"
        builds[kind] = debug
        (debug / "deps").mkdir(parents=True)
        (debug / ".fingerprint").mkdir()
        (debug / ".cargo-lock").touch()
        (debug / "deps/lib.rlib").touch()
        (debug / "roll").touch()
        (debug / "roll.d").write_text(f"{debug}/roll: src/main.rs\n")
        (debug / "keep").touch()
    (builds["data"] / "deps/.roll").mkdir()
    (builds["recent"] / "incremental").mkdir()
    (builds["recent"] / "incremental/objects").write_bytes(b"x" * 6_000_000)
    (builds["held"].parent / ".hold-agent").touch()
    compact = root / "target-compact/debug/build/example/0123456789abcdef"
    (compact / "out").mkdir(parents=True)
    (compact / "fingerprint").mkdir()
    (root / "target-compact/debug/.cargo-lock").touch()
    artifact = compact / "out/libexample-0123456789abcdef.rlib"
    artifact.write_bytes(b"x" * 6_000_000)
    external = root / "shared"
    for path in (root / ".test-build/target/debug", root / "target/verify", external / "debug"):
        shutil.copytree(builds["idle"], path)
    subprocess.run(["git", "add", "-f", builds["tracked"] / "deps/lib.rlib"], check=True)
    (root / "target/release").mkdir()
    (root / "target/release/roll").touch()
    for directory in (*root.glob("target*"), root / ".test-build", external):
        for path in directory.rglob("*"):
            os.utime(path, (old, old))
    (builds["recent"] / "deps/lib.rlib").touch()
    if sys.platform == "darwin" and shutil.which("afsctool"):
        library = builds["recent"] / "deps/libdemo-0123456789abcdef.rlib"
        contents = b"library data" * 100_000
        library.write_bytes(contents)
        original = library.stat()
        assert "1 file compressed" in run("--compress")
        assert library.read_bytes() == contents
        assert library.stat().st_flags & stat.UF_COMPRESSED
        assert library.stat().st_mtime_ns == original.st_mtime_ns
        assert library.stat().st_blocks < original.st_blocks
        assert "1 file compressed" not in run("--compress")
    assert str(builds["idle"]) in run()
    assert (builds["idle"] / "roll").exists()
    with (builds["open"] / "deps/lib.rlib").open():
        result = run("--clean", "--target-dir", external)
        assert result.count("report only") == 4, result
        assert "0.01 GiB of compiled libraries" in result and artifact.is_file(), result
        assert "held" in result and "compiled libraries" in result
        assert "0.01 GiB of incremental compilation data" in result, result
        assert result.count("cleared") == 1, result
        assert "cleared" not in run("--clean")
    for kind, debug in builds.items():
        assert (debug / "deps/lib.rlib").exists() == (kind != "idle"), kind
        assert (debug / "roll").exists() == (kind != "idle"), kind
        assert (debug / "keep").exists()
    assert (root / "target/release/roll").exists()
    for path in (root / ".test-build/target/debug", root / "target/verify", external / "debug"):
        assert (path / "deps/lib.rlib").exists()
    os.chdir(script.parent)

#!/usr/bin/env python3
"""Exercise heavy.sh cache ownership with real concurrent processes and private slots, and the
batch train's deadlock of 2026-12-17: every slot held by jobs parked for the train, the train
waiting for a slot. The train takes none (HEAVY_NO_SLOT=1), and a job parked at the guard
(tools/train-wait.sh) gives its slot back until the train has gone."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def wait_for(path, processes, seconds=10):
    deadline = time.monotonic() + seconds
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out waiting for {path.name}")
        for process in processes:
            if process.poll() is not None:
                raise AssertionError(f"job exited early: {process.returncode}")
        time.sleep(0.02)


def check(script):
    with tempfile.TemporaryDirectory(prefix="heavy-check-") as directory:
        root = Path(directory)
        scripts = []
        for name in ("one", "two"):
            target = root / name / "crates/pg-engine/tools/heavy.sh"
            target.parent.mkdir(parents=True)
            shutil.copyfile(script, target)
            scripts.append(target)
        lock = root / "machine-lock"
        Path(str(lock) + ".slots").write_text("2\n")
        Path(str(lock) + ".jobs").write_text("1\n")
        env = dict(os.environ, HEAVY_LOCK=str(lock), HEAVY_MIN_FREE_GB="0",
                   HEAVY_MAX_INCREMENTAL_GB="0")
        sentinel = root / "one/target/debug/incremental/live-cache"
        release = root / "release"
        ready = root / "ready"
        same_started = root / "same-started"
        cross_started = root / "cross-started"
        holder = """
import pathlib, sys, time
sentinel, ready, release = map(pathlib.Path, sys.argv[1:])
sentinel.parent.mkdir(parents=True, exist_ok=True)
sentinel.write_text('live compiler data')
ready.touch()
while not release.exists():
    time.sleep(0.02)
assert sentinel.exists(), 'another job deleted the live cache'
"""
        processes = []
        log = (root / "jobs.log").open("w+")

        def launch(wrapper, *command):
            process = subprocess.Popen(["sh", str(wrapper), *command], env=env,
                                       stdout=log, stderr=log)
            processes.append(process)
            return process

        try:
            first = launch(scripts[0], sys.executable, "-c", holder,
                           str(sentinel), str(ready), str(release))
            wait_for(ready, [first])
            second = launch(scripts[0], "touch", str(same_started))
            cross = launch(scripts[1], "touch", str(cross_started))
            wait_for(cross_started, [first])
            cross.wait(timeout=10)
            # Give the second command time to run if the wrapper lacks serialization.
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                assert sentinel.exists(), "same-worktree invocation deleted the live cache"
                assert not same_started.exists(), "same-worktree commands overlapped"
                time.sleep(0.02)
            assert cross.returncode == 0, "different worktrees should share machine slots"
            release.touch()
            assert first.wait(timeout=10) == 0
            assert second.wait(timeout=10) == 0
            assert same_started.exists(), "waiting command did not resume"
            failure = launch(scripts[0], "sh", "-c", "exit 23")
            assert failure.wait(timeout=10) == 23, "command exit status was lost"
            # Every slot held (two jobs of two worktrees): a third worktree's job waits for one,
            # and with HEAVY_NO_SLOT=1 (the batch train) it runs at once and takes none.
            for name in ("three", "four"):
                target = root / name / "crates/pg-engine/tools/heavy.sh"
                target.parent.mkdir(parents=True)
                shutil.copyfile(script, target)
                scripts.append(target)
            held = [root / "held-one", root / "held-two"]
            free = root / "free"
            holders = [launch(wrapper, "sh", "-c", f"touch {mark}; until [ -e {free} ]; do sleep 0.05; done")
                       for wrapper, mark in zip(scripts[:2], held)]
            for mark in held:
                wait_for(mark, holders)
            waiting = launch(scripts[2], "touch", str(root / "waited"))
            env["HEAVY_NO_SLOT"] = "1"
            train = launch(scripts[3], "touch", str(root / "train-ran"))
            del env["HEAVY_NO_SLOT"]
            assert train.wait(timeout=10) == 0 and (root / "train-ran").exists(), "HEAVY_NO_SLOT=1 waited for a slot"
            assert sorted(p.name for p in root.glob("machine-lock*") if p.is_dir()) == ["machine-lock", "machine-lock.2"], "it took a slot"
            assert not (root / "waited").exists(), "a job ran with every slot held"
            free.touch()
            assert waiting.wait(timeout=20) == 0 and (root / "waited").exists(), "the waiting job did not get a freed slot"
            for holder_job in holders:
                assert holder_job.wait(timeout=10) == 0
            # Two chains at the guard while a train runs: parked, they hold no slot, so another
            # job runs at once; the train gone, each takes a slot again and goes on.
            guard = Path(__file__).with_name("train-wait.sh")
            for wrapper in scripts:
                shutil.copyfile(guard, wrapper.with_name("train-wait.sh"))
                wrapper.with_name("train-wait.sh").chmod(0o755)
            running = root / "train-running"
            running.touch()
            env.update(TRAIN_WAIT_BUSY=f"test -e {running}", TRAIN_WAIT_SECONDS="0.1", TRAIN_WAIT_READINGS="2", HEAVY_POLL="0.2")
            slot_dirs = lambda: sorted(p.name for p in root.glob("machine-lock*") if p.is_dir())
            chains = [launch(wrapper, "sh", "-c", f"touch {root}/at-guard-{n}; {wrapper.with_name('train-wait.sh')}; s=$(cat \"$HEAVY_SLOT_FILE\"); test -d \"$s\"; echo \"$? $s\" >{root}/step-{n}")
                      for n, wrapper in enumerate(scripts[:2])]
            for n in range(2):
                wait_for(root / f"at-guard-{n}", chains)
            deadline = time.monotonic() + 10
            while slot_dirs() and time.monotonic() < deadline:
                time.sleep(0.05)
            assert slot_dirs() == [], f"chains parked for a train kept their slots: {slot_dirs()}"
            other = launch(scripts[2], "touch", str(root / "other-ran"))
            assert other.wait(timeout=10) == 0 and (root / "other-ran").exists(), "a job waited for a parked chain's slot"
            assert not (root / "step-0").exists() and not (root / "step-1").exists(), "a chain went on while the train ran"
            running.unlink()
            for n, chain in enumerate(chains):
                assert chain.wait(timeout=20) == 0 and (root / f"step-{n}").exists(), "a parked chain did not go on after the train"
                step = (root / f"step-{n}").read_text().split()
                assert step[0] == "0" and step[1:] and step[1].startswith(str(lock)), f"a chain went on after the train without a slot: {step}"
            assert slot_dirs() == [] and not list(root.glob("*/target/.heavy.slot.*")), "a slot was left behind"
            # A job that leaves a process running (a harness's engine that was not stopped): the
            # next job of the same worktree runs at once, not when that process ends.
            leaver = launch(scripts[0], "sh", "-c", f"sleep 30 & echo $! >{root}/left.pid")
            assert leaver.wait(timeout=10) == 0
            left = int((root / "left.pid").read_text())
            try:
                after = launch(scripts[0], "touch", str(root / "after-left"))
                try:
                    assert after.wait(timeout=8) == 0 and (root / "after-left").exists()
                except subprocess.TimeoutExpired:
                    raise AssertionError("a job waited for the worktree lock a finished job's leftover process held")
            finally:
                os.kill(left, 15)
            print("PASS: cache protected; cross-worktree concurrency; waiter resumes; exit status; "
                  "no slot for HEAVY_NO_SLOT=1; no slot while parked at the train guard; "
                  "a leftover process does not hold the worktree's lock")
        finally:
            release.touch()
            for process in processes:
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            log.seek(0)
            print(log.read(), end="")
            log.close()


if __name__ == "__main__":
    check(Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).with_name("heavy.sh"))

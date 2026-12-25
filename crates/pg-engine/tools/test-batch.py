#!/usr/bin/env python3
"""Exercise batch-train.sh: which candidates land and how many passes it takes to say so.

    tools/test-batch.py                      the script beside this file
    tools/test-batch.py --against <script>   also: another version names the same candidates at
                                             fault and lands the same ones (its passes may differ)

A scratch repository with an origin, candidate branches and a stand-in train (BT_TRAIN_SCRIPT):
no build, no test. A candidate's commit adds marks/<name>; the stand-in train fails its tests
stage on alpha::t1 while marks/bad is in the worktree, and once only while marks/flaky is. Run
with BT_DRY=1 (nothing is pushed) and BT_RUN set (in this process, not a systemd unit).
- all green: one pass, every candidate lands;
- a flake: the failing test runs again on the same combination and passes: everything lands,
  and the flake is in the ledger;
- one candidate at fault and the failing test points at it (it changed tests/alpha.rs): it is
  named after ONE pass without it, the rest lands;
- the failing test points at an innocent candidate: one pass more, then the halving names the
  right one;
- it points at nobody, or at two: the halving, as before;
- the first pass is the gate (tools/train-tiers.sh's TIER_GATE; BT_STAGES another list), every
  stage of the train is in one of the two tiers, and a green batch leaves the landing's record
  ($BT_HOME/landed/<head>: the base and each candidate's commits);
- the caps lines "nice N" and "incremental 1" reach the train (HEAVY_NICE, TRAIN_INCREMENTAL),
  and with "incremental 1" the worktree's build is still there after the batch; "weight N" sets
  the unit's CPUWeight (a stand-in systemctl), and nothing is asked without it;
- a candidate that tools/test-containers.py refuses is left out before anything is built.
A few seconds.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

TOOLS = Path(__file__).resolve().parent
BRANCH = 'docs/postgres-architecture-strategy'

TRAIN = r'''#!/bin/sh
# Stand-in for verification-train.sh: a status file from what the worktree holds.
WT=$(dirname "$CARGO_TARGET_DIR"); D=$TRAIN_DIR
mkdir -p "$D"; rm -f "$D"/*.fails; : >"$D/status"
echo "$(ls "$WT/marks" 2>/dev/null | tr '\n' ' ')| ${TRAIN_STAGES:-} | ${TRAIN_TESTS:-} | nice $(awk '{print $19}' /proc/self/stat) incremental ${TRAIN_INCREMENTAL:-0} groups ${TRAIN_REGRESS_GROUPS:-0} wide ${TRAIN_WIDE_CPUS:-0}" >>"$STUB_ROOT/passes"
echo "${TRAIN_WIDE_POOL:-0}" >>"$STUB_ROOT/widepools"
# (What an incremental build leaves: gone after a batch unless the gate keeps its build.)
mkdir -p "$CARGO_TARGET_DIR/verify/incremental/pg_engine-1/s-1"; : >"$CARGO_TARGET_DIR/verify/incremental/pg_engine-1/s-1/dep-graph.bin"
bad=
[ -e "$WT/marks/bad" ] && bad=1
if [ -e "$WT/marks/flaky" ] && [ ! -e "$STUB_ROOT/flaked" ]; then bad=1; : >"$STUB_ROOT/flaked"; fi
echo "head $(git -C "$WT" rev-parse --short=9 HEAD) 00:00:00" >>"$D/status"
echo "build 0 1s 00:00:00" >>"$D/status"
if [ -n "$bad" ]; then
  echo "tests 101 1s alpha::t1  00:00:00" >>"$D/status"
  printf 'alpha::t1\tit broke\n' >"$D/tests.fails"
else
  echo "tests 0 1s 00:00:00" >>"$D/status"
fi
echo "done 0 00:00:00" >>"$D/status"
'''


def sh(*args, cwd=None, env=None):
    r = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    assert r.returncode == 0, f'{args}: {r.stdout}{r.stderr}'
    return r.stdout


def batch(script, cands, caps='', stages=None, measuring=None, waiting=None, full_head=False):
    """Run `script` on candidates {name: [paths its commit adds]}: (result lines, the passes'
    marks, the flake ledger, more: each pass's stages and what else the train saw, the landing's
    record, whether the worktree's build is still there)."""
    with tempfile.TemporaryDirectory(prefix='batch-check-') as d:
        root = Path(d)
        git = ['git', '-c', 'user.name=t', '-c', 'user.email=t@localhost', '-c', 'init.defaultBranch=main']
        sh(*git, 'init', '-q', '--bare', str(root / 'origin.git'))
        co = root / 'co'
        tools = co / 'crates/pg-engine/tools'
        shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic', '__pycache__'))
        shutil.copyfile(script, tools / 'batch-train.sh')
        # (As the repository's: the worktree's build is not an untracked file to clean away.)
        (co / '.gitignore').write_text('/target\n')
        (co / 'crates/pg-icu').mkdir()
        (co / 'crates/pg-icu/build.rs').write_text('fn main() {}\n')
        (co / 'crates/pg-engine/tests').mkdir()
        # (Long enough for two candidates to change one of them without a conflict.)
        for t in ('alpha', 'beta'):
            (co / f'crates/pg-engine/tests/{t}.rs').write_text(''.join(f'// {t} {i}\n' for i in range(40)))
        sh(*git, 'init', '-q', cwd=co)
        sh(*git, 'remote', 'add', 'origin', str(root / 'origin.git'), cwd=co)
        sh(*git, 'add', '-A', cwd=co)
        sh(*git, 'commit', '-q', '-m', 'base', cwd=co)
        sh(*git, 'push', '-q', 'origin', f'HEAD:refs/heads/{BRANCH}', cwd=co)
        base = sh(*git, 'rev-parse', 'HEAD', cwd=co).strip()
        for n, (name, paths) in enumerate(cands.items()):
            sh(*git, 'checkout', '-q', '--detach', base, cwd=co)
            for p in paths:
                f = co / p.replace('NAME', name)
                f.parent.mkdir(parents=True, exist_ok=True)
                lines = f.read_text().splitlines() if f.exists() else []
                # (Its own line of a file that is there, 10 lines from the next candidate's.)
                lines[n * 10:n * 10 + 1] = [f'// {name}']
                f.write_text('\n'.join(lines) + '\n')
                if f.name == 'host.sh':
                    f.write_text('docker run --pid' + '=host x\n')
            sh(*git, 'add', '-A', cwd=co)
            sh(*git, 'commit', '-q', '-m', name, cwd=co)
            sh(*git, 'push', '-q', 'origin', f'HEAD:refs/heads/cand/{name}', cwd=co)
        sh(*git, 'checkout', '-q', '--detach', base, cwd=co)
        (root / 'train.sh').write_text(TRAIN)
        (root / 'train.sh').chmod(0o755)
        run = root / 'bt/runs/run'
        run.mkdir(parents=True)
        cpus = ','.join(str(c) for c in sorted(os.sched_getaffinity(0)))
        env = dict(os.environ, HOME=str(root / 'home'), STUB_ROOT=str(root), BT_RUN=str(run), BT_HOME=str(root / 'bt'),
                   BT_DRY='1', BT_FULL='0', BT_KEEPALIVE='0', BT_CPUS=cpus, BT_TRAIN_SCRIPT=str(root / 'train.sh'), BT_PREFIX='stub',
                   HEAVY_LOCK=str(root / 'heavy-lock'), HEAVY_MIN_FREE_GB='0', GIT_CONFIG_GLOBAL='/dev/null',
                   GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@localhost', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@localhost')
        for k in ('BT_PORTS', 'BT_FLAKE_LIMIT', 'BT_KEEP_DEPS', 'BT_KEEP_TARGET', 'BT_STAGES', 'BT_GATE_MAX_MB', 'HEAVY_NO_SLOT',
                  'HEAVY_NICE', 'CARGO_TARGET_DIR', 'QC_MAP', 'QC_DIR'):
            env.pop(k, None)
        if stages:
            env['BT_STAGES'] = stages
        (root / 'bt').mkdir(exist_ok=True)
        (root / 'bt/caps').write_text(caps)
        # (build-prune.sh's cargo: nothing to clean in a stand-in build.)
        (root / 'home/.cargo/bin').mkdir(parents=True)
        (root / 'home/.cargo/bin/cargo').write_text('#!/bin/sh\nexit 0\n')
        (root / 'home/.cargo/bin/cargo').chmod(0o755)
        # (systemctl: what the script asks of its unit, which a run in this process has not.)
        (root / 'home/.local/bin').mkdir(parents=True)
        (root / 'home/.local/bin/systemctl').write_text('#!/bin/sh\necho "$*" >>"$STUB_ROOT/systemctl"\n[ "$2" = set-property ]\n')
        (root / 'home/.local/bin/systemctl').chmod(0o755)
        meas = None
        if measuring:
            # (A marked measurement that runs `measuring[0]` s more; the train waits `measuring[1]` s at most.)
            meas = subprocess.Popen(['sleep', str(measuring[0])])
            md = root / 'home/.cache/pg-engine-measure'
            md.mkdir(parents=True)
            (md / f'running.{meas.pid}').write_text(f"{meas.pid} {open(f'/proc/{meas.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
            env.update(BT_MEASURE_WAIT=str(measuring[1]), BT_MEASURE_STEP='0.2')
        waiter = head = None
        if waiting:
            # (A measurement marked as waiting for `waiting[0]` s more; `full_head`: while the
            # full suite runs a head.)
            waiter = subprocess.Popen(['sleep', str(waiting[0])])
            md = root / 'home/.cache/pg-engine-measure'
            md.mkdir(parents=True, exist_ok=True)
            (md / f'waiting.{waiter.pid}').write_text(f"{waiter.pid} {open(f'/proc/{waiter.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
            env.update(BT_MEASURE_WAIT=str(waiting[1]), BT_MEASURE_STEP='0.2')
            if full_head:
                head = subprocess.Popen(['sleep', '60'])
                (root / 'bt/full').mkdir(parents=True, exist_ok=True)
                (root / 'bt/full/running').write_text(f"{head.pid} {open(f'/proc/{head.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
        import time
        t0 = time.time()
        r = subprocess.run(['sh', str(tools / 'batch-train.sh')] + [f'cand/{n}' for n in cands], env=env, cwd=co,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        took = time.time() - t0
        if meas:
            still = meas.poll() is None
            meas.kill(); meas.wait()
        for p in (waiter, head):
            if p:
                p.kill(); p.wait()
        assert (run / 'result').exists(), f'no result: {r.stdout}{r.stderr}\n{(run / "log").read_text() if (run / "log").exists() else ""}'
        result = [l.replace(base, 'BASE') for l in (run / 'result').read_text().splitlines()]
        lines = (root / 'passes').read_text().splitlines()
        passes = [l.split('|')[0].split() for l in lines]
        ledger = (root / 'bt/flakes.tsv').read_text().splitlines() if (root / 'bt/flakes.tsv').exists() else []
        landed = [f.read_text().replace(base, 'BASE').splitlines() for f in sorted((root / 'bt/landed').glob('*'))] if (root / 'bt/landed').exists() else []
        asked = (root / 'systemctl').read_text().splitlines() if (root / 'systemctl').exists() else []
        more = dict(asked=asked, stages=[l.split('|')[1].strip() for l in lines], seen=[l.split('|')[3].strip() for l in lines], landed=landed,
                    out=r.stdout + r.stderr, took=took, measuring_at_end=bool(meas) and still, yielding=(root / 'bt/yielding').exists(),
                    built=(root / 'bt/wt/target/verify/incremental/pg_engine-1/s-1/dep-graph.bin').exists())
        more['widepool'] = (root / 'widepools').read_text().split() if (root / 'widepools').exists() else []
        return result, passes, ledger, more


def regress_order():
    """tools/ref-suites.sh (the real one) hands the gate's "groups 1" (TRAIN_REGRESS_GROUPS) to
    the regress harness as PGREGRESS_GROUPS=1, and runs the harness as before without it."""
    for groups, want in (('1', '1'), (None, '')):
        with tempfile.TemporaryDirectory(prefix='ref-suites-') as d:
            env = {k: v for k, v in os.environ.items() if k != 'TRAIN_REGRESS_GROUPS'}
            if groups:
                env['TRAIN_REGRESS_GROUPS'] = groups
            sh_ = (f'D={d}; P=x; TOOLS={TOOLS}; run() {{ printf "%s" "${{PGREGRESS_GROUPS-unset}}" >{d}/seen; }}; '
                   f'. {TOOLS}/ref-suites.sh; ref_suite regress 1 2; true')
            r = subprocess.run(['sh', '-c', sh_], env=env, capture_output=True, text=True, timeout=60)
            seen = Path(d, 'seen')
            assert seen.exists(), f'the regress harness was not run (TRAIN_REGRESS_GROUPS={groups}): {r.stdout}{r.stderr}'
            expect(seen.read_text(), want, f'PGREGRESS_GROUPS as the harness sees it with TRAIN_REGRESS_GROUPS={groups}')


def measured(script):
    """No measurement during a batch train: a marked measurement that runs is waited for before
    the train starts; one that runs on past BT_MEASURE_WAIT is not, and the log says so."""
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']}, measuring=(2, 30))
    assert more['took'] >= 1.8 and 'a measurement runs: the train waits for it' in more['out'], f"{more['took']:.1f} s: {more['out']}"
    assert 'starts beside it' not in more['out'] and not more['measuring_at_end'] and not more['yielding'], more['out']
    expect(verdicts(result)[0], ['candidate cand/c1 green-not-pushed'], 'the batch after the measurement')
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']}, measuring=(30, 1))
    assert more['took'] < 20 and 'the train starts beside it' in more['out'] and more['measuring_at_end'], f"{more['took']:.1f} s: {more['out']}"
    expect((verdicts(result)[0], more['yielding']), (['candidate cand/c1 green-not-pushed'], False), 'the batch beside a long measurement; no yielding mark left')
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']})
    assert 'a measurement runs' not in more['out'], more['out']
    # A measurement that waits is let in first (the train waits while it is marked), within
    # the same limit; not while the full suite runs a head, which it waits for too.
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']}, waiting=(2, 30))
    assert more['took'] >= 1.8 and 'a measurement waits: the train lets it start' in more['out'], f"{more['took']:.1f} s: {more['out']}"
    expect((verdicts(result)[0], more['yielding']), (['candidate cand/c1 green-not-pushed'], False), 'the batch after a waiting measurement; no yielding mark left')
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']}, waiting=(30, 1))
    assert more['took'] < 20 and 'the train starts beside it' in more['out'], f"{more['took']:.1f} s: {more['out']}"
    result, passes, _, more = batch(script, {'c1': ['crates/pg-engine/tests/alpha.rs']}, waiting=(30, 30), full_head=True)
    assert more['took'] < 20 and 'a measurement waits' not in more['out'], f"a waiter beside a full-suite head: {more['took']:.1f} s: {more['out']}"


def launcher(script):
    """Started as the coordinator starts it (no BT_RUN): the wait for a marked measurement is
    made before the train's unit exists (a stand-in systemd-run says when it was asked for the
    unit, and with what), the unit is told the wait is done, and no yielding mark is left or
    written (nothing is active to excuse)."""
    import time
    for meas in (2, 0):
        with tempfile.TemporaryDirectory(prefix='batch-launch-') as d:
            root = Path(d)
            tools = root / 'co/crates/pg-engine/tools'
            shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic', '__pycache__'))
            shutil.copyfile(script, tools / 'batch-train.sh')
            (root / 'home/.local/bin').mkdir(parents=True)
            (root / 'home/.local/bin/systemd-run').write_text(
                '#!/bin/sh\n{ date +%s.%N; ls "$STUB_ROOT/bt/yielding" 2>/dev/null; printf "%s\\n" "$@"; } >"$STUB_ROOT/systemd-run"\n')
            (root / 'home/.local/bin/systemd-run').chmod(0o755)
            env = dict(os.environ, HOME=str(root / 'home'), STUB_ROOT=str(root), BT_HOME=str(root / 'bt'), BT_MEASURE_WAIT='30', BT_MEASURE_STEP='0.2')
            for k in ('BT_RUN', 'BT_MEASURE_WAITED', 'PG_ENGINE_MEASURE_DIR', 'TRAIN_WAIT_FULL', 'TRAIN_WAIT_YIELD'):
                env.pop(k, None)
            m = None
            if meas:
                m = subprocess.Popen(['sleep', str(meas)])
                md = root / 'home/.cache/pg-engine-measure'
                md.mkdir(parents=True)
                (md / f'running.{m.pid}').write_text(f"{m.pid} {open(f'/proc/{m.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
            t0 = time.time()
            # (Watched while it waits: the mark would be gone again by the time the unit is asked for.)
            p = subprocess.Popen(['sh', str(tools / 'batch-train.sh'), 'cand/c1'], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            marked = False
            while p.poll() is None and time.time() - t0 < 60:
                marked = marked or (root / 'bt/yielding').exists()
                time.sleep(0.02)
            if p.poll() is None:
                p.kill()
            r = subprocess.CompletedProcess(p.args, p.wait(), p.stdout.read(), '')
            if m:
                m.kill(); m.wait()
            assert not marked, 'a yielding mark while the launcher waited: nothing is active to excuse'
            asked = root / 'systemd-run'
            assert asked.exists(), f'no unit was asked for: {r.stdout}{r.stderr}'
            lines = asked.read_text().splitlines()
            took = float(lines[0]) - t0
            if meas:
                assert took >= meas - 0.3, f'the unit was asked for {took:.1f} s in, while a measurement ran {meas} s'
            else:
                assert took < 5, f'no measurement, and the unit was asked for after {took:.1f} s'
            assert '--setenv=BT_MEASURE_WAITED=1' in lines, f'the unit is not told the wait is done: {lines[:6]}'
            assert not any(l.endswith('/yielding') for l in lines) and not (root / 'bt/yielding').exists(), 'a yielding mark before the unit'
            log = ''.join(p.read_text() for p in (root / 'bt/runs').glob('*/log'))
            assert ('a measurement runs: the train waits for it' in log) == bool(meas), f'the run\'s log: {log!r}'


def unpushed(script):
    """A green batch the push guard refuses (its candidate takes back lines origin's last commit
    added) stays in the worktree, named in bt/unpushed and by a branch; the next batch waits for
    its push with a review: the worktree's head is still the green one while it waits, it goes
    on from origin once that has moved, and without a push it goes on after BT_HELD_WAIT."""
    import threading
    import time
    for pushed in (True, False):
        with tempfile.TemporaryDirectory(prefix='batch-unpushed-') as d:
            root = Path(d)
            git = ['git', '-c', 'user.name=t', '-c', 'user.email=t@localhost', '-c', 'init.defaultBranch=main']
            sh(*git, 'init', '-q', '--bare', str(root / 'origin.git'))
            co = root / 'co'
            tools = co / 'crates/pg-engine/tools'
            shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic', '__pycache__'))
            shutil.copyfile(script, tools / 'batch-train.sh')
            (co / '.gitignore').write_text('/target\n')
            (co / 'crates/pg-icu').mkdir()
            (co / 'crates/pg-icu/build.rs').write_text('fn main() {}\n')
            (co / 'crates/pg-engine/tests').mkdir()
            (co / 'crates/pg-engine/tests/alpha.rs').write_text(''.join(f'// alpha {i}\n' for i in range(40)))
            sh(*git, 'init', '-q', cwd=co)
            sh(*git, 'remote', 'add', 'origin', str(root / 'origin.git'), cwd=co)
            sh(*git, 'add', '-A', cwd=co)
            sh(*git, 'commit', '-q', '-m', 'base', cwd=co)
            # Origin's last commit adds lines; candidate "takes" removes them (the guard refuses
            # that), candidate "other" touches another file.
            (co / 'crates/pg-engine/tests/guarded.rs').write_text(''.join(f'// a line somebody added {i}\n' for i in range(6)))
            sh(*git, 'add', '-A', cwd=co)
            sh(*git, 'commit', '-q', '-m', 'adds lines', cwd=co)
            sh(*git, 'push', '-q', 'origin', f'HEAD:refs/heads/{BRANCH}', cwd=co)
            base = sh(*git, 'rev-parse', 'HEAD', cwd=co).strip()
            (co / 'crates/pg-engine/tests/guarded.rs').write_text('// all of it rewritten\n')
            sh(*git, 'commit', '-q', '-am', 'takes', cwd=co)
            sh(*git, 'push', '-q', 'origin', 'HEAD:refs/heads/cand/takes', cwd=co)
            sh(*git, 'checkout', '-q', '--detach', base, cwd=co)
            (co / 'crates/pg-engine/tests/alpha.rs').write_text('// other\n' + ''.join(f'// alpha {i}\n' for i in range(40)))
            sh(*git, 'commit', '-q', '-am', 'other', cwd=co)
            sh(*git, 'push', '-q', 'origin', 'HEAD:refs/heads/cand/other', cwd=co)
            sh(*git, 'checkout', '-q', '--detach', base, cwd=co)
            (root / 'train.sh').write_text(TRAIN)
            (root / 'train.sh').chmod(0o755)
            cpus = ','.join(str(c) for c in sorted(os.sched_getaffinity(0)))
            env = dict(os.environ, HOME=str(root / 'home'), STUB_ROOT=str(root), BT_HOME=str(root / 'bt'), BT_FULL='0', BT_KEEPALIVE='0',
                       BT_CPUS=cpus, BT_TRAIN_SCRIPT=str(root / 'train.sh'), BT_PREFIX='stub', BT_HELD_STEP='0.2', BT_HELD_WAIT='3',
                       HEAVY_LOCK=str(root / 'heavy-lock'), HEAVY_MIN_FREE_GB='0', GIT_CONFIG_GLOBAL='/dev/null',
                       GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@localhost', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@localhost')
            for k in ('BT_DRY', 'BT_PORTS', 'BT_FLAKE_LIMIT', 'BT_KEEP_DEPS', 'BT_KEEP_TARGET', 'BT_STAGES', 'BT_GATE_MAX_MB', 'HEAVY_NO_SLOT',
                      'HEAVY_NICE', 'CARGO_TARGET_DIR', 'QC_MAP', 'QC_DIR', 'PUSH_DRY', 'PUSH_REMOVAL_REVIEW'):
                env.pop(k, None)
            (root / 'home/.cargo/bin').mkdir(parents=True)
            (root / 'home/.cargo/bin/cargo').write_text('#!/bin/sh\nexit 0\n')
            (root / 'home/.cargo/bin/cargo').chmod(0o755)
            (root / 'home/.local/bin').mkdir(parents=True)
            (root / 'home/.local/bin/systemctl').write_text('#!/bin/sh\n[ "$2" = set-property ]\n')
            (root / 'home/.local/bin/systemctl').chmod(0o755)

            def run(name, cand):
                r = root / 'bt/runs' / name
                r.mkdir(parents=True)
                p = subprocess.run(['sh', str(tools / 'batch-train.sh'), cand], env=dict(env, BT_RUN=str(r)), cwd=co,
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
                assert (r / 'result').exists(), f'no result: {p.stdout}{p.stderr}'
                # (What the unit's log gets: the script's own lines, here on its stdout.)
                return (r / 'result').read_text().splitlines(), p.stdout + p.stderr

            head = lambda: sh(*git, 'rev-parse', 'HEAD', cwd=root / 'bt/wt').strip()
            origin = lambda: sh(*git, 'ls-remote', str(root / 'origin.git'), BRANCH).split()[0]
            result, _ = run('one', 'cand/takes')
            green = head()
            assert any(l.startswith('push failed') for l in result) and 'candidate cand/takes green-not-pushed' in result, result
            assert any(l.startswith(f'unpushed: {green}') for l in result), result
            expect(((root / 'bt/unpushed').read_text().split(), origin()), ([green, base, 'one'], base), 'the unpushed head\'s record; origin as it was')
            expect(sh(*git, 'rev-parse', 'unpushed/one', cwd=root / 'bt/wt').strip(), green, 'the branch that names it')
            seen = {}

            def review():
                # (The coordinator's push with a review, from the worktree, once the next batch waits.)
                deadline = time.time() + 60
                while not (root / 'bt/runs/two/unpushed-waiting').exists() and time.time() < deadline:
                    time.sleep(0.05)
                seen['head'] = head()
                if pushed:
                    sh(*git, 'push', '-q', 'origin', f'HEAD:refs/heads/{BRANCH}', cwd=root / 'bt/wt')
            t = threading.Thread(target=review, daemon=True)
            t0 = time.time()
            t.start()
            result, log = run('two', 'cand/other')
            t.join(timeout=10)
            expect(seen.get('head'), green, 'the worktree\'s head while the next batch waits')
            assert 'waiting for the push with a review' in log, log
            assert not (root / 'bt/unpushed').exists(), 'the record stays after the wait'
            if pushed:
                assert 'origin has moved' in log and 'going on without it' not in log, log
                expect([l for l in result if l.startswith('candidate ')], ['candidate cand/other landed'], 'the next batch, on the pushed head')
                assert sh(*git, 'merge-base', '--is-ancestor', green, origin(), cwd=co) == '', 'origin has the green head and the next candidate'
            else:
                # (BT_HELD_WAIT in whole seconds of the clock: 2 to 3 s of this run.)
                assert 'going on without it' in log and time.time() - t0 >= 1.9, f'{time.time() - t0:.1f} s: {log}'
                expect([l for l in result if l.startswith('candidate ')], ['candidate cand/other landed'], 'the next batch, without the unpushed head')
                assert sh(*git, 'rev-list', '--count', f'{base}..{origin()}', cwd=co).strip() == '1', 'origin has the next candidate alone'


def verdicts(result):
    """What a result says of each candidate, and whether it would push."""
    return sorted(' '.join(l.split()[:4]) for l in result if l.startswith('candidate ')), any(l.startswith('dry run: would push') for l in result)


def expect(got, want, what):
    if got != want:
        raise AssertionError(f'{what}:\n  got  {got}\n  want {want}')


# name -> the candidates (in order), what each is said to be, the passes' marks with this script.
DOCS, ALPHA, BETA = 'docs/NAME.md', 'crates/pg-engine/tests/alpha.rs', 'crates/pg-engine/tests/beta.rs'
SCENARIOS = {
    'green': ({'c1': ['marks/c1', DOCS], 'c2': ['marks/c2', ALPHA]},
              ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 green-not-pushed'],
              [['c1', 'c2']]),
    'flake': ({'c1': ['marks/c1', DOCS], 'c2': ['marks/flaky', ALPHA]},
              ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 green-not-pushed'],
              [['c1', 'flaky'], ['c1', 'flaky']]),
    # The failing alpha::t1 points at c2 (it changed tests/alpha.rs): one pass without it.
    'suspect': ({'c1': ['marks/c1', BETA], 'c2': ['marks/bad', ALPHA], 'c3': ['marks/c3', DOCS], 'c4': ['marks/c4', DOCS]},
                ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 failed tests', 'candidate cand/c3 green-not-pushed',
                 'candidate cand/c4 green-not-pushed'],
                [['bad', 'c1', 'c3', 'c4'], ['bad', 'c1', 'c3', 'c4'], ['c1', 'c3', 'c4']]),
    # It points at c1, which is innocent: a pass without c1, then the halving finds c3.
    'wrong suspect': ({'c1': ['marks/c1', ALPHA], 'c2': ['marks/c2', DOCS], 'c3': ['marks/bad', DOCS]},
                      ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 green-not-pushed', 'candidate cand/c3 failed tests'],
                      [['bad', 'c1', 'c2'], ['bad', 'c1', 'c2'], ['bad', 'c2'], ['c1'], ['c1', 'c2'], ['c1', 'c2']]),
    # It points at nobody: the halving.
    'no suspect': ({'c1': ['marks/c1', DOCS], 'c2': ['marks/bad', DOCS], 'c3': ['marks/c3', BETA]},
                   ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 failed tests', 'candidate cand/c3 green-not-pushed'],
                   [['bad', 'c1', 'c3'], ['bad', 'c1', 'c3'], ['c1'], ['bad', 'c1'], ['c1', 'c3']]),
    # It points at two: the halving.
    'two suspects': ({'c1': ['marks/c1', ALPHA], 'c2': ['marks/bad', ALPHA]},
                     ['candidate cand/c1 green-not-pushed', 'candidate cand/c2 failed tests'],
                     [['bad', 'c1'], ['bad', 'c1'], ['c1'], ['c1']]),
}


def check(script, other=None):
    for name, (cands, said, passes) in SCENARIOS.items():
        result, ran, ledger, more = batch(script, cands)
        expect(verdicts(result), (said, True), f'{name}: the candidates, and a push\n' + '\n'.join(result))
        expect(ran, passes, f'{name}: the passes')
        expect(len(ledger), 1 if name == 'flake' else 0, f'{name}: flakes in the ledger')
        expect([l.split()[1] for l in result if l.startswith('suspect ')],
               {'suspect': ['cand/c2:'], 'wrong suspect': ['cand/c1:']}.get(name, []), f'{name}: the suspect lines')
        if other:
            expect(verdicts(batch(other, cands)[0]), verdicts(result), f'{name}: the candidates against {other}')
        # The gate: the first pass's stages, then the failing ones; the landing's record.
        tiers = dict(l.split('=') for l in (TOOLS / 'train-tiers.sh').read_text().splitlines() if l.startswith('TIER_'))
        expect(more['stages'][0], tiers['TIER_GATE'], f'{name}: the first pass\'s stages')
        expect(set(more['stages'][1:]), set() if name == 'green' else {'build,tests'}, f'{name}: the later passes\' stages')
        expect(more['seen'][0], 'nice 19 incremental 0 groups 0 wide 0', f'{name}: the train\'s priority, build and regress order without caps')
        landed = [c.split()[1] for c in said if 'green' in c]
        expect([[l.split()[0] for l in rec] for rec in more['landed']], [['base'] + landed], f'{name}: the landing\'s record')
        assert all(len(l.split()) == 2 for l in more['landed'][0]), more['landed']
    stages = set(tiers['TIER_GATE'].split(',')) | set(tiers['TIER_FULL'].split(','))
    expect(stages, set('build,clippy,tests,checked,crash,power,regress,iso,dump'.split(',')), 'the stages of the two tiers together')
    # A tool that takes the host's processes: left out before anything is built, the rest lands.
    result, ran, _, _ = batch(script, {'c0': ['marks/NAME'], 'c1': ['marks/NAME', 'crates/pg-engine/tools/host.sh'], 'c2': ['marks/NAME']})
    expect([l for l in result if l.startswith('candidate ')],
           ['candidate cand/c1 failed containers tools/test-containers.py refuses it', 'candidate cand/c0 green-not-pushed', 'candidate cand/c2 green-not-pushed'],
           'a tool with the host\'s processes: the candidates')
    expect([sorted(r) for r in ran], [['c0', 'c2']], 'a tool with the host\'s processes: what was built')
    # Another gate for one batch; the caps.
    cands = SCENARIOS['green'][0]
    _, _, _, more = batch(script, cands, stages='build,tests')
    expect((more['stages'], more['built'], more['asked']), (['build,tests'], False, []), 'BT_STAGES: the stages; no build left without "incremental 1"; nothing asked of the unit without "weight"')
    _, _, _, more = batch(script, cands, caps='nice 10\nincremental 1\nweight 300\n')
    expect((more['seen'], more['built']), (['nice 10 incremental 1 groups 0 wide 0'], True), 'caps "nice 10" and "incremental 1": what the train saw; its build kept')
    # "groups 1": regress in pg_regress's order.
    _, _, _, grouped = batch(script, cands, caps='groups 1\n')
    expect(grouped['seen'], ['nice 19 incremental 0 groups 1 wide 0'], 'caps "groups 1": the train is told')
    # "wide 1": the tests may use the measurement lanes' CPUs.
    _, _, _, wide = batch(script, cands, caps='wide 1\n')
    expect(wide['seen'], ['nice 19 incremental 0 groups 0 wide 6-17,24-35'], 'caps "wide 1": the train is given the lanes\' CPUs')
    expect(wide['widepool'], ['0'], 'caps "wide 1" alone: no pool of its own')
    # "widepool 7": the pool of a stage on those CPUs; "pool" is passed as it was.
    _, _, _, wide = batch(script, cands, caps='pool 5\nwide 1\nwidepool 7\n')
    expect((wide['seen'], wide['widepool']), (['nice 19 incremental 0 groups 0 wide 6-17,24-35'], ['7']), 'caps "widepool 7": the train is told')
    expect(more['asked'], ['--user set-property --runtime pg-engine-batch-train-run CPUWeight=300'], 'caps "weight 300": what is asked of the unit')


if __name__ == '__main__':
    args = sys.argv[1:]
    other = None
    if '--against' in args:
        i = args.index('--against')
        other = args[i + 1]
        del args[i:i + 2]
    check(args[0] if args else TOOLS / 'batch-train.sh', other)
    measured(args[0] if args else TOOLS / 'batch-train.sh')
    launcher(args[0] if args else TOOLS / 'batch-train.sh')
    regress_order()
    unpushed(args[0] if args else TOOLS / 'batch-train.sh')
    print('ok' + (f': the same candidates at fault and landed as {other}' if other else ''))

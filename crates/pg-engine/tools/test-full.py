#!/usr/bin/env python3
"""Exercise full-suite.sh: what it says of origin's head, and what it pushes.

    tools/test-full.py [<full-suite.sh>]

A scratch repository with an origin whose branch holds a green base and candidates landed on it
(with the landings' records, as batch-train.sh leaves them), a stand-in train (FS_TRAIN_SCRIPT)
and the real tools/push.sh with its removal guard. No build, no test. A candidate's commit adds
marks/<name> and four lines to each file it changes; the stand-in train fails its checked stage
on alpha::t1 while marks/bad is in the worktree, its crash stage while marks/badcrash is, and
checked once only while marks/flaky is.
- green: one pass, the head is the last green one;
- a flake: the failing test passes again on the same head: green, one ledger line;
- red, the failing test points at one candidate: its commits are reverted in one commit after
  the failing stages passed twice on exactly that tree, the revert is pushed through push.sh
  (which refuses it without the review full-suite.sh writes), the tree is the head's without
  that candidate, and the suite then runs on the new head: green;
- red, it points at nobody: halving, then the same; one candidate landed, suspect or not: the same;
- a fetch that fails (another fetch holds a lock) is tried again;
- a failing crash stage points at the candidate that changed the store;
- a revert that does not apply, a failing test the flake ledger knows, no green head recorded:
  nothing pushed, "needs a look", and the head is not judged again;
- "revert ask" in the caps file: the revert is a branch, the shared branch is as it was;
- FS_DRY=1: nothing pushed;
- origin moves while the suite runs: the revert is made again on the new head and pushed;
- one at a time: with the lock held by a live process it leaves word and goes;
- random queries: both generators and the sessions run once a head on its checked build, with new seeds; some that differ are in
  the result's first line and the report, and revert nothing; so do definitions made by the build before;
- measurements: the train is told to wait for them before crash and power stages
  (TRAIN_MEASURE_YIELD), a waiting one goes before the suite's next head (also while a batch
  train runs; not for longer than FS_YIELD_MAX), and none starts
  (tools/train-wait.sh --measure) while the suite runs a head.
About a minute.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time

TOOLS = Path(__file__).resolve().parent
BRANCH = 'docs/postgres-architecture-strategy'

TRAIN = r'''#!/bin/sh
# Stand-in for verification-train.sh: a status file from what the worktree holds.
WT=$(dirname "$CARGO_TARGET_DIR"); D=$TRAIN_DIR
mkdir -p "$D"; rm -f "$D"/*.fails; : >"$D/status"
echo "$(git -C "$WT" rev-parse HEAD) $(ls "$WT/marks" 2>/dev/null | tr '\n' ' ')| ${TRAIN_STAGES:-} | ${TRAIN_TESTS:-} | yield ${TRAIN_MEASURE_YIELD:-0} nice $(awk '{print $19}' /proc/self/stat) incremental ${TRAIN_INCREMENTAL:-0} $(date +%s.%N)" >>"$STUB_ROOT/passes"
# (What an incremental build leaves: gone after a head unless the suite keeps its build.)
mkdir -p "$CARGO_TARGET_DIR/verify/incremental/pg_engine-1/s-1"; head -c "${STUB_BUILD_BYTES:-10}" /dev/zero >"$CARGO_TARGET_DIR/verify/incremental/pg_engine-1/s-1/dep-graph.bin"
[ -e "$STUB_ROOT/move-origin" ] && { rm "$STUB_ROOT/move-origin"; sh "$STUB_ROOT/move.sh"; }
# (The suite's own script changed while it runs a head, as a tools checkout moving with origin changes it.)
[ -e "$STUB_ROOT/edit-suite" ] && { f=$(cat "$STUB_ROOT/edit-suite"); rm "$STUB_ROOT/edit-suite"; sed -i 's|^# --- detached.*|&\necho "the edited script runs"|' "$f"; }
[ -e "$STUB_ROOT/slow" ] && sleep 2
bad= badcrash=
[ -e "$WT/marks/bad" ] && bad=1
[ -e "$WT/marks/badcrash" ] && badcrash=1
if [ -e "$WT/marks/flaky" ] && [ ! -e "$STUB_ROOT/flaked" ]; then bad=1; : >"$STUB_ROOT/flaked"; fi
want() { case ",$TRAIN_STAGES," in *",$1,"*) return 0 ;; esac; return 1; }
[ -n "${STUB_ENGINE:-}" ] && { mkdir -p "$CARGO_TARGET_DIR/verify-checked"; cp /bin/true "$CARGO_TARGET_DIR/verify-checked/roll-engine"; }
echo "head $(git -C "$WT" rev-parse --short=9 HEAD) 00:00:00" >>"$D/status"
echo "build 0 1s 00:00:00" >>"$D/status"
if want checked; then
  if [ -n "$bad" ]; then
    echo "checked 101 1s alpha::t1  00:00:00" >>"$D/status"
    printf 'alpha::t1\tit broke\n' >"$D/checked.fails"
  else echo "checked 0 1s 00:00:00" >>"$D/status"; fi
fi
if want crash; then
  if [ -n "$badcrash" ]; then
    echo "crash 101 the store broke 00:00:00" >>"$D/status"
    printf 'crash_random\tthe store broke\n' >"$D/crash.fails"
  else echo "crash 0 00:00:00" >>"$D/status"; fi
fi
for s in iso dump; do want $s && echo "$(echo $s | sed 's/^iso$/isolation/') 0 ok 00:00:00" >>"$D/status"; done
echo "done 0 00:00:00" >>"$D/status"
'''

GIT = ['git', '-c', 'user.name=t', '-c', 'user.email=t@localhost', '-c', 'init.defaultBranch=main']


def sh(*args, cwd=None, env=None, ok=True):
    r = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    assert not ok or r.returncode == 0, f'{args}: {r.stdout}{r.stderr}'
    return r.stdout


class Scratch:
    """An origin with a green base and `cands` ({name: [paths]}, each landed as two commits)."""

    def __init__(self, script, cands, green=True, caps='', ledger=''):
        self.tmp = tempfile.TemporaryDirectory(prefix='full-check-')
        root = self.root = Path(self.tmp.name)
        sh(*GIT, 'init', '-q', '--bare', str(root / 'origin.git'))
        co = self.co = root / 'co'
        tools = co / 'crates/pg-engine/tools'
        shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic', '__pycache__'))
        shutil.copyfile(script, tools / 'full-suite.sh')
        (co / '.gitignore').write_text('/target\n')
        (co / 'crates/pg-icu').mkdir()
        (co / 'crates/pg-icu/build.rs').write_text('fn main() {}\n')
        for f in ('crates/pg-engine/tests/alpha.rs', 'crates/pg-engine/tests/beta.rs', 'crates/pg-engine/src/storage/sst.rs', 'docs/shared.md'):
            (co / f).parent.mkdir(parents=True, exist_ok=True)
            (co / f).write_text(''.join(f'// {f} {i}\n' for i in range(80)))
        sh(*GIT, 'init', '-q', cwd=co)
        sh(*GIT, 'remote', 'add', 'origin', str(root / 'origin.git'), cwd=co)
        sh(*GIT, 'add', '-A', cwd=co)
        sh(*GIT, 'commit', '-q', '-m', 'base', cwd=co)
        self.base = sh(*GIT, 'rev-parse', 'HEAD', cwd=co).strip()
        self.bt = root / 'bt'
        (self.bt / 'landed').mkdir(parents=True)
        (self.bt / 'full').mkdir()
        self.shas = {}
        for n, (name, paths) in enumerate(cands.items()):
            self.land(n, name, paths)
        self.push()
        if green:
            (self.bt / 'full/green').write_text(self.base + '\n')
        (self.bt / 'caps').write_text(caps)
        if ledger:
            (self.bt / 'flakes.tsv').write_text(ledger)
        (root / 'train.sh').write_text(TRAIN)
        (root / 'train.sh').chmod(0o755)
        (root / 'home/.cargo/bin').mkdir(parents=True)
        (root / 'home/.cargo/bin/cargo').write_text('#!/bin/sh\nexit 0\n')
        (root / 'home/.cargo/bin/cargo').chmod(0o755)
        (root / 'home/.local/bin').mkdir(parents=True)
        (root / 'home/.local/bin/systemctl').write_text('#!/bin/sh\necho "$*" >>"$STUB_ROOT/systemctl"\n[ "$2" = set-property ]\n')
        (root / 'home/.local/bin/systemctl').chmod(0o755)
        (root / 'home/.local/bin/systemd-run').write_text('#!/bin/sh\necho "$*" >>"$STUB_ROOT/systemd-run"\n')
        (root / 'home/.local/bin/systemd-run').chmod(0o755)
        cpus = ','.join(str(c) for c in sorted(os.sched_getaffinity(0)))
        self.env = dict(os.environ, HOME=str(root / 'home'), STUB_ROOT=str(root), BT_HOME=str(self.bt), FS_CPUS=cpus,
                        FS_TRAIN_SCRIPT=str(root / 'train.sh'), FS_PREFIX='stub', FS_MIN_FREE_MB='0', FS_YIELD_STEP='0.2',
                        HEAVY_LOCK=str(root / 'heavy-lock'), HEAVY_MIN_FREE_GB='0', GIT_CONFIG_GLOBAL='/dev/null',
                        PG_ENGINE_MEASURE_DIR=str(root / 'measure'), TRAIN_WAIT_FULL=str(self.bt / 'full/running'),
                        TRAIN_WAIT_BUSY='false', TRAIN_WAIT_SECONDS='0.2', TRAIN_WAIT_READINGS='1', FS_GATE_BUSY='false',
                        FS_KEEP_MIN_FREE_MB='0')
        for k in ('FS_DRY', 'FS_YIELD_MAX', 'HEAVY_NO_SLOT', 'HEAVY_NICE', 'CARGO_TARGET_DIR', 'QC_MAP', 'QC_DIR', 'PUSH_REMOVAL_REVIEW', 'PUSH_DRY'):
            self.env.pop(k, None)
        self.script = tools / 'full-suite.sh'

    def land(self, n, name, paths, record=True):
        """Two commits (its change, its mark) on the checkout's head, and the landing's record."""
        co, shas = self.co, []
        for part in (paths, [f'marks/{name}']):
            for p in part:
                f = co / p
                f.parent.mkdir(parents=True, exist_ok=True)
                lines = f.read_text().splitlines() if f.exists() else []
                # (Four lines of its own, 12 from the next candidate's: the guard counts them.)
                lines[n * 12:n * 12 + 1] = [f'// {name}: line {i} of its change' for i in range(4)]
                f.write_text('\n'.join(lines) + '\n')
            sh(*GIT, 'add', '-A', cwd=co)
            sh(*GIT, 'commit', '-q', '-m', f'{name}: {part[0]} (agent {300 + n})', cwd=co)
            shas.append(sh(*GIT, 'rev-parse', 'HEAD', cwd=co).strip())
        self.shas[name] = shas
        if record:
            (self.bt / 'landed' / shas[-1]).write_text(f'base {self.base}\ncand/{name} {" ".join(shas)}\n')

    def push(self):
        sh(*GIT, 'push', '-q', 'origin', f'HEAD:refs/heads/{BRANCH}', cwd=self.co)

    def run(self, **env):
        try:
            r = subprocess.run(['sh', str(self.script)], env=dict(self.env, **env), cwd=self.co, stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired as e:
            passes = (self.root / 'passes').read_text() if (self.root / 'passes').exists() else ''
            raise AssertionError(f'full-suite.sh did not end:\n{(e.stdout or b"").decode()[-1500:]}{(e.stderr or b"").decode()[-1500:]}\npasses:\n{passes}')
        self.out = r.stdout + r.stderr
        return r.returncode

    def origin(self, ref=BRANCH):
        return sh(*GIT, 'ls-remote', str(self.root / 'origin.git'), f'refs/heads/{ref}').split()[:1]

    def branches(self):
        return sorted(l.split('refs/heads/')[1] for l in sh(*GIT, 'ls-remote', '--heads', str(self.root / 'origin.git')).splitlines())

    def marks(self, sha):
        return sorted(l.split('/')[1] for l in sh(*GIT, 'ls-tree', '-r', '--name-only', sha, 'marks', cwd=self.root / 'origin.git').splitlines())

    def passes(self):
        f = self.root / 'passes'
        return [l.split('|') for l in f.read_text().splitlines()] if f.exists() else []

    def result(self):
        f = self.bt / 'full/result'
        return f.read_text().splitlines() if f.exists() else []

    def green(self):
        f = self.bt / 'full/green'
        return f.read_text().strip() if f.exists() else None

    def close(self):
        self.tmp.cleanup()


def expect(got, want, what):
    if got != want:
        raise AssertionError(f'{what}:\n  got  {got}\n  want {want}')


DOCS, ALPHA, BETA, STORE = 'docs/NAME.md', 'crates/pg-engine/tests/alpha.rs', 'crates/pg-engine/tests/beta.rs', 'crates/pg-engine/src/storage/sst.rs'
FULL = 'build,checked,crash,power,iso,dump'


def stages(s):
    return [p[1].strip() for p in s.passes()]


def check(script):
    tiers = dict(l.split('=') for l in (TOOLS / 'train-tiers.sh').read_text().splitlines() if l.startswith('TIER_'))
    expect(tiers['TIER_FULL'], FULL, 'the full tier')

    # Green; then nothing to do for the same head.
    s = Scratch(script, {'c1': [DOCS], 'c2': [ALPHA]})
    head = s.origin()
    expect((s.run(), stages(s), s.green(), s.result()[0].split()[2:]), (0, [FULL], head[0], ['green']), 'green: exit, passes, the green head, the result')
    expect([p[3].split()[:4] for p in s.passes()], [['yield', '1', 'nice', '19']], 'the train is told to wait for measurements, at nice 19')
    expect((s.run(), len(s.passes())), (0, 1), 'the same head again: no pass')
    assert not (s.root / 'systemctl').exists(), 'something was asked of the unit without a "fullweight" line'
    s.close()
    # Random queries: both generators on the head's checked build; none that differs says nothing, some
    # are in the result and the report, and the head stays green (nothing reverted, no second pass).
    for differ in (0, 3):
        s = Scratch(script, {'c1': [DOCS]})
        (s.root / 'joins.py').write_text(f'''import os, sys
open(os.environ['STUB_ROOT'] + '/joins', 'a').write(' '.join(sys.argv[1:]) + '\\n')
n = {differ} if '--shapes' not in sys.argv else 0
print(f'seed 1: 2500 queries, 9 with rows, 0 left out as slow, {{n}} different')
if n: print('-- query 7\\nSELECT the_query;')
sys.exit(n > 0)
''')
        (s.root / 'queries.py').write_text((s.root / 'joins.py').read_text().replace('the_query', 'another_query'))
        (s.root / 'sessions.py').write_text((s.root / 'joins.py').read_text().replace('the_query', 'a_session'))
        # (The build before, which made definitions: the last sync's in one, which stays, else the last green head's.)
        maker = s.bt / 'full/maker'
        maker.parent.mkdir(parents=True, exist_ok=True)
        maker.write_text('the build before')
        maker.chmod(0o755)
        (s.bt / 'full/maker.head').write_text('0123456789abcdef\n')
        if differ:
            (s.bt / 'full/maker.synced').touch()
        head = s.origin()
        code = s.run(STUB_ENGINE='1', FS_RANDOM_TOOL=str(s.root / 'joins.py'), FS_RANDOM_QUERIES_TOOL=str(s.root / 'queries.py'), FS_SERIALIZABLE_TOOL=str(s.root / 'queries.py'), FS_RANDOM_SESSIONS_TOOL=str(s.root / 'sessions.py'), FS_ACROSS_TOOL=str(s.root / 'queries.py'))
        ran = [l.split() for l in (s.root / 'joins').read_text().splitlines()]
        lo, hi = map(int, ran[0][1].split('-'))
        engine = str(s.bt / 'full/wt/target/verify-checked/roll-engine')
        expect((code, [r[0] for r in ran], hi - lo, ran[0][2:4], ran[1][1:6], ran[2][1:5], ran[3][1:], ran[4][1:5], ran[5][1:5], ran[6][1:3]),
               (0, [engine] * 7, 1, ['--n', '2500'], [str(lo), '--n', '2500', '--shapes', 'wide'], ['--seed', str(lo), '--seconds', '120'],
                ['--seed', str(lo), '--seconds', '60', '--areas', 'pulled,selfjoins', *ran[3][-2:]], ['--seed', str(lo), '--seconds', '90'], ['--seed', str(lo), '--seconds', '90'], ['--maker', str(maker)]), 'random queries: six runs and the definitions of the build before, their build, new seeds')
        kept = (maker.read_bytes() == b'the build before', (s.bt / 'full/maker.head').read_text().strip())
        expect(kept, (True, '0123456789abcdef') if differ else (False, head[0]), 'the build before: the green head is it next, unless a sync said which')
        first = f'full {head[0]} green' + (f'; random joins: {differ} differ (seeds {lo}-{hi}); random queries: {differ} differ (seeds {lo}); pulled-up queries: {differ} differ (seeds {lo}); random serializable: {differ} differ (seeds {lo}); random sessions: {differ} differ (seeds {lo}); definitions of the build before: {differ} differ (seeds 012345678)' if differ else '')
        expect((s.result()[0], s.green(), len(s.passes()), s.origin()), (first, head[0], 1, head), 'random queries: the result, the head green, one pass, nothing pushed')
        text = '\n'.join(s.result())
        expect(('SELECT the_query;' in text, 'SELECT another_query;' in text, 'SELECT a_session;' in text), (bool(differ),) * 3, 'random queries: the queries in the report')
        expect([l.split('\t')[2:] for l in (s.bt / 'random-joins.tsv').read_text().splitlines()],
               [[f'{lo}-{hi}', f'{differ} differ', 'random joins'], [str(lo), '0 differ', 'wide joins'], [str(lo), f'{differ} differ', 'random queries'], [str(lo), f'{differ} differ', 'pulled-up queries'], [str(lo), f'{differ} differ', 'random serializable'], [str(lo), f'{differ} differ', 'random sessions'], ['012345678', f'{differ} differ', 'definitions of the build before']], 'random queries: the ledger')
        s.close()
    # A fetch that fails twice (another fetch held a lock): the suite tries again and judges the head.
    s = Scratch(script, {'c1': [DOCS]})
    (s.root / 'home/.local/bin/git').write_text('#!/bin/sh\ncase " $* " in *" fetch "*) n=$(cat "$STUB_ROOT/fetch-fails" 2>/dev/null || echo 0)\n'
                                              '  [ "$n" -gt 0 ] && { echo $((n - 1)) >"$STUB_ROOT/fetch-fails"; echo "fatal: cannot lock ref" >&2; exit 128; } ;; esac\n'
                                              'exec /usr/bin/git "$@"\n')
    (s.root / 'home/.local/bin/git').chmod(0o755)
    (s.root / 'fetch-fails').write_text('2\n')
    head = s.origin()
    expect((s.run(FS_FETCH_WAIT='0.2'), s.green(), s.out.count('fetch failed (')), (0, head[0], 2), 'two failed fetches: exit, the green head, the tries logged')
    (s.root / 'fetch-fails').write_text('50\n')
    s2 = len(s.passes())
    expect((s.run(FS_FETCH_WAIT='0.1', FS_FETCH_TRIES='3'), len(s.passes())), (1, s2), 'a fetch that keeps failing: exit 1, no pass')
    s.close()
    # "fullincremental 1" in the caps file: the train builds incrementally, the build stays after
    # the head and a unit keeps it written to; without the line it goes, as before, and so it
    # does once it is over its size.
    built = lambda s: (s.bt / 'full/wt/target/verify/incremental/pg_engine-1/s-1/dep-graph.bin').exists()
    kept = lambda s: (s.root / 'systemd-run').read_text() if (s.root / 'systemd-run').exists() else ''
    s = Scratch(script, {'c1': [DOCS]})
    s.run()
    expect(('incremental 0' in s.passes()[0][3], built(s), kept(s)), (True, False, ''), 'without "fullincremental": no incremental build, nothing kept, no unit')
    s.close()
    s = Scratch(script, {'c1': [DOCS]}, caps='fullincremental 1\n')
    s.run()
    expect(('incremental 1' in s.passes()[0][3], built(s)), (True, True), 'caps "fullincremental 1": what the train saw; its build kept')
    assert '--unit=pg-engine-full-keepalive' in kept(s) and str(s.bt / 'full/wt/target') in kept(s), f'the keepalive unit: {kept(s)!r}'
    s.close()
    s = Scratch(script, {'c1': [DOCS]}, caps='fullincremental 1\n')
    s.run(STUB_BUILD_BYTES='3000000', FS_KEEP_MAX_MB='1')
    expect(built(s), False, 'a kept build over its size: gone')
    s.close()
    s = Scratch(script, {'c1': [DOCS]}, caps='fullincremental 1\n')
    s.run(FS_KEEP_MIN_FREE_MB='999999999')
    expect(built(s), False, 'a short disk at the head\'s end: the build gone')
    s.close()
    # The unit's loop (its script as full-suite.sh gives it to systemd-run): it writes to the
    # build while a head runs and for FS_KEEP_SECONDS after the last, then ends.
    s = Scratch(script, {'c1': [DOCS]}, caps='fullincremental 1\n')
    s.run(FS_KEEP_SECONDS='2')
    loop, args = kept(s).rsplit('sh -c ', 1)[1].rsplit('done ', 1)
    target, fdir, seconds = args.split()
    expect(seconds, '2', 'FS_KEEP_SECONDS reaches the unit')
    t0 = time.time()
    subprocess.run(['sh', '-c', loop.replace('sleep 110', 'sleep 0.2') + 'done', target, fdir, seconds], timeout=30, check=True)
    assert 0.5 < time.time() - t0 < 6 and (Path(target) / '.keepalive').exists(), f'the keepalive loop ran {time.time() - t0:.1f} s past the last head'
    s.close()
    # "fullweight N" in the caps file: the unit's CPU weight.
    s = Scratch(script, {'c1': [DOCS]}, caps='fullweight 40\n')
    s.run(FS_UNIT='pg-engine-full-suite-x')
    expect((s.root / 'systemctl').read_text().splitlines(), ['--user set-property --runtime pg-engine-full-suite-x CPUWeight=40'], 'caps "fullweight 40"')
    s.close()

    # A flake.
    s = Scratch(script, {'c1': [DOCS], 'flaky': [ALPHA]})
    head = s.origin()
    s.run()
    expect((stages(s), s.green(), s.origin()), ([FULL, 'build,checked'], head[0], head), 'a flake: passes, green, origin as it was')
    expect((len((s.bt / 'flakes.tsv').read_text().splitlines()), ' '.join(s.result()[0].split()[2:4])), (1, 'green (flakes:'), 'a flake: the ledger, the result')
    s.close()

    # Red, the failing test points at c2 (it changed tests/alpha.rs): reverted after two green runs.
    s = Scratch(script, {'c1': [BETA], 'bad': [ALPHA], 'c3': [DOCS], 'c4': [DOCS]})
    head = s.origin()[0]
    s.run()
    new = s.origin()[0]
    assert new != head, 'nothing was pushed:\n' + '\n'.join(s.result()) + s.out
    expect(sh(*GIT, 'rev-list', '--count', f'{head}..{new}', cwd=s.root / 'origin.git').strip(), '1', 'one revert commit on the head')
    expect(s.marks(new), ['c1', 'c3', 'c4'], 'the tree after the revert: every candidate but the one at fault')
    expect(sh(*GIT, 'diff', '--stat', s.base, new, '--', ALPHA, cwd=s.root / 'origin.git'), '', 'its change to tests/alpha.rs is gone')
    expect(stages(s), [FULL, 'build,checked', 'build,checked', 'build,checked', FULL], 'the passes: head twice, the revert twice, the new head')
    expect([p[2].strip() for p in s.passes()][1:4], ['alpha::t1'] * 3, 'only the failing test runs again')
    expect([p[0].split()[0] == new for p in s.passes()], [False, False, True, True, True], 'the two runs of the revert are on the commit that is pushed')
    expect(s.green(), new, 'the new head is the green one')
    first = (s.bt / 'full/reports' / f'{head}.txt').read_text().splitlines()
    assert first[0].startswith(f'full {head} red: reverted cand/bad (agents 301) as {new}'), first
    assert 'suspect cand/bad: the failing tests point at it' in first, first
    subject = sh(*GIT, 'log', '-1', '--format=%s%n%an', new, cwd=s.root / 'origin.git').splitlines()
    assert subject[0].startswith('pg-engine: revert cand/bad: the full suite failed with it on') and subject[1] == 'pg-engine-full-suite', subject
    # push.sh's guard does refuse that revert without the review.
    wt = s.bt / 'full/wt'
    sh(*GIT, 'checkout', '-q', '--detach', new, cwd=wt)
    sh(*GIT, 'push', '-q', '--force', str(s.root / 'origin.git'), f'{head}:refs/heads/{BRANCH}', cwd=wt)
    r = subprocess.run(['sh', 'crates/pg-engine/tools/push.sh'], cwd=wt, env=dict(s.env, PUSH_DRY='1'), capture_output=True, text=True)
    assert r.returncode != 0 and "takes back other commits' work" in r.stderr, f'the guard let the revert through without a review: {r.stdout}{r.stderr}'
    s.close()

    # One candidate landed since the green head, and the failing test points at it: reverted (the
    # first real red head was this case, and its revert was not tried).
    s = Scratch(script, {'bad': [ALPHA]})
    head = s.origin()[0]
    s.run()
    new = s.origin()[0]
    assert new != head, 'one candidate, the suspect: nothing was pushed:\n' + '\n'.join(s.result())
    expect((s.marks(new), stages(s)), ([], [FULL, 'build,checked', 'build,checked', 'build,checked', FULL]), 'one candidate, the suspect: the tree after, the passes')
    s.close()
    # One candidate, and the failing test points at nobody: the same.
    s = Scratch(script, {'bad': [DOCS]})
    s.run()
    expect((s.marks(s.origin()[0]), len(s.passes())), ([], 5), 'one candidate, no suspect: the tree after, the passes')
    s.close()

    # Red, it points at nobody: halving, then the revert.
    s = Scratch(script, {'c1': [DOCS], 'bad': [DOCS], 'c3': [BETA]})
    head = s.origin()[0]
    s.run()
    new = s.origin()[0]
    expect((s.marks(new), len(s.passes())), (['c1', 'c3'], 7), 'no suspect: the tree after, the passes (head twice, two prefixes, the revert twice, the new head)')
    expect([sorted(p[0].split()[1:]) for p in s.passes()][2:4], [['c1'], ['bad', 'c1']], 'the prefixes')
    s.close()

    # A failing crash stage points at the candidate that changed the store.
    s = Scratch(script, {'c1': [ALPHA], 'badcrash': [STORE], 'c3': [DOCS]})
    s.run()
    expect((s.marks(s.origin()[0]), stages(s)[:4]), (['c1', 'c3'], [FULL, 'build,crash', 'build,crash', 'build,crash']), 'a crash stage: the tree after, the passes')
    s.close()

    # A revert that does not apply (a later candidate changed its lines): nothing pushed.
    s = Scratch(script, {'c1': [DOCS], 'bad': ['docs/shared.md']})
    (s.co / 'docs/shared.md').write_text('rewritten\n')
    sh(*GIT, 'commit', '-q', '-am', 'later: docs/shared.md (agent 309)', cwd=s.co)
    s.push()
    head = s.origin()
    s.run()
    expect((s.origin(), s.green()), (head, s.base), 'a revert that does not apply: origin and the green head as they were')
    assert s.result()[0].startswith(f'full {head[0]} red: needs a look: the revert of cand/bad does not apply'), s.result()
    n = len(s.passes())
    expect((s.run(), len(s.passes())), (0, n), 'a head that needs a look is not judged again')
    s.close()

    # A failing test the flake ledger knows; no green head recorded.
    s = Scratch(script, {'c1': [DOCS], 'bad': [ALPHA]}, ledger='2026-12-18T06:07Z\tabc\ttests\talpha::t1\tit broke\n')
    head = s.origin()
    s.run()
    assert s.origin() == head and 'the flake ledger knows alpha::t1' in s.result()[0] and len(s.passes()) == 2, (s.result(), s.passes())
    s.close()
    s = Scratch(script, {'c1': [DOCS], 'bad': [ALPHA]}, green=False)
    head = s.origin()
    s.run()
    assert s.origin() == head and 'no green head recorded' in s.result()[0], s.result()
    s.close()

    # "revert ask": a branch, the shared one as it was. FS_DRY: nothing at all.
    s = Scratch(script, {'c1': [BETA], 'bad': [ALPHA]}, caps='revert ask\n')
    head = s.origin()
    s.run()
    expect((s.origin(), s.branches()), (head, [BRANCH, f'revert/cand-bad-{head[0][:9]}']), 'revert ask: the shared branch, the branches')
    expect(s.marks(s.origin(f'revert/cand-bad-{head[0][:9]}')[0]), ['c1'], 'revert ask: the branch\'s tree')
    assert 'red: needs a look: the revert of cand/bad (agents 301) is on branch' in s.result()[0], s.result()
    s.close()
    s = Scratch(script, {'c1': [BETA], 'bad': [ALPHA]})
    head = s.origin()
    s.run(FS_DRY='1')
    expect((s.origin(), s.branches()), (head, [BRANCH]), 'FS_DRY: nothing pushed')
    assert 'dry run: would revert cand/bad' in s.result()[0], s.result()
    s.close()

    # Origin moves while the suite runs: the revert is made again on the new head.
    s = Scratch(script, {'c1': [BETA], 'bad': [ALPHA]})
    (s.root / 'move.sh').write_text(f'cd {s.co} && mkdir -p marks && echo x >marks/later && git {" ".join(GIT[1:])} add -A && '
                                    f'git {" ".join(GIT[1:])} commit -q -m "later (agent 309)" && git push -q origin HEAD:refs/heads/{BRANCH}\n')
    (s.root / 'move-origin').touch()
    s.run()
    new = s.origin()[0]
    expect(s.marks(new), ['c1', 'later'], 'origin moved: the tree after (the later landing kept, the candidate at fault gone)')
    assert any('origin had moved' in l for r in (s.bt / 'full/reports').glob('*.txt') for l in r.read_text().splitlines()), 'no word of it in the report'
    expect(s.green(), new, 'origin moved: the suite ran on the new head too')
    s.close()

    # The script changes while the suite runs a head and origin moves: the next head is the
    # changed script's, in the same process and under the same lock, which is gone at the end.
    s = Scratch(script, {'c1': [DOCS]})
    (s.root / 'move.sh').write_text(f'cd {s.co} && mkdir -p marks && echo x >marks/later && git {" ".join(GIT[1:])} add -A && '
                                    f'git {" ".join(GIT[1:])} commit -q -m "later (agent 309)" && git push -q origin HEAD:refs/heads/{BRANCH}\n')
    (s.root / 'move-origin').touch()
    (s.root / 'edit-suite').write_text(str(s.script))
    expect(s.run(), 0, 'the suite whose script changed: exit')
    assert 'full-suite.sh has changed: the new one goes on' in s.out and 'the edited script runs' in s.out, s.out
    expect((len(s.passes()), s.green(), (s.bt / 'full/lock').exists()), (2, s.origin()[0], False), 'both heads judged, the second green; the lock gone')
    s.close()

    # One at a time.
    s = Scratch(script, {'c1': [DOCS]})
    (s.bt / 'full/lock').mkdir()
    (s.bt / 'full/lock/pid').write_text(str(os.getpid()))
    expect((s.run(), s.passes(), (s.bt / 'full/again').exists()), (0, [], True), 'the lock held: exit, no pass, word left')
    s.close()

    # A measurement waits while a batch train runs: the suite holds its head back all the same
    # (the train ends, the measurement starts; a suite that began beside a train's last seconds
    # kept two measurements out for an hour). Past the limit it starts.
    # (FS_GATE_BUSY: how a script that asked whether a train runs was told one does.)
    for env, why, waits in ((dict(FS_GATE_BUSY='true'), 'a batch train runs', True), (dict(FS_YIELD_MAX='1'), 'the limit of 1 s', False)):
        s = Scratch(script, {'c1': [DOCS]})
        (s.root / 'measure').mkdir()
        waiter = subprocess.Popen(['sleep', '3' if waits else '5'])
        (s.root / 'measure' / f'waiting.{waiter.pid}').write_text(f"{waiter.pid} {open(f'/proc/{waiter.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
        t0 = time.time()
        s.run(**env)
        began = float(s.passes()[0][3].split()[-1])
        waiter.kill(); waiter.wait()
        if waits:
            assert began - t0 >= 2.5, f'{why}: the suite began its head {began - t0:.1f} s in, while a measurement waited'
        else:
            assert began - t0 < 3.5, f'{why}: the suite still waited {began - t0:.1f} s for the measurement'
        s.close()

    # Measurements: a waiting one goes first; none starts while the suite runs a head.
    s = Scratch(script, {'c1': [DOCS]})
    (s.root / 'measure').mkdir()
    waiter = subprocess.Popen(['sleep', '2'])
    ident = f"{waiter.pid} {open(f'/proc/{waiter.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}"
    (s.root / 'measure' / f'waiting.{waiter.pid}').write_text(ident + '\n')
    t0 = time.time()
    (s.root / 'slow').touch()
    measured = {}

    def measure():
        # (Started while the suite runs its head: it must not return before the suite's pass ends.)
        deadline = time.time() + 60
        while not s.passes() and time.time() < deadline:
            time.sleep(0.05)
        subprocess.run(['sh', str(s.script.with_name('train-wait.sh')), '--measure'], env=s.env)
        measured['at'] = time.time()
    t = threading.Thread(target=measure, daemon=True)
    t.start()
    s.run()
    t.join(timeout=30)
    waiter.wait()
    began = float(s.passes()[0][3].split()[-1])
    assert began - t0 >= 1.8, f'the suite started {began - t0:.1f} s in, before the waiting measurement had gone'
    assert measured.get('at', 0) >= began + 1.9, f"a measurement started {measured.get('at', 0) - began:.1f} s into the suite's pass"
    # tools/lane.sh: its command starts only when the suite's head is done, and while the command
    # runs it is a marked measurement (the suite's crash and power stages would wait for it).
    # (Marks of its own: the check above left this process marked as measuring.)
    lane_env = dict(s.env, PG_ENGINE_MEASURE_DIR=str(s.root / 'measure-lane'), LANE_CPUS=s.env['FS_CPUS'].split(',')[0], LANE_WHO='test',
                    TRAIN_WAIT_YIELD=str(s.root / 'no-train-yields'))
    # (lane.sh itself samples the lane for 2 s before its command: the head lasts longer.)
    busy = subprocess.Popen(['sleep', '6'])
    (s.bt / 'full/running').write_text(f"{busy.pid} {open(f'/proc/{busy.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
    t0 = time.time()
    lane = subprocess.Popen(['sh', str(s.script.with_name('lane.sh')), 'a', '30', 'sh', '-c', f'date +%s.%N >{s.root}/lane-started; sleep 1.5'],
                            env=lane_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # (There, and written.)
    while not ((s.root / 'lane-started').exists() and (s.root / 'lane-started').read_text().strip()) and lane.poll() is None:
        time.sleep(0.05)
    busy.wait()
    started = float((s.root / 'lane-started').read_text())
    assert started - t0 >= 5.9, f'lane.sh ran its command {started - t0:.1f} s in, while the full suite ran a head'
    subprocess.run(['sh', str(s.script.with_name('train-wait.sh')), '--measuring'], env=lane_env, capture_output=True, text=True, timeout=30)
    expect(lane.wait(timeout=30), 0, 'lane.sh\'s exit')
    assert time.time() - started >= 1.4, 'train-wait.sh --measuring returned while lane.sh\'s command ran'
    # The lane first, then the quiet moment: a measurement queued behind its lane's holder is
    # not admitted yet, so a head of the suite that begins while it queues is waited for when
    # the lane comes free (admitted before it queued, it started in the middle of that head),
    # marked as waiting meanwhile, for the suite to let it go before its next head.
    q_env = dict(lane_env, PG_ENGINE_MEASURE_DIR=str(s.root / 'measure-queue'))
    lock = Path(s.env['HOME']) / '.cache/lane-a.lock'
    lock.parent.mkdir(parents=True, exist_ok=True)
    holder = subprocess.Popen(['flock', str(lock), 'sleep', '3'])
    time.sleep(0.5)
    t0 = time.time()
    lane = subprocess.Popen(['sh', str(s.script.with_name('lane.sh')), 'a', '30', 'sh', '-c', f'date +%s.%N >{s.root}/queued-started; sleep 0.5'],
                            env=q_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1.0)
    busy = subprocess.Popen(['sleep', '6'])
    (s.bt / 'full/running').write_text(f"{busy.pid} {open(f'/proc/{busy.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
    holder.wait()
    time.sleep(1.5)
    waiting = sorted(p.name.split('.')[0] for p in (s.root / 'measure-queue').iterdir()) if (s.root / 'measure-queue').exists() else []
    if busy.poll() is not None or waiting != ['waiting']:
        # (Its own processes go with it: lane.sh's command in its group, then lane.sh.)
        lane.terminate(); lane.wait(); busy.kill(); busy.wait()
        raise AssertionError(f'with the lane, under a head of the suite: marked {waiting}')
    busy.wait()
    try:
        expect(lane.wait(timeout=30), 0, 'the queued lane.sh\'s exit')
    except subprocess.TimeoutExpired:
        lane.kill(); lane.wait()
        raise AssertionError('the queued lane.sh did not end')
    started = float((s.root / 'queued-started').read_text())
    assert started - t0 >= 6.4, f'a measurement queued for its lane ran its command {started - t0:.1f} s in, under a head of the suite begun while it queued'
    # A wrapper that asks train-wait.sh --measure itself and then runs tools/lane.sh (which asks
    # again), with a head of the suite begun in between: the head's crash and power stages wait
    # for the wrapper's mark, so lane.sh's call must not wait for the head (each stood waiting
    # for the other, 2026-12-19). Its command starts while the head runs, and the suite's wait
    # ends when the wrapper does.
    wrap_env = dict(lane_env, PG_ENGINE_MEASURE_DIR=str(s.root / 'measure-wrap'))
    (s.bt / 'full/running').unlink()
    tools = s.script.parent
    wrapper = subprocess.Popen(['sh', '-c', f'sh {tools}/train-wait.sh --measure && touch {s.root}/wrap-admitted && '
                                f'while [ ! -e {s.root}/head-began ]; do sleep 0.05; done; '
                                f'sh {tools}/lane.sh a 30 sh -c "date +%s.%N >{s.root}/wrap-started; sleep 1"'],
                               env=wrap_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    while not (s.root / 'wrap-admitted').exists() and wrapper.poll() is None:
        time.sleep(0.05)
    head = subprocess.Popen(['sleep', '12'])
    (s.bt / 'full/running').write_text(f"{head.pid} {open(f'/proc/{head.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
    t0 = time.time()
    (s.root / 'head-began').touch()
    # (When the suite's wait ended, by its own clock: the wrapper's command has run its second
    # by then. Asking this process whether the wait still ran just after the wrapper's exit
    # lost to the wait's next reading now and then on a loaded machine.)
    suite = subprocess.Popen(['sh', '-c', f'sh {tools}/train-wait.sh --measuring; rc=$?; date +%s.%N >{s.root}/suite-ended; exit $rc'],
                             env=wrap_env, stdout=subprocess.DEVNULL)
    expect(wrapper.wait(timeout=30), 0, 'the wrapper\'s exit')
    ended = time.time()
    assert head.poll() is None, f'the wrapper\'s lane.sh waited for the suite\'s head ({ended - t0:.1f} s)'
    expect(suite.wait(timeout=10), 0, 'train-wait.sh --measuring')
    began, over = float((s.root / 'wrap-started').read_text()), float((s.root / 'suite-ended').read_text())
    assert over - began >= 0.95, f'the suite\'s wait ended {over - began:.2f} s into the wrapper\'s measurement of 1 s'
    # (Outside a marked measurement the head is waited for, as before.)
    other = subprocess.Popen(['sh', str(tools / 'train-wait.sh'), '--measure'], env=wrap_env, stdout=subprocess.DEVNULL)
    time.sleep(1.0)
    assert other.poll() is None and head.poll() is None, 'a measurement of its own started while the suite ran a head'
    head.kill(); head.wait()
    expect(other.wait(timeout=10), 0, 'train-wait.sh --measure after the head')
    # A batch train that waits for the measurements before it starts (batch-train.sh, its mark
    # in TRAIN_WAIT_YIELD): a call from inside a marked measurement doesn't wait for it (each
    # would wait for the other), nor does a measurement of its own (the train lets a waiting
    # one in first); once the train has begun (no mark), a measurement waits for it.
    yield_env = dict(lane_env, PG_ENGINE_MEASURE_DIR=str(s.root / 'measure-yield'), TRAIN_WAIT_BUSY='true', TRAIN_WAIT_YIELD=str(s.root / 'yielding'))
    (s.bt / 'full/running').unlink(missing_ok=True)
    train = subprocess.Popen(['sleep', '30'])
    (s.root / 'yielding').write_text(f"{train.pid} {open(f'/proc/{train.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
    (s.root / 'measure-yield').mkdir()
    inside = subprocess.Popen(['sh', '-c', f'echo "$$ $(sed "s/.*) //" /proc/$$/stat | cut -d" " -f20)" >{s.root}/measure-yield/running.$$; '
                               f'sh {tools}/train-wait.sh --measure; echo done >{s.root}/inside-done; sleep 0.2'], env=yield_env, stdout=subprocess.DEVNULL)
    expect(inside.wait(timeout=10), 0, 'train-wait.sh --measure inside a marked measurement, beside a train that waits for it')
    own = subprocess.Popen(['sh', str(tools / 'train-wait.sh'), '--measure'], env=yield_env, stdout=subprocess.DEVNULL)
    try:
        expect(own.wait(timeout=10), 0, 'train-wait.sh --measure of a measurement of its own, beside a train that has not begun and waits')
    except subprocess.TimeoutExpired:
        # (SIGKILL: train-wait.sh's trap on TERM tidies its mark and waits on.)
        own.kill(); own.wait(); train.kill(); train.wait()
        raise AssertionError('a measurement of its own waited for a batch train that has not begun and waits for the measurements')
    (s.root / 'yielding').unlink()
    own = subprocess.Popen(['sh', str(tools / 'train-wait.sh'), '--measure'], env=yield_env, stdout=subprocess.DEVNULL)
    time.sleep(1.0)
    assert own.poll() is None, 'a measurement of its own started beside a batch train that has begun'
    own.kill(); own.wait(); train.kill(); train.wait()
    # A head held long by a marked measurement: a line says so, with the process, and
    # full/held has it while the wait lasts.
    long_env = dict(lane_env, PG_ENGINE_MEASURE_DIR=str(s.root / 'measure-long'), TRAIN_WAIT_LONG='1')
    (s.root / 'measure-long').mkdir()
    meas = subprocess.Popen(['sleep', '3'])
    (s.root / 'measure-long' / f'running.{meas.pid}').write_text(f"{meas.pid} {open(f'/proc/{meas.pid}/stat').read().rsplit(') ', 1)[1].split()[19]}\n")
    suite = subprocess.Popen(['sh', str(tools / 'train-wait.sh'), '--measuring'], env=long_env, stdout=subprocess.PIPE, text=True)
    held = s.bt / 'full/held'
    deadline = time.time() + 10
    while not held.exists() and time.time() < deadline:
        time.sleep(0.05)
    assert meas.poll() is None and f'pid {meas.pid}' in held.read_text() and 'sleep 3' in held.read_text(), f'full/held while the suite waits: {held.read_text() if held.exists() else None!r}'
    out, _ = suite.communicate(timeout=20)
    meas.wait()
    assert 'the full suite has waited' in out and not held.exists(), f'the line, and full/held gone after the wait: {out!r}'
    s.close()


if __name__ == '__main__':
    check(sys.argv[1] if len(sys.argv) > 1 else TOOLS / 'full-suite.sh')
    print('ok')

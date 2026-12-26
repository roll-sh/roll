#!/usr/bin/env python3
"""Exercise verification-train.sh's stages with a stand-in cargo and stand-in test binaries.

    tools/test-train.py                      the script beside this file
    tools/test-train.py --against <script>   also: another version of the script (say origin's,
                                             `git show origin/<branch>:crates/pg-engine/tools/
                                             verification-train.sh`) runs the same binaries the
                                             same way and writes the same status lines and .fails

No compiler and no engine: a copy of the tools in a scratch checkout whose `cargo` "builds" each
target as a small program that records how it was run (its build, arguments and CRASH_*
environment), sleeps, and passes or fails as the scenario says. The stages without a container
run (build, clippy, tests, checked, crash, power). Checked, for a green train and for one with a
failure in every stage:
- the runs: every test binary once per build, crash_random's seeds 1-30 x 4 once plain, once as a
  power cut and once as a power cut with CRASH_ASYNC, the power_cut tests once;
- the status lines and each stage's .fails names;
- the crash stages run beside the tests, not after them;
- tests and checked run their binaries one after another, and with TRAIN_POOL=3 three at a time,
  the longest first, with the same runs, status lines and .fails;
- every cargo builds with heavy.sh's jobs, and with TRAIN_JOBS's when that is set; the crash
  stages get CRASH_JOBS from TRAIN_CRASH_JOBS, and none without it;
- regress, isolation and pg_dump_tap (stand-ins for tools/ref-suites.sh) side by side, one after
  another with TRAIN_REF_POOL=1, and pg_dump_tap after regress when the PostgreSQL sources both
  read are yet to be fetched; their status lines either way;
- TRAIN_SHARDS: a binary's tests in two processes, every test in exactly one, a failure reported
  as the binary's; named tests in one process; a binary that lists no tests fails;
- TRAIN_WIDE_CPUS: the test binaries on the train's CPUs and those, the builds and the crash
  stages on the train's alone; all on the train's alone while a measurement is marked running;
  TRAIN_WIDE_POOL: that many binaries at once in a stage on those CPUs, TRAIN_POOL otherwise;
- TRAIN_INCREMENTAL=1: the builds without CARGO_INCREMENTAL=0; TRAIN_MEASURE_YIELD=1: while a
  measurement is marked as running no crash or power stage starts, and the tests do;
- the builds: verify, verify-checked, clippy, and the power cut build in `--profile verify-power`,
  started before the verify build ends.
A minute or two.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

TOOLS = Path(__file__).resolve().parent
SEEDS = ','.join(str(i) for i in range(1, 31))
TESTS = {'crash_random': ['crash_random_child', 'random_crashes', 'power_cut_a', 'power_cut_b']}

CARGO = r'''#!/usr/bin/env python3
import json, os, sys, time
a = sys.argv[1:]
power = '--features' in a
def note(what):
    with open(os.path.join(os.environ['STUB_ROOT'], 'cargos'), 'a') as f:
        f.write(json.dumps({'what': what, 'args': a[:3], 'power': power, 'jobs': os.environ.get('CARGO_BUILD_JOBS'), 'incremental': os.environ.get('CARGO_INCREMENTAL'), 'cpus': sorted(os.sched_getaffinity(0)), 'at': time.monotonic()}) + '\n')
note('start')
if a[0] == 'clippy':
    sys.exit(0)
# (The verify build takes a while: until the power cut build, which is to start beside it, has
# begun, or 5 s. A fixed half second lost to a loaded machine now and then.)
cargos = os.path.join(os.environ['STUB_ROOT'], 'cargos')
deadline = time.monotonic() + 5
while not power and a[a.index('--profile') + 1] == 'verify' and time.monotonic() < deadline:
    if any(json.loads(l)['power'] for l in open(cargos)):
        break
    time.sleep(0.05)
# A run's build: its profile, verify-power as the verify it is, and the feature.
build = a[a.index('--profile') + 1].replace('verify-power', 'verify') + ('+powerloss' if power else '')
# (A target named twice is built once, as cargo does.)
names = list(dict.fromkeys('lib' if x == '--lib' else a[i + 1] for i, x in enumerate(a) if x in ('--lib', '--test')))
out = os.path.join(os.environ['STUB_ROOT'], 'built', build)
os.makedirs(out, exist_ok=True)
for n in names:
    exe = os.path.join(out, n)
    with open(exe, 'w') as f:
        f.write('#!/bin/sh\necho "%s %s" >>"$STUB_ROOT/spawned"\nexec python3 -I "$STUB_ROOT/testbin.py" %s %s "$@"\n' % (build, n, build, n))
    os.chmod(exe, 0o755)
    print(json.dumps({'reason': 'compiler-artifact', 'executable': exe, 'profile': {'test': True},
                      'target': {'kind': ['lib' if n == 'lib' else 'test'], 'name': n}}))
note('end')
'''

TESTBIN = r'''import json, os, sys, time
build, name, args = sys.argv[1], sys.argv[2], sys.argv[3:]
env = {k: v for k, v in sorted(os.environ.items()) if k.startswith('CRASH_')}
run = {'build': build, 'bin': name, 'args': args, 'env': env, 'threads': os.environ.get('RUST_TEST_THREADS'), 'cpus': sorted(os.sched_getaffinity(0))}
def trace(what):
    with open(os.environ['STUB_ROOT'] + '/trace', 'a') as f:
        f.write(json.dumps(dict(run, what=what, at=time.monotonic())) + '\n')
tests = json.loads(os.environ['STUB_TESTS']).get(name, ['t1', 't2'])
if args == ['--list']:
    # (As libtest lists them; not a run. "<build>/<binary>::--list" in STUB_FAIL: no list.)
    if '%s/%s::--list' % (build, name) in os.environ['STUB_FAIL'].split():
        sys.exit(1)
    print(''.join('%s: test\n' % t for t in tests) + '\n%d tests, 0 benchmarks' % len(tests))
    sys.exit(0)
trace('start')
if '--exact' in args:
    tests = [t for t in tests if t in args[args.index('--exact') + 1:]]
elif args:
    tests = [t for t in tests if args[0] in t]
# (The seeded crash runs outlast the tests lane: "done" is last only if the train waits for theirs.)
time.sleep(float(os.environ['STUB_SLEEP']) * (5 if 'CRASH_SEEDS' in env else 1))
key = '%s/%s%s' % (build, name, ''.join('/' + k for k in env if k in ('CRASH_SEEDS', 'CRASH_POWER', 'CRASH_ASYNC')))
bad = [t for t in tests if key + '::' + t in os.environ['STUB_FAIL'].split()]
print('\nrunning %d tests' % len(tests))
for t in tests:
    print('test %s ... %s' % (t, 'FAILED' if t in bad else 'ok'))
if bad:
    print('\nfailures:\n')
    for t in bad:
        print("---- %s stdout ----\n\nthread '%s' panicked at tests/%s.rs:1:2:\n%s broke\n" % (t, t, name, t))
    print('\nfailures:\n' + ''.join('    %s\n' % t for t in bad))
print('\ntest result: %s. %d passed; %d failed; 0 ignored' % ('FAILED' if bad else 'ok', len(tests) - len(bad), len(bad)))
trace('end')
sys.exit(101 if bad else 0)
'''

# A failure in every stage: one test of a binary (tests, and another in checked), each crash stage.
FAILING = ' '.join([
    'verify/alpha::t2', 'verify-checked/beta::t1', 'verify/crash_random/CRASH_SEEDS::random_crashes',
    'verify+powerloss/crash_random::power_cut_b',
    'verify+powerloss/crash_random/CRASH_POWER/CRASH_SEEDS::random_crashes',
    'verify+powerloss/crash_random/CRASH_ASYNC/CRASH_POWER/CRASH_SEEDS::random_crashes',
])


# Stand-ins for the reference suites: when each ran, a status detail, half a second.
REF_SUITES = r'''ref_suite() {
  echo "$1 start $(date +%s.%N)" >>"$STUB_ROOT/suites"
  sleep 0.5; [ "$1" != regress ] || sleep 1
  echo "$1 end $(date +%s.%N)" >>"$STUB_ROOT/suites"
  REF_OK=1 REF_SECS=1 REF_RC=0 REF_DETAIL="stand-in $1"
}
'''


def train(script, fail, pool=None, jobs=None, crash=None, refs=None, shards=None, named=None, cpus=None):
    """Run `script` in a scratch checkout: its status lines (times out), .fails and runs."""
    with tempfile.TemporaryDirectory(prefix='train-check-') as d:
        root = Path(d)
        tools = root / 'co/crates/pg-engine/tools'
        shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic'))
        shutil.copyfile(script, tools / 'verification-train.sh')
        tests = root / 'co/crates/pg-engine/tests'
        tests.mkdir()
        for n in ('alpha', 'beta', 'crash_random', 'golden'):
            (tests / f'{n}.rs').write_text('#[cfg(feature = "powerloss")]\n')
        git = ['git', '-C', str(root / 'co'), '-c', 'user.name=t', '-c', 'user.email=t@localhost']
        subprocess.run(git + ['init', '-q'], check=True)
        subprocess.run(git + ['add', '-A'], check=True)
        subprocess.run(git + ['commit', '-q', '-m', 'scratch'], check=True)
        cargo = root / 'home/.cargo/bin/cargo'
        cargo.parent.mkdir(parents=True)
        cargo.write_text(CARGO)
        cargo.chmod(0o755)
        # (No container is asked for: `docker` is there and has none.)
        (root / 'bin').mkdir()
        (root / 'bin/docker').write_text('#!/bin/sh\n[ "$1" = info ]\n')
        (root / 'bin/docker').chmod(0o755)
        (root / 'testbin.py').write_text(TESTBIN)
        # refs: 'at-once' (the sources regress and pg_dump_tap read are there), 'serial'
        # (TRAIN_REF_POOL=1), 'no-sources'.
        if refs:
            (tools / 'ref-suites.sh').write_text(REF_SUITES)
            (tools / 'ref-containers.sh').write_text('#!/bin/sh\n[ "$1" = up ]\n')
            if refs != 'no-sources':
                (root / 'train/pgr/src-repo').mkdir(parents=True)
        env = dict(os.environ, HOME=str(root / 'home'), PATH=f"{root / 'bin'}:{os.environ['PATH']}",
                   STUB_ROOT=str(root), STUB_FAIL=fail, STUB_SLEEP='0.8', STUB_TESTS=json.dumps(TESTS),
                   TRAIN_DIR=str(root / 'train'), TRAIN_PREFIX='stub', TRAIN_NO_CHECKOUT='1',
                   TRAIN_STAGES='build,clippy,tests,checked,crash,power')
        if pool:
            env['TRAIN_POOL'] = pool
        env['CARGO_BUILD_JOBS'] = '2'
        if jobs:
            env['TRAIN_JOBS'] = jobs
        if crash:
            env['TRAIN_CRASH_JOBS'] = crash
        else:
            env.pop('TRAIN_CRASH_JOBS', None)
        env.pop('TRAIN_REF_POOL', None)
        if refs:
            # (Nothing else to outlast them: "done" is last only if the train waits for the suites.)
            env['TRAIN_STAGES'] = 'build,regress,iso,dump'
            if refs == 'serial':
                env['TRAIN_REF_POOL'] = '1'
        for k in ('TRAIN_TESTS', 'TRAIN_SHARDS', 'TRAIN_WIDE_CPUS', 'TRAIN_WIDE_POOL', 'TRAIN_THREADS', *(() if pool else ('TRAIN_POOL',)), *(() if jobs else ('TRAIN_JOBS',)), 'TRAIN_ENGINE_BIN', 'TRAIN_PGO_PROFDATA', 'TRAIN_PORTS', 'TRAIN_ISO_REF',
                  'TRAIN_PLAN', 'RUST_TEST_THREADS', 'CARGO_TARGET_DIR'):
            env.pop(k, None)
        if shards is not None:
            env['TRAIN_SHARDS'] = shards
        if named:
            env['TRAIN_TESTS'] = named
        # (cpus: (the train's own, TRAIN_WIDE_CPUS[, TRAIN_WIDE_POOL]), as lists for taskset.)
        if cpus:
            env['TRAIN_WIDE_CPUS'] = cpus[1]
            if len(cpus) > 2:
                env['TRAIN_WIDE_POOL'] = cpus[2]
        r = subprocess.run([*(['taskset', '-c', cpus[0]] if cpus else []), 'sh', str(tools / 'verification-train.sh')], env=env,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        td = root / 'train'
        assert (td / 'status').exists(), r.stdout + r.stderr
        status = []
        for l in (td / 'status').read_text().splitlines():
            l = re.sub(r' \d\d:\d\d:\d\d$', '', l).rstrip()
            status.append(re.sub(r' \d+s\b', ' Ns', l) if l.split()[0] in ('build', 'tests', 'checked') else l)
        fails = {f.name: sorted(l.split('\t')[0] for l in f.read_text().splitlines()) for f in sorted(td.glob('*.fails'))}
        trace = [json.loads(l) for l in (root / 'trace').read_text().splitlines()] if (root / 'trace').exists() else []
        cargos = [json.loads(l) for l in (root / 'cargos').read_text().splitlines()]
        spawned = (root / 'spawned').read_text().splitlines() if (root / 'spawned').exists() else []
        if refs:
            status = [l for l in status if not l.startswith('no ')]
            return status, fails, trace, {(l.split()[0], l.split()[1]): float(l.split()[2]) for l in (root / 'suites').read_text().splitlines()}
        return status, fails, trace, (cargos, spawned)


def runs(trace):
    return sorted(json.dumps({k: t[k] for k in ('build', 'bin', 'args', 'env', 'threads')}, sort_keys=True)
                  for t in trace if t['what'] == 'start')


def expect(got, want, what):
    if got != want:
        raise AssertionError(f'{what}:\n  got  {got}\n  want {want}')


def at_once(trace, build):
    """The most binaries of a crate-tests lane running at one moment."""
    events = sorted((t['at'], 1 if t['what'] == 'start' else -1) for t in trace if t['build'] == build and not t['env'] and not t['args'])
    most = now = 0
    for _, d in events:
        now += d
        most = max(most, now)
    return most


def check(script):
    for fail, pool, jobs, crash in (('', None, None, None), (FAILING, None, None, None), ('', '3', '7', '4'), (FAILING, '3', None, None)):
        status, fails, trace, (cargos, spawned) = train(script, fail, pool, jobs, crash)
        began = {c['args'][0] + ' ' + c['args'][2] + (' powerloss' if c['power'] else ''): c['at'] for c in cargos if c['what'] == 'start'}
        expect(sorted(began), ['clippy pg-engine', 'test verify', 'test verify-checked', 'test verify-power powerloss'], 'the builds')
        expect({c['jobs'] for c in cargos}, {jobs or '2'}, f'cargo jobs (TRAIN_JOBS={jobs})')
        verify_done = [c['at'] for c in cargos if c['what'] == 'end' and c['args'][2] == 'verify'][0]
        assert began['test verify-power powerloss'] < verify_done, 'the power cut build started after the verify build'
        # (TRAIN_CRASH_JOBS: CRASH_JOBS for every run of the crash lanes, the seeds as before.)
        cj = {'CRASH_JOBS': crash} if crash else {}
        seeds = dict(cj, CRASH_ROUNDS='4', CRASH_SEEDS=SEEDS)
        want_runs = [dict(build=b, bin=n, args=[], env={}, threads='6')
                     for b in ('verify', 'verify-checked') for n in ('lib', 'alpha', 'beta', 'crash_random', 'golden')]
        want_runs += [
            dict(build='verify', bin='crash_random', args=[], env=seeds, threads=None),
            dict(build='verify+powerloss', bin='crash_random', args=['power_cut'], env={}, threads=None),
            dict(build='verify+powerloss', bin='crash_random', args=['--exact', 'random_crashes'],
                 env=dict(seeds, CRASH_POWER='1'), threads=None),
            dict(build='verify+powerloss', bin='crash_random', args=['--exact', 'random_crashes'],
                 env=dict(seeds, CRASH_POWER='1', CRASH_ASYNC='1'), threads=None),
        ]
        expect(runs(trace), sorted(json.dumps(r, sort_keys=True) for r in want_runs), 'the runs')
        lines = {l.split()[0]: l.split(' ', 1)[1] for l in status}
        expect(status[0].split()[0], 'head', 'the first status line')
        expect(status[-1], 'done 0', 'the last status line')
        if not fail:
            want = {'build': '0 Ns', 'clippy': '0 0w', 'tests': '0 Ns', 'checked': '0 Ns', 'crash': '0',
                    'power-cut': '0 2 passed', 'crash-power': '0', 'crash-power-async': '0', 'done': '0'}
            expect(fails, {}, '.fails of a green train')
        else:
            want = {'build': '0 Ns', 'clippy': '0 0w', 'tests': '101 Ns alpha::t2', 'checked': '101 Ns beta::t1',
                    'crash': '101 random_crashes broke', 'power-cut': '101 1 passed; crash_random@power::power_cut_b',
                    'crash-power': '101 random_crashes broke', 'crash-power-async': '101 random_crashes broke', 'done': '0'}
            expect(fails, {'checked.fails': ['beta::t1'], 'crash-power-async.fails': ['crash-power-async'],
                           'crash-power.fails': ['crash-power'], 'crash.fails': ['crash_random'],
                           'power-cut.fails': ['crash_random@power::power_cut_b'], 'tests.fails': ['alpha::t2']}, '.fails')
        del lines['head']
        expect(lines, want, 'status lines' + (' with failures' if fail else ''))
        # The crash lanes beside the tests: each one's seeds start before the tests lane's last binary.
        starts = [t for t in trace if t['what'] == 'start']
        last_test = max(t['at'] for t in starts if t['build'] == 'verify' and not t['env'])
        for t in starts:
            if 'CRASH_SEEDS' in t['env'] or t['args'] == ['power_cut']:
                assert t['at'] < last_test, f"a crash lane started after the tests: {t['build']} {t['args']} {t['env']}"
        # power-cut in a lane of its own: it does not wait for the crash stage's seeds.
        crash_end = [t['at'] for t in trace if t['what'] == 'end' and t['build'] == 'verify' and 'CRASH_SEEDS' in t['env']][0]
        assert [t['at'] for t in starts if t['args'] == ['power_cut']][0] < crash_end, 'power-cut waited for crash'
        # One binary of a lane at a time; a pool: that many, golden (the longest) in its first.
        for build in ('verify', 'verify-checked'):
            # (A loaded machine may never have all of a pool's binaries inside their sleeps at once.)
            most = at_once(trace, build)
            assert most == 1 if not pool else 2 <= most <= int(pool), f'{build}: {most} binaries at once (TRAIN_POOL={pool})'
            # (The order the binaries were started in, not when each got to run.)
            order = [l.split()[1] for l in spawned if l.split()[0] == build]
            expect(order.index('golden') < order.index('beta'), bool(pool), f'{build}: golden started before beta (TRAIN_POOL={pool})')


def check_knobs(script):
    """TRAIN_INCREMENTAL, and TRAIN_MEASURE_YIELD with a measurement marked as running."""
    for inc in (None, '1'):
        os.environ.pop('TRAIN_INCREMENTAL', None)
        if inc:
            os.environ['TRAIN_INCREMENTAL'] = inc
        try:
            _, _, _, (cargos, _) = train(script, '')
        finally:
            os.environ.pop('TRAIN_INCREMENTAL', None)
        builds = {c['incremental'] for c in cargos if c['what'] == 'start' and c['args'][0] == 'test'}
        expect(builds, {None} if inc else {'0'}, f"cargo's CARGO_INCREMENTAL in the builds (TRAIN_INCREMENTAL={inc})")
    # A marked measurement: no crash or power stage starts until it has ended; the tests do.
    with tempfile.TemporaryDirectory(prefix='train-measure-') as d:
        holder = subprocess.Popen(['sleep', '3'])
        stat = open(f'/proc/{holder.pid}/stat').read().rsplit(') ', 1)[1].split()
        Path(d, f'running.{holder.pid}').write_text(f'{holder.pid} {stat[19]}\n')
        os.environ.update(TRAIN_MEASURE_YIELD='1', PG_ENGINE_MEASURE_DIR=d, TRAIN_WAIT_SECONDS='0.2')
        t0 = time.monotonic()
        try:
            status, _, trace, _ = train(script, '')
        finally:
            for k in ('TRAIN_MEASURE_YIELD', 'PG_ENGINE_MEASURE_DIR', 'TRAIN_WAIT_SECONDS'):
                os.environ.pop(k, None)
            holder.wait()
        starts = [t for t in trace if t['what'] == 'start']
        crash = min(t['at'] for t in starts if t['bin'] == 'crash_random' and (t['env'] or t['args']))
        tests = min(t['at'] for t in starts if not t['env'] and not t['args'])
        assert crash - t0 >= 2.9, f'a crash or power stage started {crash - t0:.1f} s in, while a measurement ran'
        assert tests < crash, 'the tests waited for the measurement too'
        expect(status[-1], 'done 0', 'the last status line with a measurement')


def check_shards(script):
    """TRAIN_SHARDS: a binary run as several processes, each with its share of the tests; every
    test runs exactly once, a failing one is reported as the binary's, and named tests
    (TRAIN_TESTS, a second pass's) run in one process as before."""
    tests = ['t%d' % i for i in range(1, 8)]
    saved = dict(TESTS)
    TESTS['alpha'] = tests
    try:
        for fail in ('', 'verify/alpha::t5'):
            status, fails, trace, _ = train(script, fail, pool='3', shards='alpha:2 nosuch:3')
            for build in ('verify', 'verify-checked'):
                shards = [t['args'] for t in trace if t['what'] == 'start' and t['bin'] == 'alpha' and t['build'] == build]
                expect(len(shards), 2, f"{build}: alpha's processes")
                assert all(a[0] == '--exact' for a in shards), shards
                ran = sorted(x for a in shards for x in a[1:])
                expect(ran, tests, f'{build}: every test of alpha in exactly one shard')
                assert all(len(a) > 2 for a in shards), f'{build}: a shard with one test or none: {shards}'
                others = [t['args'] for t in trace if t['what'] == 'start' and t['bin'] == 'beta' and t['build'] == build]
                expect(others, [[]], f'{build}: beta, not named in TRAIN_SHARDS, in one process')
            line = [l for l in status if l.startswith('tests ')][0]
            expect(line, 'tests 101 Ns alpha::t5' if fail else 'tests 0 Ns', 'the tests stage with a shard failing' if fail else 'the tests stage in shards')
            expect(fails.get('tests.fails', []), ['alpha::t5'] if fail else [], 'tests.fails')
        # Named tests: one process, those tests.
        _, _, trace, _ = train(script, '', pool='3', shards='alpha:2', named='alpha::t2 alpha::t6 beta')
        shards = [t['args'] for t in trace if t['what'] == 'start' and t['bin'] == 'alpha' and t['build'] == 'verify']
        expect(shards, [['--exact', 't2', 't6']], "TRAIN_TESTS naming two of alpha's tests: one process")
        # A binary that cannot list its tests fails; no shard of it passes with nothing run.
        status, _, trace, _ = train(script, 'verify/alpha::--list', pool='3', shards='alpha:2')
        expect([l for l in status if l.startswith('tests ')][0], 'tests 101 Ns alpha:list alpha:list', 'the tests stage when alpha lists nothing')
        expect([t for t in trace if t['what'] == 'start' and t['bin'] == 'alpha' and t['build'] == 'verify'], [], "alpha's runs without a list")
        # No shards: as before.
        _, _, trace, _ = train(script, '', pool='3', shards='')
        expect([t['args'] for t in trace if t['what'] == 'start' and t['bin'] == 'alpha' and t['build'] == 'verify'], [[]], 'TRAIN_SHARDS empty: alpha in one process')
    finally:
        TESTS.clear()
        TESTS.update(saved)


def check_wide(script):
    """TRAIN_WIDE_CPUS: the test binaries of tests and checked on the train's CPUs and those,
    the builds and the crash stages on the train's alone; with a measurement marked as running
    as a stage starts, its test binaries on the train's alone too."""
    have = sorted(os.sched_getaffinity(0))
    if len(have) < 4:
        return
    own, more = have[:2], have[2:4]
    lists = (','.join(map(str, own)), ','.join(map(str, more)))
    for measuring in (False, True):
        with tempfile.TemporaryDirectory(prefix='train-wide-') as d:
            holder = subprocess.Popen(['sleep', '60'])
            try:
                if measuring:
                    stat = open(f'/proc/{holder.pid}/stat').read().rsplit(') ', 1)[1].split()
                    Path(d, f'running.{holder.pid}').write_text(f'{holder.pid} {stat[19]}\n')
                os.environ['PG_ENGINE_MEASURE_DIR'] = d
                status, _, trace, (cargos, _) = train(script, '', pool='3', cpus=lists)
            finally:
                os.environ.pop('PG_ENGINE_MEASURE_DIR', None)
                holder.kill()
                holder.wait()
        expect(status[-1], 'done 0', 'the last status line with TRAIN_WIDE_CPUS')
        starts = [t for t in trace if t['what'] == 'start']
        staged = lambda t: t['bin'] == 'crash_random' and (t['env'] or t['args'])
        tests = {tuple(t['cpus']) for t in starts if not staged(t)}
        want = tuple(own) if measuring else tuple(own + more)
        expect(tests, {want}, f"the test binaries' CPUs (a measurement runs: {measuring})")
        crash = {tuple(t['cpus']) for t in starts if staged(t)}
        expect(crash, {tuple(own)}, "the crash and power stages' CPUs with TRAIN_WIDE_CPUS")
        expect({tuple(c['cpus']) for c in cargos}, {tuple(own)}, "the builds' CPUs with TRAIN_WIDE_CPUS")
    # Without it: where the train runs.
    _, _, trace, _ = train(script, '', pool='3', cpus=(lists[0], ''))
    expect({tuple(t['cpus']) for t in trace if t['what'] == 'start'}, {tuple(own)}, 'CPUs without TRAIN_WIDE_CPUS')
    # TRAIN_WIDE_POOL: the pool of a stage on those CPUs, and of no other.
    for measuring, wide in ((False, True), (True, True), (False, False)):
        with tempfile.TemporaryDirectory(prefix='train-wide-') as d:
            holder = subprocess.Popen(['sleep', '60'])
            try:
                if measuring:
                    stat = open(f'/proc/{holder.pid}/stat').read().rsplit(') ', 1)[1].split()
                    Path(d, f'running.{holder.pid}').write_text(f'{holder.pid} {stat[19]}\n')
                os.environ['PG_ENGINE_MEASURE_DIR'] = d
                status, _, trace, _ = train(script, '', pool='2', cpus=(lists[0], lists[1] if wide else '', '5'))
            finally:
                os.environ.pop('PG_ENGINE_MEASURE_DIR', None)
                holder.kill()
                holder.wait()
        expect(status[-1], 'done 0', 'the last status line with TRAIN_WIDE_POOL')
        for build in ('verify', 'verify-checked'):
            most = at_once(trace, build)
            if wide and not measuring:
                assert 3 <= most <= 5, f'{build}: {most} binaries at once on the wide CPUs (TRAIN_POOL=2, TRAIN_WIDE_POOL=5)'
            else:
                assert most <= 2, f'{build}: {most} binaries at once (TRAIN_POOL=2; a measurement runs: {measuring}; TRAIN_WIDE_CPUS: {wide})'


def check_refs(script):
    for refs in ('at-once', 'serial', 'no-sources'):
        status, fails, _, at = train(script, '', refs=refs)
        expect(sorted(l for l in status if l.split()[0] in ('regress', 'isolation', 'dump')),
               ['dump 0 stand-in dump', 'isolation 0 stand-in iso', 'regress 0 stand-in regress'], f'the reference suites\' status lines ({refs})')
        expect((status[-1], len(at)), ('done 0', 6), f'the last status line, the suites run ({refs})')
        beside = lambda a, b: at[a, 'start'] < at[b, 'end'] and at[b, 'start'] < at[a, 'end']
        expect((beside('iso', 'regress'), beside('dump', 'regress'), at['dump', 'start'] > at['regress', 'end']),
               {'at-once': (True, True, False), 'serial': (False, False, True), 'no-sources': (True, False, True)}[refs],
               f'isolation beside regress, pg_dump_tap beside regress, pg_dump_tap after regress ({refs})')


def same(script, other):
    for fail in ('', FAILING):
        a, b = train(script, fail), train(other, fail)
        expect(sorted(a[0][1:]), sorted(b[0][1:]), f'status lines against {other}')
        expect(a[1], b[1], f'.fails against {other}')
        expect(runs(a[2]), runs(b[2]), f'the runs against {other}')
    a, b = train(script, '', refs='at-once'), train(other, '', refs='at-once')
    expect(sorted(a[0][1:]), sorted(b[0][1:]), f'status lines with the reference suites against {other}')


if __name__ == '__main__':
    args = sys.argv[1:]
    other = None
    if '--against' in args:
        i = args.index('--against')
        other = args[i + 1]
        del args[i:i + 2]
    script = args[0] if args else TOOLS / 'verification-train.sh'
    check(script)
    check_refs(script)
    check_knobs(script)
    check_shards(script)
    check_wide(script)
    if other:
        same(script, other)
    print('ok' + (f': same runs, status lines and .fails as {other}' if other else ''))

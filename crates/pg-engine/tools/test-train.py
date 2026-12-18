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
- every cargo builds with heavy.sh's jobs, and with TRAIN_JOBS's when that is set;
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

TOOLS = Path(__file__).resolve().parent
SEEDS = ','.join(str(i) for i in range(1, 31))
TESTS = {'crash_random': ['crash_random_child', 'random_crashes', 'power_cut_a', 'power_cut_b']}

CARGO = r'''#!/usr/bin/env python3
import json, os, sys, time
a = sys.argv[1:]
power = '--features' in a
def note(what):
    with open(os.path.join(os.environ['STUB_ROOT'], 'cargos'), 'a') as f:
        f.write(json.dumps({'what': what, 'args': a[:3], 'power': power, 'jobs': os.environ.get('CARGO_BUILD_JOBS'), 'at': time.monotonic()}) + '\n')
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
        f.write('#!/bin/sh\nexec python3 -I "$STUB_ROOT/testbin.py" %s %s "$@"\n' % (build, n))
    os.chmod(exe, 0o755)
    print(json.dumps({'reason': 'compiler-artifact', 'executable': exe, 'profile': {'test': True},
                      'target': {'kind': ['lib' if n == 'lib' else 'test'], 'name': n}}))
note('end')
'''

TESTBIN = r'''import json, os, sys, time
build, name, args = sys.argv[1], sys.argv[2], sys.argv[3:]
env = {k: v for k, v in sorted(os.environ.items()) if k.startswith('CRASH_')}
run = {'build': build, 'bin': name, 'args': args, 'env': env, 'threads': os.environ.get('RUST_TEST_THREADS')}
def trace(what):
    with open(os.environ['STUB_ROOT'] + '/trace', 'a') as f:
        f.write(json.dumps(dict(run, what=what, at=time.monotonic())) + '\n')
trace('start')
tests = json.loads(os.environ['STUB_TESTS']).get(name, ['t1', 't2'])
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


def train(script, fail, pool=None, jobs=None):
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
        env = dict(os.environ, HOME=str(root / 'home'), PATH=f"{root / 'bin'}:{os.environ['PATH']}",
                   STUB_ROOT=str(root), STUB_FAIL=fail, STUB_SLEEP='0.8', STUB_TESTS=json.dumps(TESTS),
                   TRAIN_DIR=str(root / 'train'), TRAIN_PREFIX='stub', TRAIN_NO_CHECKOUT='1',
                   TRAIN_STAGES='build,clippy,tests,checked,crash,power')
        if pool:
            env['TRAIN_POOL'] = pool
        env['CARGO_BUILD_JOBS'] = '2'
        if jobs:
            env['TRAIN_JOBS'] = jobs
        for k in ('TRAIN_TESTS', 'TRAIN_THREADS', *(() if pool else ('TRAIN_POOL',)), *(() if jobs else ('TRAIN_JOBS',)), 'TRAIN_ENGINE_BIN', 'TRAIN_PGO_PROFDATA', 'TRAIN_PORTS', 'TRAIN_ISO_REF',
                  'TRAIN_PLAN', 'RUST_TEST_THREADS', 'CARGO_TARGET_DIR'):
            env.pop(k, None)
        r = subprocess.run(['sh', str(tools / 'verification-train.sh')], env=env, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=120)
        td = root / 'train'
        assert (td / 'status').exists(), r.stdout + r.stderr
        status = []
        for l in (td / 'status').read_text().splitlines():
            l = re.sub(r' \d\d:\d\d:\d\d$', '', l).rstrip()
            status.append(re.sub(r' \d+s\b', ' Ns', l) if l.split()[0] in ('build', 'tests', 'checked') else l)
        fails = {f.name: sorted(l.split('\t')[0] for l in f.read_text().splitlines()) for f in sorted(td.glob('*.fails'))}
        trace = [json.loads(l) for l in (root / 'trace').read_text().splitlines()]
        cargos = [json.loads(l) for l in (root / 'cargos').read_text().splitlines()]
        return status, fails, trace, cargos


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
    for fail, pool, jobs in (('', None, None), (FAILING, None, None), ('', '3', '7'), (FAILING, '3', None)):
        status, fails, trace, cargos = train(script, fail, pool, jobs)
        began = {c['args'][0] + ' ' + c['args'][2] + (' powerloss' if c['power'] else ''): c['at'] for c in cargos if c['what'] == 'start'}
        expect(sorted(began), ['clippy pg-engine', 'test verify', 'test verify-checked', 'test verify-power powerloss'], 'the builds')
        expect({c['jobs'] for c in cargos}, {jobs or '2'}, f'cargo jobs (TRAIN_JOBS={jobs})')
        verify_done = [c['at'] for c in cargos if c['what'] == 'end' and c['args'][2] == 'verify'][0]
        assert began['test verify-power powerloss'] < verify_done, 'the power cut build started after the verify build'
        seeds = {'CRASH_ROUNDS': '4', 'CRASH_SEEDS': SEEDS}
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
            first = {t['bin']: t['at'] for t in starts if t['build'] == build and not t['env'] and not t['args']}
            expect(first['golden'] < first['beta'], bool(pool), f'{build}: golden before beta (TRAIN_POOL={pool})')


def same(script, other):
    for fail in ('', FAILING):
        a, b = train(script, fail), train(other, fail)
        expect(sorted(a[0][1:]), sorted(b[0][1:]), f'status lines against {other}')
        expect(a[1], b[1], f'.fails against {other}')
        expect(runs(a[2]), runs(b[2]), f'the runs against {other}')


if __name__ == '__main__':
    args = sys.argv[1:]
    other = None
    if '--against' in args:
        i = args.index('--against')
        other = args[i + 1]
        del args[i:i + 2]
    script = args[0] if args else TOOLS / 'verification-train.sh'
    check(script)
    if other:
        same(script, other)
    print('ok' + (f': same runs, status lines and .fails as {other}' if other else ''))

#!/usr/bin/env python3
"""Exercise quick-check.sh's build and test steps with a stand-in cargo, stand-in test binaries
and stand-in reference suites (no compiler, no engine, no container).

    tools/test-quick-check.py                      the script beside this file
    tools/test-quick-check.py --against <script>   also: another version prints the same lines

A scratch checkout with a changed source file that has unit tests, so quick-check picks golden,
wire, wire_waits and the lib. Checked:
- one cargo builds the three reference harnesses, the tests and the lib's tests together;
- the reference suites start while that cargo is still building (their harnesses are linked
  first here), and each test binary runs once;
- the lines printed: diff, ports, build, tests, regress, iso, dump, all;
- a build that fails prints "qc build FAIL", exits 1 and starts no reference suite;
- while a batch train runs (a stand-in for the units tools/train-wait.sh looks at) the build goes
  on and ends, and no test binary and no reference suite starts until the train has gone; the
  build line's seconds are the build's, not the build's and the wait's.
Half a minute.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

TOOLS = Path(__file__).resolve().parent

# The harnesses come out first, the rest a moment later (STUB_BUILD_FAILS: an error, nothing built).
CARGO = r'''#!/usr/bin/env python3
import json, os, sys, time
a = sys.argv[1:]
root = os.environ['STUB_ROOT']
def note(what):
    with open(os.path.join(root, 'cargos'), 'a') as f:
        f.write(json.dumps({'what': what, 'args': a, 'at': time.time()}) + '\n')
note('start')
if os.environ.get('STUB_BUILD_FAILS'):
    sys.stderr.write('error: stand-in build failure\n')
    note('end')
    sys.exit(101)
names = list(dict.fromkeys('lib' if x == '--lib' else a[i + 1] for i, x in enumerate(a) if x in ('--lib', '--test')))
names.sort(key=lambda n: not n.startswith('pg_'))
out = os.path.join(root, 'built')
os.makedirs(out, exist_ok=True)
slow = any(not n.startswith('pg_') for n in names)
for n in names:
    if slow and not n.startswith('pg_'):
        time.sleep(5)
        slow = False
    exe = os.path.join(out, n)
    with open(exe, 'w') as f:
        f.write('#!/bin/sh\necho "%s $(date +%%s.%%N)" >>"$STUB_ROOT/ran"\necho "test result: ok. 2 passed; 0 failed"\n' % n)
    os.chmod(exe, 0o755)
    print(json.dumps({'reason': 'compiler-artifact', 'executable': exe, 'profile': {'test': True},
                      'target': {'kind': ['lib' if n == 'lib' else 'test'], 'name': n}}), flush=True)
note('end')
'''

REF_SUITES = r'''ref_suite() {
  echo "$1 $(date +%s.%N)" >>"$STUB_ROOT/suites"
  REF_OK=1 REF_SECS=1 REF_RC=0 REF_DETAIL="stand-in $1"
}
'''


def quick_check(script, build_fails=False, train=False):
    """Run `script` in a scratch checkout: its lines (times out), exit status, cargos, suites, runs
    (with `train`: and when the stand-in train ended, 6 seconds after the build; it is there from
    the start, or with train='late' from the moment the first reference suite began; and the
    seconds of the build line)."""
    with tempfile.TemporaryDirectory(prefix='qc-check-') as d:
        root = Path(d)
        tools = root / 'co/crates/pg-engine/tools'
        shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic'))
        shutil.copyfile(script, tools / 'quick-check.sh')
        (tools / 'ref-suites.sh').write_text(REF_SUITES)
        (tools / 'ref-containers.sh').write_text('#!/bin/sh\n[ "$1" = up ]\n')
        for n in ('golden', 'wire', 'wire_waits', 'pg_regress', 'pg_isolation', 'pg_dump', 'other'):
            (root / 'co/crates/pg-engine/tests').mkdir(exist_ok=True)
            (root / f'co/crates/pg-engine/tests/{n}.rs').write_text('')
        src = root / 'co/crates/pg-engine/src/unit.rs'
        src.parent.mkdir()
        src.write_text('#[test]\nfn t() {}\n')
        git = ['git', '-C', str(root / 'co'), '-c', 'user.name=t', '-c', 'user.email=t@localhost']
        subprocess.run(git + ['init', '-q'], check=True)
        subprocess.run(git + ['add', '-A'], check=True)
        subprocess.run(git + ['commit', '-q', '-m', 'scratch'], check=True)
        src.write_text('#[test]\nfn t() {}\n// changed\n')
        cargo = root / 'home/.cargo/bin/cargo'
        cargo.parent.mkdir(parents=True)
        cargo.write_text(CARGO)
        cargo.chmod(0o755)
        env = dict(os.environ, HOME=str(root / 'home'), STUB_ROOT=str(root), QC_PREFIX='stub', QC_DIR=str(root / 'qc'),
                   QC_BASE='HEAD', QC_SKIP='clippy')
        for k in ('QC_PORTS', 'QC_TESTS', 'QC_ALL', 'QC_DRY', 'QC_PGO', 'QC_CHECKED', 'QC_PROFILE', 'QC_REF_CHAIN', 'CARGO_TARGET_DIR'):
            env.pop(k, None)
        if build_fails:
            env['STUB_BUILD_FAILS'] = '1'
        running, gone = root / 'train-running', []
        env.update(TRAIN_WAIT_BUSY=f'test -e {running}', TRAIN_WAIT_SECONDS='0.2')
        env.pop('QC_TRAIN_WAIT', None)
        if train:
            if train != 'late':
                running.touch()

            def end_train():
                while train == 'late' and not (root / 'suites').exists():
                    time.sleep(0.02)
                running.touch()
                built = lambda: (root / 'cargos').exists() and '"end"' in (root / 'cargos').read_text()
                while not built():
                    time.sleep(0.05)
                time.sleep(6 if train != 'late' else 1)
                gone.append(time.time())
                running.unlink()
            threading.Thread(target=end_train, daemon=True).start()
        r = subprocess.run(['sh', str(tools / 'quick-check.sh')], env=env, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=120)
        plain = lambda l: re.sub(r'\b[0-9a-f]{9}\b', 'HEAD', re.sub(r'\b\d{4,5}\b', 'PORT', l.replace(str(root), '')))
        lines = [re.sub(r' \d+s\b', ' Ns', plain(l)) for l in r.stdout.splitlines()]
        read = lambda n: (root / n).read_text().splitlines() if (root / n).exists() else []
        began = [float(l.split()[1]) for l in read('ran') + read('suites')]
        gone += [int(m.group(1)) for l in r.stdout.splitlines() for m in [re.match(r'qc build ok (\d+)s ', l)] if m]
        return lines, r.returncode, [json.loads(l) for l in read('cargos')], read('suites'), sorted(l.split()[0] for l in read('ran')), (gone, began)


def expect(got, want, what):
    if got != want:
        raise AssertionError(f'{what}:\n  got  {got}\n  want {want}')


def check(script):
    lines, rc, cargos, suites, ran, _ = quick_check(script)
    expect(rc, 0, 'exit status\n' + '\n'.join(lines))
    expect([' '.join(l.split()[:3]) for l in lines],
           ['qc diff ok', 'qc ports ok', 'qc build ok', 'qc tests ok', 'qc regress ok', 'qc iso ok', 'qc dump ok', 'qc all ok'], 'the lines')
    expect(lines[2], 'qc build ok Ns profile verify, 7 test binaries', 'the build line')
    expect(lines[3], 'qc tests ok Ns 8 passed in 4 binaries', 'the tests line')
    expect(ran, ['golden', 'lib', 'wire', 'wire_waits'], 'the test binaries run')
    builds = [c for c in cargos if c['what'] == 'start']
    expect(len(builds), 1, 'cargo builds')
    targets = sorted(a for a in builds[0]['args'] if not a.startswith('-') and a not in ('test', 'verify', 'pg-engine'))
    expect(targets, ['golden', 'pg_dump', 'pg_isolation', 'pg_regress', 'wire', 'wire_waits'], "the build's --test targets")
    assert '--lib' in builds[0]['args'], 'the lib tests are not in the build'
    built = [c['at'] for c in cargos if c['what'] == 'end'][0]
    expect([s.split()[0] for s in suites], ['regress', 'iso', 'dump'], 'the reference suites')
    assert float(suites[0].split()[1]) < built, 'the reference suites waited for the whole build'

    lines, rc, cargos, suites, ran, _ = quick_check(script, build_fails=True)
    expect((rc, suites, ran), (1, [], []), 'a failed build: exit status, suites, runs')
    assert lines[-1].startswith('qc build FAIL Ns error: stand-in build failure'), lines

    lines, rc, cargos, suites, ran, (gone, began) = quick_check(script, train=True)
    expect((rc, ran, len(suites)), (0, ['golden', 'lib', 'wire', 'wire_waits'], 3), 'with a train: exit status, runs, suites')
    assert gone and min(began) > gone[0], f'a test or a suite ran while the train did ({min(began) - gone[0]:.2f} s)'
    took = [c['at'] for c in cargos if c['what'] == 'end'][0] - [c['at'] for c in cargos if c['what'] == 'start'][0]
    assert gone[1] <= took + 3, f"the build line says {gone[1]} s for a build of {took:.1f} s: the wait for the train is in it"

    # A train that starts once the first suite runs: the tests and the next suites wait for it.
    lines, rc, cargos, suites, ran, (gone, began) = quick_check(script, train='late')
    expect((rc, ran, len(suites)), (0, ['golden', 'lib', 'wire', 'wire_waits'], 3), 'with a late train: exit status, runs, suites')
    assert gone and sorted(began)[1] > gone[0], f'a test or a later suite ran while the train did ({sorted(began)[1] - gone[0]:.2f} s)'


if __name__ == '__main__':
    args = sys.argv[1:]
    other = None
    if '--against' in args:
        i = args.index('--against')
        other = args[i + 1]
        del args[i:i + 2]
    script = args[0] if args else TOOLS / 'quick-check.sh'
    check(script)
    if other:
        for fails in (False, True):
            a, b = quick_check(script, fails), quick_check(other, fails)
            expect((a[0], a[1], a[4]), (b[0], b[1], b[4]), f'lines, exit status and runs against {other}')
    print('ok' + (f': same lines, exit status and runs as {other}' if other else ''))

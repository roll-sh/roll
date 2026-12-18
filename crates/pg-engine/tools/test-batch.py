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
- it points at nobody, or at two: the halving, as before.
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
echo "$(ls "$WT/marks" 2>/dev/null | tr '\n' ' ')| ${TRAIN_STAGES:-} | ${TRAIN_TESTS:-}" >>"$STUB_ROOT/passes"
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


def batch(script, cands):
    """Run `script` on candidates {name: [paths its commit adds]}: (result lines, the passes'
    marks, the flake ledger)."""
    with tempfile.TemporaryDirectory(prefix='batch-check-') as d:
        root = Path(d)
        git = ['git', '-c', 'user.name=t', '-c', 'user.email=t@localhost', '-c', 'init.defaultBranch=main']
        sh(*git, 'init', '-q', '--bare', str(root / 'origin.git'))
        co = root / 'co'
        tools = co / 'crates/pg-engine/tools'
        shutil.copytree(TOOLS, tools, ignore=shutil.ignore_patterns('bench', 'compat', 'refimage', 'powercut', 'fdwtraffic', '__pycache__'))
        shutil.copyfile(script, tools / 'batch-train.sh')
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
                   BT_DRY='1', BT_KEEP_TARGET='1', BT_CPUS=cpus, BT_TRAIN_SCRIPT=str(root / 'train.sh'), BT_PREFIX='stub',
                   HEAVY_LOCK=str(root / 'heavy-lock'), HEAVY_MIN_FREE_GB='0', GIT_CONFIG_GLOBAL='/dev/null',
                   GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@localhost', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@localhost')
        for k in ('BT_PORTS', 'BT_FLAKE_LIMIT', 'BT_KEEP_DEPS', 'HEAVY_NO_SLOT', 'CARGO_TARGET_DIR', 'QC_MAP', 'QC_DIR'):
            env.pop(k, None)
        (root / 'home').mkdir()
        r = subprocess.run(['sh', str(tools / 'batch-train.sh')] + [f'cand/{n}' for n in cands], env=env, cwd=co,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        assert (run / 'result').exists(), f'no result: {r.stdout}{r.stderr}\n{(run / "log").read_text() if (run / "log").exists() else ""}'
        result = [l.replace(base, 'BASE') for l in (run / 'result').read_text().splitlines()]
        passes = [l.split('|')[0].split() for l in (root / 'passes').read_text().splitlines()]
        ledger = (root / 'bt/flakes.tsv').read_text().splitlines() if (root / 'bt/flakes.tsv').exists() else []
        return result, passes, ledger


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
        result, ran, ledger = batch(script, cands)
        expect(verdicts(result), (said, True), f'{name}: the candidates, and a push\n' + '\n'.join(result))
        expect(ran, passes, f'{name}: the passes')
        expect(len(ledger), 1 if name == 'flake' else 0, f'{name}: flakes in the ledger')
        expect([l.split()[1] for l in result if l.startswith('suspect ')],
               {'suspect': ['cand/c2:'], 'wrong suspect': ['cand/c1:']}.get(name, []), f'{name}: the suspect lines')
        if other:
            expect(verdicts(batch(other, cands)[0]), verdicts(result), f'{name}: the candidates against {other}')


if __name__ == '__main__':
    args = sys.argv[1:]
    other = None
    if '--against' in args:
        i = args.index('--against')
        other = args[i + 1]
        del args[i:i + 2]
    check(args[0] if args else TOOLS / 'batch-train.sh', other)
    print('ok' + (f': the same candidates at fault and landed as {other}' if other else ''))

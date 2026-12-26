#!/usr/bin/env python3
"""Keeps the engine's directories on main and on docs/postgres-architecture-strategy in step, both ways.

  crates/pg-engine/tools/sync-main.py status   what would be done; changes nothing
  crates/pg-engine/tools/sync-main.py back     main's own commits to the engine, as a candidate for the train
  crates/pg-engine/tools/sync-main.py forward  the branch's engine as one commit on a new branch from main

Run by hand after a landing whose full suite is green; "back" comes first: "forward" refuses while a commit
on main that touches the engine isn't on the branch. A commit brought back carries "Main-Commit: <sha>" in
its text, which is how the next run knows it landed; one whose change the branch has anyway counts as
landed, too. crates/pg-engine/.main-sync on main names the commit of the branch main's engine is from.
main-differs.txt lists where the two may differ; the branch's copy of it counts.

Each command works in a worktree of its own (printed), makes new branches only and pushes one only with
--push: no force, no pull request, nothing on the engine branch itself. A conflict stops it with the
worktree left as it is, to be solved there by hand.

  --from <commit>   the branch's commit main's engine is from, while .main-sync isn't on main yet
  --head <commit>   the branch's commit to bring (default: its head on origin)
  --push            push the branch that was made

"forward" runs main's rules that read every crate's sources over the engine's, since main's CI leaves them
out for a change of the engine alone: roll-tls's (no TLS provider made in place), roll-crypto's (MD5 and SHA-1;
pg-engine itself is exempt there) and scripts/docker-rm-volumes.mjs. The patterns are read from main's tests.

Exit status: 0 done or nothing to do; 2 a conflict; 3 "back" has to come (or land) first; 4 main's own
crates would get another dependency or feature; 5 one of main's rules is broken; 1 anything else.
"""
import argparse, concurrent.futures, json, os, re, subprocess, sys, tempfile

ENGINE = "docs/postgres-architecture-strategy"
DIRS = ["crates/pg-engine", "crates/pg-snowball", "crates/pg-icu", "vendor/crossbeam-skiplist"]
STATE = "crates/pg-engine/.main-sync"
LIST = "crates/pg-engine/tools/main-differs.txt"
MEMBERS = {"pg-engine", "pg-snowball", "pg-icu"}


class Stop(Exception):
    def __init__(s, rc, msg):
        super().__init__(msg)
        s.rc = rc


def git(*a, cwd=None, ok=False, data=None):
    r = subprocess.run(["git", *a], cwd=cwd, capture_output=True, input=data)
    if r.returncode and not ok:
        raise Stop(1, f"git {' '.join(a[:4])}: {r.stderr.decode(errors='replace').strip()[-600:]}")
    return r.stdout if ok != "rc" else r


def text(*a, **k):
    return git(*a, **k).decode(errors="replace").strip()


def blob(rev, path):
    r = git("show", f"{rev}:{path}", ok="rc")
    return r.stdout if r.returncode == 0 else None


def lists(head):
    never, differs = [], []
    for line in (blob(head, LIST) or b"").decode().splitlines():
        if line.strip() and not line.startswith("#"):
            kind, path = line.split(None, 1)
            {"never": never, "differs": differs}[kind].append(path.strip())
    return never, differs


def worktree(branch, at):
    if git("rev-parse", "-q", "--verify", f"refs/heads/{branch}", ok="rc").returncode == 0 or text("ls-remote", "origin", f"refs/heads/{branch}"):
        raise Stop(1, f"the branch {branch} is there already: a run before this one made it")
    d = tempfile.mkdtemp(prefix="sync-main-")
    git("worktree", "add", "-q", "-b", branch, d, at)
    return d


class Sync:
    def __init__(s, a):
        git("fetch", "-q", "origin", "main", ENGINE)
        s.main, s.head = text("rev-parse", "origin/main"), text("rev-parse", (a.head or f"origin/{ENGINE}") + "^{commit}")
        state = blob(s.main, STATE)
        if state:
            s.base = state.decode().split()[0]
            s.since = text("log", "-1", "--format=%H", s.main, "--", STATE)
        elif a.from_:
            s.base = text("rev-parse", a.from_ + "^{commit}")
            s.since = text("log", "--diff-filter=A", "--format=%H", s.main, "--", "crates/pg-engine/Cargo.toml").split("\n")[-1]
            if not s.since:
                raise Stop(1, "main has no engine yet")
        else:
            raise Stop(1, f"main has no {STATE} yet: say with --from which commit of the branch its engine is from")
        if git("merge-base", "--is-ancestor", s.base, s.head, ok="rc").returncode:
            raise Stop(1, f"{s.base[:10]} (what main has) isn't in the history of {s.head[:10]}")
        s.never, s.differs = lists(s.head)
        # (What main's commits changed in its own versions stays there: those of either side's list.)
        s.own = sorted({STATE, LIST, *s.never, *s.differs, *(p for l in lists(s.main) for p in l)})
        own = text("log", "--reverse", "--format=%H", f"{s.since}..{s.main}", "--", *DIRS, f":!{STATE}").split()
        # main's commit -> the branch's that brought it.
        s.brought = {m: c for c, body in re.findall(r"^(\S{40})\0(.*?)\0\0", text("log", "--format=%H%x00%B%x00%x00", f"{s.base}..{s.head}"), re.M | re.S) for m in re.findall(r"^Main-Commit: ([0-9a-f]{40})$", body, re.M)}
        s.mains = own
        s.missing = s.not_there([c for c in own if c not in s.brought], s.head)
        s.push = a.push

    def bring(s, c, d):
        """main's commit `c` applied in the worktree `d`: git's result, None when it touches only what main has of its own."""
        patch = git("diff", "--binary", "--full-index", f"{c}^", c, "--", *DIRS, *[f":!{p}" for p in s.own])
        return git("apply", "--3way", "--index", cwd=d, data=patch, ok="rc") if patch else None

    def not_there(s, commits, at):
        """Those of main's commits whose change the commit `at` doesn't have (it may have come there on its own)."""
        if not commits:
            return []
        d, out = tempfile.mkdtemp(prefix="sync-main-look-"), []
        git("worktree", "add", "-q", "--detach", d, at)
        try:
            for c in commits:
                r = s.bring(c, d)
                if r and (r.returncode or git("diff", "--cached", "--quiet", cwd=d, ok="rc").returncode):
                    out.append(c)
                git("reset", "-q", "--hard", cwd=d)
        finally:
            git("worktree", "remove", "--force", d)
        return out

    def taken(s, new):
        """What became of each of main's commits in the commit `new`, a line each: none is overwritten without a word."""
        lost, out = set(s.not_there(s.mains, new)), []
        for c in s.mains:
            kept = [p for p in s.own if p not in (STATE, LIST, *s.never) and text("diff", "--name-only", f"{c}^", c, "--", p)]
            how = f"taken over by {s.brought[c][:10]}" if c in s.brought else "the branch has the same change" if s.bring_text(c) else "in main's own version only"
            how += f"; main's own version stays in {', '.join(kept)}" * bool(kept)
            how += "; CHANGED on the branch since, look at it" * (c in lost)
            out.append(f"- {text('log', '-1', '--format=%h %s', c)}: {how}")
        return out

    def bring_text(s, c):
        return text("diff", "--name-only", f"{c}^", c, "--", *DIRS, *[f":!{p}" for p in s.own])

    def status(s):
        print(f"main {s.main[:10]} has the engine of {s.base[:10]}; the branch is at {s.head[:10]}")
        for c in s.missing:
            print("  only on main:", text("log", "-1", "--format=%h %s", c))
        n = text("rev-list", "--count", f"{s.base}..{s.head}", "--", *DIRS)
        print(f"  {n} commits of the branch aren't on main")

    def publish(s, d, branch):
        if s.push:
            git("push", "-q", "origin", f"refs/heads/{branch}:refs/heads/{branch}", cwd=d)
        print(f"{'pushed' if s.push else 'made (not pushed)'}: {branch} {text('rev-parse', 'HEAD', cwd=d)[:10]} in {d}")

    def back(s):
        if not s.missing:
            return print("nothing on main that the branch doesn't have")
        branch = f"cand/main-{s.missing[-1][:10]}"
        d = worktree(branch, s.head)
        for c in s.missing:
            own = [p for p in s.own if p != STATE and text("diff", "--name-only", f"{c}^", c, "--", p)]
            if own:
                print(f"{c[:10]} also changes main's own version of {', '.join(own)}: not brought back, look whether the branch needs it")
            r = s.bring(c, d)
            if r and r.returncode:
                raise Stop(2, f"{text('log', '-1', '--format=%h %s', c)}: conflicts with the branch in\n  "
                    + "\n  ".join(text("diff", "--name-only", "--diff-filter=U", cwd=d).split() or [r.stderr.decode()[-600:]])
                    + f"\nSolve them in {d}, commit with the line \"Main-Commit: {c}\" in the text, and go on by hand with the later ones: {' '.join(x[:10] for x in s.missing)}")
            if git("diff", "--cached", "--quiet", cwd=d, ok="rc").returncode == 0:
                continue  # (An earlier one of these made the same change.)
            msg = text("log", "-1", "--format=%B", c) + f"\n\nMain-Commit: {c}\n"
            git("commit", "-q", "-F", "-", cwd=d, data=msg.encode())
        s.publish(d, branch)
        print('hand it to the train; "forward" goes on when it has landed')

    def forward(s):
        if s.missing:
            raise Stop(3, "on main, not on the branch (run \"back\", and let it land):\n  " + "\n  ".join(text("log", "-1", "--format=%h %s", c) for c in s.missing))
        if not text("diff", "--name-only", s.base, s.head, "--", *DIRS, *[f":!{p}" for p in s.never]):
            return print("main has the branch's engine")
        branch = f"pg-engine-main-{s.head[:10]}"
        d = worktree(branch, s.main)
        merged = {p: s.merge(p) for p in s.differs}
        git("rm", "-r", "-q", "-f", "--ignore-unmatch", *DIRS, cwd=d)
        git("checkout", s.head, "--", *DIRS, cwd=d)
        if s.never:
            git("rm", "-r", "-q", "-f", "--ignore-unmatch", *s.never, cwd=d)
        conflicts = []
        for p, (body, clean) in merged.items():
            if body is None:
                git("rm", "-q", "-f", "--ignore-unmatch", p, cwd=d)
            else:
                os.makedirs(os.path.dirname(f"{d}/{p}"), exist_ok=True)
                with open(f"{d}/{p}", "wb") as f:
                    f.write(body)
                if body == blob(s.head, p):
                    print(f"{p} is the same on both now: take it out of {LIST}")
            if not clean:
                conflicts.append(p)
        with open(f"{d}/{STATE}", "w") as f:
            f.write(f"{s.head}\nThe commit of {ENGINE} this directory is from (tools/sync-main.py).\n")
        s.manifest(d)
        if conflicts:
            raise Stop(2, "main's own version and the branch's changes conflict in\n  " + "\n  ".join(conflicts) + f"\nSolve them in {d}")
        s.rules(d)
        s.lock(d)
        git("add", "-A", cwd=d)
        subjects = text("log", "--reverse", "--format=- %s", f"{s.base}..{s.head}", "--", *DIRS).split("\n")
        more = [f"- and {len(subjects) - 80} more"] if len(subjects) > 80 else []
        def commit(mains, *how):
            msg = [f"pg-engine: what landed on its branch up to {s.head[:10]}", "", *subjects[:80], *more, *(["", "Of main's own changes to the engine since the last time:", *mains] if mains else []), "", f"Engine-Commit: {s.head}"]
            git("commit", "-q", *how, "-F", "-", cwd=d, data="\n".join(msg).encode())

        commit([])
        mains = s.taken(text("rev-parse", "HEAD", cwd=d))
        commit(mains, "--amend")
        print("main's own commits to the engine since the last time:", *(mains or ["none"]), sep="\n  ")
        s.publish(d, branch)

    def merge(s, p):
        """main's own version of `p` with what the branch changed in it since the last sync: (its text or None, whether that was clean)."""
        base, ours, theirs = blob(s.base, p), blob(s.main, p), blob(s.head, p)
        if ours is None:  # (Taken out on main: it stays out. New on the branch: it comes.)
            return (None if base is not None else theirs), True
        if theirs is None or base is None:  # (Taken out on the branch: here, too. Made on both sides: main's.)
            return (ours if theirs is not None else None), True
        with tempfile.TemporaryDirectory() as t:
            for n, b in (("main", ours), ("before", base), ("branch", theirs)):
                with open(f"{t}/{n}", "wb") as f:
                    f.write(b)
            r = subprocess.run(["git", "merge-file", "-p", "--diff3", "main", "before", "branch"], cwd=t, capture_output=True)
        if r.returncode > 127:
            raise Stop(1, f"{p}: {r.stderr.decode()}")
        return r.stdout, r.returncode == 0

    def rules(s, d):
        """main's rules about every crate's sources, over the engine's (tests aside, as main's tests have it)."""
        def patterns(path, find):
            with open(f"{d}/{path}") as f:
                src = f.read()
            m = re.search(find, src, re.S)
            names = re.findall(r'"([^"]+)"', m[1]) if m else []
            if not names:
                raise Stop(1, f"{path}: the patterns its test looks for aren't where they were; mend `rules` in tools/sync-main.py")
            return src, names

        _, tls = patterns("crates/roll-tls/src/lib.rs", r"if \[([^\]]*default_provider[^\]]*)\]\.iter\(\)\.any")
        crypto_src, crypto = patterns("crates/roll-crypto/src/tests.rs", r"const NAMES: &\[&str\] = &\[([^\]]*)\];")
        found = []
        for c in [c for c in DIRS if c.startswith("crates/")]:
            use = tls + ([] if f'name == "{os.path.basename(c)}"' in crypto_src else crypto)
            for at, _, files in os.walk(f"{d}/{c}/src"):
                for name in sorted(f for f in files if f.endswith(".rs")):
                    with open(f"{at}/{name}", encoding="utf-8") as f:
                        code = f.read().split("#[cfg(test)]")[0]
                    found += [f"{os.path.relpath(at, d)}/{name}:{n}: {p}" for n, l in enumerate(code.split("\n"), 1) if not l.lstrip().startswith("//") for p in use if p in l]
        r = subprocess.run(["node", "scripts/docker-rm-volumes.mjs"], cwd=d, capture_output=True, text=True)
        if r.returncode:
            found += [l for l in (r.stdout + r.stderr).split("\n") if l.strip()]
        if found:
            raise Stop(5, "main's rules (roll-tls, roll-crypto, docker rm -fv) are broken by\n  " + "\n  ".join(found[:40]) + f"\nin {d}; mend it on the branch")
        print(f"main's rules about sources hold: {len(tls)} patterns of roll-tls, {len(crypto)} of roll-crypto, docker rm -fv")

    def manifest(s, d):
        """Dependencies the engine's manifests take from the workspace and main's doesn't have, from the branch's."""
        want = set()
        for c in DIRS:
            m = f"{d}/{c}/Cargo.toml"
            if os.path.exists(m) and c.startswith("crates/"):
                with open(m) as f:
                    want |= set(re.findall(r"^([\w-]+)(?:\.workspace\s*=|\s*=\s*\{[^}\n]*\bworkspace\s*=)\s*true", f.read(), re.M))
        want -= {"version", "edition", "license", "publish", "rust-version", "authors", "repository"}
        with open(f"{d}/Cargo.toml") as f:
            root = f.read()
        lines = {m[1]: m[0] for m in re.finditer(r"^([\w-]+)\s*=.*$", blob(s.head, "Cargo.toml").decode(), re.M)}
        have = set(re.findall(r"^([\w-]+)\s*=", root, re.M))
        new = [lines[w] for w in sorted(want - have)]
        if new:
            at = re.search(r"^pg-engine\s*=.*\n", root, re.M).end()
            with open(f"{d}/Cargo.toml", "w") as f:
                f.write(root[:at] + "\n".join(new) + "\n" + root[at:])
            print("added to main's Cargo.toml:", *new, sep="\n  ")

    def lock(s, d):
        """Cargo.lock brought up to date, and the proof that no other crate of main's gets another version or feature."""
        cargo = lambda *a, cwd: subprocess.run(["cargo", *a], cwd=cwd, capture_output=True, text=True)
        before = tempfile.mkdtemp(prefix="sync-main-before-")
        git("worktree", "add", "-q", "--detach", before, s.main)
        try:
            r = cargo("metadata", "--format-version", "1", cwd=d)
            if r.returncode:
                raise Stop(1, f"cargo metadata in {d}: {r.stderr[-1500:]}")
            r = cargo("metadata", "--no-deps", "--format-version", "1", "--locked", cwd=before)
            if r.returncode:
                raise Stop(1, f"cargo metadata of main: {r.stderr[-1500:]}")
            names = sorted({p["name"] for p in json.loads(r.stdout)["packages"]} - MEMBERS)

            def tree(n):
                out = []
                for w in (before, d):
                    r = cargo("tree", "--locked", "-e", "features", "-p", n, cwd=w)
                    if r.returncode or not r.stdout:
                        raise Stop(1, f"cargo tree -p {n} in {w}: {r.stderr[-800:]}")
                    out.append(r.stdout.replace(os.path.realpath(w), "").replace(w, ""))
                return n, out[0] == out[1]

            with concurrent.futures.ThreadPoolExecutor(6) as ex:
                other = [n for n, same in ex.map(tree, names) if not same]
        finally:
            git("worktree", "remove", "--force", before)
        if other:
            raise Stop(4, f"these crates of main's would get another version or feature of a dependency: {', '.join(other)}\nPin what the engine needs in {d}/Cargo.toml")
        print(f"Cargo.lock: the dependencies and features of main's {len(names)} other crates are the same as before")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("command", choices=["status", "back", "forward"])
    p.add_argument("--from", dest="from_")
    p.add_argument("--head")
    p.add_argument("--push", action="store_true")
    a = p.parse_args()
    try:
        getattr(Sync(a), a.command)()
    except Stop as e:
        print(f"sync-main: {e}", file=sys.stderr)
        return e.rc
    return 0


if __name__ == "__main__":
    sys.exit(main())

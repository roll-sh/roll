#!/usr/bin/env python3
"""Sessions beside each other on an engine alone, where the engine is its own reference: index scans against sequential scans
under one snapshot, concurrent index builds against their tables, writers beside DDL, unique values.

    tools/random-sessions.py <roll-engine binary> [--seconds <n>] [--seed <first>] [--areas <a,b,..>] [--cpus <list>]

One server an area, side by side, each with a directory and a port of its own, for --seconds (60). Areas: indexes, rebuilds
(the default), unique, writers (random-sessions/run.py says what each does; those that need 18.6 beside run on the farm). Exit
status 1 when something is wrong: a find, a shard that asked nothing or ended early, a server that went away. Each find says its
seed; schedules of several threads don't come back by it, run the area again and longer."""
import json, os, shutil, signal, socket, subprocess as sp, sys, tempfile, time

TOOLS = os.path.dirname(os.path.abspath(__file__))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def up(port, p):
    for _ in range(300):
        if p.poll() is not None:
            return False
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            return True
        except OSError:
            time.sleep(.1)
    return False


def main():
    opts, args = {"--seconds": "60", "--seed": str(int(time.time())), "--areas": "indexes,rebuilds", "--cpus": ""}, sys.argv[1:]
    if not args or args[0].startswith("--") or len(args) % 2 == 0 or any(a not in opts for a in args[1::2]):
        sys.exit(__doc__)
    opts.update(zip(args[1::2], args[2::2]))
    engine, d = os.path.abspath(args[0]), tempfile.mkdtemp(prefix="random-sessions-")
    pin = ["taskset", "-c", opts["--cpus"]] if opts["--cpus"] else []
    env = {**os.environ, "RANDOM_QUERIES_PG": "1", "PYTHONDONTWRITEBYTECODE": "1"}  # (No 18.6 is asked in these areas.)
    runs, wrong = [], 0
    try:
        for k, a in enumerate(opts["--areas"].split(",")):
            port, seed = free_port(), int(opts["--seed"]) + 100 * k
            log = open(f"{d}/{a}.log", "w")
            p = sp.Popen([*pin, engine, "--data", f"{d}/{a}", "--listen", f"127.0.0.1:{port}", "--no-sync", "--cache-mb", "64"], stdout=log, stderr=sp.STDOUT)
            q = None
            if up(port, p):
                q = sp.Popen([*pin, sys.executable, TOOLS + "/random-sessions/run.py", str(port), a, str(seed), opts["--seconds"], f"{d}/{a}.jsonl"], env=env, stdout=open(f"{d}/{a}.out", "w"), stderr=sp.STDOUT)
            runs.append((a, seed, p, q))
        for a, seed, p, q in runs:
            finds, note, asked = [], "", 0
            if q is None:
                note = "the server didn't start"
            else:
                try:
                    q.wait(int(opts["--seconds"]) + 180)
                except sp.TimeoutExpired:
                    q.kill()
                    note = "never ended"
                out = open(f"{d}/{a}.out").read()
                if os.path.exists(f"{d}/{a}.jsonl"):
                    finds = [json.loads(x) for x in open(f"{d}/{a}.jsonl")]
                try:
                    asked = json.loads(out.splitlines()[-1])["counts"].get("queries", 0)
                    note = note or ("" if asked else "asked nothing")
                except (ValueError, IndexError, KeyError):
                    note = note or "ended early: " + out[-400:]
                if p.poll() is not None:
                    note += f"; the server ended ({p.returncode}): " + open(f"{d}/{a}.log").read()[-1500:]
            wrong += len(finds) + bool(note)
            for x in finds:
                print(f"{a} (seed {seed}) {x['bucket']}: {x['what']}\n  {x['sql'][:1500]}\n  {str(x['got'])[:1500]}")
            if note:
                print(f"{a} (seed {seed}) {note}")
            print(f"seed {a}-{seed}: {asked} statements, {len(finds) + bool(note)} different")
    finally:
        for _, _, p, q in runs:
            for x, s in ((q, signal.SIGKILL), (p, signal.SIGINT)):
                if x is not None and x.poll() is None:
                    x.send_signal(s)
                    try:
                        x.wait(20)
                    except sp.TimeoutExpired:
                        x.kill()
                        x.wait()
        shutil.rmtree(d, ignore_errors=True)
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()

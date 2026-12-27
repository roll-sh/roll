#!/usr/bin/env python3
"""Random schemas and queries on PostgreSQL 18.6 and an engine: the same answers, or it says which not.

    tools/random-queries.py <roll-engine binary> [--seconds <n>] [--seed <first>] [--areas <a,b,..>] [--cpus <list>] [--keep <file>]
    tools/random-queries.py --ports <18.6's>,<the engine's> [--seconds ..] [--seed ..] [--areas ..] [--keep ..]

The second generator beside tools/random-joins.py, written without it: tables of every common type, with
partitions, children, views, domains, enums and collations, statistics fresh, old or never made; joins with
USING, LATERAL and sub-selects everywhere, grouping sets, windows, set operations, recursive CTEs, and changes
by UPDATE, DELETE, INSERT and MERGE (areas `classes`, `constructs`, `dml`), queries as people and ORMs write them, short and
many (`everyday`), and values of the queries around read from
every place, each column marked with a type of its own (`passed`, `nested`), CTEs read inside LATERAL items (`ctes`), and what a
condition sees of the rows a policy hides (`leaks`), and columns made equal beside conditions with other operators between them
(`equal`), conditions through sub-selects at any place of the tree (`placed`), joins as one FROM item whose sides read outside it (`items`),
sub-selects in sub-selects that read every level around them (`deep`),
values of the row outside handed through items and outer joins (`outer`), and self-joins on a key under every kind of join, and joins
that only look like one (`selfjoins`), and sub-selects pulled up through up to three levels (`pulled`). A query runs on 18.6 once and on the
engine three ways or more: as written, under other planner settings, prepared, by the extended protocol, through a
cursor; one in twenty also inside a PL/pgSQL or SQL function (random-queries/functions.py). A seed is `<area>-<n>` and the same everywhere while random-queries/gen.py (passed.py) is unchanged.

One shard an area, side by side, for --seconds (55). What counts as different: other rows, another order where the
query asks for one, a lost connection and an internal error (XX000: in a checked build the engine's own
assertions). An error only one side gives and a query past 2.5 s are listed after, as `also`. Exit status 1 when
something is different, and when a shard compared none, less than half of what it asked of both, or less than a tenth of its
queries (most of those without a row on 18.6 aren't asked of the engine: run.py's EMPTY). --keep: every difference as JSON, for random-queries/shrink.py.
A server that crashes is named, with its last lines; 18.6 does, too, and the shards go on after it.
--ports: on two servers that run already and take postgres without a password; no Docker. tools/farm runs the areas on
machines of their own without end, and those of random-queries/kept.py and random-sessions/ with them.
"""
import collections, json, os, re, subprocess as sp, sys, tempfile, time

TOOLS = os.path.dirname(os.path.abspath(__file__))
PG = "postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873"
DEBIAN = "debian@sha256:62bd423aeee912639ca8ee681c2b762cb3e25137e0a92b20be455898a9f034ad"


def sh(*args):
    return sp.run(args, capture_output=True, text=True)


def shards(opts, ports, d):
    """One an area, side by side: (counts, differences, shards that ended early)."""
    os.environ["RANDOM_QUERIES_PG"], os.environ["PYTHONDONTWRITEBYTECODE"] = ports[0], "1"
    areas = opts["--areas"].split(",")
    seeds = [int(opts["--seed"]) + 100 * k for k in range(len(areas))]
    ps = [sp.Popen([sys.executable, TOOLS + "/random-queries/run.py", ports[1], a, str(s), opts["--seconds"], f"{d}/{k}.jsonl"],
                       stdout=open(f"{d}/{k}.out", "w"), stderr=sp.STDOUT) for k, (a, s) in enumerate(zip(areas, seeds))]
    for p in ps:
        p.wait()
    counts, found, broken = collections.Counter(), [], []
    for k, a in enumerate(areas):
        out = open(f"{d}/{k}.out").read()
        try:
            c = collections.Counter(json.loads(out.splitlines()[-1])["counts"])
            counts.update(c)
            # (Two servers that give nothing, or the same error to everything, differ nowhere.)
            # (Those without a row on 18.6 mostly aren't asked of the engine, run.py's EMPTY: the bar is over the
            # rest, and they mayn't be nearly all.)
            asked = c["queries"] - c["empty"] + c["pg-gone"]
            if c["dead"] or not c["compared"] or 2 * c["compared"] < asked or 10 * c["compared"] < c["queries"]:
                why = "".join(l + "; " for l in out.splitlines() if l.startswith("dead: "))
                broken.append(f"shard {a}-{seeds[k]} FAILS: {why}only {c['compared']} of its {asked} queries were compared ({c['empty']} more have no row on 18.6, {c['pg-gone']} times 18.6 was gone, {c['pg-slow']} past its time limit, {c['pg-errors']} errors)")
        except (ValueError, IndexError):
            broken.append(f"shard {a}-{seeds[k]} ended early: {out[-600:]}")
        if os.path.exists(f"{d}/{k}.jsonl"):
            found += [json.loads(l) for l in open(f"{d}/{k}.jsonl")]
    return counts, found, broken


def crashed(name, what):
    """What a server says of its end, or of a backend's (18.6 goes on after that, without its connections)."""
    r = sh("docker", "logs", "--tail", "400", name)
    log, state = r.stdout + r.stderr, sh("docker", "inspect", "-f", "{{.State.Running}} {{.State.ExitCode}}", name).stdout.split()
    out = [f"{what} crashes: {m[0]}" for m in re.finditer(r"[^\n]*was terminated by signal[^\n]*(\n[^\n]*DETAIL:[^\n]*(\n\t[^\n]*)*)?", log)]
    if state[:1] == ["false"]:
        out.append(f"{what} died, exit status {state[1]}; its last lines:\n" + "\n".join(log.splitlines()[-25:]))
    return out


def main():
    args = sys.argv[1:]
    opts = {"--seconds": "55", "--seed": str(int(time.time()) % 100000000), "--areas": "everyday,everyday,classes,constructs,dml,passed,nested,leaks,equal,placed,deep,outer,items,selfjoins,pulled", "--cpus": "0-5,18-23", "--keep": "", "--ports": ""}
    for o in opts:
        if o in args:
            i = args.index(o)
            opts[o] = args[i + 1]
            del args[i:i + 2]
    if opts["--ports"] and not args:
        with tempfile.TemporaryDirectory(prefix="random-queries-") as d:
            return report(opts, *shards(opts, opts["--ports"].split(","), d))
    if len(args) != 1 or not os.access(args[0], os.X_OK):
        sys.exit(__doc__)
    ports = sh(TOOLS + "/ports.sh", "take", str(os.getpid()), "2").stdout.strip().split(",")
    names = [f"random-queries-{p}" for p in ports]
    base = ["docker", "run", "-d", "--network", "host", "--cpuset-cpus", opts["--cpus"]]
    with tempfile.TemporaryDirectory(prefix="random-queries-", ignore_cleanup_errors=True) as d:
        os.chmod(d, 0o777)
        data = d + "/data"
        os.mkdir(data)
        os.chmod(data, 0o777)
        try:
            # (Both on 127.0.0.1 only, for this run: no password.)
            for name, cmd in zip(names, (
                    ["--memory", "4g", "--shm-size", "1g", "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", "POSTGRES_INITDB_ARGS=--locale=C --encoding=UTF8", PG,
                     "-c", f"port={ports[0]}", "-c", "listen_addresses=127.0.0.1", "-c", "autovacuum=off", "-c", "fsync=off"],
                    ["--memory", "8g", "--user", f"{os.getuid()}:{os.getgid()}", "-v", f"{os.path.realpath(args[0])}:/roll-engine:ro", "-v", f"{data}:/data",
                     "-v", "/usr/share/zoneinfo:/usr/share/zoneinfo:ro", "-e", "TMPDIR=/data", DEBIAN, "/roll-engine", "--data", "/data", "--listen", f"127.0.0.1:{ports[1]}", "--no-sync", "-c", "autovacuum=off"])):
                r = sh(*base, "--name", name, *cmd)
                if r.returncode:
                    sys.exit(r.stderr)
            sys.dont_write_bytecode = True
            sys.path.insert(0, TOOLS + "/random-queries")
            from pgc import Conn
            for name, port in zip(names, ports):
                for _ in range(200):
                    try:
                        Conn(int(port)).close()
                        break
                    except Exception:
                        time.sleep(0.3)
                else:
                    sys.exit(f"{name} doesn't answer: " + sh("docker", "logs", name).stderr[-2000:])
            time.sleep(1)  # (The image's first server stops once its setup is done.)
            found = shards(opts, ports, d)
            found[2].extend(crashed(names[1], "the engine"))
            for x in crashed(names[0], "18.6"):  # (Not the engine's fault: said, no failure.)
                print(x)
        finally:
            for name in names:
                sh("docker", "rm", "-f", "-v", name)
            for p in ports:
                sh(TOOLS + "/ports.sh", "release", p)
    report(opts, *found)


def report(opts, counts, found, broken):
    if opts["--keep"]:
        with open(opts["--keep"], "w") as f:
            f.writelines(json.dumps(x) + "\n" for x in found)
    wrong = [x for x in found if x["bucket"] in ("rows", "order", "crash", "ddl") or x["bucket"] == "error" and x["got"][0] == "XX000"]
    also = [x for x in found if x not in wrong and x["bucket"] in ("error", "slow", "pg-wrong")]
    print(f"seed {opts['--seed']}: {counts['queries']} queries, {counts['with-rows']} with rows, {counts['runs']} runs, {counts['slow']} slow, {len(wrong)} different", flush=True)
    for x, what in [(x, "") for x in wrong] + [(x, "also ") for x in also]:
        print(f"-- {what}{x['bucket']} {x['area']}-{x['seed']} query {x.get('i')} ({x.get('mode')})\n{x.get('settings', '')};\n{x['sql']};" + (f"\n{x['dml']};" if x.get("dml") else ""))
        print(f"--   18.6   {str(x['want'])[:300]}\n--   engine {str(x['got'])[:300]}")
    if counts["pg-gone"]:
        print(f"18.6 lost its connections at {counts['pg-gone']} queries, which are not compared")
    print("\n".join(broken))
    sys.exit(1 if wrong or broken else 0)


main()

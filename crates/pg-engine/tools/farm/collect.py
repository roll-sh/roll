#!/usr/bin/env python3
"""The farm's other end: what the machines found, once each, small, worst first.

    collect.py <dir> pick <round.jsonl> [<most>]      finds not seen yet, a few of each kind, for judge.py
    collect.py <dir> take <round.jsonl> <verdicts>    the judge's verdicts into groups.json, and found.md anew
    collect.py <dir> write                            found.md anew
    collect.py <dir> regroup                          groups.json and found.md anew from every verdict there is
    collect.py <dir> again <round.jsonl> <commit>     every open entry's small case for judge.py, which says what the build still has
    collect.py <dir> gone <round.jsonl> <verdicts> <commit>    what no build shows any more gets that commit in found.md
    collect.py <dir> hours                            what the machines did: queries an hour by area

<dir>/finds/{finds,runs}.jsonl are the machines' lines (node.py). known.json beside this file lists what is accepted, each
with its reason: a bucket, an area and expressions for the statement, 18.6's answer and ours. <dir>/notes.json is written by
hand: {"F12": {"cause": .., "owner": .., "same": "F3", "fixed": "<commit>"}}; what it calls the same goes into one entry.
"""
import collections, json, os, re, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
RANK = {"died": 0, "crash": 0, "damage": 1, "hang": 2, "broke": 2, "rows": 3, "state": 4, "internal": 5, "diverge": 6, "order": 7, "error": 8, "slow": 9}
WORD = {"died": "server dies", "crash": "connection lost", "damage": "catalog or index broken", "hang": "hang", "rows": "wrong rows", "state": "another state after", "internal": "internal error (XX000)",
        "diverge": "another answer or wait", "order": "wrong order", "error": "error", "slow": "slow", "broke": "a turn ended early or compared too little"}
SESSIONS = ("ddl", "beside", "rights")


def bare(m):
    """An error's text without names and numbers."""
    return re.sub(r"\s+", " ", re.sub(r"\"[^\"]*\"|'[^']*'|\d+", "_", str(m or "").split("\n")[0]))[:160]


def shape(sql):
    """A statement without the names and constants that differ from seed to seed."""
    s = re.sub(r"'(?:[^']|'')*'", "?", sql)
    s = re.sub(r"\b([a-z]+?)_?\d+[a-z]?(_\w+)?\b", r"\1", s)
    s = re.sub(r"\b\d+(\.\d+)?\b", "?", s)
    return re.sub(r"\s+", " ", re.sub(r"\?(, \?)+", "?", s)).strip()


def load(path):
    if not os.path.exists(path):
        return []
    with open(path, errors="replace") as f:
        return [json.loads(l) for l in f if l.startswith("{")]


def bucket_of(d):
    got = d.get("got") or [None]
    return "internal" if d["bucket"] == "error" and got[0] in ("XX000", "XX001", "XX002") else d["bucket"]


def first_sign(d):
    """What kind of find it is before it is judged: a few of each go to the judge."""
    b, w, g = bucket_of(d), d.get("want") or [None], d.get("got") or [None]
    if d["area"] in SESSIONS and d.get("where"):
        x = d["where"]
        if b == "diverge":
            a, c = (x[1] or [[0, "", ""]])[0], (x[2] or [[0, "", ""]])[0]
            if "concurrent schema change" in c[2]:  # (One cause, any statement: told apart by its kind and whether 18.6 goes on.)
                return f"{b} {' '.join(re.findall(r'[A-Z]+', c[1])[:2])} | {'18.6 fails too' if 'ERR' in a[2] else '18.6 goes on'} | concurrent schema change"
            return f"{b} {d['area']} {shape(a[1])[:60]} | {bare(a[2])[:60]} | {bare(c[2])[:60]}"
        return f"{b} {d['area']} {bare(json.dumps(x[0]))[:120]}"
    if d["area"] in ("joins", "wide") and b == "error":  # (psql's lines, with the SQLSTATE alone.)
        code = lambda x: " ".join(sorted(set(re.findall(r"ERROR:\s+(\w{5})", json.dumps(x))))) or "rows"
        return f"{b} {d['area']} {code(w)} / {code(g)}"
    if b == "error" and d["area"] == "types" and w[0] and g[0] and bare(w[2]) != bare(g[2]):
        return f"{b} types, both fail, not alike"  # (Two things wrong in one query: which is met first.)
    if b in ("error", "internal"):
        return f"{b} {w[0]} {bare(w[2])} / {g[0]} {bare(g[2])}" if len(w) > 2 and len(g) > 2 else f"{b} {d['area']} {bare(w)} / {bare(g)}"
    if b in ("hang", "died", "broke", "pg-crash"):
        return f"{b} {d['area']} {bare(str(d.get('what', '')) + str(d.get('log', ''))[-120:])}"
    return f"{b} {d['area']}"


def known(d, rules):
    text = d.get("sql", "") if isinstance(d.get("sql"), str) else " ; ".join(d.get("sql") or [])
    for r in rules:
        if r.get("bucket", d["bucket"]) == d["bucket"] and re.fullmatch(r.get("area", ".*"), d["area"]) and re.search(r.get("sql", ""), text, re.S) and \
                re.search(r.get("want", ""), json.dumps(d.get("want") or d.get("where")), re.S) and re.search(r.get("got", ""), json.dumps(d.get("got") or d.get("where")), re.S):
            return r["why"]


def pick(base, dst, most):
    seen_path, groups_path = base + "/seen.json", base + "/groups.json"
    seen = json.load(open(seen_path)) if os.path.exists(seen_path) else {"line": 0, "signs": {}, "known": {}}
    finds, rules = load(base + "/finds/finds.jsonl"), json.load(open(HERE + "/known.json"))
    # Of an error, two a build; of what can't be told apart before it is small, as many as fit.
    cap = {"rows": 25, "error": 2, "internal": 3, "diverge": 2, "state": 2, "damage": 3, "slow": 6, "hang": 3}
    out, counts = [], collections.Counter()
    for n, d in enumerate(finds[seen["line"]:], seen["line"]):
        if d["bucket"] in ("repr", "vague", "oracle", "pg-wrong"):
            continue
        why = known(d, rules)
        if why:
            seen["known"][why] = seen["known"].get(why, 0) + 1
            continue
        k = f"{d.get('commit')} {first_sign(d)}"
        seen["signs"][k] = seen["signs"].get(k, 0) + 1
        if seen["signs"][k] <= cap.get(bucket_of(d), 60):
            out.append({**d, "line": n})
        else:
            counts[k] += 1
    # The worst first; schedules of sessions take a minute each, so they get no more than a third.
    out.sort(key=lambda d: RANK.get(bucket_of(d), 9))
    long = [d for d in out if d["area"] in SESSIONS]
    out = sorted([d for d in out if d["area"] not in SESSIONS][:most - min(len(long), most // 3)] + long[:most // 3], key=lambda d: RANK.get(bucket_of(d), 9)) + \
        [None] + [d for d in out if d["area"] not in SESSIONS][most - min(len(long), most // 3):] + long[most // 3:]
    cut = out.index(None)
    late, out = out[cut + 1:], out[:cut]
    seen["line"] = len(finds)
    if late:
        # (Those that don't fit now come first next time.)
        with open(base + "/finds/finds.jsonl", "a") as f:
            f.writelines(json.dumps({k: v for k, v in d.items() if k != "line"}) + "\n" for d in late)
        for d in late:
            seen["signs"][f"{d.get('commit')} {first_sign(d)}"] -= 1
    with open(dst, "w") as f:
        f.writelines(json.dumps(d) + "\n" for d in out)
    json.dump(seen, open(seen_path, "w"), indent=1)
    print(f"{len(out)} for the judge, {len(late)} for the next round, {sum(counts.values())} more of a kind that is there")


def last_statement(msgs):
    """The statement that shows it: the last that isn't about the transaction."""
    ms = [m if isinstance(m, str) else m[0] for m in msgs]
    return next((m for m in reversed(ms) if not re.match(r"(s\d: )?(ROLLBACK|COMMIT|BEGIN|RESET|SET |FETCH|MOVE|CLOSE|EXECUTE|DEALLOCATE|SAVEPOINT|RELEASE)", m)), ms[-1] if ms else "")


def take(base, src, verdicts):
    path = base + "/groups.json"
    g = json.load(open(path)) if os.path.exists(path) else {"next": 1, "load": {}, "groups": {}}
    finds = load(src)
    for v in load(verdicts):
        d = finds[v["key"]]
        b = bucket_of(d)
        if v.get("again") == [] or v.get("again") and v.get("kind") is None:
            k = f"{b} {d['area']}"
            g["load"][k] = g["load"].get(k, 0) + 1
            continue
        small = v.get("again") and v.get("msgs")
        if small:
            plan = sorted(set(re.findall(r"(?:->  |^)([A-Z][A-Za-z ]+?)(?:  | on | using |$|\")", "\n".join(v.get("plan") or []), re.M)))
            sign = first_sign({**d, **{x: v[x] for x in ("want", "got", "where") if x in v}}) if b in ("error", "internal") or d["area"] in SESSIONS else f"{b} {shape(last_statement(v['msgs']))}"
            sign += f" {' '.join(plan)}" if b in ("rows", "order", "slow") else ""
        else:
            sign = first_sign(d)
        e = g["groups"].get(sign)
        if not e:
            e = g["groups"][sign] = dict(id=f"F{g['next']}", bucket=b, area=d["area"], first=d.get("commit"), found=time.strftime("%m-%d %H:%M"), n=0, builds=[], seeds=[], size=10 ** 9)
            g["next"] += 1
        e["n"] += 1
        e.pop("gone", None)
        e["last"] = d.get("commit")
        for x in v.get("again") or ["as found, not repeated"]:
            if x not in e["builds"]:
                e["builds"].append(x)
        e["seeds"] = (e["seeds"] + [f"{d['area']}-{d.get('seed')} {d.get('i', d.get('n', ''))}"])[-6:]
        size = len(json.dumps([v.get("ddl"), v.get("msgs")])) if small else 10 ** 8
        if size < e["size"]:
            e["size"] = size
            e["case"] = {k: v.get(k) for k in ("ddl", "msgs", "want", "got", "plan", "pg_plan", "where", "kind")} if small else {k: d.get(k) for k in ("sql", "want", "got", "log", "activity", "what", "where", "waits", "index", "table", "mode", "settings")}
    json.dump(g, open(path, "w"), indent=1)
    write(base)


def again(base, dst, commit):
    """The open entries that weren't run on this build yet, as finds: `entry` is the id, a schedule of sessions is its steps in their order."""
    g, notes = json.load(open(base + "/groups.json")), json.load(open(base + "/notes.json")) if os.path.exists(base + "/notes.json") else {}
    out = []
    for e in g["groups"].values():
        c = e["case"]
        if not c.get("msgs") or e.get("gone") or e.get("on") == commit or notes.get(e["id"], {}).get("fixed"):
            continue
        d = dict(entry=e["id"], area=e["area"], bucket=e["bucket"])
        if e["area"] in SESSIONS:
            steps = [(int(m[1]), m[2]) for m in (re.match(r"s(\d+): (.*)", q, re.S) for q in c["msgs"])]
            d.update(sessions=[[q for i, q in steps if i == j] for j in range(max(i for i, _ in steps) + 1)], order=[i for i, _ in steps])
        else:
            d.update(ddl=c["ddl"], msgs=c["msgs"], changes=e["area"] in ("kept", "owners", "keys"), ordered=e["bucket"] == "order")
        out.append(d)
    out.sort(key=lambda d: (d["area"] in SESSIONS, RANK.get(d["bucket"], 9)))  # (Schedules take a minute each: those not reached stay open.)
    with open(dst, "w") as f:
        f.writelines(json.dumps(d) + "\n" for d in out)
    print(f"{len(out)} entries")


def gone(base, src, verdicts, commit):
    g, finds, n = json.load(open(base + "/groups.json")), load(src), 0
    by = {e["id"]: e for e in g["groups"].values()}
    for v in load(verdicts):
        if v.get("again") is not None:
            e = by[finds[v["key"]]["entry"]]
            e["on"] = commit
            if not v["again"]:
                e["gone"] = commit
                n += 1
    json.dump(g, open(base + "/groups.json", "w"), indent=1)
    write(base)
    print(f"{n} gone on {commit}, {sum(1 for v in load(verdicts) if v.get('again'))} still there")


def text(v, n=900):
    return v if isinstance(v, str) and len(v) <= n else (v if isinstance(v, str) else json.dumps(v, ensure_ascii=False))[:n]


def answer(a, e):
    if e["area"] in SESSIONS or not isinstance(a, list) or len(a) < 4:
        return text(a, 1200)
    took = f", {a[4]} s" if len(a) > 4 and e["bucket"] == "slow" else ""
    return f"ERROR {a[0]} {text(a[2], 700)}" if a[0] else f"{a[3]} rows{took}: {text(a[1], 500)}"


def write(base):
    g = json.load(open(base + "/groups.json"))
    notes = json.load(open(base + "/notes.json")) if os.path.exists(base + "/notes.json") else {}
    es = {e["id"]: {**e, **notes.get(e["id"], {})} for e in g["groups"].values()}
    more = collections.defaultdict(list)
    for i, e in es.items():
        if e.get("same") in es:
            more[e["same"]].append(e)
    for e in es.values():
        if e.get("gone") and not e.get("fixed") and all(x.get("gone") for x in more[e["id"]]):
            e["fixed"] = "gone on " + e["gone"]
    top = sorted((e for e in es.values() if e.get("same") not in es), key=lambda e: (bool(e.get("fixed")), RANK.get(e["bucket"], 9), "plain" not in e["builds"], int(e["id"][1:])))
    o = ["# What the farm found (engine against PostgreSQL 18.6)", "",
         f"Written by tools/farm/collect.py, {time.strftime('%m-%d %H:%M')}; worst first. Each case stands alone: run `ddl` in an empty database, then `run`, on both servers.",
         "`plain`: the build without assertions shows it too. Don't edit: causes and owners are in notes.json.", "", "| | what | where | builds | times | cause / owner |", "|---|---|---|---|---|---|"]
    for e in top:
        o.append(f"| {e['id']} | {WORD.get(e['bucket'], e['bucket'])} | {e['area']} | {', '.join(e['builds'])} | {e['n'] + sum(x['n'] for x in more[e['id']])} | {e.get('cause', '')}{' (' + e['owner'] + ')' if e.get('owner') else ''}{' FIXED ' + e['fixed'] if e.get('fixed') else ''} |")
    for e in top:
        c = e["case"]
        o += ["", f"## {e['id']}: {WORD.get(e['bucket'], e['bucket'])}{': ' + e['cause'] if e.get('cause') else ''}", "",
              f"Area {e['area']}, {e['n']} times, first {e['found']} on {e['first']}, last on {e['last']}; seeds {'; '.join(e['seeds'])}; builds: {', '.join(e['builds'])}." +
              (f" The same: {', '.join(x['id'] for x in more[e['id']])}." if more[e["id"]] else ""), "", "```sql"]
        if c.get("msgs"):
            o += [f"{q};" for q in c["ddl"]] + ["-- run"] * bool(c["ddl"]) + [(f"{m};" if isinstance(m, str) else f"{m[0]};  -- Parse / Bind with {m[1]}") for m in c["msgs"]]
        else:
            o += [text(c.get("settings") or "", 600), text(c.get("sql") or "", 3000)]
        o += ["```", ""]
        if c.get("where"):
            o.append(f"Where: `{text(c['where'], 1500)}`")
        elif c.get("want") is not None or c.get("got") is not None:
            o += [f"- 18.6: `{answer(c.get('want'), e)}`", f"- engine: `{answer(c.get('got'), e)}`"]
        for k in ("what", "log", "activity", "waits", "index", "table"):
            if c.get(k):
                o.append(f"- {k}: `{text(c[k], 2500)}`")
        if c.get("plan"):
            o += ["", "```", "engine's plan", *c["plan"][:30], "18.6's plan", *(c.get("pg_plan") or [])[:30], "```"]
    o += ["", "## Not repeated alone (load or timing)", "", ", ".join(f"{k}: {n}" for k, n in sorted(g["load"].items())) or "none", ""]
    with open(base + "/found.md.new", "w") as f:
        f.write("\n".join(o))
    os.replace(base + "/found.md.new", base + "/found.md")
    print(f"{len(top)} entries: " + ", ".join(f"{WORD.get(b, b)} {n}" for b, n in collections.Counter(e["bucket"] for e in top if not e.get("fixed")).most_common()))


def hours(base):
    by, secs, ms = collections.defaultdict(collections.Counter), collections.Counter(), collections.defaultdict(list)
    for d in load(base + "/finds/runs.jsonl"):
        ms[d["machine"]].append(d["t"])
        if "counts" in d:
            by[d["area"]].update(d["counts"])
            secs[d["area"]] += d["secs"]
    for a, c in sorted(by.items()):
        rest = ", ".join(f"{k} {n}" for k, n in c.most_common() if k not in ("queries", "with-rows", "runs"))
        print(f"{a:11} {c['queries']:8} queries {100 * c['with-rows'] // max(1, c['queries']):3}% with rows {secs[a] / 3600:6.1f} shard hours {c['queries'] / max(1, secs[a]) * 3600:8.0f} an hour and shard   {rest}")
    for m, t in sorted(ms.items()):
        print(f"machine {m}: {(max(t) - min(t)) / 3600:.1f} h")
    runs = [d for d in load(base + "/finds/runs.jsonl") if "counts" in d]
    print(f"turns that compared less than half of their queries: {sum(1 for d in runs if d.get('short'))} of {len(runs)}", collections.Counter(d["machine"] for d in runs if d.get("short")) or "")
    print("all:", sum(c["queries"] for c in by.values()), "queries")


def main():
    a = sys.argv[1:]
    if len(a) < 2:
        sys.exit(__doc__)
    base, cmd = os.path.expanduser(a[0]), a[1]
    if cmd == "pick":
        pick(base, a[2], int(a[3]) if len(a) > 3 else 60)
    elif cmd == "take":
        take(base, a[2], a[3])
    elif cmd == "again":
        again(base, a[2], a[3])
    elif cmd == "gone":
        gone(base, a[2], a[3], a[4])
    elif cmd == "write":
        write(base)
    elif cmd == "regroup":
        os.path.exists(base + "/groups.json") and os.remove(base + "/groups.json")
        for v in sorted(x for x in os.listdir(base + "/finds") if x.startswith("verdicts-")):
            take(base, f"{base}/finds/round-{v[9:]}", f"{base}/finds/{v}")
    elif cmd == "hours":
        hours(base)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()

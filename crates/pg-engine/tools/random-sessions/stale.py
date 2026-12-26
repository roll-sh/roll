"""stale.py <finds.jsonl>..: finds of keptrights sorted: `STALE` where the engine gives the answer it gave this session's same statement before, and 18.6 another than it gave."""
import collections, json, sys
seen = collections.OrderedDict()
for f in sys.argv[1:]:
    for l in open(f):
        d = json.loads(l)
        kind, what = d["bucket"], str(d["where"])[:400]
        if kind == "diverge":
            at = d["where"][0]
            g, w = d["got"][at:at + 1], d["want"][at:at + 1]
            if g and w and g[0][:2] == w[0][:2]:
                before = lambda e: next((x[2] for x in reversed(e[:at]) if x[:2] == e[at][:2] and x[2] != "waits"), None)
                old = before(d["got"])
                kind = "STALE" if old == g[0][2] and before(d["want"]) != w[0][2] else "in 18.6 late" if before(d["want"]) == w[0][2] and old != g[0][2] else "other"
                what = f"{g[0][1][:90]} | 18.6 {w[0][2][:90]} | ours {g[0][2][:90]}"
        e = seen.setdefault((kind, what), [0, d["n"], [x for x in d["sql"] if x[:3] in ("s0:", "s1:")][:12]])
        e[0] += 1
for (k, w), (n, i, ddl) in sorted(seen.items(), key=lambda x: (x[0][0] != "STALE", -x[1][0])):
    print(n, k, w, f"(schedule {i})", *(["\n      " + " / ".join(ddl)[:500]] if k in ("STALE", "damage", "hang") else []))
print("total", sum(e[0] for e in seen.values()))

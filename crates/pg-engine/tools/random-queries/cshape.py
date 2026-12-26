"""cshape.py <finds>: area `counted`'s finds by the statement's shape; of each the shortest, with the functions it calls and the log's differences"""
import json, re, sys, random, collections
import counted
c, ex = collections.Counter(), {}
def log(rows): return {(r[0], r[1]): int(r[2]) for r in rows if len(r) == 3 and re.fullmatch(r"[a-z]", r[0] or "") and (r[2] or "").isdigit()}
for l in open(sys.argv[1]):
    d = json.loads(l)
    if d["bucket"] == "ddl": c["ddl"] += 1; ex.setdefault("ddl", []).append((len(d["sql"]), d["sql"], {}, d["want"][2], d["got"][2])); continue
    q, w, g = d["raw"], log(d["want"][1]), log(d["got"][1])
    ddl = {m[1]: x for x in counted.Schema(random.Random(f"{d['area']}-{d['seed']}")).ddl() if (m := re.match(r"CREATE FUNCTION (f\w)", x))}
    used = {f: re.sub(r".*RETURNS ", "", x) for f, x in ddl.items() if re.search(rf"\b{f}\(", q)}
    tags = sorted({k[0] for k in set(w) | set(g) if w.get(k) != g.get(k)})
    more = "".join(sorted({"+" if g.get(k, 0) > w.get(k, 0) else "-" for k in set(w) | set(g) if w.get(k) != g.get(k)})) or "rows only"
    shape = re.sub(r"\b(hit|f[1-4])\(", "F(", re.sub(r"\d+", "N", q))
    k = (re.sub(r"\(.*", "", shape)[:40], ",".join(tags), more, "error" if d["want"][0] or d["got"][0] else "")
    c[k] += 1
    ex.setdefault(k, []).append((len(q) + sum(map(len, used.values())), q, used, {f"{a}{b}": (w.get((a, b), 0), g.get((a, b), 0)) for a, b in sorted(set(w) | set(g), key=str) if w.get((a, b)) != g.get((a, b))}, d["seed"]))
for k, n in c.most_common(int(sys.argv[2]) if len(sys.argv) > 2 else 25):
    print(n, k); e = min(ex[k], key=lambda e: e[0]); print("     ", e[1][:260], "|", {f: b[:150] for f, b in e[2].items()}, "| 18.6, ours", str(e[3])[:200], "| seed", e[4])

#!/usr/bin/env python3
"""Random trees of set operations with a condition above them, on 18.6 and an engine: setops.py <engine port> <seed> <seconds> [<older engine's port>]

Compares the rows, over values that are equal and not the same (1.0 and 1.00, -0 and 0, 24 hours and 1 day), and WHERE the condition stands, in the arms or above
them: one that stays above without need gives the same rows and costs every index. The arms read tables of two lengths of each type, partitions, views and
FROM sub-selects of UNION ALL, UNION and EXCEPT, their columns left out, in another order, cast. 18.6 answers on port RANDOM_QUERIES_PG. With an older
engine it also says what was right there. SHOWN: how many differences of a kind are printed (3). Rows that differ by which of two equal values comes out
(sort or hash, the order of an INTERSECT's arms: both by cost) are no fault of the condition's place: `other count` and `right before` are the lines to read.
"""
import collections, os, random, re, sys, time
import run
from pgc import Conn

sys.dont_write_bytecode = True
port,seed,secs,old=int(sys.argv[1]),int(sys.argv[2]),float(sys.argv[3]),int(sys.argv[4]) if len(sys.argv)>4 else 0; r=random.Random(seed); L=[]
S=["CREATE TABLE x (id int, n numeric, k int, c char(4), v varchar(5), f float8, i interval, d timestamp(3))","INSERT INTO x VALUES (1, 1.0, 1, 'a', 'a', 0, '1 day', '2026-01-01'), (2, 1.00, 1, 'a', 'b', '-0', '24 hours', '2026-01-01'), (3, 2, 2, 'b', 'b', 2, '2 days', '2026-01-02'), (4, 2.0, 2, 'b', 'a', 2, '48 hours', '2026-01-03'), (5, 3, 3, 'c', 'c', 3, '3 days', NULL)",
"CREATE TABLE y (k int, i interval, v varchar(3), id int, n numeric(6,2), f float8, c char(2), d timestamp(0))","INSERT INTO y VALUES (1, '24 hours', 'a', 1, 1.00, '-0', 'a', '2026-01-01'), (2, '2 days', 'b', 2, 2.00, 2, 'b', '2026-01-02')",
"CREATE TABLE p (id int, k int, n numeric, c char(3), v varchar(4), f float8, i interval, d timestamp) PARTITION BY LIST (k)","CREATE TABLE p1 PARTITION OF p FOR VALUES IN (1)","CREATE TABLE p2 (n numeric, id int, k int, c char(3), v varchar(4), d timestamp, f float8, i interval)","ALTER TABLE p ATTACH PARTITION p2 DEFAULT","INSERT INTO p SELECT id, k, n, c, v, f, i, d FROM x"]
A="id, n, k, c, v, f, i, d"; B="k, d, i, c, n, f, id, v"
S+=[f"CREATE VIEW ua AS SELECT {A} FROM x UNION ALL SELECT {A} FROM y",f"CREATE VIEW ub AS SELECT {B} FROM y UNION ALL SELECT {B} FROM p",f"CREATE VIEW un AS SELECT {B} FROM x UNION SELECT {B} FROM y",f"CREATE VIEW ue AS SELECT {A} FROM x EXCEPT SELECT {A} FROM y",f"CREATE VIEW uc AS SELECT 1::bigint src, {A} FROM x UNION ALL SELECT 2, {A} FROM y",
f"CREATE VIEW un3 AS SELECT {A} FROM ua UNION ALL (SELECT {A} FROM p UNION SELECT {A} FROM x)",f"CREATE VIEW vp AS SELECT {B} FROM p",f"CREATE VIEW vs WITH (security_barrier) AS SELECT {A} FROM ua","ANALYZE"]
P=[run.PG,port]+([old] if old else [])
for q in P:
    z=Conn(q); db=f"setops_{seed}"; z.simple("DROP DATABASE IF EXISTS "+db+" WITH (FORCE)"); z.simple("CREATE DATABASE "+db); c=Conn(q,db,timeout=30)
    for s in S:
        for w in c.simple(s): assert not w[2],(q,s,w)
    c.simple("SET max_parallel_workers_per_gather = 0"); c.simple("SET statement_timeout = 5000"); L.append((z,c))
a,b=L[0][1],L[1][1]; o=L[2][1] if old else None
CN={"n":["n","n","n","n + 0.0","n::numeric(6,1)","round(n, 1)","k::numeric","k","1.0"],"c":["c","c","c","c::char(6)","v::char(4)","'a'::char(3)","c::text","v"],"v":["v","v","v","v::varchar(9)","v::text","c","'a'::text"],"f":["f","f","-f","n::float8","k"],"i":["i","i","i * 1","'24 hours'::interval","justify_hours(i)"],"d":["d","d","d::timestamp(1)","d::date","d + interval '0'"],"k":["k","k","id","k::bigint","n","k + 0"]}
CO={"n":["{}::text = '1.0'","scale({}) = 1","{} = 1","{}::text LIKE '%0'","{} IN (1, 2)"],"c":["{} = 'a'","octet_length({}) > 2","{}::text = 'a'","{} > 'a'"],"v":["{} = 'a'","length({}) = 1","{} || 'x' = 'ax'"],"f":["{}::text = '-0'","{} = 0","{} > 0"],"i":["{}::text = '1 day'","{} = '1 day'","{} > '1 day'"],"d":["{} = '2026-01-01'","extract(day FROM {}) = 1","{} > '2026-01-01'"],"k":["{} = 1","{} > 1","{}::text = '1'"]}
KC=["{} = 1","{} > 1","{} <> 2","{} IS NOT NULL"]; SO=["x","y","x","y","p","p2","ua","ub","un","ue","uc","un3","vp","vs"]
ops=lambda: r.choice(["EXCEPT","EXCEPT ALL","INTERSECT","INTERSECT","INTERSECT ALL","UNION","UNION","UNION ALL","UNION ALL","UNION ALL"])
def src():
    t=r.choice(SO)
    if r.random()<.8: return t
    cols=r.sample(A.split(", "),8); cl=", ".join(cols); extra=r.choice(["","1::bigint q, ","NULL::text q, "]); other=r.choice(["","2 q, ","'z' q, "]) if extra else ""
    if extra and not other: other="NULL q, "
    return f"(SELECT {extra}{cl} FROM {t} UNION ALL SELECT {other}{cl} FROM {r.choice(SO)}) w"
def leaf(k):
    e=r.choice(CN[k]); t=src(); w=r.choice(["","",""," WHERE k < 3"," WHERE id % 2 = 1"]); p=r.random(); z="k z"
    if p<.70: return f"SELECT {e} v, {z} FROM {t}{w}"
    if p<.77: return f"SELECT DISTINCT {e} v, {z} FROM {t}{w}"
    if p<.81: return f"(SELECT DISTINCT ON (k) {e} v, {z} FROM {t}{w} ORDER BY k, id, n::text, c, i::text, f::text, v)"
    if p<.84: return f"(SELECT {e} v, {z} FROM {t}{w} ORDER BY id, n::text, c, i::text, f::text, v, k LIMIT 2)"
    if p<.88: return f"SELECT {e} v, (count(*) OVER (PARTITION BY k))::int z FROM {t}{w}"
    if p<.90: return f"SELECT v, 1 z FROM (SELECT {e} v, row_number() OVER (PARTITION BY k) FROM {t}{w}) s"
    if p<.93: return f"SELECT s.v, s.z FROM ({tree(k,1)}) s"
    if p<.97: return f"SELECT s.v, s.z FROM ({leaf(k)}) s"
    return f"SELECT {k} v, max(k) z FROM {t}{w} GROUP BY {k}"
def tree(k,d):
    if d==0: return leaf(k)
    l,q=tree(k,d-1 if r.random()<.5 else 0),tree(k,d-1 if r.random()<.5 else 0); return f"({l}) {ops()} ({q})"
def place(P):
    i=next((i for i,l in enumerate(P) if re.search(r"SetOp|Append|Unique|HashAggregate",l)),0); return "above" if any("Filter:" in l for l in P[:i]) else "in"
n=collections.Counter(); end=time.time()+secs; shown=collections.Counter(); most=int(os.environ.get("SHOWN","3"))
while time.time()<end:
    k=r.choice("nncvfidk"); w=r.choice(CO[k]).format("s.v")
    if r.random()<.35: w+=r.choice([" AND "," AND "," OR "])+r.choice(KC).format("s.z")
    q=f"SELECT s.v::text, s.z FROM ({tree(k,r.choice([1,1,2,3]))}) s WHERE {w}"
    X,Y=run.answer(a.simple(q)),run.answer(b.simple(q)); n["asked"]+=1; n["with rows"]+=bool(X[1]); n["errors"]+=bool(X[0])
    if X[0] and X[0]==Y[0]: continue
    pa,pb=[[l[0] for l in run.answer(c.simple("EXPLAIN (COSTS OFF) "+q))[1]] for c in (a,b)]; A1,B1=place(pa),place(pb); rows=X[0]!=Y[0] or sorted(map(str,X[1]))!=sorted(map(str,Y[1]))
    if A1!=B1: n["place differs"]+=1
    if rows: n["rows differ"]+=1; n["rows differ, other count"]+=len(X[1])!=len(Y[1])
    if not (rows or A1!=B1): continue
    was=""
    if o:
        Z=run.answer(o.simple(q)); pc=[l[0] for l in run.answer(o.simple("EXPLAIN (COSTS OFF) "+q))[1]]
        if rows and Z[0]==X[0] and sorted(map(str,Z[1]))==sorted(map(str,X[1])): n["rows right before"]+=1; was+=" ROWS RIGHT BEFORE"
        if A1!=B1 and place(pc)==A1: n["place right before"]+=1; was+=" PLACE RIGHT BEFORE"
    kind="place "+A1+"->"+B1 if A1!=B1 else "rows"
    if shown[kind]<most: shown[kind]+=1; print("--",kind,was,"|",q,"\n   18.6",X[0],X[1][:4],"ours",Y[0],Y[1][:4])
print(port,seed,dict(n))
for z,c in L: c.close(); z.simple(f"DROP DATABASE setops_{seed} WITH (FORCE)")

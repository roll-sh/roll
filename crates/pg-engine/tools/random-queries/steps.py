#!/usr/bin/env python3
"""Single long steps, each ended in every phase of its run: steps.py <port> [<rows>] [<part>/<parts>] [keep] [only=<name> ..]

Scans, sorts, groupings, joins, windows, functions over large values, index builds and changes of a large table (2 million rows;
`keep`: the one an earlier call made). A step runs once with 4 s at most, then with a statement_timeout of 3, 30, 60 and 90 % of what it
took. For each: the longest it went on after its timeout, how long it takes whole, and (time after the timeout, timeout in ms) where that is
over 0.4 s. obey.py tells short statements to end; what runs long before its next look shows here. Parts can run beside each other."""
import os, sys, time
from pgc import Conn,Gone
port=int(sys.argv[1]); N=int(sys.argv[2]) if len(sys.argv)>2 else 2000000; part,parts=map(int,sys.argv[3].split("/")) if len(sys.argv)>3 else (0,1)
db="big"
def ans(r):
    for t,rows,code,msg in r:
        if code: return code+" "+msg[:60]
    return "ended"
if part==0 and "keep" not in sys.argv:
    a=Conn(port); a.simple(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)"); a.simple(f"CREATE DATABASE {db}"); c=Conn(port,db,timeout=60)
    for q in (f"CREATE TABLE b AS SELECT i AS id, i % 1000 AS a, (i::bigint * 7919 % {N})::int AS r, md5(i::text) AS s, (i % 977)::numeric / 7 AS n FROM generate_series(1,{N}) i","CREATE TABLE e AS SELECT * FROM b LIMIT 0","ANALYZE b"):
        x=ans(c.simple(q)); print("made",x) if x!="ended" else None
    c.close()
    if parts>1: sys.exit()
P="SET max_parallel_workers_per_gather = 2; "; S="SET max_parallel_workers_per_gather = 0; "
Q=[("par filter none",P+"SELECT count(*) FROM b WHERE s = 'x'"),("ser filter none",S+"SELECT count(*) FROM b WHERE s = 'x'"),("filter none, rows",S+"SELECT * FROM b WHERE s LIKE '%zzz%'"),("par filter rows",P+"SELECT * FROM b WHERE s LIKE '%zzz%'"),
("sort int",S+"SELECT * FROM b ORDER BY r OFFSET 100000000"),("sort text",S+"SELECT * FROM b ORDER BY s OFFSET 100000000"),("sort text one col",S+"SELECT s FROM b ORDER BY s OFFSET 100000000"),("sort big mem",S+"SET work_mem='900MB'; SELECT * FROM b ORDER BY s, r OFFSET 100000000"),("sort numeric",S+"SET work_mem='900MB'; SELECT n FROM b ORDER BY n, s OFFSET 100000000"),("par sort",P+"SELECT * FROM b ORDER BY s OFFSET 100000000"),
("hash agg",S+"SELECT r, count(*) FROM b GROUP BY r OFFSET 100000000"),("par hash agg",P+"SELECT r, count(*) FROM b GROUP BY r OFFSET 100000000"),("agg one",S+"SELECT sum(r), avg(n) FROM b"),("par agg one",P+"SELECT sum(r), avg(n) FROM b"),("agg distinct",S+"SELECT count(DISTINCT s) FROM b"),("ordered agg",S+"SELECT string_agg(s, ',' ORDER BY r) FROM b"),("percentile",S+"SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY r) FROM b"),("array_agg unnest",S+"SELECT count(*) FROM unnest((SELECT array_agg(s) FROM b)) x"),
("hash join",S+"SELECT count(*) FROM b x JOIN b y ON x.r = y.id"),("par hash join",P+"SELECT count(*) FROM b x JOIN b y ON x.r = y.id"),("hash join none",S+"SELECT count(*) FROM b x JOIN b y ON x.s = y.s || 'q'"),("hash one key",S+"SET work_mem='900MB'; SELECT count(*) FROM (SELECT 1 AS k, r FROM b) x JOIN (SELECT 1 AS k, r FROM b) y ON x.k = y.k AND x.r + y.r < 0"),("merge join",S+"SET enable_hashjoin=off; SELECT count(*) FROM b x JOIN b y ON x.s = y.s"),("merge dup",S+"SET enable_hashjoin=off; SET enable_nestloop=off; SELECT count(*) FROM b x JOIN b y ON x.a = y.a AND x.r+y.r < 0"),("nest loop",S+"SELECT count(*) FROM b x JOIN b y ON x.r + y.r < 0"),("anti join",S+"SELECT count(*) FROM b x WHERE NOT EXISTS (SELECT 1 FROM b y WHERE y.s = x.s)"),("not in",S+"SELECT count(*) FROM b x WHERE r NOT IN (SELECT id FROM b)"),
("window",S+"SELECT * FROM (SELECT sum(r) OVER (ORDER BY id ROWS BETWEEN 100000 PRECEDING AND CURRENT ROW EXCLUDE TIES) AS q FROM b) z WHERE q < 0"),("window part",S+"SELECT * FROM (SELECT count(*) OVER () AS q FROM b) z WHERE q < 0"),("window max frame",S+"SELECT * FROM (SELECT max(s) OVER (ORDER BY id ROWS BETWEEN 100000 PRECEDING AND 10 PRECEDING) AS q FROM b) z WHERE q < ''"),("distinct",S+"SELECT DISTINCT s FROM b OFFSET 100000000"),("except",S+"SELECT s FROM b EXCEPT SELECT s FROM b"),("union",S+"SELECT s FROM b UNION SELECT s FROM b OFFSET 100000000"),("rollup",S+"SELECT count(*) FROM (SELECT a, r FROM b GROUP BY ROLLUP (a, r)) x WHERE a < 0"),("cte mat",S+"WITH c AS MATERIALIZED (SELECT * FROM b) SELECT count(*) FROM c WHERE s = 'x'"),("recursive",S+"WITH RECURSIVE t AS (SELECT 1 AS n UNION SELECT n % 5000000 + 1 FROM t) SELECT count(*) FROM t"),
("series",S+"SELECT count(*) FROM generate_series(1, 300000000) g"),("series filter",S+"SELECT * FROM generate_series(1, 300000000) g WHERE g < 0"),("series array",S+"SELECT cardinality(array_agg(g)) FROM generate_series(1, 20000000) g"),("repeat regexp",S+"SELECT regexp_replace(repeat('ab ', 5000000), '(a)(b)', '\\2\\1', 'g') = ''"),("regexp back",S+"SELECT repeat('a', 5000) ~ '^(a+)+\\1b$'"),("numeric pow",S+"SELECT length((3::numeric ^ 60000)::text), length(factorial(30000)::text)"),("numeric exp",S+"SELECT length(exp(5000::numeric(20,10))::text), sqrt(2::numeric(1000,900))"),("replace",S+"SELECT length(replace(repeat('ab', 50000000), 'a', 'cd'))"),("split unnest",S+"SELECT count(*) FROM string_to_table(repeat('a,', 20000000), ',')"),("levenshtein like",S+"SELECT repeat('a', 100000) LIKE repeat('%a', 3000) || 'b'"),("json",S+"SELECT length(jsonb_agg(b)::text) FROM b"),("json parse",S+"SELECT jsonb_array_length(('[' || repeat('{\"a\":[1,2,3]},', 3000000) || '1]')::jsonb)"),("md5 big",S+"SELECT md5(repeat('a', 900000000))"),("array sort",S+"SELECT cardinality(array_sort((SELECT array_agg(s) FROM b)))"),("tsvector",S+"SELECT length(to_tsvector('english', (SELECT string_agg(s, ' ') FROM b LIMIT 1)))"),
("insert select",S+"INSERT INTO e SELECT * FROM b"),("ctas",S+"CREATE TABLE q AS SELECT * FROM b"),("update",S+"UPDATE b SET a = a + 1"),("update none",S+"UPDATE b SET a = 1 WHERE s = 'x'"),("delete",S+"DELETE FROM b WHERE r > 0"),("delete none",S+"DELETE FROM b WHERE s = 'x'"),("index int","CREATE INDEX i1 ON b (r)"),("index text","CREATE INDEX i2 ON b (s)"),("index expr","CREATE INDEX i3 ON b (lower(s))"),("index partial none","CREATE INDEX i4 ON b (r) WHERE s = 'x'"),("unique","ALTER TABLE b ADD PRIMARY KEY (id)"),("index gin","CREATE INDEX i5 ON b USING gin (string_to_array(s, 'a'))"),("index brin","CREATE INDEX i6 ON b USING brin (r)"),("index hash","CREATE INDEX i7 ON b USING hash (s)"),("index gist","CREATE INDEX i8 ON b USING gist (point(r, a))"),("vacuum","VACUUM b"),("vacuum full","VACUUM FULL b"),("analyze","ANALYZE b"),("alter type","ALTER TABLE b ALTER a TYPE bigint"),("check","ALTER TABLE b ADD CHECK (r >= 0)"),("not null","ALTER TABLE b ALTER s SET NOT NULL"),("add col","ALTER TABLE b ADD COLUMN z float DEFAULT random()"),("foreign key","ALTER TABLE b ADD FOREIGN KEY (id) REFERENCES b (id)"),("matview","CREATE MATERIALIZED VIEW m AS SELECT * FROM b"),("copy out","COPY b TO '/dev/null'"),("plpgsql loop","DO $$ BEGIN LOOP END LOOP; END $$"),("plpgsql query","DO $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM b WHERE s = 'x' LOOP END LOOP; END $$"),("sql recursion",S+"SELECT sum((SELECT max(y.r) FROM b y WHERE y.id < x.id)) FROM b x"),
]
only=[x[5:] for x in sys.argv if x.startswith("only=")]
c=Conn(port,db,timeout=20); late=0
def go(st,q,ms):
    """(seconds the statement took, how it ended); rolled back"""
    global c
    try:
        c.simple("ROLLBACK"); c.simple("RESET ALL"); [c.simple(x) for x in st]; c.simple("BEGIN") if "VACUUM" not in q else None; c.simple(f"SET statement_timeout = {ms}"); t=time.time(); r=ans(c.simple(q)); d=time.time()-t; c.simple("ROLLBACK"); return d,r
    except Gone as e: c.close(); c=Conn(port,db,timeout=20); return time.time()-t,"GONE "+str(e)
T0=time.time()
for i,(name,q) in enumerate(Q):
    if i%parts!=part%parts or only and name not in only: continue
    if time.time()-T0>42: print("LEFT",name,flush=True); continue
    *st,q=q.split("; ") if not q.startswith("DO ") else [q]
    d,r=go(st,q,4000); whole=d if r=="ended" else 4.; res=[]
    if not r.startswith(("ended","57014")): print(f"        {name:20} {r}",flush=True); continue
    if r!="ended": res.append((round(d-4,2),4000))
    for f in (.03,.3,.6,.9):
        ms=max(1,int(whole*1000*f)); d,r=go(st,q,ms); res.append((round(d-ms/1000,2),ms) if r!="ended" else (round(d-ms/1000,2),ms,"ended"))
    worst=max(x[0] for x in res); late+=worst>1
    print(f"{worst:6.2f} s  {name:20} whole {whole:5.2f}  {res if worst>.4 else ''}",flush=True)
print("part",part,"done, over 1 s:",late)

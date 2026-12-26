#!/usr/bin/env python3
"""functions.py <18.6's port> <engine's port>: every function of 18.6's pg_catalog is called with NULLs on both; those only the
engine doesn't know, or refuses as not supported, one a line: error, signature. With --names: the names, for random-queries/missing-functions.txt."""
import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "random-queries"))
sys.dont_write_bytecode = True
from pgc import Conn, Gone

args = [a for a in sys.argv[1:] if a != "--names"]
if len(args) != 2:
    sys.exit(__doc__)
pg, en = (Conn(int(p)) for p in args)
rows = pg.simple("""SELECT p.proname, p.prokind, quote_ident(p.proname), coalesce((SELECT string_agg(format_type(t, NULL), '|' ORDER BY n) FROM unnest(p.proargtypes) WITH ORDINALITY a(t, n)), ''), p.provariadic <> 0
    FROM pg_proc p WHERE pronamespace = 'pg_catalog'::regnamespace AND prokind IN ('f', 'a', 'w') AND proname !~ '^(pg_(sleep|reload|terminate|cancel|switch|promote|rotate|log_|create|drop|backup|start|stop|wal_replay|copy_|logical|replication|sync|import)|lo_|binary_upgrade)'
    AND NOT EXISTS (SELECT FROM unnest(proargtypes || prorettype) t JOIN pg_type y ON y.oid = t WHERE typtype = 'p' AND typname IN ('internal', 'cstring', 'trigger', 'event_trigger', 'language_handler', 'index_am_handler', 'table_am_handler', 'fdw_handler', 'tsm_handler', 'any', 'anyelement', 'anyarray', 'anynonarray', 'anyenum', 'anyrange', 'anymultirange', 'anycompatible', 'anycompatiblearray', 'anycompatiblenonarray', 'anycompatiblerange', 'anycompatiblemultirange', 'record'))
    ORDER BY 1, 4""")[0][1]
n, names = 0, []
for name, kind, q, types, variadic in rows:
    if kind == "a" and name in ("rank", "dense_rank", "percent_rank", "cume_dist", "percentile_disc", "percentile_cont", "mode"):
        continue
    sql = f"SELECT pg_catalog.{q}({', '.join(f'NULL::{t}' for t in types.split('|') if t)}){' OVER ()' if kind == 'w' else ''}"
    out = []
    for c in (pg, en):
        try:
            r = c.simple(sql)[-1]
            out.append((r[2], r[3]))
        except Gone as e:
            sys.exit(f"{sql}: {e}")
    n += 1
    if out[0][0] != out[1][0] and out[1][0] in ("42883", "0A000", "XX000"):
        names.append(name)
        if "--names" not in sys.argv:
            print(out[1][0], f"{name}({types.replace('|', ', ')})", "" if out[1][0] == "42883" else out[1][1][:100])
print("\n".join(sorted(set(names))) if "--names" in sys.argv else f"{len(names)} of {n} functions")

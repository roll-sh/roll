"""gin.py <engine port> <18.6 port> <seconds> <seed>: random GIN, GiST, SP-GiST and BRIN indexes of one to three columns, random conditions on them: ours by the index,
ours by the table, 18.6 by the table; some asked in a transaction with writes of its own, some behind a changed table."""
import sys, random, time, collections; sys.dont_write_bytecode = True
from conn import Conn
US, PG, SECS, SEED = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), int(sys.argv[4]); DB = f'gn{US}_{SEED}'; r = random.Random(SEED); C = {}
T = ['a', 'A', 'b', 'B', 'a ', 'ab', 'é', 'e\u0301', '', 'abc', 'ABC', 'xabcx']; W = ['a', 'b', 'c', 'A', 'B', 'a ', 'é', 'e\u0301', 'ab']
arr = lambda pool: '{' + ','.join(r.choice(pool) for _ in range(r.randint(0, 3))) + '}'; q = lambda x: '"' + x.replace('"', '\\"') + '"'
def js(d=0): return r.choice(['1', '1.0', 'null', 'true', q(r.choice(W)), q('a')]) if d > 1 or r.random() < .3 else '{' + ', '.join(f"{q(r.choice(W[:5]))}: {js(d + 1)}" for _ in range(r.randint(0, 2))) + '}' if r.random() < .6 else '[' + ', '.join(js(d + 1) for _ in range(r.randint(0, 2))) + ']'
def tsq(): return r.choice(['a', 'b', 'a & b', 'a | c', '!a', 'a:*', 'a <-> b', 'a:A', '(a | b) & !c', 'ab & a', ''])
eqs = ['=', '<', '<=', '>', '>=']; AR = ['@>', '&&', '<@', '=', '@>', '&&']; RG = ['&&', '@>', '<@', '=', '<<', '>>', '&<', '&>', '-|-']
rng = lambda: r.choice(['[1,5)', '[1,4]', '[2,3)', '[5,9)', 'empty', '(,3)', '[7,)', '(,)'])
COLS = {'ia': ('int[]', lambda: arr(['1', '2', '3', 'NULL', '4']), {'gin': AR}), 'ta': ('text[]', lambda: arr([q(x) for x in W] + ['NULL']), {'gin': AR}), 'tci': ('text[] COLLATE ci', lambda: arr([q(x) for x in W]), {'gin': AR}), 'na': ('numeric[]', lambda: arr(['1', '1.0', '2', 'NaN', '0', '-0.0']), {'gin': AR}),
 'fa': ('float8[]', lambda: arr(['1', '0', '-0', 'NaN', '2']), {'gin': AR}), 'ba': ('bpchar[]', lambda: arr([q(x) for x in W]), {'gin': AR}), 'j': ('jsonb', js, {'gin': ['@>', '?', '@>', '@?', '@@j'], 'gin jsonb_path_ops': ['@>', '@?']}), 'v': ('tsvector', lambda: ' '.join(r.choice(['a', 'b', 'c', 'ab', 'a:1A', 'b:2']) for _ in range(r.randint(0, 3))), {'gin': ['@@'], 'gist': ['@@']}),
 'i': ('int', lambda: str(r.randint(0, 6)), {'gin': eqs, 'gist': eqs, 'brin': eqs}), 't': ('text', lambda: r.choice(T), {'gin': eqs, 'gist': eqs, 'spgist': eqs, 'brin': eqs, 'gin gin_trgm_ops': ['~~', '=', '%', '~~*', '~'], 'gist gist_trgm_ops': ['~~', '=', '%', '~~*']}), 'ci': ('text COLLATE ci', lambda: r.choice(T), {'gin': eqs, 'gist': eqs, 'spgist': eqs, 'brin': eqs}), 'en': ('text COLLATE "en-x-icu"', lambda: r.choice(T), {'gin': eqs, 'gist': eqs, 'spgist': eqs, 'brin': eqs, 'gin gin_trgm_ops': ['~~', '=', '~~*']}),
 'n': ('numeric', lambda: r.choice(['1', '1.0', '2', 'NaN', '0']), {'gin': eqs, 'gist': eqs, 'brin': eqs}), 'r': ('int4range', rng, {'gist': RG, 'spgist': RG}), 'p': ('point', lambda: f'({r.randint(0, 4)},{r.randint(0, 4)})', {'gist': ['<@b', '~=', '<<'], 'spgist': ['<@b', '~=', '<<']}), 'b': ('box', lambda: '({},{}),({},{})'.format(*(r.randint(0, 5) for _ in range(4))), {'gist': ['&&', '@>', '<@', '~='], 'spgist': ['&&', '@>', '<@', '~=']}), 'c': ('bpchar', lambda: r.choice(T), {'gin': eqs, 'gist': eqs, 'brin': eqs}), 'iv': ('interval', lambda: r.choice(['1 day', '24 hours', '1 month', '30 days', '2 days']), {'gin': eqs, 'gist': eqs}), 'ip': ('inet', lambda: r.choice(['10.0.0.1', '10.0.0.0/8', '10.1.0.0/16', '::1']), {'gin': eqs, 'gist': eqs, 'gist inet_ops': ['&&', '<<', '>>='], 'spgist': ['&&', '<<', '>>=']})}
lit = lambda x: "'" + x.replace("'", "''") + "'"
def cond(c, how):
    ty, gen, ops = COLS[c]; op = r.choice(ops[how]); x = 'NULL' if r.random() < .03 else None; base = ty.split(' ')[0]; co = r.choice(['', '', '', ' COLLATE ci', ' COLLATE "C"', ' COLLATE "en-x-icu"']) if base in ('text', 'bpchar', 'text[]') else ''
    if base == 'jsonb' and op == '?': return r.choice([f"j ? {lit(r.choice(W[:5]))}", f"j ?| {lit(arr([q(x) for x in W[:5]]))}", f"j ?& {lit(arr([q(x) for x in W[:5]]))}"])
    if op == '@?': return f"j @? {lit(r.choice(['$.a', '$.a.b', '$[*] ? (@ == 1)', '$.**.a', '$.a ? (@ > 0)']))}"
    if op == '@@j': return f"j @@ {lit(r.choice(['$.a == 1', '$.a > 0', '$[*] == 1']))}"
    if op == '@@': return f"v @@ {lit(tsq())}::tsquery"
    if op == '<@b': return f"p <@ {lit(COLS['b'][1]())}::box"
    if op in ('~~', '~~*'): return f"{c} {op} {lit(r.choice(['%ab%', 'a%', '%abc%', '%', 'A%', '%b_x%']))}{co}"
    if base == 'text' and op != '=' and op != '%' and r.random() < .1: return f"starts_with({c}, {lit(r.choice(T))}{co})"
    v = x or lit(gen()) + ('::' + base if base not in ('text',) else ''); cq = r.choice([f"{c} {op} {v}{co}", f"{c} {op} {v}{co}", f"{c} = ANY (ARRAY[{lit(gen())}, {lit(gen())}]::{base}[])" if op == '=' and '[' not in base else f"{c} {op} {v}{co}", f"{c} IS NULL" if r.random() < .2 else f"{c} {op} {v}{co}"])
    return cq if op not in TURN or r.random() < .7 or ' IS NULL' in cq or 'ANY' in cq else f"{v}{co} {TURN[op]} {c}"
TURN = {'=': '=', '&&': '&&', '@>': '<@', '<@': '@>', '<': '>', '>': '<', '<=': '>=', '>=': '<='}
for p in (US, PG):
    c = Conn(p); c.q(f"DROP DATABASE IF EXISTS {DB} WITH (FORCE)", 60); assert not c.q(f"CREATE DATABASE {DB} TEMPLATE template0 LOCALE 'C'", 60); c.close(); c = C[p] = Conn(p, DB)
    for s in ('btree_gin', 'btree_gist', 'pg_trgm'): c.q(f"CREATE EXTENSION {s}", 60)
    c.q("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); SET client_min_messages = error")
n = collections.Counter(); end = time.time() + SECS; shown = collections.Counter(); INDEX = "SET enable_seqscan = off"; HEAP = "SET enable_seqscan = on; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off"
def rows(k): return 'VALUES ' + ', '.join('(' + ', '.join([str(k + i)] + [('NULL' if r.random() < .04 else lit(g())) for _, g, _ in COLS.values()]) + ')' for i in range(60))
while time.time() < end:
    w = [rows(0), rows(100)]
    for p in C: x = C[p].q("DROP TABLE IF EXISTS g; CREATE TABLE g(id int, " + ', '.join(f"{c} {v[0]}" for c, v in COLS.items()) + ')'); assert not x, x; [C[p].q(f"INSERT INTO g {y}") for y in w]
    for _ in range(12):
        m = r.choice(('gin', 'gin', 'gin', 'gist', 'spgist', 'brin')); have = [(c, h) for c, v in COLS.items() for h in v[2] if h.split(' ')[0] == m]; k = r.sample(have, 1 if m == 'spgist' else r.choice((1, 2, 2, 3))); ix = f"CREATE INDEX i ON g USING {m} ({', '.join(c + ' ' + ' '.join(h.split(' ')[1:]) for c, h in k)})" + r.choice(('', '', ' WHERE id > 20'))
        for p in C: C[p].q('DROP INDEX IF EXISTS i')
        a, b = C[US].q(ix), C[PG].q(ix)
        if a or b: n['no index'] += 1; (a != b and shown[ix] == 0) and print('index', ix, a, b); continue
        n['indexes'] += 1; own = r.random() < .3
        for p in C:
            if own: C[p].q("BEGIN")
        if r.random() < .5:
            ch = r.choice(["DELETE FROM g WHERE id % 7 = 3", "UPDATE g SET id = id WHERE id % 5 = 1", f"INSERT INTO g {rows(300)}", "UPDATE g SET ta = tci, tci = ta WHERE id % 3 = 0"])
            # (Ours has its structure before the change; one that fails mustn't end the transaction.)
            C[US].q(INDEX); own and C[US].q('SAVEPOINT w'); x = C[US].q(f"SELECT count(*) FROM g WHERE {cond(*k[0])}")
            if own and x and x[0].startswith('ERR'): C[US].q('ROLLBACK TO w')
            for p in C: C[p].q(ch)
        for _ in range(14):
            cs = [cond(*r.choice(k)) for _ in range(r.choice((1, 2, 2, 3)))] + (['id > 20'] if 'WHERE' in ix else []); sql = f"SELECT id FROM g WHERE {' AND '.join(cs)} ORDER BY id"; out = []
            for p, s in ((US, INDEX), (US, HEAP), (PG, HEAP)): 
                if own: C[p].q('SAVEPOINT s')
                C[p].q('RESET ALL; ' + s); out.append(C[p].q(sql))
                if out[-1] and out[-1][0].startswith('ERR') and own: C[p].q('ROLLBACK TO s')
            n['questions'] += 1; e = [x and x[0].startswith('ERR') for x in out]; n['with rows'] += bool(out[2]) and not e[2]
            C[US].q('RESET ALL; ' + INDEX); pl = C[US].q('EXPLAIN (COSTS OFF) ' + sql); n['by the index'] += any(' on i' in x or ' i ' in x for x in pl)
            if out[0] != out[1] or out[1] != out[2]:
                k2 = ('index ' if out[0] != out[1] else '') + ('table ' if out[1] != out[2] else '') + ('an error' if any(e) else 'rows'); n[k2] += 1
                if shown[k2] < 6: shown[k2] += 1; print('==', k2, ix, '|', sql, '\n  ', str(out[0])[:150], '\n  ', str(out[1])[:150], '\n  ', str(out[2])[:150], flush=True)
        for p in C:
            if own: C[p].q(r.choice(('COMMIT', 'COMMIT')))
print(dict(n))
for p in C: C[p].close(); Conn(p).q(f"DROP DATABASE {DB} WITH (FORCE)", 60)

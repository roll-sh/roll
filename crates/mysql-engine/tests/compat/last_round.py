#!/usr/bin/env python3
"""The last round on quotients in changes, before roll mysql is switched on: which statements are asked of MySQL 8.4.13 and of ours.

python3 last_round.py <directory>    writes last_round_0.sql … last_round_11.sql and prints how many changes they hold.

The plan was fixed on 2026-12-29, before the commit it judges was there. What it doesn't cover goes to the known differences.

What is judged: the rows a DELETE, an UPDATE or an INSERT … SELECT takes, and what it stores. Each statement runs in a transaction
that is rolled back, and what it left is read before that. Warnings and what a SELECT shows aren't judged.

How a value is given: written out, and the same statement with every constant sent over the binary protocol as a number, as a text and as a
double (compat's params mode). A sent statement is right if it does what MySQL does with it sent, or, where MySQL's sent form loses
value (it cuts a quotient to the places of another argument), what MySQL does with it written.

The tables: t has 1,000 rows and r 200, with statistics, so that MySQL's plan is one of a table in use. Every fiftieth row of t has a NULL
above or below the line (not a 0 below: MySQL refuses the whole change then, 1365), so each statement with a column on its left also has
a NULL there. Of the subqueries one is empty, one is empty for some rows, and three have a NULL.

Part 1, every operator x every left side x every subquery, in three places:                    10 x 9 x 16 x 3 = 4,320
Part 2, every operator in the other 11 places, for two left sides and four subqueries:         10 x 11 x 2 x 4 = 880, less 50 with HAVING, which
                                                                                               can't name n / k or a correlated subquery's column
Part 3, joins and EXISTS on a quotient, 9 left sides x 4 forms x 2 kinds of change:            72
Part 4, what is stored, 14 quotients x 5 ways into a table with a column of each kind:         70

Not covered: tables of a few rows, more than one quotient condition in a statement, row values, window functions and HAVING in the subquery,
stored programs, what a prepared statement does when it runs again with values of another type.
"""
import os
import sys

SCRIPTS = 12
OPERATORS = ['IN', 'NOT IN', '= ANY', '<> ALL', '= ALL', '<> ANY', '<= ALL', '> ALL', '< ANY', '>= ANY']
LEFT = [
    '1 / 3',
    't.n / t.k',
    't.n / t.k * 1',
    'COALESCE(t.n / t.k, 0)',
    'IF(t.id > 0, 1 / 3, 5.5)',
    'IF(1 = 1, 1 / 3, 5.5)',
    'CASE WHEN t.id > 0 THEN t.n / t.k ELSE 2.5 END',
    '0.3333',
    't.c9',
]
SUBQUERIES = [
    'SELECT r.n / r.k FROM r WHERE r.id < 7',
    'SELECT r.c9 FROM r WHERE r.id < 7',
    'SELECT r.c4 FROM r WHERE r.id < 7',
    'SELECT r.d FROM r WHERE r.id < 7',
    'SELECT DISTINCT r.n / r.k FROM r WHERE r.id < 7',
    'SELECT r.n / r.k FROM r WHERE r.id < 7 GROUP BY r.n / r.k',
    'SELECT r.n / r.k FROM r WHERE r.id < 7 UNION SELECT r.c6 FROM r WHERE r.id < 7',
    'SELECT r.n / r.k FROM r WHERE r.g = t.g AND r.id < 60',
    'SELECT r.n / r.k FROM r WHERE r.id < t.g + 2',
    'SELECT x FROM (SELECT DISTINCT r.n / r.k x FROM r WHERE r.id < 7) y',
    'SELECT MAX(r.n / r.k) FROM r WHERE r.id < 7',
    'SELECT r.n / r.k FROM r WHERE r.id = 1',
    # With a NULL (row 61), with none at all, and with none for some of t's rows and a NULL for others.
    'SELECT r.n / r.k FROM r WHERE r.id < 7 OR r.id = 61',
    'SELECT r.c9 FROM r WHERE r.id < 7 OR r.id = 61',
    'SELECT r.n / r.k FROM r WHERE r.id < 0',
    'SELECT r.n / r.k FROM r WHERE r.g = t.g AND (r.id < 3 OR r.id IN (61, 62))',
]
FEW = ['DELETE FROM t WHERE {c}', 'UPDATE t SET z = 1 WHERE {c} ORDER BY id', 'UPDATE t SET z = {c}']
PLACES = FEW + [
    'DELETE FROM t WHERE {c} LIMIT 5',
    'UPDATE t SET z = 1 WHERE {c} OR id = 1',
    'UPDATE t SET z = 1 WHERE {c} AND id < 500',
    'UPDATE t SET z = IF({c}, 5, 6) WHERE id < 100',
    'DELETE FROM t WHERE NOT ({c})',
    'UPDATE t SET z = 1 WHERE ({c}) IS TRUE',
    'UPDATE t JOIN r x ON x.id = t.id AND {c} SET t.z = 1',
    'INSERT INTO took SELECT id, 1 FROM t WHERE {c}',
    'INSERT INTO took SELECT MIN(id), g FROM t GROUP BY g HAVING {c}',
    'INSERT INTO took SELECT id, CASE WHEN {c} THEN 1 ELSE 2 END FROM t WHERE id < 50',
    'INSERT INTO took SELECT a.id, b.id FROM r a LEFT JOIN t ON t.id = a.id AND {c} JOIN r b ON b.id = a.id',
]
PLACED = (['1 / 3', 't.n / t.k'], [SUBQUERIES[i] for i in (0, 4, 7, 1)])
JOINED = [
    'EXISTS (SELECT 1 FROM r WHERE r.n / r.k = {l} AND r.id < 7)',
    'NOT EXISTS (SELECT 1 FROM r WHERE r.n / r.k = {l} AND r.id < 7)',
    'EXISTS (SELECT 1 FROM r WHERE r.c9 = {l} AND r.id < 7)',
    '{l} = (SELECT r.n / r.k FROM r WHERE r.id = 1)',
]

STORED = [
    't.n / t.k', '1 / 3', '0 / 3', 'COALESCE(t.n / t.k, 0)', 'COALESCE(0 / t.k, 5)', 'IFNULL(t.n / t.k, 0.5)', 'IF(t.id > 2, t.n / t.k, 0)', 'CASE WHEN t.id > 2 THEN 1 / 3 ELSE 0.5 END',
    't.n / t.k * 3', 'ROUND(t.n / t.k, 5)', 'CAST(t.n / t.k AS DECIMAL(20,9))', 'CAST(t.c9 AS DECIMAL(20,9))', 'GREATEST(t.n / t.k, 0.1)', 'NULLIF(t.n / t.k, 0)',
]
COLUMNS = ['v', 'c4', 'c9', 'd', 'f', 'i']
WAYS = [
    'UPDATE s JOIN t ON t.id = s.id SET ' + ', '.join('s.%s = {e}' % c for c in COLUMNS),
    'INSERT INTO s SELECT t.id + 100, ' + ', '.join(['{e}'] * len(COLUMNS)) + ' FROM t WHERE t.id <= 10',
    'INSERT INTO s SELECT id + 100, x, x, x, x, x, x FROM (SELECT t.id, {e} x FROM t WHERE t.id <= 10) y',
    'INSERT INTO s WITH y AS (SELECT t.id, {e} x FROM t WHERE t.id <= 10) SELECT id + 100, x, x, x, x, x, x FROM y',
    'INSERT INTO s SELECT t.g + 100, ' + ', '.join(['MAX({e})'] * len(COLUMNS)) + ' FROM t WHERE t.id <= 10 GROUP BY t.g',
]

PAIRS = [(1, 3), (2, 3), (1, 7), (1, 2), (333333, 1000000), (7, 9), (0, 3), (5, 1), (3333, 10000), (22, 7)]


def tables():
    def t(i):
        n, k = PAIRS[i % 10] if i <= 500 else (i, 3)
        if i % 50 == 7:
            n, k = [('NULL', k), (n, 'NULL')][i // 50 % 2]
        return f'({i}, {n}, {k}, 0, {i % 6}, {n}/{k})'

    def r(i):
        n, k = PAIRS[(i - 1) % 10] if i <= 60 else ('NULL', 7) if i <= 62 else (100000000 + i, 7)
        return f'({i}, {n}, {k}, {i % 6}, {n}/{k}, {n}/{k}, {n}/{k}, {n}/{k})'

    return [
        'DROP TABLE IF EXISTS t, r, took, s',
        'CREATE TABLE t (id INT PRIMARY KEY, n INT, k INT, z INT DEFAULT 0, g INT, c9 DECIMAL(20,9))',
        'CREATE TABLE r (id INT PRIMARY KEY, n INT, k INT, g INT, c4 DECIMAL(20,4), c6 DECIMAL(20,6), c9 DECIMAL(20,9), d DOUBLE)',
        'CREATE TABLE took (id INT, w INT)',
        'CREATE TABLE s (id INT PRIMARY KEY, v VARCHAR(80), c4 DECIMAL(20,4), c9 DECIMAL(20,9), d DOUBLE, f FLOAT, i INT)',
        'INSERT INTO s (id) VALUES ' + ', '.join(f'({i})' for i in range(1, 11)),
        'INSERT INTO t (id, n, k, z, g, c9) VALUES ' + ', '.join(map(t, range(1, 1001))),
        'INSERT INTO r (id, n, k, g, c4, c6, c9, d) VALUES ' + ', '.join(map(r, range(1, 201))),
        'ANALYZE TABLE t, r',
    ]


def changes():
    for s in SUBQUERIES:
        for l in LEFT:
            for o in OPERATORS:
                for p in FEW:
                    yield p.format(c=f'{l} {o} ({s})')
    for s in PLACED[1]:
        for l in PLACED[0]:
            for o in OPERATORS:
                for p in PLACES[len(FEW):]:
                    if 'HAVING' in p and ('t.' in s or 't.' in l):
                        continue
                    yield p.format(c=f'{l} {o} ({s})')
    for l in LEFT:
        for j in JOINED:
            for p in FEW[:2]:
                yield p.format(c=j.format(l=l))
    for e in STORED:
        for w in WAYS:
            yield w.format(e=e)


def main():
    out = [tables() for _ in range(SCRIPTS)]
    count = 0
    for i, sql in enumerate(changes()):
        count += 1
        into = out[i % SCRIPTS]
        # (With a constant each: compat's params mode compares only what it can send something in.)
        if 'INTO took' in sql:
            look = 'SELECT COUNT(*), SUM(w), SUM(id) FROM took WHERE id > 0'
        elif ' s ' in sql:
            look = 'SELECT * FROM s WHERE id > 0 ORDER BY id'
        else:
            look = 'SELECT COUNT(*), SUM(id), COUNT(z), SUM(z), SUM(id * z) FROM t WHERE id > 0'
        into += ['START TRANSACTION', sql, look, 'ROLLBACK']
        # MySQL counts the rows of a DELETE down and not up again on ROLLBACK: it would plan the next for fewer.
        if sql.startswith('DELETE'):
            into.append('ANALYZE TABLE t')
    for i, statements in enumerate(out):
        with open(os.path.join(sys.argv[1], f'last_round_{i}.sql'), 'w') as f:
            f.write('-- The last round on quotients in changes: made by last_round.py, which says what it covers.\n')
            f.write(''.join(s + ';\n' for s in statements))
    print(count, 'changes')


main()

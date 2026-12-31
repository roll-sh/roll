-- An equality whose operands' collations conflict is in no class with others of its columns: nothing is concluded from the two.
CREATE DATABASE locale_ncc TEMPLATE template0 LOCALE 'C';
\c locale_ncc
CREATE TABLE t(i int, c text COLLATE "C", d text);
CREATE TABLE u(i int, p text COLLATE "POSIX", c text COLLATE "C");
-- (A merge join by such an equality fails as it is set up.)
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t JOIN u ON t.c = u.p AND (t.d COLLATE "C") = u.p;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t JOIN u ON t.c = u.p AND t.c = u.c;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t JOIN u ON t.c = u.p AND u.p = 'x';
INSERT INTO t VALUES (1, 'a', 'b'), (2, 'b', 'b');
SELECT count(*) FROM t JOIN u ON t.c = u.p AND (t.d COLLATE "C") = u.p;
INSERT INTO u VALUES (1, 'b', 'b');
SELECT count(*) FROM t JOIN u ON (t.d COLLATE "C") = u.p AND t.c = u.p;
SELECT count(*) FROM t JOIN u ON t.c = u.c AND (t.d COLLATE "C") = u.c;

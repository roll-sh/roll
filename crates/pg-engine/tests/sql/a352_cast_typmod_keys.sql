-- An expression key cast with a typmod is that key only: an index on t::char(8) holds keys cut to 8 characters, so
-- it can't answer t::bpchar (Postgres's equal() compares a cast's resulttypmod; Expr::same_as does, by its text).
SET enable_seqscan = off;
CREATE TABLE a352c_e (id int, t text, n numeric);
INSERT INTO a352c_e VALUES (1, 'e10', 1.004), (2, 'e10xxxxxxxxxx', 1.006), (3, 'e10xxxxx', 1), (4, 'e11', 2), (5, 'e10xxxxxb', 1.01);
CREATE INDEX a352c_e_x ON a352c_e ((t::char(8)));
CREATE INDEX a352c_e_n ON a352c_e ((n::numeric(10,2)));
VACUUM (ANALYZE) a352c_e;
EXPLAIN (COSTS OFF) SELECT id FROM a352c_e WHERE t::bpchar = 'e10xxxxxxxxxx';
SELECT id FROM a352c_e WHERE t::bpchar = 'e10xxxxxxxxxx';
SELECT id FROM a352c_e WHERE t::bpchar BETWEEN 'e10xxxxxa0' AND 'e10xxxxxzz' ORDER BY id;
EXPLAIN (COSTS OFF) SELECT id FROM a352c_e WHERE t::char(8) = 'e10xxxxx';
SELECT id FROM a352c_e WHERE t::char(8) = 'e10xxxxx' ORDER BY id;
EXPLAIN (COSTS OFF) SELECT id FROM a352c_e WHERE n::numeric = 1.006;
SELECT id FROM a352c_e WHERE n::numeric = 1.006;
SELECT id FROM a352c_e WHERE n::numeric(10,2) = 1.01 ORDER BY id;
RESET enable_seqscan;
-- GROUP BY a cast with another typmod is another expression (one written over the grouped one is grouped).
SELECT t::varchar FROM a352c_e GROUP BY t::varchar(5);
SELECT n::numeric(10,2) FROM a352c_e GROUP BY n::numeric(10,3);
SELECT t::varchar(5) AS v FROM a352c_e GROUP BY t::varchar ORDER BY v;
SELECT t::char(4) AS v FROM a352c_e GROUP BY t::varchar ORDER BY v;
-- (Over a conversion, not a relabeling: the typmod applied to the grouped value, 7 digits cut to 5, 1/3 to 0.33.)
SELECT (id * 1000003)::varchar(5) AS v, count(*) FROM a352c_e GROUP BY (id * 1000003)::varchar ORDER BY v;
SELECT (id / 3.0::float8)::numeric(10,2) AS v FROM a352c_e GROUP BY (id / 3.0::float8)::numeric ORDER BY v;
DROP TABLE a352c_e;

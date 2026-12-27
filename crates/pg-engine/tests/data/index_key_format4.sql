-- index_key_format4.tar.gz: run in "postgres" and in a second database "other" by roll-engine e8d5686051
-- (--max-prepared-transactions 5), then the transactions in "postgres" alone; stopped with SIGTERM. In a third
-- database "clean": CREATE TABLE plain (id int PRIMARY KEY); BEGIN; INSERT INTO plain VALUES (1); PREPARE TRANSACTION 'c1';
CREATE TYPE e AS ENUM ('z', 'm', 'a'); CREATE TYPE c AS (x e, y int);
CREATE TABLE t (id int, e e, c c, j jsonb);
INSERT INTO t VALUES (1, 'a', ROW('a', 1), '10'), (2, 'z', ROW('z', 1), '"b"'), (3, 'm', ROW('m', 1), '9'), (4, 'a', ROW('a', 1), '[1, 2]'), (5, 'z', ROW('z', 1), '{"k": 1}');
CREATE INDEX t_e ON t (e, id); CREATE INDEX t_c ON t (c, id); CREATE INDEX t_j ON t (j, id); CREATE INDEX t_id ON t (id);
CREATE INDEX t_p ON t (id) WHERE ARRAY[e] > ARRAY['m'::e];
CREATE MATERIALIZED VIEW mv AS SELECT id, e FROM t; CREATE INDEX mv_e ON mv (e, id);
CREATE TABLE arr (id int, v int[] UNIQUE); INSERT INTO arr VALUES (1, '{1,2}');
CREATE TYPE pe AS ENUM ('a', 'z', 'm'); CREATE TABLE p (id int, v pe) PARTITION BY RANGE (v);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM ('a') TO ('m'); CREATE TABLE pd PARTITION OF p DEFAULT; INSERT INTO p VALUES (1, 'a'), (2, 'z'), (3, 'm');
-- in "postgres" only:
-- BEGIN; INSERT INTO t VALUES (6, 'z', ROW('z', 9), '1'); PREPARE TRANSACTION 'p1';
-- BEGIN; CREATE TABLE made (e e); CREATE INDEX ON made (e); PREPARE TRANSACTION 'p2';

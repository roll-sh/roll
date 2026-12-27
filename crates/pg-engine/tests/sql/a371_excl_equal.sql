-- An exclusion constraint over strings: equal ones conflict whatever the index method keeps, and what is equal is the index column's collation's say.
CREATE EXTENSION btree_gist;
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
-- SP-GiST.
CREATE TABLE s(t text, EXCLUDE USING spgist (t WITH =));
INSERT INTO s VALUES ('a'), ('A'), (NULL), (NULL);
INSERT INTO s VALUES ('a');
INSERT INTO s VALUES ('b'), ('b');
INSERT INTO s VALUES ('b'), ('b') ON CONFLICT DO NOTHING;
UPDATE s SET t = 'a' WHERE t = 'b';
UPDATE s SET t = t;
SELECT * FROM s ORDER BY t COLLATE "C";
-- Under a nondeterministic collation, of the column and of the index.
CREATE TABLE g(t text COLLATE ci, EXCLUDE USING gist (t WITH =));
INSERT INTO g VALUES ('a');
INSERT INTO g VALUES ('A');
INSERT INTO g VALUES ('A'), ('b'), ('B') ON CONFLICT DO NOTHING;
UPDATE g SET t = 'A' WHERE t = 'b';
UPDATE g SET t = 'A' WHERE t = 'a';
SELECT * FROM g ORDER BY t;
CREATE TABLE gi(t text, EXCLUDE USING gist (t COLLATE ci WITH =));
INSERT INTO gi VALUES ('a'), ('b');
INSERT INTO gi VALUES ('B');
CREATE TABLE gc(t text COLLATE ci, EXCLUDE USING gist (t COLLATE "C" WITH =));
INSERT INTO gc VALUES ('a'), ('A');
INSERT INTO gc VALUES ('a');
CREATE TABLE b(t text COLLATE ci, EXCLUDE USING btree (t WITH =));
INSERT INTO b VALUES ('a'), ('A');
CREATE TABLE h(t text, EXCLUDE USING hash (t COLLATE ci WITH =));
INSERT INTO h VALUES ('a'), ('A');
CREATE TABLE x(t text COLLATE ci, EXCLUDE USING gist ((t || 'x') WITH =) WHERE (t <> 'no'));
INSERT INTO x VALUES ('a'), ('no'), ('NO'), ('No');
INSERT INTO x VALUES ('A');
CREATE TABLE sc(id int, t text, EXCLUDE USING spgist (t WITH =) DEFERRABLE INITIALLY DEFERRED);
BEGIN;
INSERT INTO sc VALUES (1, 'a'), (2, 'a');
DELETE FROM sc WHERE id = 2;
COMMIT;
INSERT INTO sc VALUES (3, 'a');
-- <>: only equal ones may stand together.
CREATE TABLE n(t text COLLATE ci, EXCLUDE USING gist (t WITH <>));
INSERT INTO n VALUES ('a'), ('A');
INSERT INTO n VALUES ('b');
-- bpchar: the trailing spaces don't count.
CREATE TABLE p(t bpchar, EXCLUDE USING gist (t WITH =));
INSERT INTO p VALUES ('a');
INSERT INTO p VALUES ('a  ');
-- A second column narrows.
CREATE TABLE r(t text COLLATE ci, r int4range, EXCLUDE USING gist (t WITH =, r WITH &&));
INSERT INTO r VALUES ('a', '[1,5)'), ('A', '[5,9)'), ('b', '[1,9)');
INSERT INTO r VALUES ('A', '[4,5)');
-- Rows that conflict already.
CREATE TABLE d(t text COLLATE ci);
INSERT INTO d VALUES ('a'), ('b'), ('A');
ALTER TABLE d ADD EXCLUDE USING gist (t WITH =);
ALTER TABLE d ADD EXCLUDE USING spgist (t COLLATE "C" WITH =);
DELETE FROM d WHERE t = 'a';
ALTER TABLE d ADD EXCLUDE USING gist (t WITH =);
-- WITHOUT OVERLAPS and PERIOD.
CREATE TABLE w(k text COLLATE ci, v int4range, PRIMARY KEY (k, v WITHOUT OVERLAPS));
INSERT INTO w VALUES ('a', '[1,5)'), ('b', '[1,5)');
INSERT INTO w VALUES ('A', '[4,8)');
INSERT INTO w VALUES ('A', '[5,8)');
CREATE TABLE wc(k text COLLATE ci, v int4range, FOREIGN KEY (k, PERIOD v) REFERENCES w (k, PERIOD v));
INSERT INTO wc VALUES ('A', '[2,7)');
INSERT INTO wc VALUES ('B', '[2,7)');
DELETE FROM w WHERE k = 'A' AND v @> 6;
-- A period of strings under the range type's collation.
CREATE TYPE cir AS RANGE (subtype = text, collation = ci);
CREATE TABLE wr(k int, v cir, PRIMARY KEY (k, v WITHOUT OVERLAPS));
INSERT INTO wr VALUES (1, '[a,C)'), (2, '[A,c)');
INSERT INTO wr VALUES (1, '[B,b]');
CREATE TABLE wrc(id int, k int, v cir, FOREIGN KEY (k, PERIOD v) REFERENCES wr (k, PERIOD v));
INSERT INTO wrc VALUES (1, 1, '[b,b]'), (2, 2, '[B,B]');
INSERT INTO wrc VALUES (3, 1, '[b,c]');
UPDATE wrc SET v = '[b,B]' WHERE id = 1;
DELETE FROM wr WHERE k = 2;
-- An enum's column beside a domain's.
CREATE TYPE en AS ENUM ('y', 'x');
CREATE DOMAIN dt AS text;
CREATE TABLE ed(id int, b en, c dt, EXCLUDE USING gist (b WITH =, c WITH =));
INSERT INTO ed VALUES (1, 'x', 'a'), (2, 'y', 'a');
UPDATE ed SET b = 'x' WHERE id = 2;
UPDATE ed SET c = 'b' WHERE id = 2;
-- Checked wherever its index is built over rows that are there: a partition attached, one the constraint reaches from above, a column's new type or
-- collation, a generated column's new expression.
CREATE TABLE pt(k int, t text, EXCLUDE USING gist (k WITH =, t WITH =)) PARTITION BY LIST (k);
CREATE TABLE pt1(k int, t text);
INSERT INTO pt1 VALUES (1, 'a'), (1, 'a');
ALTER TABLE pt ATTACH PARTITION pt1 FOR VALUES IN (1);
CREATE TABLE pw(k int, r int4range, PRIMARY KEY (k, r WITHOUT OVERLAPS)) PARTITION BY LIST (k);
CREATE TABLE pw1(k int NOT NULL, r int4range NOT NULL);
INSERT INTO pw1 VALUES (1, '[1,5)'), (1, '[2,3)');
ALTER TABLE pw ATTACH PARTITION pw1 FOR VALUES IN (1);
UPDATE pw1 SET r = 'empty';
ALTER TABLE pw ATTACH PARTITION pw1 FOR VALUES IN (1);
CREATE TABLE pq(k int, t text) PARTITION BY LIST (k);
CREATE TABLE pq1 PARTITION OF pq FOR VALUES IN (1);
INSERT INTO pq VALUES (1, 'a'), (1, 'a');
ALTER TABLE pq ADD EXCLUDE USING gist (k WITH =, t WITH =);
CREATE TABLE at(t int, u text, b int GENERATED ALWAYS AS (t * 2) STORED, EXCLUDE USING gist (b WITH =), EXCLUDE USING btree (u WITH =));
INSERT INTO at VALUES (1, 'a'), (2, 'A');
ALTER TABLE at ALTER b SET EXPRESSION AS (t / 5);
ALTER TABLE at ALTER u TYPE text COLLATE ci;
ALTER TABLE at ALTER u TYPE varchar USING 'x';
ALTER TABLE at ALTER u TYPE varchar USING u || 'x', ADD c float8 DEFAULT random();
SELECT u, b FROM at ORDER BY 1;
-- The operator is its class's, whatever the reader's search_path finds under that name.
CREATE EXTENSION citext;
CREATE TABLE ct(b citext, i int, EXCLUDE USING btree (b WITH =), EXCLUDE USING gist (i WITH =));
INSERT INTO ct VALUES ('q', 1);
CREATE SCHEMA mine;
CREATE FUNCTION mine.no(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT false';
CREATE OPERATOR mine.= (LEFTARG = int, RIGHTARG = int, FUNCTION = mine.no);
SET search_path = mine, pg_catalog;
INSERT INTO public.ct VALUES ('Q', 2);
INSERT INTO public.ct VALUES ('r', 1);
RESET search_path;
CREATE TABLE cn(b citext);
INSERT INTO cn VALUES ('q'), ('Q');
ALTER TABLE cn ADD EXCLUDE USING hash (b WITH =);
DROP SCHEMA mine CASCADE;
CREATE TABLE cg(b citext, EXCLUDE USING gist (b WITH =));
-- Many rows with one value in the first column, and ranges a statement writes itself.
CREATE TABLE mr(k int, r int4range, EXCLUDE USING gist (k WITH =, r WITH &&));
INSERT INTO mr SELECT 1, int4range(i * 2, i * 2 + 1) FROM generate_series(1, 2000) i;
INSERT INTO mr VALUES (1, '[2001,2002)'), (2, '[2000,2002)');
INSERT INTO mr VALUES (1, '[1999,2001)');
INSERT INTO mr SELECT 3, int4range(i % 700, i % 700 + 1) FROM generate_series(1, 701) i;
INSERT INTO mr SELECT 3, int4range(-i, -i + 1) FROM generate_series(1, 1000) i ON CONFLICT DO NOTHING;
INSERT INTO mr SELECT 3, int4range(i % 5000 - 500, i % 5000 - 499) FROM generate_series(1, 6000) i ON CONFLICT DO NOTHING;
SELECT k, count(*), min(lower(r)), max(upper(r)) FROM mr GROUP BY k ORDER BY k;
ALTER TABLE mr ADD c float8 DEFAULT random();
UPDATE mr SET r = int4range(lower(r) + 1, upper(r) + 1) WHERE k = 1 AND lower(r) > 3990;
ALTER TABLE mr ALTER r TYPE int4range USING int4range(lower(r) / 2, lower(r) / 2 + 1);
ALTER TABLE mr ALTER r TYPE int8range USING int8range(lower(r) * 2, lower(r) * 2 + 1);
DROP TABLE s, g, gi, gc, b, h, x, sc, n, p, r, d, wc, w, wrc, wr, ed, pt, pt1, pw, pw1, pq, at, ct, cn, mr;
DROP EXTENSION citext;
DROP TYPE en, cir;
DROP DOMAIN dt;
DROP COLLATION ci;
DROP EXTENSION btree_gist;

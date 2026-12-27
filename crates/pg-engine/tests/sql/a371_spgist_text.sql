-- Text under SP-GiST and btree_gist: every operator finds what a sequential scan finds, after each kind of write.
CREATE TABLE a371_w (id int PRIMARY KEY, t text, c text COLLATE "C", v varchar(20), n int DEFAULT 0);
INSERT INTO a371_w SELECT i, CASE WHEN i % 50 = 0 THEN NULL ELSE (ARRAY['w', 'W', 'é', 'wé', ''])[1 + i % 5] || i % 97 END, 'k' || i % 61, 'v' || i % 13 FROM generate_series(1, 2000) i;
INSERT INTO a371_w VALUES (3000, '', '', ''), (3001, chr(1114111), chr(1114111), 'v'), (3002, 'w9 ', 'k9 ', 'v9 ');
CREATE INDEX a371_w_t ON a371_w USING spgist (t);
CREATE INDEX a371_w_c ON a371_w USING spgist (c);
CREATE INDEX a371_w_v ON a371_w USING spgist (v);
CREATE INDEX a371_w_p ON a371_w USING spgist (upper(t)) WHERE n = 0;
ANALYZE a371_w;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a371_w WHERE t = 'w1';
EXPLAIN (COSTS OFF) SELECT count(*) FROM a371_w WHERE c ^@ 'k1';
CREATE FUNCTION a371_all(OUT q text, OUT n bigint, OUT s bigint) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE x text; o text; a text;
BEGIN
  FOREACH x IN ARRAY ARRAY['t', 'c', 'v'] LOOP
    FOREACH o IN ARRAY ARRAY['=', '^@', '<', '<=', '>', '>=', '~<~', '~<=~', '~>~', '~>=~'] LOOP
      FOREACH a IN ARRAY ARRAY['w1', 'k13', 'v1', 'é', '', 'zz', 'w9 '] LOOP
        q := format('%s %s %L', x, o, a);
        EXECUTE format('SELECT count(*), sum(id) FROM a371_w WHERE %I %s %L', x, o, a) INTO n, s;
        IF n > 0 THEN RETURN NEXT; END IF;
      END LOOP;
    END LOOP;
  END LOOP;
END $$;
SELECT * FROM a371_all();
-- Written since: other strings, NULLs, deletions, and a string's last row.
UPDATE a371_w SET t = 'w1', c = 'k13', v = 'v1' WHERE id % 40 = 1;
UPDATE a371_w SET t = NULL WHERE id % 40 = 2;
DELETE FROM a371_w WHERE id % 40 = 3 OR id = 3001;
UPDATE a371_w SET n = 1 WHERE id % 40 = 4;
SELECT * FROM a371_all() WHERE q ~ '= |@';
-- A transaction's own rows, and rolled back ones.
BEGIN;
INSERT INTO a371_w VALUES (4000, 'w1', 'k13', 'v1'), (4001, 'w1x', 'k13x', 'v1x');
DELETE FROM a371_w WHERE t = 'w1' AND id < 500;
SELECT * FROM a371_all() WHERE q ~ '= |@';
SAVEPOINT a;
UPDATE a371_w SET t = 'zz' WHERE t ^@ 'w1';
SELECT count(*) FROM a371_w WHERE t = 'zz';
ROLLBACK TO a;
SELECT count(*) FROM a371_w WHERE t = 'zz';
ROLLBACK;
SELECT count(*), sum(id) FROM a371_w WHERE t = 'w1' AND t ^@ 'w' AND c > 'k1';
SELECT count(*), sum(id) FROM a371_w WHERE upper(t) = 'W1' AND n = 0;
SELECT count(*), sum(id) FROM a371_w WHERE t LIKE 'w1%';
SELECT count(*), sum(a.id) FROM (VALUES ('w1'), ('w2'), (NULL)) x(k) JOIN a371_w a ON a.t = x.k;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT count(*), sum(id) FROM a371_w WHERE t = 'w1';
COMMIT;
-- Equal, but not byte for byte.
CREATE COLLATION a371_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE EXTENSION btree_gist;
CREATE TABLE a371_ci_w (id int, t text COLLATE a371_ci);
INSERT INTO a371_ci_w SELECT i, (ARRAY['w', 'W'])[1 + i % 2] || i % 97 FROM generate_series(1, 2000) i;
CREATE INDEX a371_ci_t ON a371_ci_w USING gist (t);
EXPLAIN (COSTS OFF) SELECT count(*), sum(id) FROM a371_ci_w WHERE t = 'w1';
SELECT count(*), sum(id) FROM a371_ci_w WHERE t = 'w1';
SELECT count(*), sum(id) FROM a371_ci_w WHERE t = 'W1' OR t < 'w1';
-- (Written the other way round it is the same operator under the same collation.)
SELECT count(*), sum(id) FROM a371_ci_w WHERE 'W1' = t;
SELECT count(*), sum(a.id) FROM (VALUES ('w1'), ('W2'), (NULL)) x(k) JOIN a371_ci_w a ON x.k = a.t;
DROP TABLE a371_ci_w;
DROP COLLATION a371_ci;
DROP EXTENSION btree_gist;
DROP TABLE a371_w;
DROP FUNCTION a371_all();

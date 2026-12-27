-- An aborted transaction stays aborted however many aborted after it (the engine remembered 65,536):
-- its rows come back from no index, and their places are given out once.
CREATE TABLE a371_o (id int PRIMARY KEY, p point, u int UNIQUE, n int DEFAULT 0) WITH (autovacuum_enabled = off, fillfactor = 70);
INSERT INTO a371_o SELECT i, point(i % 30, (i / 30) % 30), i FROM generate_series(1, 600) i;
CREATE INDEX a371_o_p ON a371_o USING gist (p);
CREATE TABLE a371_oh (i int);
BEGIN;
UPDATE a371_o SET p = point(p[1], p[0]), n = 7 WHERE id <= 300;
DELETE FROM a371_o WHERE id > 500;
INSERT INTO a371_o SELECT i, point(1, 1), i FROM generate_series(1001, 1100) i;
ROLLBACK;
DO $$
BEGIN
  FOR i IN 1..66000 LOOP
    BEGIN
      INSERT INTO a371_oh VALUES (i);
      PERFORM 1 / 0;
    EXCEPTION WHEN division_by_zero THEN NULL;
    END;
  END LOOP;
END $$;
VACUUM a371_o;
INSERT INTO a371_o SELECT i, point(2, 2), i FROM generate_series(2001, 2200) i;
UPDATE a371_o SET n = n + 1 WHERE id BETWEEN 100 AND 550;
SELECT count(*), sum(id), sum(n), count(DISTINCT ctid) FROM a371_o;
SELECT count(*) FROM a371_o a WHERE EXISTS (SELECT FROM a371_o b WHERE b.ctid = a.ctid AND b.id = a.id);
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*), sum(id), sum(n) FROM a371_o WHERE p << point(99, 0);
SELECT count(*), sum(id), sum(n) FROM a371_o WHERE u > 0;
SELECT count(*), sum(id), sum(n) FROM a371_o WHERE id > 0;
RESET enable_seqscan;
RESET enable_bitmapscan;
DROP TABLE a371_o, a371_oh;

-- A scan asks the cheaper of its sub-selects first, whatever the order they are written in
CREATE TABLE b (id int, x int);
INSERT INTO b SELECT i, i % 5 FROM generate_series(1, 40) i;
CREATE TABLE c (k int, o int);
INSERT INTO c SELECT i % 9, i FROM generate_series(1, 200) i;
CREATE TABLE e (k int);
CREATE INDEX ON b (id);
ANALYZE b, c, e;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION runs(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    IF l !~ 'Memory|Rows Removed' THEN RETURN NEXT regexp_replace(regexp_replace(l, 'rows=\S+ ', ''), 'Plan \d+', 'Plan', 'g'); END IF; END LOOP; END$$;
SELECT runs('SELECT id FROM b WHERE (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5 AND EXISTS (SELECT 1 FROM e WHERE e.k = b.x OR e.k = b.id)');
SELECT runs('SELECT id FROM b WHERE EXISTS (SELECT 1 FROM e WHERE e.k = b.x OR e.k = b.id) AND (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5');
SELECT runs('SELECT id FROM b WHERE coalesce(x + 100 IN (SELECT c.k FROM c JOIN c d ON d.o > c.o WHERE c.o > b.id), true) AND x = ANY (SELECT k FROM e WHERE e.k > b.id OFFSET 0) AND id > 3 AND x <> 2');
-- By an index, in a join, under a grouping, in DML
SELECT runs('SELECT id FROM b WHERE id < 4 AND (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5 AND (SELECT max(k) FROM e WHERE e.k = b.x) > 0');
SELECT runs('SELECT b.id, c.o FROM b JOIN c ON c.k = b.id WHERE (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5 AND (SELECT max(k) FROM e WHERE e.k = b.x) > 0 AND c.o < 9');
SELECT runs('SELECT x, count(*) FROM b WHERE (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5 AND (SELECT max(k) FROM e WHERE e.k = b.x) > 0 GROUP BY x');
BEGIN;
SELECT runs('DELETE FROM b WHERE (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5 AND (SELECT max(k) FROM e WHERE e.k = b.x) > 0');
ROLLBACK;
-- An error the cheaper one keeps from being raised, and one the dearer one doesn't
SELECT count(*) FROM b WHERE (SELECT sum(1 / (c.o - 7)) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 0 AND (SELECT max(o) FROM c WHERE c.k = b.x) < 0;
SELECT count(*) FROM b WHERE (SELECT max(o) FROM c WHERE c.k = b.x) < 0 AND (SELECT sum(1 / (c.o - 7)) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 0;
SELECT count(*) FROM b WHERE (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 1000000 AND (SELECT max(1 / (o - 3)) FROM c WHERE c.k = b.x) > 0;
SELECT count(*) FROM b WHERE (SELECT max(1 / (o - 3)) FROM c WHERE c.k = b.x) > 0 AND (SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 1000000;
-- Under a policy the policy's own come first
CREATE ROLE a373_reader;
GRANT SELECT ON b, c, e TO a373_reader;
ALTER TABLE b ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON b USING ((SELECT count(*) FROM c d JOIN c ON c.o > d.o WHERE d.k = b.x) > 5);
SET ROLE a373_reader;
SELECT runs('SELECT id FROM b WHERE (SELECT max(k) FROM e WHERE e.k = b.x) > 0 AND 1 / (id - 100) >= 0');
RESET ROLE;
DROP OWNED BY a373_reader;
DROP ROLE a373_reader;

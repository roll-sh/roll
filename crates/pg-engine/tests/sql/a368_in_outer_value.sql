-- A sub-select of IN, = ANY or a row that returns a value of a query further out, beside a condition over the query it is in.
CREATE TABLE ig (id int, b int, e int);
INSERT INTO ig SELECT i, i % 4, i % 3 FROM generate_series(1, 8) i;
CREATE TABLE ip (id int, b int, c int);
INSERT INTO ip SELECT i, i % 3, i % 4 FROM generate_series(1, 12) i;
CREATE TABLE iq (id int, b int);
INSERT INTO iq SELECT i, i % 5 FROM generate_series(1, 10) i;
SELECT id, (SELECT count(*) FROM ip WHERE ip.b IN (SELECT ig.b FROM iq WHERE iq.b = ip.c)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip JOIN iq s ON ip.b = ANY (SELECT ig.b FROM iq WHERE b = ip.c)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip WHERE ip.b <= ANY (SELECT ig.b + iq.b FROM iq WHERE iq.b = ip.c)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip WHERE (ip.b, ip.c) IN (SELECT ig.b, ig.e FROM iq WHERE iq.b = ip.c AND iq.id > ip.b)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip WHERE ip.b IN (SELECT ig.b FROM iq JOIN iq r ON r.id = iq.id WHERE iq.b = ip.c)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip WHERE ip.b NOT IN (SELECT ig.b FROM iq WHERE iq.b = ip.c)) n FROM ig ORDER BY 1;
SELECT id, (SELECT count(*) FROM ip WHERE ip.b IN (SELECT ig.e FROM iq WHERE iq.b = ip.c AND iq.id <> ig.b)) n FROM ig ORDER BY 1;
SELECT ig.id, l.n FROM ig, LATERAL (SELECT count(*) n FROM ip WHERE ip.b IN (SELECT ig.b FROM iq WHERE iq.b = ip.c)) l ORDER BY 1;
SELECT id FROM ig WHERE EXISTS (SELECT 1 FROM ip WHERE ip.c = ig.e AND ip.b IN (SELECT ig.b FROM iq WHERE iq.b = ip.c)) ORDER BY 1;
CREATE FUNCTION inf(v int, w int) RETURNS bigint LANGUAGE plpgsql AS $$BEGIN RETURN (SELECT count(*) FROM ip WHERE ip.b IN (SELECT w FROM iq WHERE iq.b = ip.c AND iq.id > v)); END$$;
SELECT id, inf(id, b) FROM ig ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id, (SELECT count(*) FROM ip WHERE ip.b IN (SELECT ig.b FROM iq WHERE iq.b = ip.c)) n FROM ig;

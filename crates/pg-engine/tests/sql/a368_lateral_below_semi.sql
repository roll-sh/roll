-- A LATERAL sub-select below a semi or anti join: its condition is a join clause as it is without the IN or EXISTS, so it can be hashed.
CREATE TABLE lbs_r (id int, x int, y int);
CREATE TABLE lbs_u (id int, x int, y int, own text);
CREATE TABLE lbs_c (x int, y int, s int);
INSERT INTO lbs_r SELECT i, nullif(i % 50, 3), i % 7 FROM generate_series(1, 500) i;
INSERT INTO lbs_u SELECT CASE WHEN i % 9 = 0 THEN i - 1 ELSE i END, nullif(i % 11, 0), i % 5, CASE WHEN i % 4 = 0 THEN 'o' ELSE 'lbs_role' END FROM generate_series(100, 600) i;
INSERT INTO lbs_c SELECT nullif(i % 400, 5), i % 9, i % 40 FROM generate_series(1, 1000) i;
ANALYZE lbs_r, lbs_u, lbs_c;
SET max_parallel_workers_per_gather = 0;
SELECT count(*), sum(r.id) FROM lbs_r r JOIN LATERAL (SELECT u.id FROM lbs_u u WHERE u.id = r.id) l ON true WHERE r.x IN (SELECT z.y FROM lbs_c z WHERE z.x = l.id);
EXPLAIN (COSTS OFF) SELECT count(*) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y + r.x AS s FROM lbs_u u WHERE u.id = r.id) l ON true WHERE EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id);
SELECT count(*), sum(r.id), count(l.id), sum(l.s) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y + r.x AS s FROM lbs_u u WHERE u.id = r.id) l ON true WHERE EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id);
-- The rows the outer join fills with NULLs stay.
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y FROM lbs_u u WHERE u.id = r.id) l ON true WHERE l.id IS NULL AND EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id);
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y FROM lbs_u u WHERE u.id = r.id) l ON true WHERE coalesce(l.y, 1) = 1 AND EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id AND z.y > r.y);
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y FROM lbs_u u WHERE u.id = r.id) l ON l.y > 1 WHERE NOT EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = l.id);
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, coalesce(u.x, -1) AS y FROM lbs_u u WHERE u.id = r.id) l ON true WHERE coalesce(l.y, -2) < 3 AND r.x IN (SELECT z.s FROM lbs_c z) AND NOT EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id AND z.y = l.y);
-- Several of them, one in ON, and a join above.
SELECT count(*), sum(q.id), sum(d.x) FROM (SELECT r.id, l.id AS i FROM lbs_r r JOIN LATERAL (SELECT u.id, u.x + r.y AS y FROM lbs_u u WHERE u.id = r.id) l ON true WHERE r.x IN (SELECT z.s FROM lbs_c z) AND EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = l.id) AND NOT EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id AND z.s = l.y)) q LEFT JOIN lbs_r d ON d.id = q.id + 1;
SELECT count(*), sum(r.id), sum(d.x) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.y FROM lbs_u u WHERE u.id = r.id) l ON true LEFT JOIN lbs_r d ON d.id = r.id AND r.x IN (SELECT z.y FROM lbs_c z WHERE z.x = l.id);
-- One that is a query of its own is asked for each row.
SELECT count(*), sum(r.id), sum(l.id) FROM lbs_r r JOIN LATERAL (SELECT u.id, u.y FROM lbs_u u WHERE u.id = r.id ORDER BY u.y, u.x LIMIT 1) l ON true WHERE r.x IN (SELECT z.y FROM lbs_c z WHERE z.x = l.id);
SELECT count(*), sum(r.id), sum(l.y) FROM lbs_r r LEFT JOIN LATERAL (SELECT max(u.y) AS y FROM lbs_u u WHERE u.id = r.id) l ON true WHERE EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id AND z.y > l.y);
-- Under a policy and over a security barrier view nothing is asked of a hidden row.
CREATE ROLE lbs_role;
CREATE FUNCTION lbs_see(int, text) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS 'BEGIN IF $2 = ''o'' THEN RAISE NOTICE ''saw a hidden row''; END IF; RETURN true; END';
CREATE VIEW lbs_v WITH (security_barrier) AS SELECT * FROM lbs_u WHERE own = 'lbs_role';
GRANT ALL ON lbs_r, lbs_u, lbs_c, lbs_v TO lbs_role;
ALTER TABLE lbs_u ENABLE ROW LEVEL SECURITY;
CREATE POLICY lbs_p ON lbs_u USING (own = current_user);
SET ROLE lbs_role;
SELECT count(*), sum(r.id) FROM lbs_r r JOIN LATERAL (SELECT u.id, u.own FROM lbs_u u WHERE u.id = r.id AND lbs_see(u.id, u.own)) l ON true WHERE r.x IN (SELECT z.y FROM lbs_c z WHERE z.x = l.id);
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT u.id, u.own FROM lbs_u u WHERE u.id = r.id AND lbs_see(r.id, u.own)) l ON true WHERE EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = r.id) AND lbs_see(l.id, l.own);
SELECT count(*), sum(r.id), count(l.id) FROM lbs_r r LEFT JOIN LATERAL (SELECT v.id, v.own FROM lbs_v v WHERE v.id = r.id AND lbs_see(r.id, v.own)) l ON true WHERE NOT EXISTS (SELECT 1 FROM lbs_c z WHERE z.x = l.id);
SELECT count(*), sum(r.id) FROM lbs_r r JOIN LATERAL (SELECT u.id FROM lbs_u u WHERE u.id = r.id AND 10 / (CASE u.own WHEN 'o' THEN 0 ELSE 1 END) > 0) l ON true WHERE r.x IN (SELECT z.y FROM lbs_c z WHERE z.x = l.id);
RESET ROLE;
RESET max_parallel_workers_per_gather;
DROP VIEW lbs_v;
DROP TABLE lbs_r, lbs_u, lbs_c;
DROP FUNCTION lbs_see;
DROP ROLE lbs_role;

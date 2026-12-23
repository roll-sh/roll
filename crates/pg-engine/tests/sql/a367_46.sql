-- An absent pg_class row is distinct from an existing but ineligible relation.
CREATE TABLE pub46 (i int PRIMARY KEY);
SELECT pg_relation_is_publishable(0::regclass) AS missing,
       pg_relation_is_publishable('pg_class'::regclass) AS catalog,
       pg_relation_is_publishable('pub46'::regclass) AS ordinary,
       pg_relation_is_publishable('pub46_pkey'::regclass) AS idx;
DROP TABLE pub46;
-- NTILE determines the bucket count once per partition.
SELECT i, ntile(3-i) OVER (ORDER BY i), ntile(NULLIF(i,1)) OVER (ORDER BY i)
FROM generate_series(1,5) i;
-- The transition after the last requested row must never run.
CREATE TEMP SEQUENCE win46;
SELECT sum(nextval('win46')) OVER (ORDER BY i ROWS UNBOUNDED PRECEDING)
FROM generate_series(1,5) i LIMIT 2;
SELECT currval('win46');
DROP SEQUENCE win46;

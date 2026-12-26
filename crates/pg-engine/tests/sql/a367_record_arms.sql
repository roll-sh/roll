-- An arm can itself be a set operation. A common field type must
-- describe all its rows, including when that arm is read second.
EXPLAIN (COSTS OFF) (SELECT ROW(1) UNION ALL SELECT ROW(2)) UNION SELECT ROW(1::bigint);
(SELECT ROW(1) UNION ALL SELECT ROW(2)) UNION SELECT ROW(1::bigint);
SELECT ROW(1) UNION SELECT ROW(1::bigint) INTERSECT SELECT ROW(1::bigint);
(SELECT ROW(1) EXCEPT SELECT ROW(2)) INTERSECT SELECT ROW(1::bigint);
SELECT ROW(1) EXCEPT ALL (SELECT ROW(2::bigint) UNION ALL SELECT ROW(3::bigint));
SELECT ROW(1) UNION (SELECT ROW(2::bigint) EXCEPT SELECT ROW(2::bigint));
(SELECT ROW(0,1) UNION ALL SELECT ROW(2,2)) UNION SELECT ROW(1,1::bigint);
(SELECT ROW(1) WHERE false UNION ALL SELECT ROW(2::bigint)) UNION SELECT ROW(1::bigint);

-- A domain on a field is part of the row descriptor, even for NULL.
CREATE DOMAIN dint AS integer;
CREATE DOMAIN dint2 AS integer;
SELECT ROW(1::dint) UNION SELECT ROW(1);
SELECT r = s FROM (SELECT ROW(1::dint) r, ROW(1) s) t;
SELECT ROW(1::dint) = ROW(1);
SELECT ROW(NULL::dint) INTERSECT ALL SELECT ROW(NULL::dint2);
SELECT ROW(1) EXCEPT SELECT ROW(1::dint);
SELECT ROW(1::dint) UNION SELECT ROW(1::dint);
SELECT ROW(0,1::dint) UNION SELECT ROW(1,1);
SELECT ROW(ROW(1::dint)) UNION SELECT ROW(ROW(1));
SELECT ROW(ARRAY[1::dint]) UNION SELECT ROW(ARRAY[1]);
SELECT ROW(1::dint) EXCEPT (SELECT ROW(1) UNION ALL SELECT ROW(2));
SELECT ROW(1::dint) UNION SELECT ROW(2) WHERE false;
SELECT ROW(1::dint) UNION SELECT ROW(2) LIMIT 0;
SELECT ROW(1) UNION (SELECT ROW(2::dint) WHERE false UNION ALL SELECT ROW(1));
-- A constructor in a branch the expression did not take cannot decide
-- the domain of the returned value.
SELECT r = s FROM (SELECT CASE WHEN x=1 THEN ROW(1::dint) ELSE ROW(1) END r,
                          ROW(1::dint) s FROM generate_series(1,1) x) t;
CREATE TABLE rd(i dint);
INSERT INTO rd VALUES (1);
SELECT ROW(i) FROM rd UNION SELECT ROW(1);
SELECT ROW(i::integer) FROM rd UNION SELECT ROW(1);
SELECT ROW(i) FROM rd INTERSECT SELECT ROW(1::dint);
DROP TABLE rd;
DROP DOMAIN dint, dint2;

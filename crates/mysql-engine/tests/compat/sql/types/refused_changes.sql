-- Changes that end with 1292, each with a row in reach that it must not change: a value that is no date, time or number stands where it's needed,
-- or is written where no row gets to it.
CREATE TABLE a (id INT PRIMARY KEY, i INT, f DOUBLE, n DECIMAL(6,2), d DATE, t DATETIME, h TIME, y YEAR, s VARCHAR(20), z INT DEFAULT 0);
INSERT INTO a VALUES (1, 2, 2, 2, '2024-02-29', '2024-02-29 10:00:00', '00:00:02', 2024, '10:00:00', 0), (2, 5, 5, 5, NULL, NULL, NULL, NULL, '2024-02-30', 0);
-- A: a choice between a column and what is no date, beside the column.
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') = d;
UPDATE a SET z = z + 1 WHERE IFNULL(d, 'x') = d;
UPDATE a SET z = z + 1 WHERE IF(d IS NULL, 'x', d) = d;
UPDATE a SET z = z + 1 WHERE CASE WHEN d IS NULL THEN 'x' ELSE d END = d;
UPDATE a SET z = z + 1 WHERE COALESCE(d, '') = d;
UPDATE a SET z = z + 1 WHERE IFNULL(d, '') = d;
UPDATE a SET z = z + 1 WHERE IF(d IS NULL, '', d) = d;
UPDATE a SET z = z + 1 WHERE CASE WHEN d IS NULL THEN '' ELSE d END = d;
UPDATE a SET z = z + 1 WHERE COALESCE(d, 0) = d;
UPDATE a SET z = z + 1 WHERE IFNULL(d, 0) = d;
UPDATE a SET z = z + 1 WHERE IF(d IS NULL, 0, d) = d;
UPDATE a SET z = z + 1 WHERE CASE WHEN d IS NULL THEN 0 ELSE d END = d;
UPDATE a SET z = z + 1 WHERE COALESCE(d, '2024-02-30') = d;
UPDATE a SET z = z + 1 WHERE IFNULL(d, '2024-02-30') = d;
UPDATE a SET z = z + 1 WHERE IF(d IS NULL, '2024-02-30', d) = d;
UPDATE a SET z = z + 1 WHERE CASE WHEN d IS NULL THEN '2024-02-30' ELSE d END = d;
UPDATE a SET z = z + 1 WHERE COALESCE(t, 'x') = t;
UPDATE a SET z = z + 1 WHERE IFNULL(t, 'x') = t;
UPDATE a SET z = z + 1 WHERE IF(t IS NULL, 'x', t) = t;
UPDATE a SET z = z + 1 WHERE CASE WHEN t IS NULL THEN 'x' ELSE t END = t;
UPDATE a SET z = z + 1 WHERE COALESCE(t, '') = t;
UPDATE a SET z = z + 1 WHERE IFNULL(t, '') = t;
UPDATE a SET z = z + 1 WHERE IF(t IS NULL, '', t) = t;
UPDATE a SET z = z + 1 WHERE CASE WHEN t IS NULL THEN '' ELSE t END = t;
UPDATE a SET z = z + 1 WHERE COALESCE(t, 0) = t;
UPDATE a SET z = z + 1 WHERE IFNULL(t, 0) = t;
UPDATE a SET z = z + 1 WHERE IF(t IS NULL, 0, t) = t;
UPDATE a SET z = z + 1 WHERE CASE WHEN t IS NULL THEN 0 ELSE t END = t;
UPDATE a SET z = z + 1 WHERE COALESCE(t, '2024-02-30') = t;
UPDATE a SET z = z + 1 WHERE IFNULL(t, '2024-02-30') = t;
UPDATE a SET z = z + 1 WHERE IF(t IS NULL, '2024-02-30', t) = t;
UPDATE a SET z = z + 1 WHERE CASE WHEN t IS NULL THEN '2024-02-30' ELSE t END = t;
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') = '2024-02-29';
UPDATE a SET z = z + 1 WHERE COALESCE(d, '2024-01-01') = d;
-- B: NULLIF.
UPDATE a SET z = z + 1 WHERE NULLIF(d, 90) = d;
UPDATE a SET z = z + 1 WHERE NULLIF(d, 'x') = d;
UPDATE a SET z = z + 1 WHERE NULLIF(t, 90) = t;
UPDATE a SET z = z + 1 WHERE NULLIF(t, 'x') = t;
UPDATE a SET z = z + 1 WHERE NULLIF(h, 90) = h;
UPDATE a SET z = z + 1 WHERE NULLIF(h, 'x') = h;
-- C: GREATEST and LEAST.
UPDATE a SET z = z + 1 WHERE GREATEST(t, 0) = t;
UPDATE a SET z = z + 1 WHERE GREATEST(t, '') = t;
UPDATE a SET z = z + 1 WHERE LEAST('x', t) = t;
UPDATE a SET z = z + 1 WHERE LEAST(90, t) = t;
UPDATE a SET z = z + 1 WHERE LEAST('2024-02-30', t) = t;
-- D: a text read as a time.
UPDATE a SET z = z + 1 WHERE CAST(s AS TIME) IS NOT NULL;
UPDATE a SET z = z + 1 WHERE TIME_TO_SEC(s) > 0;
UPDATE a SET z = z + 1 WHERE id = 1 AND TIME_TO_SEC(s) > 0;
UPDATE a SET z = TIME_TO_SEC(s) > 0;
-- E and F: a time beside a text column, and in a list.
UPDATE a SET s = IF(id = 1, '00:00:02', 'x'), h = IF(id = 1, h, '05:00:00');
UPDATE a SET z = z + 1 WHERE CASE h WHEN s THEN 1 ELSE 0 END;
UPDATE a SET z = z + 1 WHERE h = s;
UPDATE a SET z = z + 1 WHERE h IN ('', 2);
UPDATE a SET z = z + 1 WHERE h IN ('x', 2);
UPDATE a SET z = z + 1 WHERE h NOT IN ('', 5);
-- G: no row gets to it, and another one is changed.
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND y = 'x';
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND i = 'x';
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND f IN ('x', 2);
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND n BETWEEN 'x' AND 'x';
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND 'x' + 0 = 1;
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND 'x';
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND ABS('x') = 1;
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND CAST('x' AS SIGNED) = 1;
UPDATE a SET z = z + 1 WHERE id = 1 OR id = 99 AND i NOT IN (0, '2024-01-01');
SELECT id, z FROM a ORDER BY id;
DROP TABLE a;

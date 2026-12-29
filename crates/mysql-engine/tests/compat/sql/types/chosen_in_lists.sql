-- What is chosen between a date and what is none, in a list and in rows: 1292 when a row needs it, and no row is changed.
CREATE TABLE a (id INT PRIMARY KEY, d DATE, t DATETIME, y YEAR, z INT DEFAULT 0);
INSERT INTO a VALUES (1, '2024-02-29', '2024-02-29 10:00:00', 2024, 0), (2, '1999-12-31', '1999-12-31 23:59:59', 1999, 0);
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') IN (d, '1999-12-31');
INSERT INTO a (id) VALUES (3);
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') IN (d, '1999-12-31');
UPDATE a SET z = z + 1 WHERE IFNULL(d, '') IN (d, '1999-12-31');
UPDATE a SET z = z + 1 WHERE COALESCE(t, 0) IN (t, '1999-12-31');
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') NOT IN (d, '1999-12-31');
UPDATE a SET z = z + 1 WHERE d IN (COALESCE(d, 'x'), '1999-12-31');
UPDATE a SET z = z + 1 WHERE COALESCE(d, 'x') BETWEEN d AND '2030-01-01';
UPDATE a SET z = z + 1 WHERE id < 3 AND COALESCE(d, 'x') IN (d, '1999-12-31');
UPDATE a SET z = z + 1 WHERE (COALESCE(d, 'x'), id) = (d, id);
SELECT id, z FROM a ORDER BY id;
DROP TABLE a;

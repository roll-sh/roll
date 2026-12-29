-- GREATEST and LEAST of a time, a date or a year and a text, where a number is asked for: numbers are compared beside a VARCHAR, and
-- texts beside a TEXT. A text in a variable is a LONGTEXT.
CREATE DATABASE extremes_of_texts;
USE extremes_of_texts;
CREATE TABLE t (i INT, s VARCHAR(20), tt TINYTEXT, x TEXT, g LONGTEXT, vb VARBINARY(20), bl BLOB, h TIME, d DATE, y YEAR);
INSERT INTO t VALUES (10, '11:00:00', '11:00:00', '11:00:00', '11:00:00', '11:00:00', '11:00:00', '10:00:00', '2020-01-01', 2020), (11, '5', '5', '5', '5', '5', '5', '10:00:00', '2020-01-01', 2020), (100000, 'abc', 'abc', 'abc', 'abc', 'abc', 'abc', '10:00:00', '2020-01-01', 2020);
SELECT i, GREATEST(h, s) + 0, GREATEST(h, tt) + 0, GREATEST(h, x) + 0, GREATEST(h, g) + 0, GREATEST(h, vb) + 0, GREATEST(h, bl) + 0 FROM t ORDER BY i;
SELECT i, LEAST(h, s) + 0, LEAST(h, tt) + 0, LEAST(h, x) + 0, LEAST(h, g) + 0, LEAST(h, vb) + 0, LEAST(h, bl) + 0 FROM t ORDER BY i;
SELECT i, GREATEST(d, s) + 0, GREATEST(d, tt) + 0, GREATEST(d, x) + 0, GREATEST(d, bl) + 0 FROM t ORDER BY i;
SELECT i, GREATEST(y, s) + 0, GREATEST(y, x) + 0, LEAST(y, s) + 0, LEAST(y, x) + 0 FROM t ORDER BY i;
SELECT i FROM t WHERE i = GREATEST(h, x) ORDER BY i;
SELECT i FROM t WHERE i = GREATEST(h, s) ORDER BY i;
SELECT i, GREATEST(h, x), IF(GREATEST(h, x), 1, 0), -GREATEST(h, x), GREATEST(h, CONCAT(x, '')) + 0, GREATEST(h, LEFT(x, 20)) + 0 FROM t ORDER BY i;
SET @x = '11:00:00';
SELECT i = GREATEST(TIME '10:00:00', @x) AS same, COUNT(*) FROM t GROUP BY same ORDER BY same;
SELECT GREATEST(h, @x) + 0, LEAST(h, @x) + 0, GREATEST(d, @x) + 0, GREATEST(y, @x) + 0, GREATEST(h, @x, 5) + 0 FROM t WHERE i = 10;
SELECT GREATEST(h, IFNULL(@x, '1')) + 0, GREATEST(h, IF(@x = '11:00:00', s, '1')) + 0, GREATEST(h, LEFT(@x, 20)) + 0 FROM t WHERE i = 10;
SET @x = 5;
SELECT i, GREATEST(h, @x) + 0, LEAST(h, @x) + 0 FROM t ORDER BY i;
SET @x = NULL;
SELECT i, GREATEST(h, @x) + 0, GREATEST(h, IFNULL(@x, s)) + 0 FROM t ORDER BY i;
DROP DATABASE extremes_of_texts;

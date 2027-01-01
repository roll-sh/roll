-- Of equal values that are written in two ways GREATEST has the last one and LEAST the first.
CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(9), z VARCHAR(9));
INSERT INTO t VALUES (1, 'a', 'A'), (2, 'b', 'B');
CREATE TABLE w (id INT PRIMARY KEY, a VARCHAR(90), b VARCHAR(90), c VARCHAR(90), d VARCHAR(90));
SET @n = 5, @s = 'A', @m = 5.0;
INSERT INTO w (id, a, b, c, d) SELECT 1, GREATEST(@n, 5.00), GREATEST(5.00, @n), LEAST(@n, 5.00), LEAST(5.00, @n) FROM t WHERE id = 1;
INSERT INTO w (id, a, b, c, d) SELECT 2, GREATEST(@n, 5.00, @m), GREATEST(@m, @n, 4), LEAST(@n, @m, 5.00), LEAST(5.00, @n, 7) FROM t WHERE id = 1;
INSERT INTO w (id, a, b, c, d) SELECT id + 2, GREATEST(s, z), GREATEST(z, s), LEAST(s, z), LEAST(z, s) FROM t;
INSERT INTO w (id, a, b, c, d) SELECT id + 4, GREATEST(s, @s), GREATEST(@s, s), LEAST(s, @s), LEAST(@s, s) FROM t;
INSERT INTO w (id, a, b, c, d) VALUES (7, GREATEST('a', 'A', 'a'), GREATEST('A', 'a'), LEAST('a', 'A', 'b'), LEAST('A', 'a'));
SELECT * FROM w ORDER BY id;
SELECT GREATEST(s, z), GREATEST(z, s), LEAST(s, z), LEAST(z, s), GREATEST(1.5, 1.500), LEAST(1.5, 1.500) FROM t ORDER BY id;
SELECT id FROM t WHERE BINARY GREATEST('a', s) = 'a' ORDER BY id;
UPDATE t SET s = GREATEST(s, z), z = LEAST(z, 'b');
SELECT * FROM t ORDER BY id;
DROP TABLE t, w;

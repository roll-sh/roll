-- What a driver's parameters are: Node's sends every number as a DOUBLE, PHP's as a text.
CREATE TABLE t (id INT PRIMARY KEY, n INT, s VARCHAR(9), x DOUBLE, m DECIMAL(6,2));
INSERT INTO t VALUES (1, 10, 'abc', 1.5, 2.5), (2, 20, 'ABD', 2.5, 3.5), (3, 30, 'é', NULL, NULL);
-- with: 2e0
SELECT id FROM t ORDER BY id LIMIT ?;
-- with: '2', '1'
SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?;
-- with: 2.5e0
SELECT id FROM t ORDER BY id LIMIT ?;
-- with: '-1'
SELECT id FROM t ORDER BY id LIMIT ?;
-- with: -1
SELECT id FROM t ORDER BY id LIMIT ?;
-- with: -1e0
SELECT NTILE(?) OVER (ORDER BY id) FROM t;
-- with: 1e0
SELECT id, SUM(n) OVER (ORDER BY id ROWS ? PRECEDING) s FROM t ORDER BY id;
-- with: 'b'
SELECT id FROM t WHERE s LIKE CONCAT('%', ?, '%') ORDER BY id;
-- with: 2e0
UPDATE t SET n = n + 1 WHERE id = ?;
-- with: '2.5', '2.5', '2.5'
SELECT '2024-01-31' + INTERVAL ? DAY a, LEFT('abcdef', ?) b, ROUND(1234.5678, ?) c;
-- with: 4e0, 1e0, 1e0
SELECT n / ? a, n + ? b, GREATEST(id, ?) c FROM t WHERE id = 1;
-- with: NULL, NULL
SELECT COLLATION(?) a, COLLATION(CONCAT(?, 'x')) b;
-- with: NAN
SELECT id FROM t WHERE n = ? ORDER BY id;
-- with: NAN
UPDATE t SET x = ? WHERE id = 1;
-- with: INFINITY
UPDATE t SET x = ? WHERE id = 1;
-- with: 1e300
UPDATE t SET n = ? WHERE id = 1;
SELECT * FROM t ORDER BY id;
-- with: 'abc'
CREATE TABLE made SELECT ? w, id FROM t;
SHOW CREATE TABLE made;
DROP TABLE t, made;

-- Forms that a prepared statement takes as well as an unprepared one.
CREATE TABLE t (id INT PRIMARY KEY, n INT);
INSERT INTO t VALUES (1, 10), (2, 20), (3, 30);
-- with: 0, 2
SELECT SQL_CALC_FOUND_ROWS id FROM t WHERE n > ? ORDER BY id LIMIT ?;
SELECT FOUND_ROWS();
-- with: 1, 0
SELECT id, LAG(n, ?, ?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: '1', '0'
SELECT id, LAG(n, ?, ?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: '2'
SELECT id, NTH_VALUE(n, ?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: 1, '0'
SELECT id, LEAD(n, ?, ?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: 2
SELECT id, NTH_VALUE(n, ?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: 2
SELECT id, NTILE(?) OVER (ORDER BY id) l FROM t ORDER BY id;
-- with: '%d/%m/%Y'
SELECT DATE_FORMAT('2024-02-09', ?) d;
-- with: ','
SELECT GROUP_CONCAT(id ORDER BY id SEPARATOR ',') a, CONCAT_WS(?, 1, 2) b FROM t;
-- with: 1, 2, 3
VALUES ROW(?, ?), ROW(?, 4);
-- with: 2
WITH RECURSIVE x AS (SELECT 1 k UNION ALL SELECT k + 1 FROM x WHERE k < ?) SELECT k FROM x ORDER BY k;
-- with: 2, 1
SELECT id FROM t WHERE id = ? UNION ALL SELECT id FROM t WHERE id = ? ORDER BY id;
DROP TABLE t;

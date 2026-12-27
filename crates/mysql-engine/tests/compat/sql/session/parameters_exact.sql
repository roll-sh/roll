-- Numbers that arrive as texts (all of PHP's, Node's decimals and large ids) are calculated with exactly.
CREATE TABLE b (id BIGINT PRIMARY KEY, ref BIGINT);
INSERT INTO b VALUES (5, 5), (9007199254740992, 9007199254740992), (9007199254740993, 9007199254740993), (1152921504606846977, 1152921504606846977);
CREATE TABLE a (id INT PRIMARY KEY, m DECIMAL(24,4));
INSERT INTO a VALUES (1, 0.1), (2, 2.5), (3, 1.005), (4, 12345678901234567.88), (5, 12345678901234567.89), (6, 100);
-- with: '9007199254740993'
SELECT id FROM b WHERE id = ?;
-- with: '9007199254740993', '9007199254740993'
SELECT id FROM b WHERE id BETWEEN ? AND ? ORDER BY id;
-- with: '9007199254740993'
SELECT id FROM b WHERE id + 0 = ? ORDER BY id;
-- with: '9007199254740993'
SELECT id FROM b WHERE COALESCE(?, id) = id ORDER BY id;
-- with: '1', '9007199254740993'
UPDATE b SET ref = ref + ? WHERE id = ?;
-- with: '1'
UPDATE b SET ref = ref + ? WHERE id = 1152921504606846977;
SELECT * FROM b ORDER BY id;
-- with: '12345678901234567.88', '3'
SELECT id FROM a WHERE m IN (?, ?) ORDER BY id;
-- with: '2', '0.1'
UPDATE a SET m = CASE WHEN id = ? THEN m + ? ELSE m END;
SELECT * FROM a ORDER BY id;
-- with: '0.1'
UPDATE a SET m = m - ?;
-- with: '1.005'
UPDATE a SET m = ROUND(m * ?, 2) WHERE id < 4;
SELECT * FROM a ORDER BY id;
-- with: '0.1', '1.005'
SELECT SUM(m * ?) a, AVG(m + ?) b FROM a WHERE id < 4;
-- with: '2.5', '0.1', '1.005', '2.45'
SELECT ROUND(?) a, ? * 3 b, ? * 100 c, ROUND(?, 1) d;
-- with: '7', '2'
SELECT id / ? a, id % ? b FROM b WHERE id = 5;
DROP TABLE a, b;

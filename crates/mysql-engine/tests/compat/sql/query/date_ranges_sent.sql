-- A range of dates whose ends are sent, as a filter form does it: an empty field, half a date, a word, an end with a time. (With an end that is a
-- day alone and a beginning that is no date, 8.4.13 answers the same statement now with rows and now without: that isn't asked.)
CREATE TABLE k (id INT PRIMARY KEY, d DATE, t DATETIME, i INT, KEY (d));
INSERT INTO k VALUES (1, '2024-01-01', '2024-01-01 10:00:00', 1), (2, '2024-02-29', '2024-02-29 00:00:00', 2), (3, NULL, NULL, NULL), (4, '1999-12-31', '1999-12-31 23:59:59', 4);
-- with: '', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '0', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '0', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: 'garbage', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: 'garbage', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-02-30', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-02-30', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01', '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01', '2024-02-29'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: NULL, '2024-02-29 12:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: NULL, '2024-02-29'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '', ''
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '', ''
SELECT id FROM k WHERE t BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01', ''
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01', ''
SELECT id FROM k WHERE t BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01 09:00', '2024-02-29 12:00:00'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '2024-01-01 09:00', '2024-02-29 12:00:00'
SELECT id FROM k WHERE t BETWEEN ? AND ? ORDER BY id;
-- with: '', '2024-02-29 12:00'
SELECT id FROM k WHERE t BETWEEN ? AND ? ORDER BY id;
-- with: '', '2024-02-29 12:00'
SELECT id FROM k WHERE d NOT BETWEEN ? AND ? ORDER BY id;
-- with: '', '2024-02-29 12:00'
SELECT id FROM k WHERE d >= ? AND d <= ? ORDER BY id;
-- with: '', '2024-02-29 12:00'
SELECT id FROM k USE INDEX () WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: '', '2024-02-29 12:00'
UPDATE k SET i = i + 10 WHERE d BETWEEN ? AND ?;
-- with: 'garbage', '2024-02-29 12:00'
DELETE FROM k WHERE d BETWEEN ? AND ?;
SELECT id, i FROM k ORDER BY id;
DROP TABLE k;

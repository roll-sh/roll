-- A parameter beside a date that is no date ('' and '0' of old applications): NULL in a list, not for <=>.
CREATE TABLE k (id INT PRIMARY KEY, d DATE, t DATETIME(3), s TIMESTAMP NULL, KEY (d));
INSERT INTO k VALUES (1, '2024-02-29', '2024-02-29', '2024-02-29'), (2, '2024-01-01', '2024-01-01', '2024-01-01'), (3, '2023-12-31', '2023-12-31 23:59:59.6', '2023-12-31 23:59:59'), (4, NULL, NULL, NULL);
SELECT id FROM k WHERE d NOT IN ('', '2024-01-01') ORDER BY id;
-- with: '', '2024-01-01'
SELECT id FROM k WHERE d NOT IN (?, ?) ORDER BY id;
-- with: '0', '2024-01-01'
SELECT id FROM k WHERE d NOT IN (?, ?) ORDER BY id;
-- with: '', '2024-01-01'
SELECT id FROM k WHERE d <> ? AND d <> ? ORDER BY id;
-- with: '2024-02-30'
SELECT id FROM k WHERE d NOT IN (?) ORDER BY id;
-- with: 'x'
SELECT id FROM k WHERE d <=> ? ORDER BY id;
-- with: ''
SELECT id FROM k WHERE t <=> ? ORDER BY id;
-- with: '2024-02-30'
SELECT id FROM k WHERE d = ? ORDER BY id;
-- with: '2024-02-30'
SELECT id FROM k WHERE s < ? ORDER BY id;
-- with: NULL
SELECT id FROM k WHERE d <=> ? ORDER BY id;
-- with: NULL, '2024-01-01'
SELECT id FROM k WHERE d NOT IN (?, ?) ORDER BY id;
-- with: '2024-01-01', '2024-02-29 23:59:59'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: 0, '2024-01-15'
SELECT id FROM k WHERE d BETWEEN ? AND ? ORDER BY id;
-- with: 0e0, '2024-01-15'
SELECT id FROM k WHERE d >= ? AND d <= ? ORDER BY id;
-- with: 0
SELECT id FROM k WHERE d > ? ORDER BY id;
-- with: 0
SELECT id FROM k WHERE t > ? ORDER BY id;
-- with: 20240101
SELECT id FROM k WHERE d >= ? ORDER BY id;
-- with: ''
UPDATE k SET id = id + 10 WHERE d <=> ?;
SELECT id FROM k ORDER BY id;
DROP TABLE k;

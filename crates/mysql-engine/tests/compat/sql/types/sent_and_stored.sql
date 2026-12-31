-- A text that is sent and stored beside a DECIMAL that is chosen; one that is no year; and zero dates that are copied in strict mode.
CREATE TABLE k (id INT PRIMARY KEY, n DECIMAL(6,2), i INT, y YEAR, v VARCHAR(60));
INSERT INTO k VALUES (1, 1, 1, 2001, 'a'), (2, 7.5, 7, 2007, 'b'), (3, NULL, NULL, NULL, 'c');
CREATE TABLE w (id INT, v VARCHAR(60));
-- with: '7'
UPDATE k SET v = COALESCE(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7'
UPDATE k SET v = IFNULL(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7'
UPDATE k SET v = IF(id = 1, ?, n);
SELECT id, v FROM k ORDER BY id;
-- with: '7'
UPDATE k SET v = CASE WHEN id = 1 THEN ? ELSE n END;
SELECT id, v FROM k ORDER BY id;
-- with: '7'
UPDATE k SET v = GREATEST(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7'
UPDATE k SET v = COALESCE(i, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7'
INSERT INTO w SELECT id, COALESCE(n, ?) FROM k;
-- with: '7.25'
UPDATE k SET v = COALESCE(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
UPDATE k SET v = IFNULL(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
UPDATE k SET v = IF(id = 1, ?, n);
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
UPDATE k SET v = CASE WHEN id = 1 THEN ? ELSE n END;
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
UPDATE k SET v = GREATEST(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
UPDATE k SET v = COALESCE(i, ?);
SELECT id, v FROM k ORDER BY id;
-- with: '7.25'
INSERT INTO w SELECT id, COALESCE(n, ?) FROM k;
-- with: 7
UPDATE k SET v = COALESCE(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 7
UPDATE k SET v = IFNULL(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 7
UPDATE k SET v = IF(id = 1, ?, n);
SELECT id, v FROM k ORDER BY id;
-- with: 7
UPDATE k SET v = CASE WHEN id = 1 THEN ? ELSE n END;
SELECT id, v FROM k ORDER BY id;
-- with: 7
UPDATE k SET v = GREATEST(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 7
UPDATE k SET v = COALESCE(i, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 7
INSERT INTO w SELECT id, COALESCE(n, ?) FROM k;
-- with: 2.5e0
UPDATE k SET v = COALESCE(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
UPDATE k SET v = IFNULL(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
UPDATE k SET v = IF(id = 1, ?, n);
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
UPDATE k SET v = CASE WHEN id = 1 THEN ? ELSE n END;
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
UPDATE k SET v = GREATEST(n, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
UPDATE k SET v = COALESCE(i, ?);
SELECT id, v FROM k ORDER BY id;
-- with: 2.5e0
INSERT INTO w SELECT id, COALESCE(n, ?) FROM k;
SELECT id, v FROM w ORDER BY id, v;
-- with: 'n/a'
SELECT id, COALESCE(n, ?) FROM k ORDER BY id;
-- with: 'n/a'
SELECT id, IF(id = 1, ?, n) FROM k ORDER BY id;
-- with: 'n/a'
SELECT id, CASE WHEN id = 1 THEN ? ELSE n END FROM k ORDER BY id;
-- with: '7'
SELECT id, COALESCE(n, ?) FROM k ORDER BY id;
-- with: '7'
SELECT id, IF(id = 1, ?, n) FROM k ORDER BY id;
-- with: '7'
SELECT id, CASE WHEN id = 1 THEN ? ELSE n END FROM k ORDER BY id;
-- with: ''
SELECT id, COALESCE(n, ?) FROM k ORDER BY id;
-- with: ''
SELECT id, IF(id = 1, ?, n) FROM k ORDER BY id;
-- with: ''
SELECT id, CASE WHEN id = 1 THEN ? ELSE n END FROM k ORDER BY id;
-- with: 'x'
UPDATE k SET y = CAST(? AS YEAR) WHERE id = 1;
SELECT y FROM k WHERE id = 1;
-- with: ''
UPDATE k SET y = CAST(? AS YEAR) WHERE id = 1;
SELECT y FROM k WHERE id = 1;
-- with: '2024'
UPDATE k SET y = CAST(? AS YEAR) WHERE id = 1;
SELECT y FROM k WHERE id = 1;
-- with: '5x'
UPDATE k SET y = CAST(? AS YEAR) WHERE id = 1;
SELECT y FROM k WHERE id = 1;
CREATE TABLE z (id INT PRIMARY KEY, zd DATE, zt DATETIME, zm DATETIME(3));
CREATE TABLE z2 LIKE z;
SET @was = @@sql_mode;
SET sql_mode = '';
INSERT INTO z VALUES (1, '0000-00-00', '0000-00-00', '0000-00-00'), (2, '2024-01-01', '2024-01-01', '2024-01-01');
SET sql_mode = @was;
INSERT INTO z2 (id, zd) SELECT id + 10, zd FROM z;
REPLACE INTO z2 (id, zd) SELECT id, zd FROM z;
UPDATE z a JOIN z b ON a.id = b.id SET a.zd = b.zd;
UPDATE z SET zd = zd;
INSERT INTO z2 (id, zt) SELECT id + 10, zt FROM z;
REPLACE INTO z2 (id, zt) SELECT id, zt FROM z;
UPDATE z a JOIN z b ON a.id = b.id SET a.zt = b.zt;
UPDATE z SET zt = zt;
INSERT INTO z2 (id, zm) SELECT id + 10, zm FROM z;
REPLACE INTO z2 (id, zm) SELECT id, zm FROM z;
UPDATE z a JOIN z b ON a.id = b.id SET a.zm = b.zm;
UPDATE z SET zm = zm;
INSERT INTO z2 SELECT * FROM z;
INSERT INTO z2 SELECT * FROM z WHERE id = 2;
INSERT IGNORE INTO z2 SELECT * FROM z;
SELECT * FROM z2 ORDER BY id;
CREATE TABLE z3 SELECT zd FROM z;
-- A text that is no number is shown, and goes into a variable as the DECIMAL.
-- with: 'n/a'
SELECT id, IF(n IS NULL, ?, n) x FROM k ORDER BY id;
-- with: 'n/a'
SELECT IF(n IS NULL, ?, n) INTO @o FROM k WHERE id = 3;
SELECT @o + 0;
DROP TABLE k, w, z, z2;

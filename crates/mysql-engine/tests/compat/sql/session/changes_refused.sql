-- What a strict change refuses because a value is no date, time, year or number, wherever it's compared; and what it takes.
CREATE TABLE t (id INT PRIMARY KEY, n INT, d DATE, ti TIME, s SET('x','1','b'), y YEAR, v VARCHAR(9), de DECIMAL(6,2), db DOUBLE, k INT); INSERT INTO t VALUES (1,1,'2024-01-01','00:00:01','x',2001,'1',1,1,0),(2,5,'2024-02-29','10:00:00','1,b',2024,'x',2,2,0);
CREATE TABLE e LIKE t;
UPDATE t SET k=k WHERE n BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE n BETWEEN 'x' AND 90;
UPDATE e SET k=k WHERE n BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE 1=0 AND n BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE id=9 AND n BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE de BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE db BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE s BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE v BETWEEN 90 AND 'x';
UPDATE e SET k=k WHERE v BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE y BETWEEN 90 AND 'x';
UPDATE t SET k=k WHERE y BETWEEN 90 AND '';
UPDATE e SET k=k WHERE d <> 1;
UPDATE e SET k=k WHERE d = 1;
UPDATE t SET k=k WHERE d IN (1, '2024-01-01');
UPDATE t SET k=k WHERE d IN (1, 2);
UPDATE t SET k=k WHERE d IN (1);
UPDATE t SET k=k WHERE d NOT IN (1, DATE'2024-01-01');
UPDATE t SET k=k WHERE d <> 0;
UPDATE t SET k=k WHERE d < 20240230;
UPDATE t SET k=k WHERE d <> 20240230;
UPDATE t SET k=k WHERE d+0 <> 1;
UPDATE t SET k=k WHERE d <> 1+1;
UPDATE t SET k=k WHERE d <> n;
UPDATE t SET k=k WHERE d <> y;
UPDATE t SET k=k WHERE ti <> n;
UPDATE t SET k=k WHERE ti IN (90, '10:00:00');
UPDATE t SET k=k WHERE ti IN (90);
UPDATE t SET k=k WHERE ti IN (v, '10:00:00');
UPDATE t SET k=k WHERE ti IN (v, v);
UPDATE t SET k=k WHERE ti BETWEEN v AND v;
UPDATE t SET k=k WHERE ti BETWEEN '1' AND v;
UPDATE t SET k=k WHERE ti = v;
UPDATE t SET k=k WHERE ti <> v;
UPDATE t SET k=k WHERE d <> v;
UPDATE t SET k=k WHERE d <> CONCAT(v);
UPDATE t SET k=k WHERE CAST(v AS DATE) <> d;
UPDATE t SET k=k WHERE d <> (SELECT 'x');
UPDATE t SET k=k WHERE d <> ANY (SELECT v FROM (SELECT v FROM t) q);
UPDATE t SET k=k WHERE d IN (SELECT v FROM (SELECT v FROM t) q);
UPDATE t SET k=k WHERE CASE d WHEN v THEN 1 END;
UPDATE t SET k=k WHERE NULLIF(d, v) IS NULL;
UPDATE t SET k=k WHERE GREATEST(d, v) > 1;
SET @x='x', @n=90;
UPDATE t SET k=k WHERE d <> @x;
UPDATE t SET k=k WHERE d <> @n;
UPDATE t SET k=k WHERE ti <> @x;
UPDATE t SET k=k WHERE n <> @x;
UPDATE t SET k=k WHERE (d, n) = ('x', 1);
UPDATE t SET k=k WHERE (d, n) IN (('x', 1), ('2024-01-01', 1));
UPDATE t SET k=k WHERE d IS NOT NULL ORDER BY d = 'x' LIMIT 1;
UPDATE t SET k = d <> 'x';
UPDATE t SET k = d <> v;
UPDATE t SET k = d <> 90;
UPDATE t SET k=k WHERE IF(d <> v, 1, 0);
ALTER TABLE t ADD b BIT(8), ADD KEY (d), ADD KEY (ti), ADD KEY (y);
UPDATE t SET b = id;
-- with: 'x'
UPDATE t SET k = k WHERE d = ?;
-- with: 'x'
UPDATE t SET k = k WHERE d <> ?;
-- with: 'x'
UPDATE t SET k = k WHERE d > ?;
-- with: 'x'
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: 'x'
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: 'x'
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: 'x'
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: ''
UPDATE t SET k = k WHERE d = ?;
-- with: ''
UPDATE t SET k = k WHERE d <> ?;
-- with: ''
UPDATE t SET k = k WHERE d > ?;
-- with: ''
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: ''
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: ''
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: ''
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: 1
UPDATE t SET k = k WHERE d = ?;
-- with: 1
UPDATE t SET k = k WHERE d <> ?;
-- with: 1
UPDATE t SET k = k WHERE d > ?;
-- with: 1
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: 1
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: 1
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: 1
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: 90
UPDATE t SET k = k WHERE d = ?;
-- with: 90
UPDATE t SET k = k WHERE d <> ?;
-- with: 90
UPDATE t SET k = k WHERE d > ?;
-- with: 90
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: 90
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: 90
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: 90
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: 2.5
UPDATE t SET k = k WHERE d = ?;
-- with: 2.5
UPDATE t SET k = k WHERE d <> ?;
-- with: 2.5
UPDATE t SET k = k WHERE d > ?;
-- with: 2.5
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: 2.5
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: 2.5
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: 2.5
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: '2024-02-30'
UPDATE t SET k = k WHERE d = ?;
-- with: '2024-02-30'
UPDATE t SET k = k WHERE d <> ?;
-- with: '2024-02-30'
UPDATE t SET k = k WHERE d > ?;
-- with: '2024-02-30'
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: '2024-02-30'
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: '2024-02-30'
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: '2024-02-30'
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: 20240102
UPDATE t SET k = k WHERE d = ?;
-- with: 20240102
UPDATE t SET k = k WHERE d <> ?;
-- with: 20240102
UPDATE t SET k = k WHERE d > ?;
-- with: 20240102
UPDATE t SET k = k WHERE NOT d <=> ?;
-- with: 20240102
UPDATE t SET k = k WHERE d NOT IN (?, '2024-01-01');
-- with: 20240102
UPDATE t SET k = k WHERE d NOT BETWEEN ? AND '2024-01-01';
-- with: 20240102
DELETE FROM t WHERE d <> ? AND id > 100;
-- with: 'x'
UPDATE t SET k = k WHERE ti = ?;
-- with: 'x'
UPDATE t SET k = k WHERE ti <> ?;
-- with: 'x'
UPDATE t SET k = k WHERE ti > ?;
-- with: 'x'
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: 'x'
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: 'x'
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: 'x'
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: ''
UPDATE t SET k = k WHERE ti = ?;
-- with: ''
UPDATE t SET k = k WHERE ti <> ?;
-- with: ''
UPDATE t SET k = k WHERE ti > ?;
-- with: ''
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: ''
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: ''
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: ''
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: 90
UPDATE t SET k = k WHERE ti = ?;
-- with: 90
UPDATE t SET k = k WHERE ti <> ?;
-- with: 90
UPDATE t SET k = k WHERE ti > ?;
-- with: 90
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: 90
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: 90
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: 90
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: 20240102
UPDATE t SET k = k WHERE ti = ?;
-- with: 20240102
UPDATE t SET k = k WHERE ti <> ?;
-- with: 20240102
UPDATE t SET k = k WHERE ti > ?;
-- with: 20240102
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: 20240102
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: 20240102
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: 20240102
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: '2024-01-02'
UPDATE t SET k = k WHERE ti = ?;
-- with: '2024-01-02'
UPDATE t SET k = k WHERE ti <> ?;
-- with: '2024-01-02'
UPDATE t SET k = k WHERE ti > ?;
-- with: '2024-01-02'
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: '2024-01-02'
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: '2024-01-02'
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: '2024-01-02'
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: 2
UPDATE t SET k = k WHERE ti = ?;
-- with: 2
UPDATE t SET k = k WHERE ti <> ?;
-- with: 2
UPDATE t SET k = k WHERE ti > ?;
-- with: 2
UPDATE t SET k = k WHERE NOT ti <=> ?;
-- with: 2
UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00');
-- with: 2
UPDATE t SET k = k WHERE ti NOT BETWEEN ? AND '10:00:00';
-- with: 2
DELETE FROM t WHERE ti <> ? AND id > 100;
-- with: 'x'
UPDATE t SET k = k WHERE y = ?;
-- with: 'x'
UPDATE t SET k = k WHERE y <> ?;
-- with: 'x'
UPDATE t SET k = k WHERE y > ?;
-- with: 'x'
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: 'x'
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: 'x'
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: 'x'
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: ''
UPDATE t SET k = k WHERE y = ?;
-- with: ''
UPDATE t SET k = k WHERE y <> ?;
-- with: ''
UPDATE t SET k = k WHERE y > ?;
-- with: ''
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: ''
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: ''
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: ''
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: '2.5'
UPDATE t SET k = k WHERE y = ?;
-- with: '2.5'
UPDATE t SET k = k WHERE y <> ?;
-- with: '2.5'
UPDATE t SET k = k WHERE y > ?;
-- with: '2.5'
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: '2.5'
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: '2.5'
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: '2.5'
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: '2024-01-01'
UPDATE t SET k = k WHERE y = ?;
-- with: '2024-01-01'
UPDATE t SET k = k WHERE y <> ?;
-- with: '2024-01-01'
UPDATE t SET k = k WHERE y > ?;
-- with: '2024-01-01'
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: '2024-01-01'
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: '2024-01-01'
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: '2024-01-01'
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: 1
UPDATE t SET k = k WHERE y = ?;
-- with: 1
UPDATE t SET k = k WHERE y <> ?;
-- with: 1
UPDATE t SET k = k WHERE y > ?;
-- with: 1
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: 1
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: 1
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: 1
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: '1'
UPDATE t SET k = k WHERE y = ?;
-- with: '1'
UPDATE t SET k = k WHERE y <> ?;
-- with: '1'
UPDATE t SET k = k WHERE y > ?;
-- with: '1'
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: '1'
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: '1'
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: '1'
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: 2001
UPDATE t SET k = k WHERE y = ?;
-- with: 2001
UPDATE t SET k = k WHERE y <> ?;
-- with: 2001
UPDATE t SET k = k WHERE y > ?;
-- with: 2001
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: 2001
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: 2001
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: 2001
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: 99999
UPDATE t SET k = k WHERE y = ?;
-- with: 99999
UPDATE t SET k = k WHERE y <> ?;
-- with: 99999
UPDATE t SET k = k WHERE y > ?;
-- with: 99999
UPDATE t SET k = k WHERE NOT y <=> ?;
-- with: 99999
UPDATE t SET k = k WHERE y NOT IN (?, 2024);
-- with: 99999
UPDATE t SET k = k WHERE y NOT BETWEEN ? AND 2024;
-- with: 99999
DELETE FROM t WHERE y <> ? AND id > 100;
-- with: 'x'
UPDATE t SET k = k WHERE b = ?;
-- with: 'x'
UPDATE t SET k = k WHERE b <> ?;
-- with: 'x'
UPDATE t SET k = k WHERE b > ?;
-- with: 'x'
UPDATE t SET k = k WHERE NOT b <=> ?;
-- with: 'x'
UPDATE t SET k = k WHERE b NOT IN (?, 1);
-- with: 'x'
UPDATE t SET k = k WHERE b NOT BETWEEN ? AND 1;
-- with: 'x'
DELETE FROM t WHERE b <> ? AND id > 100;
-- with: ''
UPDATE t SET k = k WHERE b = ?;
-- with: ''
UPDATE t SET k = k WHERE b <> ?;
-- with: ''
UPDATE t SET k = k WHERE b > ?;
-- with: ''
UPDATE t SET k = k WHERE NOT b <=> ?;
-- with: ''
UPDATE t SET k = k WHERE b NOT IN (?, 1);
-- with: ''
UPDATE t SET k = k WHERE b NOT BETWEEN ? AND 1;
-- with: ''
DELETE FROM t WHERE b <> ? AND id > 100;
-- with: '2.5'
UPDATE t SET k = k WHERE b = ?;
-- with: '2.5'
UPDATE t SET k = k WHERE b <> ?;
-- with: '2.5'
UPDATE t SET k = k WHERE b > ?;
-- with: '2.5'
UPDATE t SET k = k WHERE NOT b <=> ?;
-- with: '2.5'
UPDATE t SET k = k WHERE b NOT IN (?, 1);
-- with: '2.5'
UPDATE t SET k = k WHERE b NOT BETWEEN ? AND 1;
-- with: '2.5'
DELETE FROM t WHERE b <> ? AND id > 100;
-- with: 5
UPDATE t SET k = k WHERE b = ?;
-- with: 5
UPDATE t SET k = k WHERE b <> ?;
-- with: 5
UPDATE t SET k = k WHERE b > ?;
-- with: 5
UPDATE t SET k = k WHERE NOT b <=> ?;
-- with: 5
UPDATE t SET k = k WHERE b NOT IN (?, 1);
-- with: 5
UPDATE t SET k = k WHERE b NOT BETWEEN ? AND 1;
-- with: 5
DELETE FROM t WHERE b <> ? AND id > 100;
-- with: '5'
UPDATE t SET k = k WHERE b = ?;
-- with: '5'
UPDATE t SET k = k WHERE b <> ?;
-- with: '5'
UPDATE t SET k = k WHERE b > ?;
-- with: '5'
UPDATE t SET k = k WHERE NOT b <=> ?;
-- with: '5'
UPDATE t SET k = k WHERE b NOT IN (?, 1);
-- with: '5'
UPDATE t SET k = k WHERE b NOT BETWEEN ? AND 1;
-- with: '5'
DELETE FROM t WHERE b <> ? AND id > 100;
CREATE TABLE c (id INT PRIMARY KEY, n INT, v VARCHAR(9), k INT, KEY (n));
INSERT INTO c VALUES (1, 1, '', 0), (2, 2, '0', 0), (3, 3, 'Bob', 0);
CREATE TABLE ce LIKE c;
UPDATE c SET k = k WHERE n IN ('2x', '2x', 1) ORDER BY id DESC;
-- with: '2x', '2x', 1
UPDATE c SET k = k WHERE n IN (?, ?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE n IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE c SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE n IN (1, '2x') ORDER BY id DESC;
-- with: 1, '2x'
UPDATE c SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE n IN ('2x', '2x') ORDER BY id DESC;
-- with: '2x', '2x'
UPDATE c SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE n IN ('2x') ORDER BY id DESC;
-- with: '2x'
UPDATE c SET k = k WHERE n IN (?) ORDER BY id DESC;
UPDATE c SET k = k WHERE n NOT IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE c SET k = k WHERE n NOT IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE v IN ('', 0, 0.5) ORDER BY id DESC;
-- with: '', 0, 0.5
UPDATE c SET k = k WHERE v IN (?, ?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE v IN (0, 0.5) ORDER BY id DESC;
-- with: 0, 0.5
UPDATE c SET k = k WHERE v IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE v IN ('x', 0) ORDER BY id DESC;
-- with: 'x', 0
UPDATE c SET k = k WHERE v IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE v NOT IN ('', 0) ORDER BY id DESC;
-- with: '', 0
UPDATE c SET k = k WHERE v NOT IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE id = 9 AND n IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE c SET k = k WHERE id = 9 AND n IN (?, ?) ORDER BY id DESC;
UPDATE c SET k = k WHERE id = 9 AND v IN ('', 0) ORDER BY id DESC;
-- with: '', 0
UPDATE c SET k = k WHERE id = 9 AND v IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n IN ('2x', '2x', 1) ORDER BY id DESC;
-- with: '2x', '2x', 1
UPDATE ce SET k = k WHERE n IN (?, ?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE ce SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n IN (1, '2x') ORDER BY id DESC;
-- with: 1, '2x'
UPDATE ce SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n IN ('2x', '2x') ORDER BY id DESC;
-- with: '2x', '2x'
UPDATE ce SET k = k WHERE n IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n IN ('2x') ORDER BY id DESC;
-- with: '2x'
UPDATE ce SET k = k WHERE n IN (?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE n NOT IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE ce SET k = k WHERE n NOT IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE v IN ('', 0, 0.5) ORDER BY id DESC;
-- with: '', 0, 0.5
UPDATE ce SET k = k WHERE v IN (?, ?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE v IN (0, 0.5) ORDER BY id DESC;
-- with: 0, 0.5
UPDATE ce SET k = k WHERE v IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE v IN ('x', 0) ORDER BY id DESC;
-- with: 'x', 0
UPDATE ce SET k = k WHERE v IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE v NOT IN ('', 0) ORDER BY id DESC;
-- with: '', 0
UPDATE ce SET k = k WHERE v NOT IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE id = 9 AND n IN ('2x', 1) ORDER BY id DESC;
-- with: '2x', 1
UPDATE ce SET k = k WHERE id = 9 AND n IN (?, ?) ORDER BY id DESC;
UPDATE ce SET k = k WHERE id = 9 AND v IN ('', 0) ORDER BY id DESC;
-- with: '', 0
UPDATE ce SET k = k WHERE id = 9 AND v IN (?, ?) ORDER BY id DESC;
-- with: '', 'Bob ', '2024-01-01', '2024-02-29 25:00:00'
DELETE FROM t WHERE k NOT BETWEEN ? AND ? AND d BETWEEN ? AND ? ORDER BY id;
CREATE TABLE m (id INT PRIMARY KEY, n INT, u BIGINT UNSIGNED, de DECIMAL(6,2), db DOUBLE, y YEAR, d DATE, ti TIME, v VARCHAR(9), k INT);
INSERT INTO m VALUES (1, 0, 0, 0, 0, 0, '2024-01-01', '00:00:00', '', 0), (2, 5, 5, 5, 5, 2024, '2024-02-29', '10:00:00', 'x', 0);
CREATE TABLE me LIKE m;
UPDATE m SET k = k WHERE n BETWEEN '' AND '';
UPDATE m SET k = k WHERE n BETWEEN 0 AND '';
UPDATE m SET k = k WHERE n BETWEEN '' AND 9;
UPDATE m SET k = k WHERE n NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE n BETWEEN 5 AND '';
UPDATE m SET k = k WHERE n BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE n = '';
UPDATE m SET k = k WHERE n IN ('', 5);
UPDATE m SET k = k WHERE n IN (NULL, 2);
UPDATE m SET k = k WHERE n NOT IN (NULL, 2);
UPDATE m SET k = k WHERE n > '';
UPDATE m SET k = k WHERE u BETWEEN '' AND '';
UPDATE m SET k = k WHERE u BETWEEN 0 AND '';
UPDATE m SET k = k WHERE u BETWEEN '' AND 9;
UPDATE m SET k = k WHERE u NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE u BETWEEN 5 AND '';
UPDATE m SET k = k WHERE u BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE u = '';
UPDATE m SET k = k WHERE u IN ('', 5);
UPDATE m SET k = k WHERE u IN (NULL, 2);
UPDATE m SET k = k WHERE u NOT IN (NULL, 2);
UPDATE m SET k = k WHERE u > '';
UPDATE m SET k = k WHERE de BETWEEN '' AND '';
UPDATE m SET k = k WHERE de BETWEEN 0 AND '';
UPDATE m SET k = k WHERE de BETWEEN '' AND 9;
UPDATE m SET k = k WHERE de NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE de BETWEEN 5 AND '';
UPDATE m SET k = k WHERE de BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE de = '';
UPDATE m SET k = k WHERE de IN ('', 5);
UPDATE m SET k = k WHERE de IN (NULL, 2);
UPDATE m SET k = k WHERE de NOT IN (NULL, 2);
UPDATE m SET k = k WHERE de > '';
UPDATE m SET k = k WHERE db BETWEEN '' AND '';
UPDATE m SET k = k WHERE db BETWEEN 0 AND '';
UPDATE m SET k = k WHERE db BETWEEN '' AND 9;
UPDATE m SET k = k WHERE db NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE db BETWEEN 5 AND '';
UPDATE m SET k = k WHERE db BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE db = '';
UPDATE m SET k = k WHERE db IN ('', 5);
UPDATE m SET k = k WHERE db IN (NULL, 2);
UPDATE m SET k = k WHERE db NOT IN (NULL, 2);
UPDATE m SET k = k WHERE db > '';
UPDATE m SET k = k WHERE y BETWEEN '' AND '';
UPDATE m SET k = k WHERE y BETWEEN 0 AND '';
UPDATE m SET k = k WHERE y BETWEEN '' AND 9;
UPDATE m SET k = k WHERE y NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE y BETWEEN 5 AND '';
UPDATE m SET k = k WHERE y BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE y = '';
UPDATE m SET k = k WHERE y IN ('', 5);
UPDATE m SET k = k WHERE y IN (NULL, 2);
UPDATE m SET k = k WHERE y NOT IN (NULL, 2);
UPDATE m SET k = k WHERE y > '';
UPDATE m SET k = k WHERE v BETWEEN '' AND '';
UPDATE m SET k = k WHERE v BETWEEN 0 AND '';
UPDATE m SET k = k WHERE v BETWEEN '' AND 9;
UPDATE m SET k = k WHERE v NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE v BETWEEN 5 AND '';
UPDATE m SET k = k WHERE v BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE v = '';
UPDATE m SET k = k WHERE v IN ('', 5);
UPDATE m SET k = k WHERE v IN (NULL, 2);
UPDATE m SET k = k WHERE v NOT IN (NULL, 2);
UPDATE m SET k = k WHERE v > '';
UPDATE m SET k = k WHERE ti BETWEEN '' AND '';
UPDATE m SET k = k WHERE ti BETWEEN 0 AND '';
UPDATE m SET k = k WHERE ti BETWEEN '' AND 9;
UPDATE m SET k = k WHERE ti NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE ti BETWEEN 5 AND '';
UPDATE m SET k = k WHERE ti BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE ti = '';
UPDATE m SET k = k WHERE ti IN ('', 5);
UPDATE m SET k = k WHERE ti IN (NULL, 2);
UPDATE m SET k = k WHERE ti NOT IN (NULL, 2);
UPDATE m SET k = k WHERE ti > '';
UPDATE m SET k = k WHERE d BETWEEN '' AND '';
UPDATE m SET k = k WHERE d BETWEEN 0 AND '';
UPDATE m SET k = k WHERE d BETWEEN '' AND 9;
UPDATE m SET k = k WHERE d NOT BETWEEN '' AND 9;
UPDATE m SET k = k WHERE d BETWEEN 5 AND '';
UPDATE m SET k = k WHERE d BETWEEN ' ' AND 9;
UPDATE m SET k = k WHERE d = '';
UPDATE m SET k = k WHERE d IN ('', 5);
UPDATE m SET k = k WHERE d IN (NULL, 2);
UPDATE m SET k = k WHERE d NOT IN (NULL, 2);
UPDATE m SET k = k WHERE d > '';
UPDATE me SET k = k WHERE n BETWEEN '' AND '';
UPDATE me SET k = k WHERE n BETWEEN 0 AND '';
UPDATE me SET k = k WHERE n BETWEEN '' AND 9;
UPDATE me SET k = k WHERE n NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE n BETWEEN 5 AND '';
UPDATE me SET k = k WHERE n BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE n = '';
UPDATE me SET k = k WHERE n IN ('', 5);
UPDATE me SET k = k WHERE n IN (NULL, 2);
UPDATE me SET k = k WHERE n NOT IN (NULL, 2);
UPDATE me SET k = k WHERE n > '';
UPDATE me SET k = k WHERE u BETWEEN '' AND '';
UPDATE me SET k = k WHERE u BETWEEN 0 AND '';
UPDATE me SET k = k WHERE u BETWEEN '' AND 9;
UPDATE me SET k = k WHERE u NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE u BETWEEN 5 AND '';
UPDATE me SET k = k WHERE u BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE u = '';
UPDATE me SET k = k WHERE u IN ('', 5);
UPDATE me SET k = k WHERE u IN (NULL, 2);
UPDATE me SET k = k WHERE u NOT IN (NULL, 2);
UPDATE me SET k = k WHERE u > '';
UPDATE me SET k = k WHERE de BETWEEN '' AND '';
UPDATE me SET k = k WHERE de BETWEEN 0 AND '';
UPDATE me SET k = k WHERE de BETWEEN '' AND 9;
UPDATE me SET k = k WHERE de NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE de BETWEEN 5 AND '';
UPDATE me SET k = k WHERE de BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE de = '';
UPDATE me SET k = k WHERE de IN ('', 5);
UPDATE me SET k = k WHERE de IN (NULL, 2);
UPDATE me SET k = k WHERE de NOT IN (NULL, 2);
UPDATE me SET k = k WHERE de > '';
UPDATE me SET k = k WHERE db BETWEEN '' AND '';
UPDATE me SET k = k WHERE db BETWEEN 0 AND '';
UPDATE me SET k = k WHERE db BETWEEN '' AND 9;
UPDATE me SET k = k WHERE db NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE db BETWEEN 5 AND '';
UPDATE me SET k = k WHERE db BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE db = '';
UPDATE me SET k = k WHERE db IN ('', 5);
UPDATE me SET k = k WHERE db IN (NULL, 2);
UPDATE me SET k = k WHERE db NOT IN (NULL, 2);
UPDATE me SET k = k WHERE db > '';
UPDATE me SET k = k WHERE y BETWEEN '' AND '';
UPDATE me SET k = k WHERE y BETWEEN 0 AND '';
UPDATE me SET k = k WHERE y BETWEEN '' AND 9;
UPDATE me SET k = k WHERE y NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE y BETWEEN 5 AND '';
UPDATE me SET k = k WHERE y BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE y = '';
UPDATE me SET k = k WHERE y IN ('', 5);
UPDATE me SET k = k WHERE y IN (NULL, 2);
UPDATE me SET k = k WHERE y NOT IN (NULL, 2);
UPDATE me SET k = k WHERE y > '';
UPDATE me SET k = k WHERE v BETWEEN '' AND '';
UPDATE me SET k = k WHERE v BETWEEN 0 AND '';
UPDATE me SET k = k WHERE v BETWEEN '' AND 9;
UPDATE me SET k = k WHERE v NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE v BETWEEN 5 AND '';
UPDATE me SET k = k WHERE v BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE v = '';
UPDATE me SET k = k WHERE v IN ('', 5);
UPDATE me SET k = k WHERE v IN (NULL, 2);
UPDATE me SET k = k WHERE v NOT IN (NULL, 2);
UPDATE me SET k = k WHERE v > '';
UPDATE me SET k = k WHERE ti BETWEEN '' AND '';
UPDATE me SET k = k WHERE ti BETWEEN 0 AND '';
UPDATE me SET k = k WHERE ti BETWEEN '' AND 9;
UPDATE me SET k = k WHERE ti NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE ti BETWEEN 5 AND '';
UPDATE me SET k = k WHERE ti BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE ti = '';
UPDATE me SET k = k WHERE ti IN ('', 5);
UPDATE me SET k = k WHERE ti IN (NULL, 2);
UPDATE me SET k = k WHERE ti NOT IN (NULL, 2);
UPDATE me SET k = k WHERE ti > '';
UPDATE me SET k = k WHERE d BETWEEN '' AND '';
UPDATE me SET k = k WHERE d BETWEEN 0 AND '';
UPDATE me SET k = k WHERE d BETWEEN '' AND 9;
UPDATE me SET k = k WHERE d NOT BETWEEN '' AND 9;
UPDATE me SET k = k WHERE d BETWEEN 5 AND '';
UPDATE me SET k = k WHERE d BETWEEN ' ' AND 9;
UPDATE me SET k = k WHERE d = '';
UPDATE me SET k = k WHERE d IN ('', 5);
UPDATE me SET k = k WHERE d IN (NULL, 2);
UPDATE me SET k = k WHERE d NOT IN (NULL, 2);
UPDATE me SET k = k WHERE d > '';
UPDATE m SET k = k WHERE d IN ('x', 2);
UPDATE m SET k = k WHERE d NOT IN ('x', 2);
UPDATE m SET k = k WHERE d IN (2, 'x');
UPDATE m SET k = k WHERE d IN ('x', '2024-01-01');
UPDATE m SET k = k WHERE ti = '';
UPDATE m SET k = k WHERE ti <> '';
UPDATE m SET k = k WHERE ti <=> '';
UPDATE m SET k = k WHERE ti > '';
UPDATE m SET k = k WHERE ti IN ('', '10:00:00');
UPDATE m SET k = k WHERE ti NOT IN (0, '2024-01-01');
UPDATE m SET k = k WHERE ti IN ('2024-01-01', 2);
UPDATE m SET k = k WHERE ti IN ('x', '10:00:00');
UPDATE m SET k = k WHERE u BETWEEN 'x' AND 'x';
UPDATE m SET k = k WHERE n NOT IN (0, '2024-01-01');
UPDATE m SET k = k WHERE db IN ('x', 2);
UPDATE m SET k = k WHERE id = 9 AND d IN ('x', 2);
UPDATE m SET k = k WHERE id = 0x32;
UPDATE m SET k = k WHERE id = 0x32 OR id = x'31';
UPDATE m SET k = k WHERE id IN (0x31, 7);
UPDATE m SET k = k WHERE n >= 0b110010;
UPDATE me SET k = k WHERE d IN ('x', 2);
UPDATE me SET k = k WHERE d NOT IN ('x', 2);
UPDATE me SET k = k WHERE d IN (2, 'x');
UPDATE me SET k = k WHERE d IN ('x', '2024-01-01');
UPDATE me SET k = k WHERE ti = '';
UPDATE me SET k = k WHERE ti <> '';
UPDATE me SET k = k WHERE ti <=> '';
UPDATE me SET k = k WHERE ti > '';
UPDATE me SET k = k WHERE ti IN ('', '10:00:00');
UPDATE me SET k = k WHERE ti NOT IN (0, '2024-01-01');
UPDATE me SET k = k WHERE ti IN ('2024-01-01', 2);
UPDATE me SET k = k WHERE ti IN ('x', '10:00:00');
UPDATE me SET k = k WHERE u BETWEEN 'x' AND 'x';
UPDATE me SET k = k WHERE n NOT IN (0, '2024-01-01');
UPDATE me SET k = k WHERE db IN ('x', 2);
UPDATE me SET k = k WHERE id = 9 AND d IN ('x', 2);
UPDATE me SET k = k WHERE id = 0x32;
UPDATE me SET k = k WHERE id = 0x32 OR id = x'31';
UPDATE me SET k = k WHERE id IN (0x31, 7);
UPDATE me SET k = k WHERE n >= 0b110010;
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(n, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id > 0, n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN n ELSE ? END = n;
-- with: 'x'
UPDATE m SET k = k WHERE CASE n WHEN ? THEN 1 ELSE 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(n, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE LEAST(n, ?) IS NOT NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND COALESCE(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND CASE n WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET n = COALESCE(n, ?);
-- with: 'x'
UPDATE m SET n = IF(1, n, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(y, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id > 0, y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN y ELSE ? END = y;
-- with: 'x'
UPDATE m SET k = k WHERE CASE y WHEN ? THEN 1 ELSE 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(y, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE LEAST(y, ?) IS NOT NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND COALESCE(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND CASE y WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET y = COALESCE(y, ?);
-- with: 'x'
UPDATE m SET y = IF(1, y, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(d, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id > 0, d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN d ELSE ? END = d;
-- with: 'x'
UPDATE m SET k = k WHERE CASE d WHEN ? THEN 1 ELSE 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(d, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE LEAST(d, ?) IS NOT NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND COALESCE(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND CASE d WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET d = COALESCE(d, ?);
-- with: 'x'
UPDATE m SET d = IF(1, d, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(ti, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id > 0, ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN ti ELSE ? END = ti;
-- with: 'x'
UPDATE m SET k = k WHERE CASE ti WHEN ? THEN 1 ELSE 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(ti, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE LEAST(ti, ?) IS NOT NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND COALESCE(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND CASE ti WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET ti = COALESCE(ti, ?);
-- with: 'x'
UPDATE m SET ti = IF(1, ti, ?);
-- with: '2024-01-01'
UPDATE m SET k = k WHERE COALESCE(d, ?) = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE COALESCE(d, ?) IS NULL;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE IFNULL(d, ?) = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE IF(id > 0, d, ?) = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN d ELSE ? END = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE CASE d WHEN ? THEN 1 ELSE 1 END;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE NULLIF(d, ?) IS NULL;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE NULLIF(d, ?) = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE GREATEST(d, ?) = d;
-- with: '2024-01-01'
UPDATE m SET k = k WHERE LEAST(d, ?) IS NOT NULL;
-- with: '10:00:00'
UPDATE m SET k = k WHERE COALESCE(ti, ?) = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE COALESCE(ti, ?) IS NULL;
-- with: '10:00:00'
UPDATE m SET k = k WHERE IFNULL(ti, ?) = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE IF(id > 0, ti, ?) = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN ti ELSE ? END = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE CASE ti WHEN ? THEN 1 ELSE 1 END;
-- with: '10:00:00'
UPDATE m SET k = k WHERE NULLIF(ti, ?) IS NULL;
-- with: '10:00:00'
UPDATE m SET k = k WHERE NULLIF(ti, ?) = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE GREATEST(ti, ?) = ti;
-- with: '10:00:00'
UPDATE m SET k = k WHERE LEAST(ti, ?) IS NOT NULL;
-- with: 5
UPDATE m SET k = k WHERE COALESCE(n, ?) = n;
-- with: 5
UPDATE m SET k = k WHERE COALESCE(n, ?) IS NULL;
-- with: 5
UPDATE m SET k = k WHERE IFNULL(n, ?) = n;
-- with: 5
UPDATE m SET k = k WHERE IF(id > 0, n, ?) = n;
-- with: 5
UPDATE m SET k = k WHERE CASE WHEN id > 0 THEN n ELSE ? END = n;
-- with: 5
UPDATE m SET k = k WHERE CASE n WHEN ? THEN 1 ELSE 1 END;
-- with: 5
UPDATE m SET k = k WHERE NULLIF(n, ?) IS NULL;
-- with: 5
UPDATE m SET k = k WHERE NULLIF(n, ?) = n;
-- with: 5
UPDATE m SET k = k WHERE GREATEST(n, ?) = n;
-- with: 5
UPDATE m SET k = k WHERE LEAST(n, ?) IS NOT NULL;
INSERT INTO m (id, k) VALUES (3, 0);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(n, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id < 3, n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id < 3 THEN n ELSE ? END = n;
-- with: 'x'
UPDATE m SET k = k WHERE CASE n WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(n, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(n, ?) = n;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND NULLIF(n, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND GREATEST(n, ?) = n;
-- with: 'x'
UPDATE m SET n = COALESCE(n, ?) WHERE id < 3;
-- with: 'x'
UPDATE m SET n = COALESCE(n, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(y, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id < 3, y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id < 3 THEN y ELSE ? END = y;
-- with: 'x'
UPDATE m SET k = k WHERE CASE y WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(y, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(y, ?) = y;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND NULLIF(y, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND GREATEST(y, ?) = y;
-- with: 'x'
UPDATE m SET y = COALESCE(y, ?) WHERE id < 3;
-- with: 'x'
UPDATE m SET y = COALESCE(y, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(d, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id < 3, d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id < 3 THEN d ELSE ? END = d;
-- with: 'x'
UPDATE m SET k = k WHERE CASE d WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(d, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(d, ?) = d;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND NULLIF(d, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND GREATEST(d, ?) = d;
-- with: 'x'
UPDATE m SET d = COALESCE(d, ?) WHERE id < 3;
-- with: 'x'
UPDATE m SET d = COALESCE(d, ?);
-- with: 'x'
UPDATE m SET k = k WHERE COALESCE(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE IFNULL(ti, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE IF(id < 3, ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE CASE WHEN id < 3 THEN ti ELSE ? END = ti;
-- with: 'x'
UPDATE m SET k = k WHERE CASE ti WHEN ? THEN 1 END;
-- with: 'x'
UPDATE m SET k = k WHERE NULLIF(ti, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE GREATEST(ti, ?) = ti;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND NULLIF(ti, ?) IS NULL;
-- with: 'x'
UPDATE m SET k = k WHERE id = 9 AND GREATEST(ti, ?) = ti;
-- with: 'x'
UPDATE m SET ti = COALESCE(ti, ?) WHERE id < 3;
-- with: 'x'
UPDATE m SET ti = COALESCE(ti, ?);
DROP TABLE t, e, c, ce, m, me;

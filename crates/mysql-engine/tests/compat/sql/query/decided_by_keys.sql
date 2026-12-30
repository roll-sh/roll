-- Columns that GROUP BY doesn't name and its keys decide: answered with ONLY_FULL_GROUP_BY, and the others refused (1055, 1140, 3065).
CREATE TABLE city (id INT PRIMARY KEY, name VARCHAR(20), code INT UNIQUE, zone INT NOT NULL, part INT NOT NULL, UNIQUE KEY (zone, part));
CREATE TABLE cust (id INT PRIMARY KEY, name VARCHAR(20), city INT, born DATE, mail VARCHAR(20) NOT NULL UNIQUE);
CREATE TABLE ord (id INT PRIMARY KEY, cust_id INT, total DECIMAL(9,2), parts INT, note VARCHAR(20));
INSERT INTO city VALUES (1, 'Ulm', 5, 1, 1), (2, 'Oslo', 6, 1, 2), (3, 'Rome', NULL, 2, 1), (4, 'Bern', NULL, 2, 2);
INSERT INTO cust VALUES (1, 'Ann', 1, '2001-01-01', 'a'), (2, 'Bob', NULL, NULL, 'b'), (3, 'Zoe', 2, '1999-12-31', 'z'), (4, 'Jan', 9, NULL, 'j');
INSERT INTO ord VALUES (1, 1, 10, 3, 'x'), (2, 1, 20, 7, NULL), (3, 2, 5, 2, 'y'), (4, NULL, 1, 3, 'z'), (5, 77, 2, 1, 'none'), (6, 3, 7.5, 4, 'x');

-- A join to a key, and rows without a partner.
SELECT o.id, c.name, SUM(o.total) FROM ord o JOIN cust c ON c.id = o.cust_id GROUP BY o.id ORDER BY o.id;
SELECT o.id, c.name, SUM(o.total) FROM ord o LEFT JOIN cust c ON c.id = o.cust_id GROUP BY o.id ORDER BY o.id;
SELECT o.cust_id, c.name, SUM(o.total) FROM ord o LEFT JOIN cust c ON c.id = o.cust_id GROUP BY o.cust_id ORDER BY o.cust_id;
SELECT o.cust_id, c.name, COUNT(*) FROM ord o, cust c WHERE c.id = o.cust_id GROUP BY o.cust_id ORDER BY c.name;
SELECT c.id, c.name, y.name, SUM(o.total) FROM cust c LEFT JOIN ord o ON o.cust_id = c.id LEFT JOIN city y ON y.id = c.city GROUP BY c.id ORDER BY y.name, c.id;
SELECT o.id, y.name FROM ord o LEFT JOIN (cust c JOIN city y ON y.id = c.city) ON c.id = o.cust_id GROUP BY o.id ORDER BY o.id;
SELECT o.id, y.name FROM ord o LEFT JOIN (cust c LEFT JOIN city y ON y.id = c.city) ON c.id = o.cust_id GROUP BY o.id ORDER BY o.id;
SELECT c.id, y.name FROM ord o LEFT JOIN (cust c LEFT JOIN city y ON y.id = c.city) ON c.id = o.cust_id GROUP BY c.id ORDER BY c.id;
SELECT o.id, UPPER(c.name), IF(c.born > '2000-01-01', c.mail, y.name) FROM ord o JOIN cust c ON c.id = o.cust_id LEFT JOIN city y ON y.id = c.city GROUP BY o.id ORDER BY o.id;
SELECT id, c.name FROM cust c JOIN city y USING (id) GROUP BY id ORDER BY id;
SELECT c.name FROM city y RIGHT JOIN cust c ON y.id = c.city GROUP BY c.mail ORDER BY c.mail;

-- The other way round there are several, and one of a side that may be missing says nothing of the other.
SELECT c.id, o.note FROM ord o JOIN cust c ON c.id = o.cust_id GROUP BY c.id;
SELECT o.id FROM ord o LEFT JOIN cust c ON c.id = o.cust_id GROUP BY c.id;
SELECT o.cust_id FROM ord o LEFT JOIN cust c ON c.id = o.cust_id GROUP BY c.id;
SELECT o.cust_id FROM ord o LEFT JOIN cust c ON c.id = o.cust_id WHERE c.name > 'A' GROUP BY c.id ORDER BY 1;
-- Whether there is a partner hangs on all that the condition reads.
SELECT o.cust_id, c.name FROM ord o LEFT JOIN cust c ON c.id = o.cust_id AND o.parts > 5 GROUP BY o.cust_id;
SELECT o.cust_id, o.parts, c.name FROM ord o LEFT JOIN cust c ON c.id = o.cust_id AND o.parts > 5 GROUP BY o.cust_id, o.parts ORDER BY 1, 2;
SELECT o.cust_id, c.name FROM ord o LEFT JOIN cust c ON c.id = o.cust_id AND c.born > '2000-01-01' GROUP BY o.cust_id ORDER BY 1;
SELECT o.cust_id, c.name FROM ord o LEFT JOIN cust c ON c.id = o.cust_id OR c.id = 2 GROUP BY o.cust_id;
SELECT y.name, COUNT(*) FROM cust c LEFT JOIN city y ON y.id = 1;
SELECT y.name, COUNT(*) FROM cust c LEFT JOIN city y ON y.id = 1 AND c.id > 2;

-- Constants, and what isn't one.
SELECT name, COUNT(*) FROM cust WHERE id = 1;
SELECT name, COUNT(*) FROM cust WHERE id = 99;
SELECT name, COUNT(*) FROM cust WHERE id = '1';
SELECT name, COUNT(*) FROM cust WHERE id = 1 + 1;
SELECT name, city, COUNT(*) FROM cust WHERE name = 'ann' GROUP BY city;
SELECT c.name, SUM(o.total) FROM ord o JOIN cust c ON c.id = o.cust_id WHERE c.id = 1;
SELECT name, COUNT(*) FROM cust WHERE id = 1 OR id = 1;
SELECT name, COUNT(*) FROM cust WHERE id <=> 1;
SELECT name, COUNT(*) FROM cust WHERE id = @x;
SELECT name, COUNT(*) FROM cust WHERE id = CONNECTION_ID();
SELECT name, COUNT(*) FROM cust WHERE id = (SELECT MIN(id) FROM ord);
PREPARE p FROM 'SELECT name, COUNT(*) FROM cust WHERE id = ?';
-- with: 3
SELECT o.id, c.name FROM ord o JOIN cust c ON c.id = o.cust_id WHERE o.parts > ? GROUP BY o.id ORDER BY o.id;

-- A unique key: whole, and without NULLs.
SELECT mail, name FROM cust GROUP BY mail ORDER BY mail;
SELECT code, name FROM city GROUP BY code;
SELECT code, name FROM city WHERE code IS NOT NULL GROUP BY code ORDER BY code;
SELECT code, name FROM city WHERE code > 5 GROUP BY code;
SELECT y.code, y.name FROM city y JOIN ord o ON o.id = y.code GROUP BY y.code ORDER BY 1;
SELECT zone, name FROM city GROUP BY zone;
SELECT zone, name FROM city WHERE part = 1 GROUP BY zone ORDER BY zone;
SELECT zone, part, name FROM city GROUP BY part, zone ORDER BY zone, part;

-- Queries in FROM.
SELECT d.id, d.name FROM (SELECT * FROM cust) d GROUP BY d.id ORDER BY d.id;
SELECT d.id, d.name FROM (SELECT * FROM cust ORDER BY id LIMIT 2) d GROUP BY d.id ORDER BY d.id;
SELECT c.id, c.name, d.n, d.t FROM cust c JOIN (SELECT cust_id, COUNT(*) n, SUM(total) t FROM ord GROUP BY cust_id) d ON d.cust_id = c.id GROUP BY c.id ORDER BY c.id;
SELECT d.parts, d.t FROM (SELECT cust_id, parts, SUM(total) t FROM ord GROUP BY cust_id, parts) d GROUP BY d.parts;
SELECT d.cust_id, d.t FROM (SELECT cust_id, SUM(total) t FROM ord GROUP BY cust_id WITH ROLLUP) d GROUP BY d.cust_id;
SELECT d.id, d.name FROM (SELECT id, name FROM cust UNION SELECT id, name FROM city) d GROUP BY d.id;
SELECT d.id, d.n FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY name DESC) n FROM cust) d GROUP BY d.id ORDER BY d.id;
WITH q AS (SELECT cust_id, SUM(total) t FROM ord GROUP BY cust_id) SELECT a.cust_id, a.t, b.t FROM q a JOIN q b ON b.cust_id = a.cust_id GROUP BY a.cust_id ORDER BY 1;
SELECT c.id, x.name FROM cust c, LATERAL (SELECT y.name FROM city y WHERE y.id = c.city) x GROUP BY c.id ORDER BY c.id;
SELECT x.id, x.n FROM cust c, LATERAL (SELECT y.id, y.zone + c.id n FROM city y WHERE y.id < 3) x GROUP BY x.id;
CREATE VIEW sums AS SELECT c.id, c.name, y.name town, SUM(o.total) t FROM ord o JOIN cust c ON c.id = o.cust_id LEFT JOIN city y ON y.id = c.city GROUP BY c.id;
SELECT * FROM sums ORDER BY id;
SELECT s.id, s.town, s.t, COUNT(*) FROM sums s JOIN ord o ON o.cust_id = s.id GROUP BY s.id ORDER BY s.id;
SELECT town, name FROM sums GROUP BY town;

-- The row around a query is one while it is answered.
SELECT c.id, (SELECT y.name FROM city y WHERE y.id = c.city GROUP BY y.zone) FROM cust c ORDER BY c.id;
SELECT c.id, (SELECT CONCAT(y.name, COUNT(*)) FROM city y WHERE y.id = c.city) FROM cust c ORDER BY c.id;
SELECT c.id, (SELECT y.name FROM city y WHERE y.zone = c.city GROUP BY y.zone) FROM cust c;

-- HAVING, ORDER BY, windows and totals.
SELECT o.id FROM ord o JOIN cust c ON c.id = o.cust_id GROUP BY o.id ORDER BY c.name DESC, o.id;
SELECT o.id, c.name n FROM ord o JOIN cust c ON c.id = o.cust_id GROUP BY o.id HAVING n > 'B' ORDER BY o.id;
SELECT o.id, ROW_NUMBER() OVER (ORDER BY c.name, o.id) FROM ord o JOIN cust c ON c.id = o.cust_id GROUP BY o.id ORDER BY o.id;
SELECT id, name FROM cust GROUP BY id WITH ROLLUP;
SELECT id, COUNT(*) FROM cust GROUP BY id WITH ROLLUP;
SELECT DISTINCT city FROM cust ORDER BY name;
SELECT DISTINCT id FROM cust ORDER BY name;
SELECT DISTINCT zone FROM city ORDER BY zone * -1;
SELECT DISTINCT zone, part FROM city ORDER BY zone + part, zone;
SELECT DISTINCT zone FROM city ORDER BY zone + part;
SELECT DISTINCT zone FROM city GROUP BY zone ORDER BY MAX(part), zone;
SELECT DISTINCT MAX(part) FROM city GROUP BY zone ORDER BY zone;

-- The name in GROUP BY is the column's, not the item's.
SELECT city = 1 AS name, COUNT(*) FROM cust GROUP BY name;
SELECT id AS name FROM cust GROUP BY name;

-- Into tables.
CREATE TABLE into_it (id INT, name VARCHAR(20), q DOUBLE, t VARCHAR(40));
INSERT INTO into_it SELECT o.id, c.name, SUM(o.total), y.name FROM ord o JOIN cust c ON c.id = o.cust_id LEFT JOIN city y ON y.id = c.city GROUP BY o.id;
SELECT * FROM into_it ORDER BY id;
INSERT INTO into_it SELECT o.cust_id, o.note, 1, 'x' FROM ord o GROUP BY o.cust_id;

-- Columns of several types that are equal, and what is made of a key.
CREATE TABLE n (id INT PRIMARY KEY, big BIGINT UNSIGNED NOT NULL UNIQUE, price DECIMAL(9,2) NOT NULL UNIQUE, d DATE NOT NULL UNIQUE, at DATETIME NOT NULL UNIQUE, ts TIMESTAMP NOT NULL UNIQUE, s VARCHAR(20) NOT NULL UNIQUE, m VARCHAR(40) CHARACTER SET utf8mb3 NOT NULL UNIQUE, v INT);
INSERT INTO n VALUES (1, 1, 1, '2024-01-01', '2024-01-01', '2024-01-01', 'Ann', 'Ann', 10), (2, 2, 2, '2024-01-02', '2024-01-02 10:00:00', '2024-01-02 10:00:00', 'Bob', 'Bob', 20), (3, 3, 3.5, '2024-01-03', '2024-01-03', '2024-01-03', 'Zoe', 'Zoe', 30);
SELECT v, COUNT(*) FROM n WHERE big = '2';
SELECT v, COUNT(*) FROM n WHERE price = '3.5';
SELECT v, COUNT(*) FROM n WHERE price = 2;
SELECT v, COUNT(*) FROM n WHERE d = '2024-01-02';
SELECT v, COUNT(*) FROM n WHERE at = '2024-01-03';
SELECT v, COUNT(*) FROM n WHERE ts = '2024-01-02 10:00:00';
SELECT v, COUNT(*) FROM n WHERE s = 'ann';
SELECT v, COUNT(*) FROM n WHERE m = 'bob';
SELECT a.id, b.v FROM n a JOIN n b ON b.big = a.id GROUP BY a.id ORDER BY a.id;
SELECT a.id, b.v FROM n a JOIN n b ON b.price = a.id GROUP BY a.id ORDER BY a.id;
SELECT a.id, b.v FROM n a JOIN n b ON b.id = a.price GROUP BY a.id ORDER BY a.id;
SELECT a.id, b.v FROM n a JOIN n b ON b.d = a.at GROUP BY a.id ORDER BY a.id;
SELECT a.id, b.v FROM n a JOIN n b ON b.at = a.d GROUP BY a.id ORDER BY a.id;
SELECT a.s, b.v FROM n a JOIN n b ON b.s = a.s GROUP BY a.s ORDER BY a.s;
SELECT a.id, b.v FROM n a LEFT JOIN n b ON b.s = a.m GROUP BY a.id ORDER BY a.id;
SELECT UPPER(name), CONCAT(name, '!'), HEX(name), COUNT(*) FROM cust GROUP BY name ORDER BY name;
CREATE VIEW loud AS SELECT id, name, UPPER(name) big, LOWER(name) small FROM cust;
SELECT big, small FROM loud GROUP BY name ORDER BY name;
SELECT d.big FROM (SELECT name, UPPER(name) big FROM cust LIMIT 9) d GROUP BY d.name ORDER BY d.name;

-- Which values there are is asked of all rows: IN, ANY, ALL and EXISTS leave out a GROUP BY that nothing is asked of.
CREATE TABLE w (id INT, b INT NOT NULL, c INT, n DECIMAL(10,2), k INT);
INSERT INTO w VALUES (1, 1, 3, 1, 3), (2, 1, 5, 2, 7), (3, 2, 7, 5, 9), (4, 2, NULL, NULL, 1);
CREATE TABLE q (x INT);
INSERT INTO q VALUES (3), (5), (7), (9);
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x NOT IN (SELECT c FROM w WHERE c > 0 GROUP BY b) ORDER BY x;
SELECT x, x IN (SELECT c FROM w GROUP BY b) y FROM q ORDER BY x;
SELECT x FROM q WHERE x > ANY (SELECT c FROM w GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x >= ALL (SELECT c FROM w WHERE c > 0 GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x IN (SELECT DISTINCT c FROM w GROUP BY b ORDER BY id) ORDER BY x;
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY b UNION SELECT 9) ORDER BY x;
SELECT x FROM q WHERE (x, 1) IN (SELECT c, b FROM w GROUP BY id) ORDER BY x;
SELECT x FROM q WHERE EXISTS (SELECT c FROM w WHERE w.c = q.x GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x IN (SELECT MAX(c) FROM w GROUP BY b) ORDER BY x;
SELECT id FROM w WHERE n / k IN (SELECT COALESCE(n, 0) / k FROM w GROUP BY n / k, id, k) ORDER BY id;
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY b HAVING b > 1);
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY b WITH ROLLUP);
SELECT x FROM q WHERE x = (SELECT c FROM w WHERE id < 3 GROUP BY b);
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY nosuch);
SET sql_mode = 'STRICT_TRANS_TABLES';
SELECT x FROM q WHERE x IN (SELECT c FROM w GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x NOT IN (SELECT c FROM w WHERE c > 0 GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x > ANY (SELECT c + 3 FROM w GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE x >= ALL (SELECT c FROM w WHERE c > 0 GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE EXISTS (SELECT 1 FROM w WHERE c = q.x GROUP BY b) ORDER BY x;
SELECT x FROM q WHERE NOT EXISTS (SELECT 1 FROM w WHERE c = q.x GROUP BY b) ORDER BY x;
-- (Two groups, and four rows.)
SELECT COUNT(*) FROM q WHERE EXISTS (SELECT c FROM w GROUP BY b LIMIT 1 OFFSET 2);
SELECT COUNT(*) FROM q WHERE EXISTS ((SELECT b FROM w GROUP BY b) LIMIT 2, 1);
SELECT COUNT(*) FROM q WHERE EXISTS (SELECT c FROM w GROUP BY b LIMIT 1 OFFSET 4);
SELECT COUNT(*) FROM q WHERE EXISTS (SELECT b FROM w GROUP BY b UNION SELECT 1 LIMIT 2, 1);
SELECT COUNT(*) FROM q WHERE EXISTS (SELECT MAX(c) FROM w GROUP BY b LIMIT 1 OFFSET 2);
DELETE FROM q WHERE x IN (SELECT c FROM w GROUP BY b);
SELECT * FROM q ORDER BY x;
INSERT INTO q VALUES (3), (5), (7);
UPDATE q SET x = -x WHERE x NOT IN (SELECT c FROM w WHERE c > 0 GROUP BY b);
SELECT * FROM q ORDER BY x;
UPDATE q SET x = 0 WHERE x >= ALL (SELECT c FROM w WHERE c > 0 GROUP BY b);
SELECT * FROM q ORDER BY x;
DELETE FROM q WHERE EXISTS (SELECT 1 FROM w WHERE c = x GROUP BY b);
SELECT * FROM q ORDER BY x;

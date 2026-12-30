-- CREATE TABLE … SELECT: the columns that a query's expressions make. They stay in the table.
CREATE TABLE r (id INT PRIMARY KEY, n INT, nn INT NOT NULL, u INT UNSIGNED, b BIGINT, ub BIGINT UNSIGNED, si SMALLINT, ti TINYINT, y YEAR, bt BIT(5),
  v VARCHAR(40), w VARCHAR(512), w3 VARCHAR(513), l VARCHAR(600) CHARACTER SET latin1, vb VARBINARY(600), bi VARBINARY(512), tx TEXT, tt TINYTEXT, m DECIMAL(10,2), d DATE, f DOUBLE, j JSON);
INSERT INTO r (id, n, nn, u, v, m) VALUES (1, 1, 1, 1, 'a', 1.25), (2, NULL, 2, NULL, NULL, NULL);

-- Whole numbers: INT where they are no longer than one, and not everywhere.
CREATE TABLE c1 SELECT 1 a, 12345678 b, 123456789 c, -123456789 d, TRUE e, 1 + 1 f, n g, -n h, n + 1 i, n % 5 j, n DIV 5 k, u DIV 5 l, si + si m, ABS(n) o, ROUND(n) p, SIGN(n) q, n & 1 s, BIT_COUNT(n) t, y + 1 x, bt + 1 z FROM r;
SHOW CREATE TABLE c1;
CREATE TABLE c2 SELECT LENGTH(v) a, CHAR_LENGTH(tx) b, LOCATE('a', v) c, ASCII(v) d, ORD(v) e, CRC32(v) f, FIELD(v, 'a') g, FIND_IN_SET('a', v) h, YEAR(d) i, MONTH(d) j, TO_DAYS(d) k, DATEDIFF(d, d) m, UNIX_TIMESTAMP(d) o, TIMESTAMPDIFF(DAY, d, d) p, JSON_LENGTH(j) q, n = 1 s, n IS NULL t, n XOR 1 x FROM r;
SHOW CREATE TABLE c2;
-- One of several: COALESCE goes by its length, IFNULL by its type.
CREATE TABLE c3 SELECT COALESCE(n, 5) a, IFNULL(n, 5) b, COALESCE(LENGTH(v), 0) c, IFNULL(LENGTH(v), 0) d, COALESCE(n, b) e, COALESCE(n, u) f, COALESCE(si, ti) g, COALESCE(si, u) h, COALESCE(u DIV 5, -1) i, COALESCE(ub, 5) j, IFNULL(CRC32(v), 0) k, IF(id = 1, n, 2) m, IF(id = 1, LENGTH(v), 0) o, CASE WHEN id = 1 THEN 1 END p, NULLIF(n, 1) q, GREATEST(n, 1) s FROM r;
SHOW CREATE TABLE c3;
CREATE TABLE c4 SELECT COUNT(*) a, MAX(n) b, MAX(LENGTH(v)) c, MIN(1) d, MIN(si) e, LENGTH(MAX(v)) f, IFNULL(MAX(n), 0) g, SUM(n) h, SUM(n + 5) i, SUM(n + ub) j, SUM(ub + ub) k, SUM(b + b) m, AVG(n + ub) o, AVG(b) p, BIT_OR(n) q FROM r;
SHOW CREATE TABLE c4;

-- Texts: from 513 characters on a TEXT, but for the largest of a column.
CREATE TABLE c5 SELECT CONCAT(w, '') a, CONCAT(w3, '') b, COALESCE(w3, 'a') c, UPPER(tx) d, UPPER(tt) e, CONCAT(tt, 'a') f, LEFT(tx, 512) g, LEFT(tx, 513) h, HEX(w) i, MD5(v) j, SHA2(v, 256) k, CONCAT(l, '') m, CONCAT(vb, '') o, CONCAT(bi, '') p, REPEAT(v, 12) q, REPEAT(v, 13) s, RPAD(v, 600, 'a') t, CONCAT(n, '') x, CONCAT(j, '') z FROM r;
SHOW CREATE TABLE c5;
CREATE TABLE c6 SELECT CAST(v AS CHAR) a, CAST(tx AS CHAR) b, CAST(n AS CHAR) c, CAST(v AS CHAR(600)) d, CAST(v AS BINARY) e, CAST(v AS BINARY(600)) f, CAST(n AS BINARY) g, COALESCE(d, 'a') h, COALESCE(d, n) i, COALESCE(d, w3) j, ELT(1, w3) k, _latin1'abc' m, x'41' o, b'101' p, 'a' q, '' s, NULL t FROM r;
SHOW CREATE TABLE c6;
CREATE TABLE em (e ENUM('é', '日本語', 'a'), s SET('é', '日本語', 'a'));
INSERT INTO em VALUES ('日本語', 'é,日本語'), ('é', 'a'), (NULL, NULL);
CREATE TABLE c6b SELECT CAST(e AS BINARY) a, CAST(s AS BINARY) b, CONVERT(e, BINARY) c, CAST(e AS CHAR) d, CAST(s AS CHAR) f, CONCAT(CAST(e AS BINARY), 'x') g FROM em;
SELECT HEX(a), HEX(b), HEX(c), d, f, HEX(g) FROM c6b;
SHOW CREATE TABLE c6b;
CREATE TABLE c7 SELECT MAX(w3) a, MAX(CONCAT(w3, '')) b, GROUP_CONCAT(v) c, GROUP_CONCAT(vb) d, GROUP_CONCAT(l) e, GROUP_CONCAT(n) f, ANY_VALUE(w3) g FROM r;
SHOW CREATE TABLE c7;
SET group_concat_max_len = 512;
CREATE TABLE c8 SELECT GROUP_CONCAT(v) a, GROUP_CONCAT(vb) b FROM r;
SHOW CREATE TABLE c8;
SET group_concat_max_len = 1000000;
CREATE TABLE c9 SELECT GROUP_CONCAT(v) a, GROUP_CONCAT(vb) b FROM r;
SHOW CREATE TABLE c9;
SET group_concat_max_len = DEFAULT;

-- Of other queries, and of days and times, whose first value depends on the mode.
CREATE TABLE d1 SELECT n x FROM r UNION SELECT 5;
SHOW CREATE TABLE d1;
CREATE TABLE d2 SELECT 1 x UNION SELECT NULL;
SHOW CREATE TABLE d2;
CREATE TABLE d3 SELECT w x FROM r UNION SELECT w3 FROM r;
SHOW CREATE TABLE d3;
CREATE TABLE d4 SELECT x, y, z, x + 0 s FROM (SELECT LENGTH(v) x, 1 y, CONCAT(w3, '') z FROM r) q;
SHOW CREATE TABLE d4;
CREATE TABLE d5 SELECT NOW() a, CURDATE() b, CURTIME() c, CURTIME(3) d;
SHOW CREATE TABLE d5;
SET sql_mode = '';
CREATE TABLE d6 SELECT NOW() a, CURDATE() b, CURTIME() c, NOW(3) d;
SHOW CREATE TABLE d6;
SET sql_mode = DEFAULT;

-- What is sent: a column of the type that the parameter has, and it takes NULL.
SET @t = 'none', @n = NULL, @i = 5, @u = 18446744073709551615, @d = 1.5, @f = 1.5e0;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, COALESCE(v, ?) b, CONCAT(v, ?) c, UPPER(?) d, LEFT(?, 2) e, IF(id = 1, ?, v) f FROM r';
EXECUTE p USING @t, @t, @t, @t, @t, @t;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, COALESCE(v, ?) b, COALESCE(n, ?) c, COALESCE(m, ?) d, COALESCE(d, ?) e, n + ? f, IF(id = 1, ?, n) g FROM r';
EXECUTE p USING @n, @n, @n, @n, @n, @n, @n;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, ? + 1 b, n + ? c, COALESCE(n, ?) d, COALESCE(u, ?) e, COALESCE(nn, ?) f, IFNULL(nn, ?) g, GREATEST(n, ?) h, COALESCE(m, ?) i, n DIV ? j FROM r';
EXECUTE p USING @i, @i, @i, @i, @i, @i, @i, @i, @i, @i;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, COALESCE(n, ?) b, COALESCE(ub, ?) c FROM r';
EXECUTE p USING @u, @u, @u;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, COALESCE(m, ?) b, COALESCE(f, ?) c, -? d, ROUND(?, 1) e FROM r';
EXECUTE p USING @d, @d, @d, @d, @d;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT ? a, COALESCE(m, ?) b, n + ? c FROM r';
EXECUTE p USING @f, @f, @f;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT SUM(?) a, SUM(n + ?) b, COUNT(?) c, GROUP_CONCAT(?) d, MAX(?) e FROM r';
EXECUTE p USING @i, @i, @i, @i, @i;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT n x FROM r UNION SELECT ?';
EXECUTE p USING @t;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT n / 3 x FROM r UNION SELECT ?';
EXECUTE p USING @i;
SHOW CREATE TABLE u;
DROP TABLE u;
PREPARE p FROM 'CREATE TABLE u SELECT v x FROM r UNION SELECT ?';
EXECUTE p USING @n;
SHOW CREATE TABLE u;
DROP TABLE u;
-- with: 'abc'
CREATE TABLE u SELECT ? a FROM r;
SHOW CREATE TABLE u;
DROP TABLE u;
-- with: 5
CREATE TABLE u SELECT ? a FROM r;
SHOW CREATE TABLE u;
DROP TABLE u;

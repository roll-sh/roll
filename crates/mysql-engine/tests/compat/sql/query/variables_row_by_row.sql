-- User variables that get a value in each row: running sums, row numbers, ranks and the row before, as they were done without window functions.
CREATE TABLE t (id INT PRIMARY KEY, g INT, x DECIMAL(10,2), f DOUBLE, u BIGINT UNSIGNED, i INT, d DATE, s VARCHAR(9), b BIT(8), y YEAR);
INSERT INTO t VALUES (1, 1, 2.50, 0.1, 5, 7, '2024-01-01', 'a', 65, 2024), (2, 1, 3.75, 0.25, 3, -7, '2024-01-03', 'a', 66, 2024), (3, 2, 1.25, 1e3, 9, 0, '2024-02-01', 'B', 3, 1999), (4, 2, 0.10, NULL, 0, 3, '2024-02-02', 'b', 0, 2001), (5, 1, 9.00, 7, 1, 1, '2023-02-02', 'c', 1, 1990);
CREATE TABLE w (k INT, id INT, a VARCHAR(80), b VARCHAR(80), c VARCHAR(80));
CREATE TABLE z (id INT PRIMARY KEY, a DECIMAL(30,6), b DOUBLE);
CREATE TABLE n (id INT PRIMARY KEY, x INT, g INT);
INSERT INTO n WITH RECURSIVE q AS (SELECT 1 k UNION ALL SELECT k + 1 FROM q WHERE k < 700) SELECT k, k * 7919 % 701, k % 5 FROM q;
-- A sum and a rank within groups. The group before is NULL, was never set, is 0, is empty.
SET @t = 0, @p = NULL;
INSERT INTO w (k, id, a, b) SELECT 1, id, @t := IF(@p = g, @t + x, x), @p := g FROM t WHERE id < 5;
INSERT INTO w (k, id, a, b) SELECT 2, id, @t1 := IF(@p1 = g, @t1 + x, x), @p1 := g FROM t WHERE id < 5;
SET @t2 = 0, @p2 = 0;
INSERT INTO w (k, id, a, b) SELECT 3, id, @t2 := IF(@p2 = g, @t2 + x, x), @p2 := g FROM t WHERE id < 5;
SET @t3 = NULL, @p3 = '';
INSERT INTO w (k, id, a, b) SELECT 4, id, @t3 := CASE WHEN @p3 = g THEN @t3 + 1 ELSE 1 END, @p3 := g FROM t WHERE id < 5;
SELECT * FROM w ORDER BY k, id;
DELETE FROM w;
SET @n = NULL, @p = NULL;
INSERT INTO w (k, id, a, b) SELECT 5, id, @n := IF(@p = s, @n + 1, 1), @p := s FROM t;
INSERT INTO w (k, id, a, b) SELECT 6, id, @n4 := IF(@p4 = s, @n4 + 1, 1), @p4 := s FROM t;
SET @p5 = '';
INSERT INTO w (k, id, a, b) SELECT 7, id, @n5 := IF(@p5 = x, @n5 + 1, 1), @p5 := x FROM t;
SET @p6 = NULL;
INSERT INTO w (k, id, a, b) SELECT 8, id, @n6 := IF(@p6 = d, @n6 + 1, 1), @p6 := d FROM t;
SELECT * FROM w ORDER BY k, id;
DELETE FROM w;
-- A sum over all rows. A variable that was an integer, or never had a value beside one, counts in whole numbers where IFNULL hands it on.
SET @a = NULL, @b = 0, @c = '', @e = 1.5, @f = 2e0;
INSERT INTO w (k, id, a, b, c) SELECT 9, id, @a := IFNULL(@a, 0) + x, @b := IFNULL(@b, 0) + x, @c := @c + x FROM t;
INSERT INTO w (k, id, a, b, c) SELECT 10, id, @e := COALESCE(@e, 0) + x, @f := COALESCE(@f, 0) + x, @o := COALESCE(@o, 0) + x FROM t;
SET @a = 0, @b = 0, @c = 0;
INSERT INTO w (k, id, a, b, c) SELECT 11, id, @a := @a + x, @b := @b + f, @c := @c + u FROM t WHERE id < 4;
SELECT * FROM w ORDER BY k, id;
SELECT @a, @b, @c, @e, @f, @o;
-- A double counts with all its digits, and is a text with 15.
SET @a = NULL, @b = NULL, @c = '', @l = NULL;
INSERT INTO w (k, id, a, b, c) SELECT 22, id, @a := IF(id = 1, f / 3, @a + f / 3), @b := IFNULL(@b, 0) + i / 7e0, @c := @c + f / 3 FROM t WHERE id < 4;
INSERT INTO w (k, id, a, b, c) SELECT 23, id, @l, @l := i / 7e0, @l = i / 7e0 FROM t;
INSERT INTO z SELECT id, ABS(@l := i / 7e0), @l FROM t;
SELECT * FROM w ORDER BY k, id;
SELECT * FROM z ORDER BY id;
DELETE FROM z;
DELETE FROM w;
-- The row before, stored as a text, a DECIMAL and a DOUBLE.
SET @l = NULL, @m = 0;
INSERT INTO w (k, id, a, b, c) SELECT 12, id, @l, @l := x, 0 FROM t;
INSERT INTO w (k, id, a, b, c) SELECT 13, id, @m, @m := x, 0 FROM t;
INSERT INTO w (k, id, a, b, c) SELECT 14, id, @l7, @l7 := x, x - @l7 FROM t;
SELECT * FROM w ORDER BY k, id;
SET @l = NULL, @m = 0;
INSERT INTO z SELECT id, @l, @l := x FROM t;
SELECT * FROM z ORDER BY id;
DELETE FROM z;
INSERT INTO z SELECT id, @m, @m := x FROM t;
SELECT * FROM z ORDER BY id;
DELETE FROM z;
DELETE FROM w;
-- What a variable was says how it is read, whatever it is given.
SET @i = 0, @s = 'q', @h = 1.5, @r = 2e0;
SELECT id, @i, @i := x, @i + 1, @i + 0.5, @i > 2.4, CONCAT(@i), ROUND(@i) FROM t ORDER BY id;
INSERT INTO w SELECT 90, id, @s, @s := x, CONCAT(@s, '|', @s = '2.50') FROM t;
SELECT id, @h, @h := i, @r, @r := x, GREATEST(@h, 0), COALESCE(@r, 1) FROM t ORDER BY id;
SET @i = 0;
SELECT id, @i, @i := f, @i := d, @i, @i := s, @i FROM t ORDER BY id;
-- NULL leaves a variable's type, and a NULL of a column brings its own.
SET @i = 5;
SET @i = NULL;
SELECT @i, IFNULL(@i, 0), @i + 1;
SET @q = (SELECT x FROM t WHERE id = 99);
SELECT @q, IFNULL(@q, 0);
-- Bits and a year are numbers in a variable, and a date is its text.
SELECT id, @v := b, @v + 0, @v := y, @v := d FROM t ORDER BY id;
SET @v = (SELECT b FROM t WHERE id = 1);
SELECT @v, @v + 0, CONCAT(@v);
INSERT INTO w (k, id, a, b, c) SELECT 15, id, @v8 := b, @v8, CONCAT(@v8) FROM t;
INSERT INTO z SELECT id, @v9 := y, @v9 FROM t;
SELECT * FROM w ORDER BY k, id;
SELECT * FROM z ORDER BY id;
DELETE FROM w;
DELETE FROM z;
-- Several in one row: from the left to the right.
INSERT INTO w SELECT 91, id, @l1 := i, CONCAT(@m1 := @l1, '|', @l1 := @l1 + 1), CONCAT(@l1 + @m1, '|', (@l1 := i) + @l1) FROM t;
SELECT * FROM w ORDER BY k, id;
DELETE FROM w;
-- They are worked out in the order of the answer, for the rows that are in it.
SET @n = 0, @l = NULL;
SELECT id, @n := @n + 1, @l, @l := x FROM t ORDER BY x;
SET @n = 0;
SELECT id, @n := @n + 1 FROM t ORDER BY x DESC LIMIT 2;
SELECT @n;
SET @n = 0;
SELECT id, @n := @n + 1 FROM t ORDER BY id LIMIT 2, 2;
SELECT @n;
SET @n = 0, @p = NULL;
SELECT id, @n := IF(@p = g, @n + 1, 1) AS r, @p := g FROM t ORDER BY g, x;
SET @n = 0;
INSERT INTO w (k, id, a) SELECT 16, id, @n := @n + 1 FROM t ORDER BY x LIMIT 1, 3;
SELECT id, a FROM w ORDER BY k, id;
DELETE FROM w;
SELECT id, @n, x FROM t ORDER BY (@n := x);
-- The best of each group.
SET @n = 0, @p = NULL;
SELECT id + 0, r FROM (SELECT id, g, @n := IF(@p = g, @n + 1, 1) r, @p := g FROM t ORDER BY g, x DESC) v WHERE r = 1 ORDER BY id;
SET @n = 0, @p = NULL;
INSERT INTO w (k, id, a, b) SELECT 17, id, g, r FROM (SELECT id, g, @n := IF(@p = g, @n + 1, 1) r, @p := g FROM n ORDER BY g, x) v WHERE r <= 2 ORDER BY id;
SELECT id, a, b FROM w ORDER BY k, id;
DELETE FROM w;
SELECT id, @c1 := @c1 + 1, @c2 := @c2 + x FROM (SELECT @c1 := 0, @c2 := 0) v, t ORDER BY x;
-- Rows that are numbered first, in an order of their own, and then joined.
CREATE TABLE r (id INT PRIMARY KEY, g INT, n INT);
INSERT INTO r SELECT t.id, v.g, v.r FROM t JOIN (SELECT id, g, @j1 := @j1 + 1 r FROM t, (SELECT @j1 := 0) i ORDER BY x DESC) v ON v.id = t.id;
SELECT * FROM r ORDER BY id;
SET @n = 0, @p = NULL;
UPDATE r JOIN (SELECT id, @n := IF(@p = g, @n + 1, 1) n, @p := g FROM t ORDER BY g, x) v ON v.id = r.id SET r.n = v.n;
SELECT * FROM r ORDER BY id;
SET @n = 0;
UPDATE r, (SELECT id, @n := @n + 1 n FROM t ORDER BY x DESC) v SET r.n = v.n * 10 WHERE v.id = r.id AND v.n < 4;
SELECT * FROM r ORDER BY id;
REPLACE INTO r WITH v AS (SELECT id, g, @j2 := IFNULL(@j2, 0) + 1 n FROM t ORDER BY x) SELECT t.id, v.g, v.n FROM v JOIN t USING (id) JOIN n USING (id);
SELECT * FROM r ORDER BY id;
UPDATE r JOIN (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY x) n FROM t) v USING (id) SET r.n = v.n;
SELECT * FROM r ORDER BY id;
DROP TABLE r;
-- An exact number past BIGINT is none for a variable that was an integer.
SET @big = 18446744073709551615, @o = 0;
INSERT INTO w (k, id, a, b) SELECT 24, id, COALESCE(@big, x), @big := 18446744073709551615.0 FROM t;
INSERT IGNORE INTO w (k, id, a, b) SELECT 25, id, @o, @o := u * 10000000000000000000.0 FROM t WHERE id < 4;
SELECT id, a, b FROM w ORDER BY k, id;
DELETE FROM w;
-- A condition gives a variable a value for the row that it lets through.
SELECT id, @c FROM n WHERE (@c := id) % 90 = 1 ORDER BY id;
SELECT id, @w FROM n WHERE (@w := IFNULL(@w, 0) + 1) <= 3 ORDER BY id;
SELECT id, @seen := IFNULL(@seen, 0) + 1 FROM n WHERE IFNULL(@seen, 0) < 3 ORDER BY id;
SELECT id, @e1 := IFNULL(@e1, 0) + 1 FROM t WHERE (@c := id) > 1 ORDER BY id LIMIT 2;
INSERT INTO w (k, id) SELECT 20, id FROM t WHERE (@last := id) > 1;
SELECT id, @last FROM w ORDER BY k, id;
DELETE FROM w;
SELECT id, @c FROM t HAVING (@c := id) > 0 ORDER BY id;
SELECT id, @y1 FROM t WHERE (@y1 := id) IS NOT NULL ORDER BY id;
SELECT id, @y2 FROM t WHERE (@y2 := i) IS NOT NULL ORDER BY id;
-- Changes of rows.
SET @n = 0, @l = NULL;
UPDATE t SET i = (@n := @n + 1) ORDER BY x;
SELECT id, i FROM t ORDER BY id;
UPDATE t SET f = @l, u = (@l := id) ORDER BY id;
SELECT id, f, u FROM t ORDER BY id;
UPDATE t SET i = 100 WHERE (@last := id) < 3;
SELECT id, i FROM t ORDER BY id;
SELECT @last;
-- A table that is numbered in a condition is numbered once.
SET @n = 0;
DELETE FROM z;
INSERT INTO z SELECT id, x, f FROM t;
DELETE FROM z WHERE id IN (SELECT id FROM (SELECT id, @n := @n + 1 r FROM t ORDER BY id DESC) q WHERE r > 2);
SELECT id FROM z ORDER BY id;
SELECT @n;
DELETE FROM z;
REPLACE INTO z SELECT id, @k5, @k5 := x FROM t;
SELECT * FROM z ORDER BY id;
INSERT INTO w (k, id, a, b) VALUES (21, 1, @u1 := 2.5, @u1), (21, 2, @u1, @u1 := @u1 * 2), (21, 3, @u1 := @u1 + 1, @u1);
SELECT id, a, b FROM w ORDER BY k, id;
DELETE FROM w;
CREATE TABLE c (id INT, a DECIMAL(10,3), b INT) SELECT id, @u2 := IFNULL(@u2, 0) + x a, @u2 b FROM t;
SELECT * FROM c ORDER BY id;
-- One that never had a value is an integer beside one, in the condition of a choice that gives it one too, and a text in it the number that it begins with.
CREATE TABLE o (id INT PRIMARY KEY, g INT, x DECIMAL(10,2), s VARCHAR(20));
INSERT INTO o VALUES (1, 0, 0.38, '1.63'), (2, 0, 1.63, 'abc'), (3, 2, 1.38, '7x'), (4, 1, 2.63, '1e3'), (5, 3, 9.25, NULL), (6, 9, 9.00, '-3.9');
CREATE TABLE q (id INT, a VARCHAR(90), b VARCHAR(90));
INSERT INTO q SELECT id, IF(@v1 = g, 'same', @v1 := g), @v1 := x FROM o ORDER BY id;
INSERT INTO q SELECT id, CASE WHEN @v2 = g THEN 'same' ELSE @v2 := g END, @v2 := x FROM o ORDER BY id;
INSERT INTO q SELECT id, @v3 + 1, @v3 := s FROM o ORDER BY id;
INSERT INTO q SELECT id, @v4 := @v4 + 1, @v4 := GREATEST(IFNULL(@v4, 0), x) FROM o ORDER BY id;
SELECT * FROM q;
-- An integer made of a DOUBLE right where a variable is given it is cut, and of a DECIMAL it's rounded.
SELECT id, CAST(@v5 := x + 0e0 AS SIGNED), CAST(@v5 := x AS SIGNED), CAST(x + 0e0 AS SIGNED), CAST(@v5 := -x - 0e0 AS UNSIGNED) FROM o WHERE id < 5 ORDER BY id;
-- A prepared statement takes a variable as what it was at PREPARE.
SET @t = 0;
PREPARE p FROM 'SELECT id, @t, @t := x FROM t ORDER BY id';
EXECUTE p;
EXECUTE p;
SET @t = 'q';
EXECUTE p;
DEALLOCATE PREPARE p;
-- ROLLBACK leaves them, and nobody else has them.
SET @t = 7;
BEGIN;
UPDATE t SET i = (@t := @t + 1);
ROLLBACK;
SELECT @t;
s2: SELECT @t;
-- Not a variable's: a text that is no number beside a NULL, and a moment's number in a text.
INSERT INTO w (id, a) SELECT id, NULL + s FROM t;
INSERT INTO w (id, a) SELECT id, s * NULL FROM t;
CREATE TABLE m (dt DATETIME(2), d DATETIME);
INSERT INTO m VALUES ('2024-01-01 10:00:00.25', '2024-01-01 10:00:00'), ('2024-02-01', '2024-02-01');
INSERT INTO w (id, a, b, c) SELECT MONTH(dt), 0 + dt, dt * 1.0, 0 + d FROM m;
SELECT * FROM w ORDER BY id;
DROP TABLE t, w, z, n, c, m, o, q;

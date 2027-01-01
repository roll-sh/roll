-- FLOAT(M,D) and DOUBLE(M,D) keep what is before the point, and round what is after it, a half to the even digit.
CREATE TABLE t (id INT PRIMARY KEY, a FLOAT(7,2), b DOUBLE(9,2), c DOUBLE(20,0), d FLOAT(9,3), e DOUBLE(16,6));
INSERT INTO t (id, a, b) VALUES (1, 2.675, 2.675), (2, 1.005, 1.005), (3, 1.115, 1.115), (4, 0.125, 0.125), (5, 0.135, 0.135), (6, -2.675, -2.675), (7, 1234.565, 1234.565), (8, 99.995, 99.995), (9, '2.675', '2.675');
INSERT INTO t (id, c) VALUES (11, 0.5), (12, 1.5), (13, 2.5), (14, 3.5), (15, -0.5), (16, -0.3), (17, -2.5), (18, 1e15), (19, 9007199254740993);
INSERT INTO t (id, d, e) VALUES (21, 1.0005, 1.0000005), (22, 2.0015, 2.0000015), (23, 123.4565, 123.4567895), (24, -0.0001, -0.0000001), (25, 8.1235, 8.1234565);
UPDATE t SET b = b + 0.005 WHERE id < 5;
SELECT * FROM t ORDER BY id;
SELECT id FROM t WHERE c = 1 OR b = 2.67 ORDER BY id;
-- A variable that was an integer shows a DOUBLE without digits, where a text is wanted.
CREATE TABLE f (id INT PRIMARY KEY, f DOUBLE);
INSERT INTO f VALUES (1, 0.5), (2, 1.5), (3, 2.5), (4, -0.5), (5, 0.7), (6, 99.5), (7, 1001.35), (8, 0), (9, 1e-9), (10, -1e-9), (11, 1e20), (12, 123456789012345678), (13, NULL), (14, -1.5);
CREATE TABLE w (id INT, a VARCHAR(40), b VARCHAR(40), c VARCHAR(40));
SET @n = 0;
INSERT INTO w SELECT id, @n := f, CONCAT('<', @n, '>'), LPAD(@n, 6, '*') FROM f ORDER BY id;
SELECT * FROM w ORDER BY id;
DROP TABLE t, f, w;

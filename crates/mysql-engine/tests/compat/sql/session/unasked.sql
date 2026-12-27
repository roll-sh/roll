-- What is asked after a statement that warned or failed, when nobody asked SHOW WARNINGS in between: as most
-- applications do.
CREATE TABLE w (n INT, s VARCHAR(5));
INSERT INTO w VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, '5');
CREATE TABLE k (id INT PRIMARY KEY);
CREATE PROCEDURE p() SELECT 1/0, n FROM w;
CREATE PROCEDURE q() INSERT IGNORE INTO k VALUES (1), (1);
CREATE FUNCTION f() RETURNS INT DETERMINISTIC RETURN CAST('x' AS SIGNED);
-- unasked
SELECT 1/0;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT 1/0;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT 1/0;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT 1/0;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT 1/0;
-- unasked
SHOW WARNINGS;
-- unasked
SELECT 1/0;
-- unasked
SHOW ERRORS;
-- unasked
SELECT 1/0;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SHOW WARNINGS;
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SHOW ERRORS;
-- unasked
SELECT CAST('x' AS SIGNED);
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SHOW WARNINGS;
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SHOW ERRORS;
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SHOW WARNINGS;
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SHOW ERRORS;
-- unasked
SELECT * FROM w WHERE s = 0 LIMIT 1;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SHOW WARNINGS;
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SHOW ERRORS;
-- unasked
INSERT IGNORE INTO k VALUES (1), (1), (9);
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SHOW WARNINGS;
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SHOW ERRORS;
-- unasked
UPDATE w SET n = n + 1 WHERE n < 3;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SHOW WARNINGS;
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SHOW ERRORS;
-- unasked
DROP TABLE IF EXISTS nothing;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT nothing;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT nothing;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT nothing;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT nothing;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT nothing;
-- unasked
SHOW WARNINGS;
-- unasked
SELECT nothing;
-- unasked
SHOW ERRORS;
-- unasked
SELECT nothing;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT 1;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT 1;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT 1;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT 1;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT 1;
-- unasked
SHOW WARNINGS;
-- unasked
SELECT 1;
-- unasked
SHOW ERRORS;
-- unasked
SELECT 1;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SET @x = 1/0;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SET @x = 1/0;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SET @x = 1/0;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SET @x = 1/0;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SET @x = 1/0;
-- unasked
SHOW WARNINGS;
-- unasked
SET @x = 1/0;
-- unasked
SHOW ERRORS;
-- unasked
SET @x = 1/0;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
DO 1/0;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
DO 1/0;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
DO 1/0;
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
DO 1/0;
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
DO 1/0;
-- unasked
SHOW WARNINGS;
-- unasked
DO 1/0;
-- unasked
SHOW ERRORS;
-- unasked
DO 1/0;
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
CALL p();
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
CALL p();
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
CALL p();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
CALL p();
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
CALL p();
-- unasked
SHOW WARNINGS;
-- unasked
CALL p();
-- unasked
SHOW ERRORS;
-- unasked
CALL p();
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
CALL q();
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
CALL q();
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
CALL q();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
CALL q();
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
CALL q();
-- unasked
SHOW WARNINGS;
-- unasked
CALL q();
-- unasked
SHOW ERRORS;
-- unasked
CALL q();
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
SELECT f();
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT f();
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT f();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SELECT f();
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
SELECT f();
-- unasked
SHOW WARNINGS;
-- unasked
SELECT f();
-- unasked
SHOW ERRORS;
-- unasked
SELECT f();
-- unasked
SELECT COUNT(*) FROM w;
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SHOW COUNT(*) WARNINGS;
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SHOW WARNINGS;
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SHOW ERRORS;
-- unasked
CREATE TABLE IF NOT EXISTS w (a INT);
-- unasked
SELECT COUNT(*) FROM w;
-- And one after the other.
-- unasked
SELECT CAST(s AS SIGNED) FROM w;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SHOW WARNINGS;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT nothing;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SHOW WARNINGS;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
CALL p();
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();
-- unasked
SELECT LAST_INSERT_ID(), FOUND_ROWS();
-- unasked
SHOW WARNINGS;
-- unasked
SELECT @@warning_count, @@error_count;
-- unasked
SELECT FOUND_ROWS(), ROW_COUNT();

--mode ANSI_QUOTES
SELECT "a" FROM t
--;
SELECT "a""b", 'x' AS "c" FROM "t" "x y"
--;
SELECT 'a' "b"
--;
SELECT 'a' 'b'
--;
SELECT "a
--;
--mode NO_BACKSLASH_ESCAPES
SELECT 'a\'
--;
SELECT 'a\n', 'a\'' '
--;
SELECT 'x' LIKE 'x' ESCAPE '\'
--;
SELECT "a\"
--;
--mode PIPES_AS_CONCAT
SELECT 1 || 2 + 3
--;
SELECT 'a' || 'b' || 'c' LIKE 'a%'
--;
SELECT 1 ^ 2 || 3
--;
SELECT -1 || 2
--;
SELECT 'a' LIKE 'a' || 'b'
--;
SELECT NOT 'a' || 'b'
--;
--mode IGNORE_SPACE
SELECT COUNT (*), MAX (1), NOW ()
--;
CREATE TABLE count (a INT)
--;
CREATE TABLE `count` (a INT)
--;
SELECT 1 AS count
--;
SELECT count FROM t
--;
SELECT CAST (1 AS CHAR)
--;
SELECT nosuch (1)
--;
--mode
CREATE TABLE count(a INT)
--;
CREATE TABLE count (a INT)
--;
SELECT 1 AS now, 2 max
--;
SELECT 1 AS count(1)
--;
SELECT now.a FROM now
--;
CREATE TABLE t (now INT, max INT)
--;
CREATE TABLE t (max int)
--;
--mode HIGH_NOT_PRECEDENCE
SELECT NOT 1 BETWEEN -5 AND 5
--;
SELECT 1 = NOT 1
--;
SELECT NOT NOT 1
--;
SELECT 1 NOT IN (1)
--;
--mode REAL_AS_FLOAT
CREATE TABLE t (a REAL)
--;
SELECT CAST(1 AS REAL)
--;
--mode ANSI
SELECT "a" || 'b' FROM t
--;
SELECT COUNT (*) FROM t
--;
--mode
SELECT 1; SELECT 2
--;
SELECT 1;
--;
SELECT 1 /* a */;  -- b
--;
SELECT 1;;
--;
SELECT _utf8mb4 'a' COLLATE utf8mb4_bin
--;
SELECT 1 /*!50000 , 2 */ /*!99999 , 3 */
--;
SELECT 1 /*!50000 , 2
--;
SELECT 1 /* , 2
--;
SELECT/**/1
--;
SELECT 1 AS `a`, `b`.`c` FROM b
--;
SELECT * FROM t WHERE a=1--1
--;
SELECT 1e1000
--;
SELECT 18446744073709551615, 18446744073709551616, 0.1e-5

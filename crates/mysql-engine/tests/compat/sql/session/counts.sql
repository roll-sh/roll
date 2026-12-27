-- @@warning_count and @@error_count: of the statement before.
CREATE TABLE t (id INT, v VARCHAR(3));
INSERT INTO t VALUES (1, 1), (2, 2);
SELECT 1/0, 2/0;
SELECT @@warning_count, @@error_count;
SELECT @@warning_count, @@error_count;
SELECT nosuch;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SELEC;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SELEC;
SHOW WARNINGS;
INSERT IGNORE INTO t VALUES (3, 'abcdef');
SELECT @@warning_count, @@error_count;
SET @x = 1/0;
SELECT @@warning_count, @@error_count;
DROP TABLE IF EXISTS nn;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SELECT @@warning_count, 1/0;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SHOW COUNT(*) WARNINGS;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SHOW WARNINGS;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SELECT 1;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SET @b = 1;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
BEGIN;
SELECT @@warning_count, @@error_count;
COMMIT;
SELECT 1/0, 2/0;
SET @a = @@warning_count;
SELECT @a;
SELECT 1/0, 2/0;
INSERT INTO t VALUES (50, @@warning_count);
SELECT v FROM t WHERE id = 50;
SELECT 1/0, 2/0;
SELECT id FROM t WHERE id = @@warning_count;
SELECT 1/0, 2/0;
SELECT @@session.warning_count + 1 UNION SELECT 7;
SET max_error_count = 1;
SELECT 1/0, 2/0;
SELECT @@warning_count, @@error_count;
SET max_error_count = DEFAULT;
PREPARE p FROM 'SELECT 1/0, 2/0, 3/0';
EXECUTE p;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SHOW VARIABLES LIKE 'warning_count';
DELIMITER //
CREATE PROCEDURE p1() BEGIN SET @a1 = @@warning_count; END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p1();
SELECT @a1;
DELIMITER //
CREATE PROCEDURE p3() BEGIN SELECT 1/0 INTO @z; SET @a3 = @@warning_count; SET @b3 = @@warning_count; END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p3();
SELECT @a3, @b3;
DELIMITER //
CREATE PROCEDURE p6() BEGIN INSERT IGNORE INTO t VALUES (1, 'abcd'); SET @b6 = @@warning_count, @c6 = @@error_count; END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p6();
SELECT @b6, @c6;
DELIMITER //
CREATE PROCEDURE p7() BEGIN SELECT 1/0 INTO @z; END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p7();
CALL p7();
SELECT @@warning_count, @@error_count;
DELIMITER //
CREATE PROCEDURE p8() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET @a8 = @@warning_count, @b8 = @@error_count; INSERT INTO nosuch VALUES (1); SET @c8 = @@warning_count; END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p8();
SELECT @a8, @b8, @c8;
CALL p8();
SELECT @@warning_count, @@error_count;
DELIMITER //
CREATE PROCEDURE p9() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SET @a9 = @@warning_count; SET @b9 = @@warning_count; END; INSERT INTO nosuch VALUES (1); END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p9();
SELECT @a9, @b9;
DELIMITER //
CREATE PROCEDURE p10() BEGIN INSERT INTO nosuch VALUES (1); END//
DELIMITER ;
SELECT 1/0, 2/0;
CALL p10();
SELECT @@warning_count, @@error_count;

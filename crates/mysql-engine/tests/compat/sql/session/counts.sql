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
EXPLAIN FORMAT=TREE SELECT @@warning_count;
SELECT @@warning_count, @@error_count;
SELECT 1/0, 2/0;
SHOW VARIABLES LIKE 'warning_count';
DELIMITER //
CREATE PROCEDURE p1() BEGIN SET @a = @@warning_count; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p1();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p2() BEGIN DECLARE n INT DEFAULT @@warning_count; SET @a = n; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p2();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p3() BEGIN SELECT 1/0 INTO @z; SET @a = @@warning_count; SET @b = @@warning_count; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p3();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p4() BEGIN SELECT 1/0 INTO @z; IF @@warning_count > 0 THEN SET @a = 1; ELSE SET @a = 0; END IF; SET @b = @@warning_count; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p4();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p5() BEGIN DECLARE n INT; SELECT 1/0 INTO @z; SET n = @@warning_count; SET @a = n; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p5();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p6() BEGIN INSERT IGNORE INTO t VALUES (1, 'abcd'); SET @b = @@warning_count, @c = @@error_count; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p6();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p7() BEGIN SELECT 1/0 INTO @z; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p7();
SELECT @a, @b, @c;
CALL p7();
SELECT @@warning_count, @@error_count;
DELIMITER //
CREATE PROCEDURE p8() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET @a = @@warning_count, @b = @@error_count; INSERT INTO nosuch VALUES (1); SET @c = @@warning_count; END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p8();
SELECT @a, @b, @c;
CALL p8();
SELECT @@warning_count, @@error_count;
DELIMITER //
CREATE PROCEDURE p9() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SET @a = @@warning_count; SET @b = @@warning_count; END; INSERT INTO nosuch VALUES (1); END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p9();
SELECT @a, @b, @c;
DELIMITER //
CREATE PROCEDURE p10() BEGIN INSERT INTO nosuch VALUES (1); END//
DELIMITER ;
SET @a = NULL, @b = NULL, @c = NULL;
SELECT 1/0, 2/0;
CALL p10();
SELECT @a, @b, @c;
SELECT @@warning_count, @@error_count;
CREATE FUNCTION f() RETURNS INT NO SQL RETURN @@warning_count;
SELECT 1/0, 2/0;
SELECT f();
CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.id = @@warning_count;
SELECT 1/0, 2/0;
INSERT INTO t VALUES (7, 'tr');
SELECT id FROM t WHERE v = 'tr';

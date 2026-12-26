-- A prepared CALL: OUT and INOUT parameters come back in EXECUTE's variables.
DELIMITER //
CREATE PROCEDURE p(IN a INT, OUT b INT, INOUT c VARCHAR(20)) BEGIN SET b = a * 2; SET c = CONCAT(c, 'x'); SELECT a; END//
DELIMITER ;
PREPARE s FROM 'CALL p(?, ?, ?)';
SET @a = 1, @b = 2, @c = 'c';
EXECUTE s USING @a, @b, @c;
SELECT @a, @b, @c;
PREPARE s FROM 'CALL p(1, @z, ?)';
EXECUTE s USING @c;
SELECT @z, @c;
PREPARE s FROM 'CALL p(1, ?, 5)';
EXECUTE s USING @b;

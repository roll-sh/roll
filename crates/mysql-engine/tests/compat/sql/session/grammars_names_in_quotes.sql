-- CAST and CASE have a grammar of their own: in quotes their names are those of stored functions.
SELECT `cast`(1);
SELECT `case`(1, 2);
CREATE FUNCTION `case`(x INT, y INT) RETURNS INT NO SQL RETURN x + y;
SELECT `case`(1, 2), CAST('7' AS SIGNED), CASE 1 WHEN 1 THEN 2 END;
DROP FUNCTION `case`;

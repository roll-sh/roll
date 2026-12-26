-- An earlier untyped occurrence cannot borrow a later occurrence's cast.
PREPARE early AS SELECT $1 IS NULL, $1::integer;
PREPARE missing AS SELECT $2::integer;
PREPARE conflicting AS SELECT $1, $1::integer;
SELECT name FROM pg_prepared_statements WHERE name IN ('early','missing');
PREPARE typed AS SELECT $1::integer, $1 IS NULL;
EXECUTE typed(NULL);
PREPARE bad_limit(text) AS SELECT 1 LIMIT $1;
PREPARE bad_offset(text) AS SELECT 1 OFFSET $1;
PREPARE numeric_limit(numeric) AS SELECT 1 LIMIT $1;
EXECUTE numeric_limit(1.2);
PREPARE bad_unknown(int) AS SELECT $1::unknown;
PREPARE text_unknown(text) AS SELECT $1::unknown;

-- Without an explicit RESTART, ALTER must validate the current value.
CREATE SEQUENCE narrow;
SELECT setval('narrow', 32768, false);
ALTER SEQUENCE narrow AS smallint;
SELECT last_value, is_called FROM narrow;
ALTER SEQUENCE narrow AS smallint RESTART;
SELECT last_value, is_called FROM narrow;

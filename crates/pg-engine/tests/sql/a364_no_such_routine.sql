-- What a command says of a routine that isn't there (LookupFuncWithArgs), each kind by name and by signature.
ALTER ROUTINE nosuch RENAME TO b;
ALTER ROUTINE nosuch(int) RENAME TO b;
ALTER PROCEDURE nosuch RENAME TO b;
ALTER PROCEDURE nosuch(int) OWNER TO postgres;
ALTER ROUTINE nosuch(int) SET SCHEMA public;
ALTER FUNCTION nosuch OWNER TO postgres;
ALTER AGGREGATE nosuch(*) OWNER TO postgres;
ALTER AGGREGATE nosuch(int) SET SCHEMA public;
GRANT EXECUTE ON FUNCTION nosuch TO postgres;
GRANT EXECUTE ON ROUTINE nosuch(int) TO postgres;
GRANT EXECUTE ON PROCEDURE nosuch TO postgres;
GRANT EXECUTE ON PROCEDURE nosuch(int) TO postgres;
DROP ROUTINE nosuch(int);
COMMENT ON ROUTINE nosuch(int) IS 'x';
ALTER ROUTINE nosuch(int) COST 5;
DROP ROUTINE nosuch;

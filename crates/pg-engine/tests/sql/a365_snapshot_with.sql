-- A volatile call, or a row lock, in a WITH counts for the snapshot a PL/pgSQL expression reads by, as one in the expression itself does.
CREATE TABLE a365sw_t (i int);
CREATE FUNCTION a365sw_add() RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO a365sw_t VALUES (1); RETURN 100; END $$;
CREATE FUNCTION a365sw_seen() RETURNS int LANGUAGE sql STABLE AS 'SELECT count(*)::int FROM a365sw_t';
CREATE FUNCTION a365sw_f() RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE v int; r record;
BEGIN
  v := a365sw_add() + (SELECT count(*) FROM a365sw_t); RETURN NEXT 'beside a sub-select: ' || v;
  v := (WITH w AS MATERIALIZED (SELECT a365sw_add() x) SELECT x FROM w) + (SELECT count(*) FROM a365sw_t); RETURN NEXT 'in a WITH: ' || v;
  v := (WITH w AS MATERIALIZED (SELECT a365sw_add() x) SELECT x FROM w) + a365sw_seen(); RETURN NEXT 'in a WITH, beside a call: ' || v;
  v := (SELECT count(*) FROM a365sw_t) + (WITH w AS MATERIALIZED (SELECT a365sw_add() x) SELECT x + a365sw_seen() FROM w); RETURN NEXT 'the other way round: ' || v;
  v := (WITH a AS MATERIALIZED (WITH b AS MATERIALIZED (SELECT a365sw_add() x) SELECT x FROM b) SELECT x FROM a) + a365sw_seen(); RETURN NEXT 'in a WITH of a WITH: ' || v;
  SELECT (WITH w AS MATERIALIZED (SELECT a365sw_add() x) SELECT x FROM w) a, a365sw_seen() b INTO r; RETURN NEXT 'a query without FROM: ' || r::text;
  IF (WITH w AS MATERIALIZED (SELECT a365sw_add() x) SELECT x FROM w) + a365sw_seen() > 0 THEN RETURN NEXT 'a condition, after it: ' || a365sw_seen(); END IF;
  v := (WITH w AS MATERIALIZED (SELECT i FROM a365sw_t LIMIT 1 FOR UPDATE) SELECT i FROM w) + a365sw_seen(); RETURN NEXT 'a lock in a WITH: ' || v;
END $$;
SELECT * FROM a365sw_f();
SELECT * FROM a365sw_f();
DROP FUNCTION a365sw_f, a365sw_seen, a365sw_add;
DROP TABLE a365sw_t;

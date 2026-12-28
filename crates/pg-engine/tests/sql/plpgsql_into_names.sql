-- SELECT without FROM into a record: its columns have the names and the number they have in any query.
CREATE TABLE names_t (a int, b text);
INSERT INTO names_t VALUES (1, 'q');
DO $$
DECLARE v names_t; r record; x int; y text;
BEGIN
  SELECT * INTO v FROM names_t;
  SELECT v.a, upper(v.b), 1, v.b::varchar, coalesce(v.a, 2), (v).b AS named, x INTO r;
  RAISE NOTICE '%', to_json(r);
  RAISE NOTICE '% % % %', r.a, r.upper, r.named, r.x;
  SELECT (v).* INTO r; RAISE NOTICE '%', to_json(r);
  SELECT (v).*, 5 AS five INTO r; RAISE NOTICE '%', to_json(r);
  SELECT (v).* INTO x, y; RAISE NOTICE '% %', x, y;
  SELECT (v).* INTO v; RAISE NOTICE '%', v;
  SELECT v INTO r; RAISE NOTICE '%', to_json(r);
  EXECUTE 'SELECT $1.a, $1.*' INTO r USING v; RAISE NOTICE '%', to_json(r);
  FOR r IN SELECT (v).*, v.a + 1 AS next LOOP RAISE NOTICE '%', to_json(r); END LOOP;
END $$;
CREATE FUNCTION names_q(v names_t) RETURNS SETOF names_t LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT (v).*; RETURN QUERY SELECT v.*; END $$;
SELECT * FROM names_q(ROW(4, 'rq'));
DROP FUNCTION names_q(names_t);
DROP TABLE names_t;

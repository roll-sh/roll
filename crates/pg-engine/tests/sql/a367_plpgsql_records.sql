-- A composite return compares declared field types before checking field values.
CREATE DOMAIN positive_i AS int CHECK (VALUE > 0);
CREATE TYPE pair_i AS (a positive_i, b text);
CREATE TABLE src(a positive_i, b text);
INSERT INTO src VALUES (3, 'ok');

CREATE FUNCTION sub(i int) RETURNS pair_i LANGUAGE plpgsql AS $$
BEGIN
  RETURN (SELECT ROW(i, 'x'::text));
END $$;
SELECT sub(4);
SELECT sub(0);

CREATE FUNCTION sub_next(i int) RETURNS SETOF pair_i LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT (SELECT ROW(i, 'x'::text));
END $$;
SELECT * FROM sub_next(4);
SELECT * FROM sub_next(0);

CREATE FUNCTION from_src() RETURNS SETOF pair_i LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT (SELECT ROW(a, b) FROM src);
  RETURN NEXT (SELECT ROW(4::positive_i, 'cast'::text));
  RETURN NEXT (SELECT ROW(5, 'absent'::text) WHERE false);
END $$;
SELECT * FROM from_src();

-- The same body called with different column definitions.
CREATE FUNCTION pairs(i int) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT ROW(i, 'x'::text);
END $$;
SELECT * FROM pairs(4) AS r(a int, b text);
SELECT * FROM pairs(4) AS r(a positive_i, b text);
SELECT * FROM pairs(4) AS r(a int, b int);
SELECT * FROM pairs(4) AS r(a int);
SELECT * FROM pairs(4) AS r(a int, b text);

CREATE FUNCTION dom_pairs() RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT (SELECT ROW(a, b) FROM src);
END $$;
SELECT pg_typeof(a), a, b FROM dom_pairs() AS r(a positive_i, b text);
SELECT * FROM dom_pairs() AS r(a int, b text);

CREATE FUNCTION q_pairs() RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT a, b FROM src;
END $$;
SELECT * FROM q_pairs() AS r(a positive_i, b text);
SELECT * FROM q_pairs() AS r(a int, b text);

-- Match declared types even when the caller uses the ROW constructor's names.
SELECT * FROM pairs(4) AS r(f1 positive_i, f2 text);
CREATE FUNCTION forwarded(i positive_i) RETURNS pair_i LANGUAGE plpgsql AS $$
BEGIN
  RETURN (SELECT ROW(i, 'forwarded'::text));
END $$;
SELECT forwarded(7);

CREATE FUNCTION assigned(i int) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  r := (SELECT ROW(i, 'x'::text));
  RETURN NEXT r;
END $$;
SELECT * FROM assigned(3) AS x(a positive_i, b text);
SELECT * FROM assigned(3) AS x(a int, b text);

CREATE FUNCTION var_query(i positive_i) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT i, 'v'::text;
END $$;
SELECT * FROM var_query(3) AS x(a positive_i, b text);
SELECT * FROM var_query(3) AS x(a int, b text);

-- The name affects the diagnostic when returning a record variable.
CREATE FUNCTION quoted_pair() RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE "Mixed Case" record;
BEGIN
  SELECT a, b INTO "Mixed Case" FROM src;
  RETURN NEXT "Mixed Case";
END $$;
SELECT * FROM quoted_pair() AS x(a int, b text);
SELECT * FROM quoted_pair() AS x(a positive_i, b text);

-- An individual field has the same domain when read back or overwritten.
CREATE FUNCTION field_pair(x int) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  SELECT 1::positive_i AS a, 'field'::text AS b INTO r;
  r.a := x;
  RETURN NEXT (SELECT ROW(r.a, r.b));
END $$;
SELECT * FROM field_pair(2) AS x(a positive_i, b text);
SELECT * FROM field_pair(2) AS x(a int, b text);
SELECT * FROM field_pair(0) AS x(a positive_i, b text);

-- The loop variable takes the element's tuple descriptor.
CREATE FUNCTION each_pair() RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  FOREACH r IN ARRAY ARRAY[ROW(0, 'each'::text)] LOOP
    RETURN NEXT r;
  END LOOP;
END $$;
SELECT * FROM each_pair() AS x(a positive_i, b text);

-- Plan reuse across assignments with equal base types and different domains.
CREATE FUNCTION choose_pair(d boolean) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  IF d THEN
    SELECT 4::positive_i AS a INTO r;
  ELSE
    SELECT 5 AS a INTO r;
  END IF;
  RETURN NEXT r;
END $$;
SELECT * FROM choose_pair(true) AS x(a positive_i);
SELECT * FROM choose_pair(false) AS x(a positive_i);
SELECT * FROM choose_pair(false) AS x(a int);
SELECT * FROM choose_pair(true) AS x(a int);

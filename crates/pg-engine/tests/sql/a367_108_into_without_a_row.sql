-- A row variable that INTO finds no row for becomes NULL as a whole, whatever domains it and its fields are of, as in 18.6.
CREATE DOMAIN a108_n AS int NOT NULL;
CREATE DOMAIN a108_c AS int CHECK (value IS NOT NULL);
CREATE TYPE a108_t AS (h a108_n, g text);
CREATE DOMAIN a108_o AS a108_t CHECK ((value).g IS DISTINCT FROM 'q');
CREATE DOMAIN a108_on AS a108_t NOT NULL;
CREATE TABLE a108_a(a a108_n, b int, c a108_c);
INSERT INTO a108_a VALUES (1, 2, 3);
DO $$DECLARE r a108_a; BEGIN r.b := 5; SELECT * INTO r FROM a108_a WHERE false; RAISE NOTICE '% found %', r IS NULL, found; END$$;
DO $$DECLARE r a108_a%ROWTYPE; BEGIN EXECUTE 'SELECT * FROM a108_a WHERE false' INTO r; RAISE NOTICE '%', r IS NULL; END$$;
DO $$DECLARE r a108_t; BEGIN SELECT 1, 'x' INTO r WHERE false; RAISE NOTICE '%', r IS NULL; END$$;
DO $$DECLARE r a108_o; BEGIN SELECT 1, 'x' INTO r WHERE false; RAISE NOTICE '%', r IS NULL; END$$;
DO $$DECLARE r a108_on := ROW(1, 'x'); BEGIN SELECT 1, 'x' INTO r WHERE false; RAISE NOTICE '%', r IS NULL; END$$;
DO $$DECLARE r a108_a; c CURSOR FOR SELECT * FROM a108_a WHERE false; BEGIN OPEN c; FETCH c INTO r; RAISE NOTICE '%', r IS NULL; END$$;
DO $$DECLARE r a108_a; BEGIN UPDATE a108_a SET b = 3 WHERE false RETURNING * INTO r; RAISE NOTICE '%', r IS NULL; END$$;
-- What a row brings is checked, and so is what comes after, and a scalar.
DO $$DECLARE r a108_a; BEGIN SELECT * INTO r FROM a108_a WHERE false; SELECT * INTO r FROM a108_a; RAISE NOTICE '%', r; SELECT NULL::int, 5, 6 INTO r; END$$;
DO $$DECLARE r a108_a; BEGIN SELECT * INTO r FROM a108_a WHERE false; r.b := 7; r.a := NULL; END$$;
DO $$DECLARE r a108_a; BEGIN SELECT * INTO STRICT r FROM a108_a WHERE false; END$$;
DO $$DECLARE v a108_n := 1; BEGIN SELECT 1 INTO v WHERE false; END$$;
DO $$DECLARE v a108_n := 1; w int; BEGIN SELECT 1, 2 INTO v, w WHERE false; END$$;
-- A trigger that looks a row up.
CREATE FUNCTION a108_f() RETURNS trigger LANGUAGE plpgsql AS $$DECLARE r a108_a; BEGIN SELECT * INTO r FROM a108_a WHERE a = new.a; IF NOT found THEN new.b := 0; END IF; RETURN new; END$$;
CREATE TABLE a108_b(a int, b int);
CREATE TRIGGER t BEFORE INSERT ON a108_b FOR EACH ROW EXECUTE FUNCTION a108_f();
INSERT INTO a108_b VALUES (1, 5), (9, 5);
SELECT * FROM a108_b ORDER BY a;
SELECT count(*) FROM a108_a;

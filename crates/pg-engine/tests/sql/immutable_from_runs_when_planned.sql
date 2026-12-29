-- An immutable function of constants in FROM runs as its statement is planned: not as it is prepared, nor as a view or a function with it is made.
CREATE FUNCTION ifr_p() RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE NOTICE 'runs'; RETURN 'x'; END $$;
CREATE FUNCTION ifr_s() RETURNS text LANGUAGE sql IMMUTABLE SET work_mem = '1MB' AS $$ SELECT ifr_p() $$;
CREATE FUNCTION ifr_d() RETURNS text LANGUAGE sql IMMUTABLE SET work_mem = '1MB' AS $$ SELECT to_char('01/02/2026'::date, 'Mon DD') $$;
CREATE VIEW ifr_v AS SELECT * FROM ifr_s();
CREATE VIEW ifr_vd AS SELECT * FROM ifr_d();
CREATE FUNCTION ifr_f() RETURNS text LANGUAGE sql AS $$ SELECT * FROM ifr_s() $$;
CREATE FUNCTION ifr_a() RETURNS text LANGUAGE sql BEGIN ATOMIC SELECT * FROM ifr_s(); END;
PREPARE ifr_q AS SELECT * FROM ifr_s();
PREPARE ifr_qd AS SELECT * FROM ifr_d();
SET datestyle = 'ISO, DMY';
EXECUTE ifr_qd;
SELECT * FROM ifr_vd;
RESET datestyle;
DEALLOCATE ALL;
DROP VIEW ifr_v, ifr_vd;
DROP FUNCTION ifr_f(), ifr_a(), ifr_s(), ifr_d(), ifr_p();

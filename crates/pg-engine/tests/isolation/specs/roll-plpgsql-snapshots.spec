# A query without FROM in a function reads what was committed as it starts, not as the statement that called the function did:
# "take the lock, then the next number" gives no number twice under READ COMMITTED, however the query is run.

setup
{
  CREATE TABLE num (i int);
  CREATE FUNCTION nextfree() RETURNS int LANGUAGE sql STABLE AS 'SELECT coalesce(max(i), 0) + 1 FROM num';
  CREATE FUNCTION one() RETURNS int LANGUAGE plpgsql AS 'BEGIN PERFORM pg_advisory_xact_lock(1); RETURN 1; END';
  CREATE FUNCTION f_assign() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); n := (SELECT coalesce(max(i), 0) + 1 FROM num); INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_into() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); SELECT (SELECT coalesce(max(i), 0) + 1 FROM num) INTO n; INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_execute() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); EXECUTE 'SELECT (SELECT coalesce(max(i), 0) + 1 FROM num)' INTO n; INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_using() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN EXECUTE 'SELECT (SELECT coalesce(max(i), 0) FROM num) + $1' INTO n USING one(); INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_stable() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); EXECUTE 'SELECT nextfree()' INTO n; INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_open() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); OPEN c FOR EXECUTE 'SELECT (SELECT coalesce(max(i), 0) + 1 FROM num)'; FETCH c INTO n; INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_loop() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); FOR n IN EXECUTE 'SELECT (SELECT coalesce(max(i), 0) + 1 FROM num)' LOOP EXIT; END LOOP; INSERT INTO num VALUES (n); RETURN n; END $$;
  CREATE FUNCTION f_element() RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; v int[]; c refcursor; BEGIN PERFORM pg_advisory_xact_lock(1); v[1] := (SELECT coalesce(max(i), 0) + 1 FROM num); n := v[1]; INSERT INTO num VALUES (n); RETURN n; END $$;
}

teardown
{
  DROP TABLE num CASCADE;
  DROP FUNCTION f_assign();
  DROP FUNCTION f_into();
  DROP FUNCTION f_execute();
  DROP FUNCTION f_using();
  DROP FUNCTION f_stable();
  DROP FUNCTION f_open();
  DROP FUNCTION f_loop();
  DROP FUNCTION f_element();
  DROP FUNCTION nextfree(), one();
}

session s1
step s1take { BEGIN; SELECT pg_advisory_xact_lock(1); }
step s1add  { INSERT INTO num VALUES (1); }
step s1end  { COMMIT; }

session s2
step s2assign { SELECT f_assign(); }
step s2into { SELECT f_into(); }
step s2execute { SELECT f_execute(); }
step s2using { SELECT f_using(); }
step s2stable { SELECT f_stable(); }
step s2open { SELECT f_open(); }
step s2loop { SELECT f_loop(); }
step s2element { SELECT f_element(); }
step s2see { SELECT i, count(*) FROM num GROUP BY i ORDER BY i; }

permutation s1take s2assign s1add s1end s2see
permutation s1take s2into s1add s1end s2see
permutation s1take s2execute s1add s1end s2see
permutation s1take s2using s1add s1end s2see
permutation s1take s2stable s1add s1end s2see
permutation s1take s2open s1add s1end s2see
permutation s1take s2loop s1add s1end s2see
permutation s1take s2element s1add s1end s2see

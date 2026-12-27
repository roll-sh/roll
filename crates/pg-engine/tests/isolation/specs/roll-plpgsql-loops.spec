# A FOR loop over a query locks the rows it has fetched, not all: ten, then fifty at a time in a function, one at a time in a DO block that may end its
# transaction, and it reads by the snapshot taken as it began whatever others commit between its rounds.

setup
{
  CREATE TABLE q (k int PRIMARY KEY, v int);
  INSERT INTO q SELECT g, 0 FROM generate_series(1, 200) g;
  CREATE FUNCTION locks(rounds int) RETURNS int LANGUAGE plpgsql AS $$ DECLARE r record; c int := 0; BEGIN FOR r IN SELECT * FROM q ORDER BY k FOR UPDATE LOOP c := c + 1; EXIT WHEN c = rounds; END LOOP; RETURN c; END $$;
  CREATE FUNCTION waits() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; o text; BEGIN FOR r IN SELECT k, v FROM q WHERE k < 14 ORDER BY k LOOP IF r.k = 2 THEN PERFORM pg_advisory_xact_lock(1); END IF; o := concat_ws(' ', o, r.v); END LOOP; RETURN o; END $$;
}

teardown
{
  DROP TABLE q;
  DROP FUNCTION locks(int);
  DROP FUNCTION waits();
}

session s1
step s1begin { BEGIN; }
step s1one   { SELECT locks(1); }
step s1more  { SELECT locks(11); }
step s1take  { SELECT pg_advisory_xact_lock(1); }
step s1write { UPDATE q SET v = 1; }
step s1end   { COMMIT; }

session s2
step s2free  { SELECT min(k), count(*) FROM (SELECT k FROM q ORDER BY k FOR UPDATE SKIP LOCKED) s; }
step s2waits { SELECT waits(); }

permutation s1begin s1one s2free s1end
permutation s1begin s1more s2free s1end
permutation s1begin s1take s2waits s1write s1end

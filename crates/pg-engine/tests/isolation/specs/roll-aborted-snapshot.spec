# A failed transaction's snapshot goes at its error, not at its ROLLBACK: a VACUUM removes what died
# since, and a READ ONLY DEFERRABLE transaction doesn't wait for a failed SERIALIZABLE writer. Under a
# savepoint the transaction goes on, with its snapshot.

setup
{
  CREATE TABLE as_t (id int PRIMARY KEY, v int);
  INSERT INTO as_t VALUES (1, 0), (2, 0);
  CREATE TABLE as_v (i int) WITH (autovacuum_enabled = off);
  INSERT INTO as_v SELECT generate_series(1, 500);
}

teardown
{
  DROP TABLE as_t, as_v;
}

session s1
step s1rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT sum(v) FROM as_t; }
step s1ser      { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT sum(v) FROM as_t; }
step s1upd      { UPDATE as_t SET v = v + 1 WHERE id = 1; }
step s1save     { SAVEPOINT s; }
step s1err      { SELECT 1 / 0; }
step s1to       { ROLLBACK TO s; }
step s1see      { SELECT count(*) FROM as_v; }
step s1end      { COMMIT; }

session s2
step s2delete   { DELETE FROM as_v; }
step s2vacuum   { VACUUM as_v; }
step s2pages    { SELECT pg_relation_size('as_v') > 0 AS pages; }

session s3
step s3ro       { BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE; }
step s3read     { SELECT sum(v) FROM as_t; }
step s3end      { COMMIT; }

permutation s1rr s1upd s1err s2delete s2vacuum s2pages s1end
permutation s1rr s1save s1upd s1err s2delete s2vacuum s2pages s1to s1see s1end s2vacuum s2pages
permutation s1ser s1upd s1err s3ro s3read s1end s3end
permutation s1ser s1save s1upd s1err s3ro s3read s1to s1end s3end

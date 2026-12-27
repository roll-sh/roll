# Three failed transactions that changed ONE row, one after the other, none rolled back before the
# next, with a VACUUM between: the row's versions stay a chain that ends, and the next statement on
# the table does too (rv-a371-12's hang.py: no statement on it ended again). The same under
# savepoints. And a row changed before the savepoint an error is under stays locked.

setup
{
  CREATE TABLE ac_t (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);
  INSERT INTO ac_t VALUES (1, 0), (2, 0);
}

teardown
{
  DROP TABLE ac_t;
}

session s1
step s1begin    { BEGIN; }
step s1save     { SAVEPOINT s; }
step s1upd      { UPDATE ac_t SET v = v + 1 WHERE id = 1; }
step s1upd2     { UPDATE ac_t SET v = v + 1 WHERE id = 2; }
step s1err      { SELECT 1 / 0; }
step s1to       { ROLLBACK TO s; }
step s1end      { COMMIT; }

session s2
step s2begin    { BEGIN; }
step s2save     { SAVEPOINT s; }
step s2upd      { UPDATE ac_t SET v = v + 1 WHERE id = 1; }
step s2err      { SELECT 1 / 0; }
step s2end      { COMMIT; }

session s3
step s3begin    { BEGIN; }
step s3save     { SAVEPOINT s; }
step s3upd      { UPDATE ac_t SET v = v + 1 WHERE id = 1; }
step s3err      { SELECT 1 / 0; }
step s3end      { COMMIT; }

session s4
setup           { SET statement_timeout = '20s'; SET lock_timeout = '200ms'; }
step s4vacuum   { VACUUM ac_t; }
step s4upd      { UPDATE ac_t SET v = v + 1 WHERE id = 1 RETURNING v; }
step s4upd2     { UPDATE ac_t SET v = v + 1 WHERE id = 2 RETURNING v; }
step s4rows     { SELECT id, v, ctid FROM ac_t ORDER BY id; }

permutation s1begin s1upd s1err s2begin s2upd s2err s1end s4vacuum s3begin s3upd s3err s2end s3end s4upd s4rows
permutation s1begin s1save s1upd s1err s2begin s2save s2upd s2err s1to s1end s4vacuum s3begin s3save s3upd s3err s2end s3end s4upd s4rows
# (s4upd2 after each s4upd: the session goes on only once the lock timeout is over.)
permutation s1begin s1upd s1save s1upd2 s1err s4upd s4upd2 s1to s4upd s4upd2 s1end s4upd s4rows

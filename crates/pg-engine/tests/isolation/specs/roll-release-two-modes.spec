# A transaction holding a table's lock in two modes (and one mode again through a released
# subtransaction, and a third taken in a subtransaction rolled back) releases all of them when it
# ends: waiters for either mode get the lock then, and pg_locks shows none of its locks.

setup
{
  CREATE TABLE rtm (id int);
  INSERT INTO rtm VALUES (1);
}

teardown
{
  DROP TABLE rtm;
}

session s1
step s1b     { BEGIN; }
step s1r     { SELECT count(*) FROM rtm; }
step s1u     { UPDATE rtm SET id = id; }
step s1again { SAVEPOINT a; LOCK TABLE rtm IN ROW EXCLUSIVE MODE; RELEASE a; }
step s1share { SAVEPOINT b; LOCK TABLE rtm IN SHARE MODE; ROLLBACK TO b; }
step s1l     { SELECT mode, granted FROM pg_locks WHERE relation = 'rtm'::regclass AND pid = pg_backend_pid() ORDER BY 1; }
step s1c     { COMMIT; }
step s1rb    { ROLLBACK; }

session s2
step s2b     { BEGIN; }
step s2x     { LOCK TABLE rtm IN ACCESS EXCLUSIVE MODE; }
step s2s     { LOCK TABLE rtm IN SHARE MODE; }
step s2l     { SELECT mode, granted, pid = pg_backend_pid() AS mine FROM pg_locks WHERE relation = 'rtm'::regclass ORDER BY 1, 3; }
step s2c     { COMMIT; }

# Both modes and the subtransactions' locks, released at COMMIT: the AccessExclusive waiter gets it.
permutation s1b s1r s1u s1again s1share s1l s2b s2x s1c s2l s2c
# The same released by ROLLBACK, to a SHARE waiter (which conflicts with RowExclusive alone).
permutation s1b s1r s1u s1again s1l s2b s2s s1rb s2l s2c

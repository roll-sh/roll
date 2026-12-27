# A prepared serializable transaction is still a concurrent writer to a READ ONLY one
# (GetSerializableTransactionSnapshotInt: WritableSxactCount and possibleUnsafeConflicts count it
# until COMMIT PREPARED). s1 puts a receipt in the open batch and prepares; s2 closed that batch
# before; a report on the closed batch then misses the receipt, and must not commit: after COMMIT
# PREPARED the next report shows it, which no serial order gives. With no other writer open the
# prepared one alone keeps the report tracked, and a DEFERRABLE one waiting. (Needs
# max_prepared_transactions > 0, as ref-suites.sh starts both servers.)

setup
{
  CREATE TABLE pr_batch (b int);
  INSERT INTO pr_batch VALUES (1);
  CREATE TABLE pr_receipt (b int, a int);
  INSERT INTO pr_receipt VALUES (1, 10), (1, 20);
}

teardown
{
  DROP TABLE pr_batch, pr_receipt;
}

session s1
step s1b         { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1open      { SELECT b FROM pr_batch; }
step s1ins       { INSERT INTO pr_receipt VALUES (1, 40); }
step s1p         { PREPARE TRANSACTION 'pr_g'; }
step s1commitp   { COMMIT PREPARED 'pr_g'; }
step s1rollbackp { ROLLBACK PREPARED 'pr_g'; }

session s2
step s2close     { BEGIN ISOLATION LEVEL SERIALIZABLE; UPDATE pr_batch SET b = 2; COMMIT; }

session s3
step s3ro        { BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY; }
step s3rw        { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s3def       { BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE; }
step s3batch     { SELECT b FROM pr_batch; }
step s3report    { SELECT count(*), sum(a) FROM pr_receipt WHERE b = 1; }
step s3c         { COMMIT; }

session s4
step s4report    { SELECT count(*), sum(a) FROM pr_receipt WHERE b = 1; }
step s4waits     { SELECT wait_event_type, wait_event FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'SafeSnapshot'; }

permutation s1b s1open s1ins s2close s1p s3ro s3batch s3report s3c s1commitp s4report
permutation s1b s1open s1ins s2close s1p s3rw s3batch s3report s3c s1commitp s4report
permutation s1b s1open s1ins s2close s1p s3def s3batch s1commitp s3report s3c s4report
permutation s1b s1open s1ins s2close s1p s3def s3batch s4waits s1rollbackp s3report s3c s4report
# No conflict out of the prepared one: the report comes before it, and both commit.
permutation s1b s1open s1ins s1p s3ro s3batch s3report s3c s1commitp s2close s4report

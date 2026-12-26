# A transaction that failed has aborted for everyone at its error, not at its ROLLBACK
# (AbortTransaction; for a subtransaction AbortSubTransaction): pg_xact_status, pg_stat_activity and
# a snapshot say so, and who then changes the rows it had changed finds them by a GiST index.

setup
{
  CREATE TABLE ae_t (id int PRIMARY KEY, p point, n int DEFAULT 0) WITH (autovacuum_enabled = off, fillfactor = 70);
  INSERT INTO ae_t SELECT g, point(g % 30, (g / 30) % 30) FROM generate_series(1, 600) g;
  CREATE INDEX ae_p ON ae_t USING gist (p);
  CREATE TABLE ae_x (who text, x text);
}

teardown
{
  DROP TABLE ae_t, ae_x;
}

session s1
step s1begin    { BEGIN; }
step s1rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM ae_x; }
step s1save     { SAVEPOINT s; }
step s1first    { UPDATE ae_t SET n = 1 WHERE id = 1; }
step s1swap     { UPDATE ae_t SET p = point(p[1], p[0]) WHERE id >= 422; }
step s1error    { SELECT 1 / 0; }
step s1to       { ROLLBACK TO s; }
step s1commit   { COMMIT; }
step s1rollback { ROLLBACK; }

session s2
step s2note     { INSERT INTO ae_x SELECT 'top', backend_xid FROM pg_stat_activity WHERE backend_xid IS NOT NULL AND pid <> pg_backend_pid() AND datname = current_database(); }
step s2look     { SELECT who, pg_xact_status(x::xid8), x::xid8 < pg_snapshot_xmin(pg_current_snapshot()) AS past,
                    (SELECT count(*) FROM pg_stat_activity a WHERE a.backend_xid::text = x) AS shown FROM ae_x ORDER BY 1; }
step s2sub      { SELECT pg_xact_status((x::int8 + 2)::text::xid8) FROM ae_x; }  # (s2note's own is the one between.)
step s2swap     { UPDATE ae_t SET p = point(p[1], p[0]); }
step s2n        { UPDATE ae_t SET n = n + 1; }
step s2index    { SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT count(*), sum(id) FROM ae_t WHERE p << point(15, 0); RESET enable_seqscan; RESET enable_bitmapscan; }
step s2table    { SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*), sum(id) FROM ae_t WHERE p << point(15, 0); RESET enable_indexscan; RESET enable_bitmapscan; }

permutation s1begin s1first s2note s2look s1error s2look s1rollback s2look
permutation s1begin s1first s2note s1save s1swap s2sub s1error s2look s2sub s1to s2look s1commit s2look s2sub
permutation s1rr s2swap s1swap s2n s2index s2table s1rollback s2index s2table
permutation s1begin s1swap s1error s2swap s2n s2index s2table s1commit s2index s2table

# A modelled table's index-only scan read from its index entries (agent 352): another session's
# UPDATE of a contiguous range of rows, committed while a cursor's scan is part way through (or
# before it starts), makes their pages not all-visible; the scan's rows, and its heap fetches
# (idx_tup_fetch, EXPLAIN ANALYZE's Heap Fetches) for the entries it returns after that, as
# PostgreSQL 18.6's.
setup
{
  CREATE TABLE ri (id int, m int, pad text);
  INSERT INTO ri SELECT i, i % 100, repeat('p', 40) FROM generate_series(1, 20000) i;
  CREATE INDEX ri_m ON ri (m);
}
setup { VACUUM (ANALYZE) ri; }
teardown { DROP TABLE ri; }

session s1
setup { SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step plan { EXPLAIN (COSTS OFF) SELECT m FROM ri ORDER BY m; }
step begin { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step declare { DECLARE c CURSOR FOR SELECT m FROM ri ORDER BY m; }
step part { MOVE 5000 IN c; FETCH 2 FROM c; }
step rest { MOVE ALL IN c; }
step done { CLOSE c; COMMIT; }
step stats { SELECT pg_stat_force_next_flush(); SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'ri_m'; }
step explain { EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT m, count(*) FROM ri WHERE m BETWEEN 30 AND 39 GROUP BY m; }
step counts { SELECT m, count(*) FROM ri WHERE m BETWEEN 30 AND 39 GROUP BY m ORDER BY m; }

session s2
step upd { UPDATE ri SET pad = pad || 'x' WHERE id BETWEEN 9001 AND 9040; }

# The UPDATE commits while the scan is part way: the entries it returns after are on pages that
# may no longer be all-visible.
permutation plan begin declare part upd rest done stats explain counts
# The UPDATE commits before the scan starts.
permutation begin upd declare part rest done stats explain counts

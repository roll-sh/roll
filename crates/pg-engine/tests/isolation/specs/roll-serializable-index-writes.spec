# An index scan meets the entries concurrent transactions add in its place, by an UPDATE that moves
# a row there as by an INSERT, whichever the access method: through btree and hash by the entry, for
# the ones read by their rows (GiST, SP-GiST, BRIN) by the scan's conditions. s1 reads a place where
# no row is and writes iw_m; s2 has read iw_m and put a row in that place, committed before the scan
# or not: a write skew, and one of the two fails with 40001.

setup
{
  CREATE TABLE iw_bt (id int, k int, r int4range, p point) WITH (autovacuum_enabled = off);
  INSERT INTO iw_bt SELECT i, i * 10, int4range(i * 10, i * 10 + 1), point(i * 10, 0) FROM generate_series(1, 400) i;
  CREATE INDEX iw_bt_x ON iw_bt USING btree (k);
  ANALYZE iw_bt;
  CREATE TABLE iw_ha (id int, k int, r int4range, p point) WITH (autovacuum_enabled = off);
  INSERT INTO iw_ha SELECT i, i * 10, int4range(i * 10, i * 10 + 1), point(i * 10, 0) FROM generate_series(1, 400) i;
  CREATE INDEX iw_ha_x ON iw_ha USING hash (k);
  ANALYZE iw_ha;
  CREATE TABLE iw_gi (id int, k int, r int4range, p point) WITH (autovacuum_enabled = off);
  INSERT INTO iw_gi SELECT i, i * 10, int4range(i * 10, i * 10 + 1), point(i * 10, 0) FROM generate_series(1, 400) i;
  CREATE INDEX iw_gi_x ON iw_gi USING gist (r);
  ANALYZE iw_gi;
  CREATE TABLE iw_sp (id int, k int, r int4range, p point) WITH (autovacuum_enabled = off);
  INSERT INTO iw_sp SELECT i, i * 10, int4range(i * 10, i * 10 + 1), point(i * 10, 0) FROM generate_series(1, 400) i;
  CREATE INDEX iw_sp_x ON iw_sp USING spgist (p);
  ANALYZE iw_sp;
  CREATE TABLE iw_br (id int, k int, r int4range, p point) WITH (autovacuum_enabled = off);
  INSERT INTO iw_br SELECT i, i * 10, int4range(i * 10, i * 10 + 1), point(i * 10, 0) FROM generate_series(1, 400) i;
  CREATE INDEX iw_br_x ON iw_br USING brin (k);
  ANALYZE iw_br;
  CREATE TABLE iw_m (x int);
  INSERT INTO iw_m VALUES (1);
}

teardown
{
  DROP TABLE iw_bt, iw_ha, iw_gi, iw_sp, iw_br, iw_m;
}

session s1
setup         { SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0; }
step s1b      { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS snapshot; }
step s1bt     { SELECT id, k FROM iw_bt WHERE k BETWEEN 51 AND 59; }
step s1ha     { SELECT id, k FROM iw_ha WHERE k = 55; }
step s1gi     { SELECT id, k FROM iw_gi WHERE r && int4range(55, 56); }
step s1sp     { SELECT id, k FROM iw_sp WHERE p <@ box(point(54, -1), point(56, 1)); }
step s1br     { SELECT id, k FROM iw_br WHERE k BETWEEN 51 AND 59; }
step s1w      { UPDATE iw_m SET x = x + 1; }
step s1c      { COMMIT; }

session s2
step s2b      { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT x FROM iw_m; }
step s2btmv   { UPDATE iw_bt SET k = 55, r = int4range(55, 55 + 1), p = point(55, 0) WHERE id = 300; }
step s2btin   { INSERT INTO iw_bt VALUES (1000, 55, int4range(55, 55 + 1), point(55, 0)); }
step s2hamv   { UPDATE iw_ha SET k = 55, r = int4range(55, 55 + 1), p = point(55, 0) WHERE id = 300; }
step s2hain   { INSERT INTO iw_ha VALUES (1000, 55, int4range(55, 55 + 1), point(55, 0)); }
step s2gimv   { UPDATE iw_gi SET k = 55, r = int4range(55, 55 + 1), p = point(55, 0) WHERE id = 300; }
step s2giin   { INSERT INTO iw_gi VALUES (1000, 55, int4range(55, 55 + 1), point(55, 0)); }
step s2spmv   { UPDATE iw_sp SET k = 55, r = int4range(55, 55 + 1), p = point(55, 0) WHERE id = 300; }
step s2spin   { INSERT INTO iw_sp VALUES (1000, 55, int4range(55, 55 + 1), point(55, 0)); }
step s2brmv   { UPDATE iw_br SET k = 55, r = int4range(55, 55 + 1), p = point(55, 0) WHERE id = 300; }
step s2brin   { INSERT INTO iw_br VALUES (1000, 55, int4range(55, 55 + 1), point(55, 0)); }
step s2c      { COMMIT; }

permutation s1b s2b s2btmv s1bt s1w s2c s1c
permutation s1b s2b s2btmv s2c s1bt s1w s1c
permutation s1b s2b s2btin s1bt s1w s2c s1c
permutation s1b s2b s2hamv s1ha s1w s2c s1c
permutation s1b s2b s2hamv s2c s1ha s1w s1c
permutation s1b s2b s2hain s1ha s1w s2c s1c
permutation s1b s2b s2gimv s1gi s1w s2c s1c
permutation s1b s2b s2gimv s2c s1gi s1w s1c
permutation s1b s2b s2giin s1gi s1w s2c s1c
permutation s1b s2b s2spmv s1sp s1w s2c s1c
permutation s1b s2b s2spmv s2c s1sp s1w s1c
permutation s1b s2b s2spin s1sp s1w s2c s1c
permutation s1b s2b s2brmv s1br s1w s2c s1c
permutation s1b s2b s2brmv s2c s1br s1w s1c
permutation s1b s2b s2brin s1br s1w s2c s1c

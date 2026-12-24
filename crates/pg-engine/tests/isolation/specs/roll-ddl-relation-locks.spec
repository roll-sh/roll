# DDL that names a relation locks it in 18.6's mode and looks its name up again once it has
# the lock: a table renamed, dropped or replaced meanwhile isn't the one it goes on with.
# The locks go with ROLLBACK TO, end with lock_timeout and take part in deadlock detection.
# (Which statement waits for which: tests/ddl_pairs.rs.)

setup
{
  CREATE TABLE drl (a int, b int);
  CREATE TABLE drl_u (a int, b int);
  CREATE INDEX drl_i ON drl (a);
  CREATE TABLE drl_p (a int PRIMARY KEY);
  CREATE TABLE drl_r (a int);
  CREATE TABLE drl_c () INHERITS (drl_r);
  CREATE FUNCTION drl_f() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
  CREATE TRIGGER drl_g BEFORE INSERT ON drl FOR EACH ROW EXECUTE FUNCTION drl_f();
  CREATE VIEW drl_v AS SELECT a FROM drl_u;
  CREATE SCHEMA drl_s;
}

teardown
{
  DROP SCHEMA drl_s CASCADE;
  DROP VIEW IF EXISTS drl_v;
  DROP SEQUENCE IF EXISTS drl_q;
  DROP TABLE IF EXISTS drl, drl_u, drl_old, drl_kid, drl_p, drl_r, drl_c, drl_g CASCADE;
  DROP FUNCTION drl_f() CASCADE;
}

session s1
setup		{ SET deadlock_timeout = '100s'; }
step b1		{ BEGIN; }
step c1		{ COMMIT; }
step swap1	{ ALTER TABLE drl RENAME TO drl_old; CREATE TABLE drl (a int, c int); }
step drop1	{ DROP TABLE drl; }
step again1	{ DROP TABLE drl; CREATE TABLE drl (a int, c int); }
step move1	{ ALTER TABLE drl SET SCHEMA drl_s; }
step col1	{ ALTER TABLE drl RENAME a TO z; }
step vswap1	{ ALTER VIEW drl_v RENAME TO drl_w; CREATE VIEW drl_v AS SELECT b FROM drl_u; }
step iren1	{ ALTER INDEX drl_i RENAME TO drl_j; }
step read1	{ SELECT count(*) FROM drl; }
step sp1	{ SAVEPOINT s; }
step rb1	{ ROLLBACK TO s; }
step pol1	{ CREATE POLICY p1 ON drl USING (true); }
step rule1	{ CREATE RULE r1 AS ON DELETE TO drl DO INSTEAD NOTHING; }
step upol1	{ CREATE POLICY p1 ON drl_u USING (true); }
step lock1	{ LOCK TABLE drl_p; }
step gkid1	{ CREATE TABLE drl_g () INHERITS (drl_c); }
step pdrop1	{ DROP TABLE drl_p; }
step idx1	{ CREATE INDEX ON drl (b); }
step seq1	{ CREATE SEQUENCE drl_q; }
step kid1	{ CREATE TABLE drl_kid (x int); }
teardown	{ DROP VIEW IF EXISTS drl_w; }

session s2
setup		{ SET deadlock_timeout = '10ms'; }
step pol2	{ CREATE POLICY p2 ON drl USING (a > 0); }
step rule2	{ CREATE RULE r2 AS ON UPDATE TO drl DO INSTEAD NOTHING; }
step stat2	{ CREATE STATISTICS drl_st ON a, b FROM drl; }
step ren2	{ ALTER TABLE drl RENAME a TO y; }
step mv2	{ ALTER TABLE drl SET SCHEMA drl_s; }
step kid2	{ CREATE TABLE drl_kid () INHERITS (drl); }
step rdrop2	{ DROP TABLE drl_r CASCADE; }
step radd2	{ ALTER TABLE drl_r ADD n int; }
step rchk2	{ ALTER TABLE drl_r ADD CONSTRAINT n CHECK (a > 0); }
step idx2	{ CREATE INDEX ON drl (b); }
step seq2	{ CREATE SEQUENCE drl_q OWNED BY drl_p.a; }
step fk2	{ CREATE TABLE drl_kid (a int REFERENCES drl_p); }
step view2	{ CREATE VIEW drl_v2 AS SELECT * FROM drl; }
step vrep2	{ CREATE OR REPLACE VIEW drl_v AS SELECT b, a FROM drl_u; }
step trig2	{ ALTER TRIGGER drl_g ON drl RENAME TO drl_h; }
step dtrig2	{ DROP TRIGGER drl_g ON drl; }
step dtab2	{ DROP TABLE IF EXISTS drl; }
step didx2	{ DROP INDEX drl_i; }
step trunc2	{ TRUNCATE drl; }
step grant2	{ GRANT SELECT ON drl TO PUBLIC; }
step read2	{ SELECT count(*) FROM drl; }
step ins2	{ INSERT INTO drl VALUES (1, 1); }
step short2	{ SET lock_timeout = '50ms'; }
step long2	{ RESET lock_timeout; }
step b2		{ BEGIN; }
step c2		{ COMMIT; }
step sp2	{ SAVEPOINT s; }
step rb2	{ ROLLBACK TO s; }
step upol2	{ CREATE POLICY p2 ON drl_u USING (true); }
teardown	{ RESET lock_timeout; DROP VIEW IF EXISTS drl_v2; DROP STATISTICS IF EXISTS drl_st; }

session s3
step show3	{
  SELECT c.relname, c.relnamespace::regnamespace AS nsp, c.relkind, c.relrowsecurity AS rls, c.relacl IS NOT NULL AS acl,
    (SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = c.oid AND attnum > 0 AND relkind <> 'i') AS cols,
    (SELECT string_agg(polname, ' ' ORDER BY polname) FROM pg_policy WHERE polrelid = c.oid) AS policies,
    (SELECT string_agg(rulename, ' ' ORDER BY rulename) FROM pg_rewrite WHERE ev_class = c.oid) AS rules,
    (SELECT string_agg(tgname, ' ' ORDER BY tgname) FROM pg_trigger WHERE tgrelid = c.oid) AS triggers,
    (SELECT string_agg(stxname, ' ' ORDER BY stxname) FROM pg_statistic_ext WHERE stxrelid = c.oid) AS stats
  FROM pg_class c WHERE relname LIKE 'drl%' ORDER BY 1, 2; }
step kids3	{
  SELECT relation::regclass, mode, granted FROM pg_locks
  WHERE locktype = 'relation' AND relation IN ('drl_r'::regclass, 'drl_c'::regclass, 'drl_g'::regclass) ORDER BY 1, 2, 3; }
step locks3	{
  SELECT relation::regclass, mode, granted FROM pg_locks
  WHERE locktype = 'relation' AND relation IN ('drl'::regclass, 'drl_u'::regclass) ORDER BY 1, 2, 3; }
step old3	{
  SELECT relation::regclass, mode, granted FROM pg_locks
  WHERE locktype = 'relation' AND relation IN ('drl'::regclass, 'drl_old'::regclass) ORDER BY 1, 2, 3; }

# Another table has the name.
permutation b1 swap1 pol2 c1 show3
permutation b1 swap1 rule2 c1 show3
permutation b1 swap1 ren2 c1 show3
permutation b1 swap1 mv2 c1 show3
permutation b1 swap1 kid2 c1 show3
permutation b1 swap1 view2 c1 show3
permutation b1 swap1 stat2 c1 show3
permutation b1 swap1 trig2 c1 show3
permutation b1 swap1 dtab2 c1 show3
permutation b1 swap1 trunc2 c1 show3
permutation b1 swap1 grant2 c1 show3
permutation b1 again1 pol2 c1 show3
permutation b1 again1 dtrig2 c1 show3
permutation b1 vswap1 vrep2 c1 show3
# The lock on the one that had it is let go.
permutation b1 swap1 b2 pol2 c1 old3 c2
permutation b1 swap1 b2 sp2 trig2 c1 rb2 old3 c2
# The name a statement gives is taken while it waits for a lock.
permutation b1 read1 kid1 kid2 c1 show3
permutation b1 lock1 kid1 fk2 c1 show3
permutation b1 lock1 seq1 seq2 c1 show3
# Another transaction's uncommitted name isn't chosen either.
permutation b1 idx1 idx2 c1 show3
# A foreign key's table is dropped meanwhile.
permutation b1 pdrop1 fk2 c1 show3
# What the command reaches is made while it waits.
permutation b1 gkid1 rdrop2 c1 show3
permutation b1 gkid1 radd2 c1 show3
permutation b1 gkid1 b2 rchk2 c1 kids3 c2 show3
# None has.
permutation b1 drop1 pol2 c1 show3
permutation b1 drop1 dtab2 c1 show3
permutation b1 drop1 kid2 c1 show3
permutation b1 move1 ren2 c1 show3
permutation b1 move1 dtrig2 c1 show3
permutation b1 iren1 didx2 c1 show3
# The same one, changed.
permutation b1 col1 pol2 c1 show3
permutation b1 col1 view2 c1 show3
permutation b1 col1 kid2 c1 show3
# The locks last as long as the subtransaction.
permutation b1 sp1 pol1 locks3 read2 rb1 locks3 ins2 c1
permutation b1 read1 sp1 rule1 read2 rb1 ins2 locks3 pol2 c1 show3
permutation b1 read1 b2 sp2 pol2 c1 rb2 locks3 c2
# lock_timeout.
permutation b1 read1 short2 pol2 trig2 rule2 mv2 read2 long2 c1 show3
permutation b1 read1 short2 b2 sp2 dtrig2 rb2 locks3 c2 long2 c1 show3
# Deadlocks.
permutation b1 b2 pol1 upol2 upol1 pol2 c2 c1 show3
permutation b1 b2 read1 pol2 rule1 c2 c1 show3

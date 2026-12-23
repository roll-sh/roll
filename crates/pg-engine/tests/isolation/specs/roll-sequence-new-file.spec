# A sequence's new file (ALTER SEQUENCE, identity RESTART, TRUNCATE ... RESTART IDENTITY) is its
# transaction's own: others read the old one, wait to draw from it, and drop what they cached
# of it once the new one is committed.

setup
{
  CREATE SEQUENCE s;
  CREATE SEQUENCE k CACHE 5;
  CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, w int);
  INSERT INTO t (w) VALUES (1), (2);
  SELECT nextval('s');
  CREATE TABLE ser (id serial, w int);
}

teardown
{
  DROP SEQUENCE s, k;
  DROP TABLE t, ser;
  DROP TABLE IF EXISTS other;
}

session s1
step b		{ BEGIN; }
step restart	{ ALTER SEQUENCE s RESTART 900; }
step incr	{ ALTER SEQUENCE s INCREMENT 10; }
step own	{ ALTER SEQUENCE s OWNED BY t.w; }
step ident	{ ALTER TABLE t ALTER id RESTART WITH 50; }
step trunc	{ TRUNCATE t RESTART IDENTITY; }
step sp		{ SAVEPOINT x; }
step rbsp	{ ROLLBACK TO x; }
step n1		{ SELECT nextval('s'); }
step set1	{ SELECT setval('s', 30); }
step krestart	{ ALTER SEQUENCE k RESTART 800; }
step unlog	{ ALTER SEQUENCE s SET UNLOGGED; }
step tunlog	{ ALTER TABLE ser SET UNLOGGED; }
step c		{ COMMIT; }
step r		{ ROLLBACK; }

session s2
step n2		{ SELECT nextval('s'); }
step set2	{ SELECT setval('s', 40); }
step read2	{ SELECT last_value, is_called FROM s; }
step restart2	{ ALTER SEQUENCE s RESTART 5; }
step incr2	{ ALTER SEQUENCE s INCREMENT 3; }
step i2		{ SELECT nextval('t_id_seq'); }
step b2		{ BEGIN; }
step ddl2	{ CREATE TABLE other (i int); }
step c2		{ COMMIT; }
step ser2	{ SELECT nextval('ser_id_seq'); }
step k2		{ SELECT nextval('k'); }

permutation b restart n1 read2 n2 r
permutation b restart n1 read2 n2 c read2
permutation b incr n2 c
permutation b incr n1 n2 r
permutation b own n2 r
permutation b restart set2 r read2
permutation b n1 restart n1 r n2
permutation b sp restart n1 rbsp n2 c
permutation b set1 r n2
permutation b restart set1 r n2
permutation b ident i2 r
permutation b ident i2 c
permutation b trunc i2 r
permutation b trunc i2 c
permutation b sp trunc rbsp i2 c
permutation k2 krestart k2 k2
permutation k2 b krestart r k2
permutation b incr restart2 c n2 n2
permutation b restart incr2 c n2 n2
permutation b restart n1 incr2 r n2 n2
permutation b unlog n2 c n2 n1
permutation b unlog set2 c n1
permutation b2 n2 unlog n2 c2 n1
permutation b tunlog ser2 c ser2
permutation k2 b2 ddl2 krestart k2 c2 k2
permutation b2 ddl2 incr n1 n2 c2 n1
permutation b2 ddl2 b incr c incr2 n2 c2 n1 n1
permutation b2 ddl2 b restart n1 c restart2 n2 c2 n1
permutation b2 ddl2 b incr c n2 restart2 c2 n1 n1

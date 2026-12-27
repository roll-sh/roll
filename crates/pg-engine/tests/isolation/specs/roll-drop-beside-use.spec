# An object dropped by one session while another makes something that depends on it: the DROP waits and is refused, or whoever came
# second finds it gone. (Every kind of reference is locked, LockNotPinnedObject.)
setup
{
  CREATE SCHEMA du; SET search_path = du;
  CREATE FUNCTION c(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT btint4cmp($1, $2)';
  CREATE OPERATOR CLASS o FOR TYPE int USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 c(int, int);
  CREATE TABLE t (k int, x text); CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE COLLATION co FROM "C";
  CREATE AGGREGATE ag(int) (SFUNC = int4pl, STYPE = int); CREATE TEXT SEARCH CONFIGURATION tc (COPY = simple);
  CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN new; END'; CREATE FOREIGN DATA WRAPPER w; CREATE SERVER sv FOREIGN DATA WRAPPER w;
  CREATE SCHEMA dv; CREATE FUNCTION dv.f(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; CREATE AGGREGATE dv.ag(int) (SFUNC = int4pl, STYPE = int); CREATE TYPE dv.e AS ENUM ('a'); CREATE TABLE dv.t (k int);
  CREATE OPERATOR CLASS o2 FOR TYPE int USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 c(int, int);
  CREATE TABLE pk (k int) PARTITION BY LIST (k); CREATE INDEX pk_i ON pk (k o2); CREATE DOMAIN d AS int; CREATE TEXT SEARCH DICTIONARY di (TEMPLATE = simple); CREATE TEXT SEARCH CONFIGURATION t2 (COPY = simple);
  CREATE OPERATOR @@@ (LEFTARG = int, RIGHTARG = int, FUNCTION = int4pl); CREATE TYPE e AS ENUM ('a');
}
teardown { DROP SCHEMA IF EXISTS dv CASCADE; DROP SCHEMA du CASCADE; DROP FOREIGN DATA WRAPPER IF EXISTS w CASCADE; }

session s1
setup { SET search_path = du; SET client_min_messages = error; BEGIN; }
step s1part { CREATE TABLE q (k int) PARTITION BY RANGE (k o); }
step s1index { CREATE INDEX ON t (k o); }
step s1fview { CREATE VIEW q AS SELECT f(); }
step s1coll { CREATE TABLE q (a text COLLATE co); }
step s1agg { CREATE VIEW q AS SELECT ag(k) FROM t; }
step s1ts { CREATE INDEX ON t USING gin (to_tsvector('tc', x)); }
step s1trig { CREATE TRIGGER q BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tf(); }
step s1ft { CREATE FOREIGN TABLE q (a int) SERVER sv; }
step s1oper { CREATE VIEW q AS SELECT k @@@ 1 FROM t; }
step s1check { ALTER TABLE t ADD CHECK (k > f()); }
step s1policy { CREATE POLICY q ON t USING (k > f()); }
step s1cast { CREATE VIEW q AS SELECT 'a'::e; }
step s1sf { CREATE VIEW q AS SELECT dv.f(1); }
step s1sag { CREATE VIEW q AS SELECT dv.ag(k) FROM t; }
step s1se { CREATE TABLE q (a dv.e); }
step s1famc { CREATE INDEX ON t (k o); }
step s1srv { CREATE FOREIGN TABLE q (a int) SERVER sv; }
step s1pof { CREATE TABLE q PARTITION OF pk FOR VALUES IN (2); }
step s1dom { ALTER DOMAIN d ADD CHECK (value > f()); }
step s1map { ALTER TEXT SEARCH CONFIGURATION t2 ALTER MAPPING FOR asciiword WITH di; }
step s1c { COMMIT; }

session s2
setup { SET search_path = du; SET client_min_messages = error; }
step s2class { DROP OPERATOR CLASS o USING btree; }
step s2f { DROP FUNCTION f(); }
step s2coll { DROP COLLATION co; }
step s2agg { DROP AGGREGATE ag(int); }
step s2ts { DROP TEXT SEARCH CONFIGURATION tc; }
step s2trig { DROP FUNCTION tf(); }
step s2server { DROP SERVER sv; }
step s2oper { DROP OPERATOR @@@ (int, int); }
step s2type { DROP TYPE e; }
step s2schema { DROP SCHEMA dv CASCADE; }
step s2fam { DROP OPERATOR FAMILY o USING btree CASCADE; }
step s2fdw { DROP FOREIGN DATA WRAPPER IF EXISTS w CASCADE; }
step s2dict { DROP TEXT SEARCH DICTIONARY di; }
step s2class2 { DROP OPERATOR CLASS o2 USING btree CASCADE; }
step s2left { SELECT relname::text FROM pg_class WHERE relnamespace = 'du'::regnamespace AND relname IN ('q', 't_k_idx'); }
step s2b { BEGIN; }
step s2c { COMMIT; }

permutation s1part s2class s1c
permutation s1index s2class s1c
permutation s1fview s2f s1c
permutation s1coll s2coll s1c
permutation s1agg s2agg s1c
permutation s1ts s2ts s1c
permutation s1trig s2trig s1c
permutation s1ft s2server s1c
permutation s1oper s2oper s1c
permutation s1check s2f s1c
permutation s1policy s2f s1c
permutation s1cast s2type s1c
permutation s2b s2class s1part s2c s1c
permutation s2b s2f s1fview s2c s1c
permutation s2b s2coll s1coll s2c s1c
permutation s2b s2agg s1agg s2c s1c
permutation s2b s2trig s1trig s2c s1c
permutation s2b s2server s1ft s2c s1c
permutation s2b s2oper s1oper s2c s1c
# What a CASCADE takes along is locked too, and looked for again after a wait.
permutation s1sf s2schema s1c s2left
permutation s1sag s2schema s1c s2left
permutation s1se s2schema s1c s2left
permutation s1famc s2fam s1c s2left
permutation s1srv s2fdw s1c s2left
permutation s1dom s2f s1c
permutation s1map s2dict s1c
permutation s2b s2schema s1sf s2c s1c s2left
permutation s2b s2fam s1famc s2c s1c s2left
permutation s2b s2fdw s1srv s2c s1c s2left
permutation s2b s2f s1dom s2c s1c
permutation s2b s2dict s1map s2c s1c
permutation s1pof s2class2 s1c s2left
permutation s2b s2class2 s1pof s2c s1c s2left

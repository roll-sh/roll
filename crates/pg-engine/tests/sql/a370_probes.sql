-- an index is probed by a value of any type, and equal values, however they are written, find the same rows
create extension citext; create extension hstore;
create collation nd (provider = icu, locale = 'und-u-ks-level1', deterministic = false);
create type e as enum ('c', 'b'); alter type e add value 'a' before 'c'; create type ndrange as range (subtype = text, collation = nd);
create type ct as (a int, b numeric); create type cx as (a text collate nd, b e, c numeric[]); create type cj as (j jsonb);
create function ids(t text, cond text) returns text language plpgsql as $$ declare r text; begin
  execute format('select coalesce(string_agg(id::text, '' '' order by id), ''-'') from %s t where %s', t, cond) into r; return r; end $$;
-- for each value v: = v, = any, = v with a column before and one after, a join, and ranges
create function probes(t text, vals text[], ordered bool) returns table (v text, eq text, among text, pre text, joined text, gt text, le text) language plpgsql as $$
begin foreach v in array vals loop
  eq := ids(t, 'v = ' || v); among := ids(t, 'v in (' || v || ', null)'); pre := ids(t, 'n = 1 and v = ' || v || ' and id > 100');
  execute format('select string_agg(t.id::text, '' '' order by t.id) from (select %s as x offset 0) o join %s t on t.v = o.x', v, t) into joined;
  if ordered then gt := ids(t, 'v > ' || v); le := ids(t, 'v <= ' || v || ' and n = 0'); end if;
  return next; end loop; end $$;
-- numeric
create table t0 (id int, v numeric, n int);
insert into t0 select i + 100 * g, v, g from (values (0, (1)::numeric), (1, (1.0)::numeric), (2, (1.00)::numeric), (3, (0)::numeric), (4, (-0.0)::numeric), (5, (0.10)::numeric), (6, (0.1)::numeric), (7, ('NaN')::numeric), (8, ('Infinity')::numeric), (9, ('-Infinity')::numeric), (10, (1e10)::numeric), (11, (10000000000.0)::numeric)) x (i, v), generate_series(0, 1) g; insert into t0 values (900, null, 0);
create index on t0 (v, n); create index on t0 (n, v desc); analyze t0;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t0', array[$v$(1)::numeric$v$, $v$(1.0)::numeric$v$, $v$(1.00)::numeric$v$, $v$(0)::numeric$v$, $v$(-0.0)::numeric$v$, $v$(0.10)::numeric$v$, $v$(0.1)::numeric$v$, $v$('NaN')::numeric$v$, $v$('Infinity')::numeric$v$, $v$('-Infinity')::numeric$v$, $v$(1e10)::numeric$v$, $v$(10000000000.0)::numeric$v$], true); reset all;
-- float8
create table t1 (id int, v float8, n int);
insert into t1 select i + 100 * g, v, g from (values (0, (0)::float8), (1, ('-0')::float8), (2, ('NaN')::float8), (3, ('-NaN')::float8), (4, (1.5)::float8), (5, (1.50)::float8), (6, ('Infinity')::float8), (7, ('-Infinity')::float8), (8, (0.1)::float8), (9, ('0.1'::float4)::float8)) x (i, v), generate_series(0, 1) g; insert into t1 values (900, null, 0);
create index on t1 (v, n); create index on t1 (n, v desc); analyze t1;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t1', array[$v$(0)::float8$v$, $v$('-0')::float8$v$, $v$('NaN')::float8$v$, $v$('-NaN')::float8$v$, $v$(1.5)::float8$v$, $v$(1.50)::float8$v$, $v$('Infinity')::float8$v$, $v$('-Infinity')::float8$v$, $v$(0.1)::float8$v$, $v$('0.1'::float4)::float8$v$], true); reset all;
-- char(4)
create table t2 (id int, v char(4), n int);
insert into t2 select i + 100 * g, v, g from (values (0, ('a')::char(4)), (1, ('a  ')::char(4)), (2, ('A')::char(4)), (3, ('')::char(4)), (4, ('ab')::char(4))) x (i, v), generate_series(0, 1) g; insert into t2 values (900, null, 0);
create index on t2 (v, n); create index on t2 (n, v desc); analyze t2;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t2', array[$v$('a')::char(4)$v$, $v$('a  ')::char(4)$v$, $v$('A')::char(4)$v$, $v$('')::char(4)$v$, $v$('ab')::char(4)$v$], true); reset all;
-- bpchar
create table t3 (id int, v bpchar, n int);
insert into t3 select i + 100 * g, v, g from (values (0, ('a')::bpchar), (1, ('a  ')::bpchar), (2, ('A')::bpchar), (3, ('')::bpchar), (4, (' ')::bpchar), (5, ('b')::bpchar)) x (i, v), generate_series(0, 1) g; insert into t3 values (900, null, 0);
create index on t3 (v, n); create index on t3 (n, v desc); analyze t3;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t3', array[$v$('a')::bpchar$v$, $v$('a  ')::bpchar$v$, $v$('A')::bpchar$v$, $v$('')::bpchar$v$, $v$(' ')::bpchar$v$, $v$('b')::bpchar$v$], true); reset all;
-- text COLLATE nd
create table t4 (id int, v text collate nd, n int);
insert into t4 select i + 100 * g, v, g from (values (0, ('a')::text), (1, ('A')::text), (2, ('á')::text), (3, ('b')::text), (4, ('B')::text), (5, ('ab')::text)) x (i, v), generate_series(0, 1) g; insert into t4 values (900, null, 0);
create index on t4 (v, n); create index on t4 (n, v desc); analyze t4;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t4', array[$v$('a')::text$v$, $v$('A')::text$v$, $v$('á')::text$v$, $v$('b')::text$v$, $v$('B')::text$v$, $v$('ab')::text$v$], true); reset all;
-- citext
create table t5 (id int, v citext, n int);
insert into t5 select i + 100 * g, v, g from (values (0, ('a')::citext), (1, ('A')::citext), (2, ('b')::citext), (3, ('B')::citext), (4, ('Ab')::citext), (5, ('aB')::citext)) x (i, v), generate_series(0, 1) g; insert into t5 values (900, null, 0);
create index on t5 (v, n); create index on t5 (n, v desc); analyze t5;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t5', array[$v$('a')::citext$v$, $v$('A')::citext$v$, $v$('b')::citext$v$, $v$('B')::citext$v$, $v$('Ab')::citext$v$, $v$('aB')::citext$v$], true); reset all;
-- "char"
create table t6 (id int, v "char", n int);
insert into t6 select i + 100 * g, v, g from (values (0, ('a')::"char"), (1, ('A')::"char"), (2, ('\\377')::"char"), (3, ('')::"char")) x (i, v), generate_series(0, 1) g; insert into t6 values (900, null, 0);
create index on t6 (v, n); create index on t6 (n, v desc); analyze t6;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t6', array[$v$('a')::"char"$v$, $v$('A')::"char"$v$, $v$('\\377')::"char"$v$, $v$('')::"char"$v$], true); reset all;
-- bytea
create table t7 (id int, v bytea, n int);
insert into t7 select i + 100 * g, v, g from (values (0, ('\\x00')::bytea), (1, ('\\x0000')::bytea), (2, ('')::bytea), (3, ('\\xff')::bytea)) x (i, v), generate_series(0, 1) g; insert into t7 values (900, null, 0);
create index on t7 (v, n); create index on t7 (n, v desc); analyze t7;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t7', array[$v$('\\x00')::bytea$v$, $v$('\\x0000')::bytea$v$, $v$('')::bytea$v$, $v$('\\xff')::bytea$v$], true); reset all;
-- timetz
create table t8 (id int, v timetz, n int);
insert into t8 select i + 100 * g, v, g from (values (0, ('10:00+00')::timetz), (1, ('11:00+01')::timetz), (2, ('10:00+01')::timetz), (3, ('09:00-01')::timetz)) x (i, v), generate_series(0, 1) g; insert into t8 values (900, null, 0);
create index on t8 (v, n); create index on t8 (n, v desc); analyze t8;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t8', array[$v$('10:00+00')::timetz$v$, $v$('11:00+01')::timetz$v$, $v$('10:00+01')::timetz$v$, $v$('09:00-01')::timetz$v$], true); reset all;
-- interval
create table t9 (id int, v interval, n int);
insert into t9 select i + 100 * g, v, g from (values (0, ('1 mon')::interval), (1, ('30 days')::interval), (2, ('720:00')::interval), (3, ('1 day')::interval), (4, ('24:00')::interval), (5, ('-1 day')::interval), (6, ('0')::interval), (7, ('infinity')::interval)) x (i, v), generate_series(0, 1) g; insert into t9 values (900, null, 0);
create index on t9 (v, n); create index on t9 (n, v desc); analyze t9;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t9', array[$v$('1 mon')::interval$v$, $v$('30 days')::interval$v$, $v$('720:00')::interval$v$, $v$('1 day')::interval$v$, $v$('24:00')::interval$v$, $v$('-1 day')::interval$v$, $v$('0')::interval$v$, $v$('infinity')::interval$v$], true); reset all;
-- uuid
create table t10 (id int, v uuid, n int);
insert into t10 select i + 100 * g, v, g from (values (0, ('00000000-0000-0000-0000-000000000001')::uuid), (1, ('ffffffff-ffff-ffff-ffff-ffffffffffff')::uuid), (2, ('00000000000000000000000000000001')::uuid)) x (i, v), generate_series(0, 1) g; insert into t10 values (900, null, 0);
create index on t10 (v, n); create index on t10 (n, v desc); analyze t10;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t10', array[$v$('00000000-0000-0000-0000-000000000001')::uuid$v$, $v$('ffffffff-ffff-ffff-ffff-ffffffffffff')::uuid$v$, $v$('00000000000000000000000000000001')::uuid$v$], true); reset all;
-- inet
create table t11 (id int, v inet, n int);
insert into t11 select i + 100 * g, v, g from (values (0, ('10.0.0.1')::inet), (1, ('10.0.0.1/32')::inet), (2, ('10.0.0.1/8')::inet), (3, ('10.0.0.0/8')::inet), (4, ('::1')::inet), (5, ('::ffff:10.0.0.1')::inet)) x (i, v), generate_series(0, 1) g; insert into t11 values (900, null, 0);
create index on t11 (v, n); create index on t11 (n, v desc); analyze t11;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t11', array[$v$('10.0.0.1')::inet$v$, $v$('10.0.0.1/32')::inet$v$, $v$('10.0.0.1/8')::inet$v$, $v$('10.0.0.0/8')::inet$v$, $v$('::1')::inet$v$, $v$('::ffff:10.0.0.1')::inet$v$], true); reset all;
-- macaddr
create table t12 (id int, v macaddr, n int);
insert into t12 select i + 100 * g, v, g from (values (0, ('08:00:2b:01:02:03')::macaddr), (1, ('08002b010203')::macaddr), (2, ('ff:ff:ff:ff:ff:ff')::macaddr)) x (i, v), generate_series(0, 1) g; insert into t12 values (900, null, 0);
create index on t12 (v, n); create index on t12 (n, v desc); analyze t12;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t12', array[$v$('08:00:2b:01:02:03')::macaddr$v$, $v$('08002b010203')::macaddr$v$, $v$('ff:ff:ff:ff:ff:ff')::macaddr$v$], true); reset all;
-- money
create table t13 (id int, v money, n int);
insert into t13 select i + 100 * g, v, g from (values (0, (1)::money), (1, (1.00)::money), (2, (-1)::money), (3, (0)::money)) x (i, v), generate_series(0, 1) g; insert into t13 values (900, null, 0);
create index on t13 (v, n); create index on t13 (n, v desc); analyze t13;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t13', array[$v$(1)::money$v$, $v$(1.00)::money$v$, $v$(-1)::money$v$, $v$(0)::money$v$], true); reset all;
-- bit(4)
create table t14 (id int, v bit(4), n int);
insert into t14 select i + 100 * g, v, g from (values (0, (B'0101')::bit(4)), (1, (B'0000')::bit(4)), (2, (B'1111')::bit(4))) x (i, v), generate_series(0, 1) g; insert into t14 values (900, null, 0);
create index on t14 (v, n); create index on t14 (n, v desc); analyze t14;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t14', array[$v$(B'0101')::bit(4)$v$, $v$(B'0000')::bit(4)$v$, $v$(B'1111')::bit(4)$v$], true); reset all;
-- varbit
create table t15 (id int, v varbit, n int);
insert into t15 select i + 100 * g, v, g from (values (0, (B'0101')::varbit), (1, (B'01010')::varbit), (2, (B'0')::varbit), (3, (B'00')::varbit), (4, (B'')::varbit)) x (i, v), generate_series(0, 1) g; insert into t15 values (900, null, 0);
create index on t15 (v, n); create index on t15 (n, v desc); analyze t15;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t15', array[$v$(B'0101')::varbit$v$, $v$(B'01010')::varbit$v$, $v$(B'0')::varbit$v$, $v$(B'00')::varbit$v$, $v$(B'')::varbit$v$], true); reset all;
-- oid
create table t16 (id int, v oid, n int);
insert into t16 select i + 100 * g, v, g from (values (0, (0)::oid), (1, (4294967295)::oid), (2, (5)::oid)) x (i, v), generate_series(0, 1) g; insert into t16 values (900, null, 0);
create index on t16 (v, n); create index on t16 (n, v desc); analyze t16;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t16', array[$v$(0)::oid$v$, $v$(4294967295)::oid$v$, $v$(5)::oid$v$], true); reset all;
-- xid8
create table t17 (id int, v xid8, n int);
insert into t17 select i + 100 * g, v, g from (values (0, ('0')::xid8), (1, ('18446744073709551615')::xid8), (2, ('5')::xid8)) x (i, v), generate_series(0, 1) g; insert into t17 values (900, null, 0);
create index on t17 (v, n); create index on t17 (n, v desc); analyze t17;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t17', array[$v$('0')::xid8$v$, $v$('18446744073709551615')::xid8$v$, $v$('5')::xid8$v$], true); reset all;
-- pg_lsn
create table t18 (id int, v pg_lsn, n int);
insert into t18 select i + 100 * g, v, g from (values (0, ('0/0')::pg_lsn), (1, ('0/A')::pg_lsn), (2, ('FFFFFFFF/FFFFFFFF')::pg_lsn)) x (i, v), generate_series(0, 1) g; insert into t18 values (900, null, 0);
create index on t18 (v, n); create index on t18 (n, v desc); analyze t18;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t18', array[$v$('0/0')::pg_lsn$v$, $v$('0/A')::pg_lsn$v$, $v$('FFFFFFFF/FFFFFFFF')::pg_lsn$v$], true); reset all;
-- e
create table t19 (id int, v e, n int);
insert into t19 select i + 100 * g, v, g from (values (0, ('c')::e), (1, ('a')::e), (2, ('b')::e)) x (i, v), generate_series(0, 1) g; insert into t19 values (900, null, 0);
create index on t19 (v, n); create index on t19 (n, v desc); analyze t19;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t19', array[$v$('c')::e$v$, $v$('a')::e$v$, $v$('b')::e$v$], true); reset all;
-- jsonb
create table t20 (id int, v jsonb, n int);
insert into t20 select i + 100 * g, v, g from (values (0, ('1')::jsonb), (1, ('1.0')::jsonb), (2, ('1.00')::jsonb), (3, ('"a"')::jsonb), (4, ('{"a":1}')::jsonb), (5, ('{"a":1.0}')::jsonb), (6, ('[1,2]')::jsonb), (7, ('[]')::jsonb), (8, ('null')::jsonb), (9, ('true')::jsonb)) x (i, v), generate_series(0, 1) g; insert into t20 values (900, null, 0);
create index on t20 (v, n); create index on t20 (n, v desc); analyze t20;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t20', array[$v$('1')::jsonb$v$, $v$('1.0')::jsonb$v$, $v$('1.00')::jsonb$v$, $v$('"a"')::jsonb$v$, $v$('{"a":1}')::jsonb$v$, $v$('{"a":1.0}')::jsonb$v$, $v$('[1,2]')::jsonb$v$, $v$('[]')::jsonb$v$, $v$('null')::jsonb$v$, $v$('true')::jsonb$v$], true); reset all;
-- int4[]
create table t21 (id int, v int4[], n int);
insert into t21 select i + 100 * g, v, g from (values (0, ('{1,2}')::int4[]), (1, ('[2:3]={1,2}')::int4[]), (2, ('{{1,2}}')::int4[]), (3, ('{}')::int4[]), (4, ('{1,NULL}')::int4[]), (5, ('{1}')::int4[])) x (i, v), generate_series(0, 1) g; insert into t21 values (900, null, 0);
create index on t21 (v, n); create index on t21 (n, v desc); analyze t21;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t21', array[$v$('{1,2}')::int4[]$v$, $v$('[2:3]={1,2}')::int4[]$v$, $v$('{{1,2}}')::int4[]$v$, $v$('{}')::int4[]$v$, $v$('{1,NULL}')::int4[]$v$, $v$('{1}')::int4[]$v$], true); reset all;
-- numeric[]
create table t22 (id int, v numeric[], n int);
insert into t22 select i + 100 * g, v, g from (values (0, ('{1}')::numeric[]), (1, ('{1.0}')::numeric[]), (2, ('{NaN}')::numeric[])) x (i, v), generate_series(0, 1) g; insert into t22 values (900, null, 0);
create index on t22 (v, n); create index on t22 (n, v desc); analyze t22;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t22', array[$v$('{1}')::numeric[]$v$, $v$('{1.0}')::numeric[]$v$, $v$('{NaN}')::numeric[]$v$], true); reset all;
-- int4range
create table t23 (id int, v int4range, n int);
insert into t23 select i + 100 * g, v, g from (values (0, ('[1,3)')::int4range), (1, ('(0,2]')::int4range), (2, ('empty')::int4range), (3, ('(,)')::int4range), (4, ('[1,)')::int4range)) x (i, v), generate_series(0, 1) g; insert into t23 values (900, null, 0);
create index on t23 (v, n); create index on t23 (n, v desc); analyze t23;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t23', array[$v$('[1,3)')::int4range$v$, $v$('(0,2]')::int4range$v$, $v$('empty')::int4range$v$, $v$('(,)')::int4range$v$, $v$('[1,)')::int4range$v$], true); reset all;
-- numrange
create table t24 (id int, v numrange, n int);
insert into t24 select i + 100 * g, v, g from (values (0, ('[1,2]')::numrange), (1, ('[1.0,2.00]')::numrange), (2, ('[1,2)')::numrange), (3, ('empty')::numrange), (4, ('(5,5)')::numrange)) x (i, v), generate_series(0, 1) g; insert into t24 values (900, null, 0);
create index on t24 (v, n); create index on t24 (n, v desc); analyze t24;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t24', array[$v$('[1,2]')::numrange$v$, $v$('[1.0,2.00]')::numrange$v$, $v$('[1,2)')::numrange$v$, $v$('empty')::numrange$v$, $v$('(5,5)')::numrange$v$], true); reset all;
-- ct
create table t25 (id int, v ct, n int);
insert into t25 select i + 100 * g, v, g from (values (0, (row(1,1.0)::ct)::ct), (1, (row(1,1)::ct)::ct), (2, (row(1,null)::ct)::ct), (3, (row(null,null)::ct)::ct)) x (i, v), generate_series(0, 1) g; insert into t25 values (900, null, 0);
create index on t25 (v, n); create index on t25 (n, v desc); analyze t25;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t25', array[$v$(row(1,1.0)::ct)::ct$v$, $v$(row(1,1)::ct)::ct$v$, $v$(row(1,null)::ct)::ct$v$, $v$(row(null,null)::ct)::ct$v$], true); reset all;
-- cx
create table t26 (id int, v cx, n int);
insert into t26 select i + 100 * g, v, g from (values (0, (row('a','c','{1}')::cx)::cx), (1, (row('A','c','{1.0}')::cx)::cx), (2, (row('a','a','{1}')::cx)::cx)) x (i, v), generate_series(0, 1) g; insert into t26 values (900, null, 0);
create index on t26 (v, n); create index on t26 (n, v desc); analyze t26;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t26', array[$v$(row('a','c','{1}')::cx)::cx$v$, $v$(row('A','c','{1.0}')::cx)::cx$v$, $v$(row('a','a','{1}')::cx)::cx$v$], true); reset all;
-- cj
create table t27 (id int, v cj, n int);
insert into t27 select i + 100 * g, v, g from (values (0, (row('1')::cj)::cj), (1, (row('1.0')::cj)::cj)) x (i, v), generate_series(0, 1) g; insert into t27 values (900, null, 0);
create index on t27 (v, n); create index on t27 (n, v desc); analyze t27;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t27', array[$v$(row('1')::cj)::cj$v$, $v$(row('1.0')::cj)::cj$v$], true); reset all;
-- tsvector
create table t28 (id int, v tsvector, n int);
insert into t28 select i + 100 * g, v, g from (values (0, ('a:1 b:2')::tsvector), (1, ('b:2 a:1')::tsvector), (2, ('a b')::tsvector), (3, ('')::tsvector)) x (i, v), generate_series(0, 1) g; insert into t28 values (900, null, 0);
create index on t28 (v, n); create index on t28 (n, v desc); analyze t28;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t28', array[$v$('a:1 b:2')::tsvector$v$, $v$('b:2 a:1')::tsvector$v$, $v$('a b')::tsvector$v$, $v$('')::tsvector$v$], true); reset all;
-- hstore
create table t29 (id int, v hstore, n int);
insert into t29 select i + 100 * g, v, g from (values (0, ('a=>1,b=>2')::hstore), (1, ('b=>2,a=>1')::hstore), (2, ('a=>NULL')::hstore)) x (i, v), generate_series(0, 1) g; insert into t29 values (900, null, 0);
create index on t29 (v, n); create index on t29 (n, v desc); analyze t29;
set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off;
select * from probes('t29', array[$v$('a=>1,b=>2')::hstore$v$, $v$('b=>2,a=>1')::hstore$v$, $v$('a=>NULL')::hstore$v$], false); reset all;
-- a foreign key finds the rows of a parent through an index on them, whatever its keys look like
create table fk (k int, typ text, a text, b text, c text);
insert into fk values (1, 'char(4)', $$'de'$$, $$'at'$$, $$'hung'$$), (2, 'bpchar', $$'a'$$, $$'b '$$, $$'c'$$), (3, 'text collate "en-x-icu"', $$'a'$$, $$'B'$$, $$'c'$$),
  (4, 'char(3) collate nd', $$'a'$$, $$'B'$$, $$'c'$$), (5, 'text collate nd', $$'a'$$, $$'B'$$, $$'c'$$), (6, 'e', $$'c'$$, $$'a'$$, $$'b'$$),
  (7, 'interval', $$'1 mon'$$, $$'2 days'$$, $$'3 h'$$), (8, 'citext', $$'A'$$, $$'b'$$, $$'C'$$), (9, 'jsonb', $$'1'$$, $$'2'$$, $$'[]'$$);
create function children(f fk, i int, idx text) returns text language plpgsql as $$ declare r text; q text; pa text := format('pa_%s_%s', f.k, i); ch text := format('ch_%s_%s', f.k, i); begin
  execute format('create table %1$s (v %3$s primary key); create table %2$s (v %3$s references %1$s on delete cascade on update cascade, w %3$s references %1$s, id int)', pa, ch, f.typ);
  execute format('create index on %s %s; create index on %s %s', ch, idx, ch, replace(idx, '(v', '(w'));
  execute format('insert into %s values (%s), (%s), (%s)', pa, f.a, f.b, f.c);
  execute format('insert into %s values (%s, null, 1), (%s, null, 2), (null, %s, 3)', ch, f.a, f.b, f.c);
  execute format('delete from %s where v = %s', pa, f.a); execute format('update %s set v = %s where v = %s', pa, f.a, f.b);
  begin execute format('delete from %s where v = %s', pa, f.c); q := 'deleted'; exception when foreign_key_violation then q := 'kept'; end;
  execute format('select string_agg(concat_ws(''='', id, v, w), '' '' order by id) from %s', ch) into r; return r || ', the parent of 3 ' || q; end $$;
select typ, idx, children(f, i, idx) from fk f, (values (1, '(v)'), (2, '(v desc nulls last, id)'), (3, 'using hash (v)')) x (i, idx) order by k, i;

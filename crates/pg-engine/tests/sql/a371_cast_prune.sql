-- what the planner proves of constants and casts: rows aren't lost where two constants are equal but written differently, or a cast changes the value
set timezone = 'UTC'; create collation ci(provider=icu,locale='und-u-ks-level2',deterministic=false);
create table t(id int, c bpchar, d char(4), x text); insert into t values (1,'a','a','ab'),(2,'a ','a ','a'),(3,'b','b','A');
select count(*) from t where c = 'a'::bpchar and c = 'a '::bpchar; select count(*) from t where 'a  ' = c and c = 'a'; select count(*) from t where c = 'a' and c = 'b'; select count(*) from t where d = 'a' and d = 'a  '::bpchar;
explain (costs off) select * from t where c = 'a' and c = 'b';
select count(*) from t join t u on t.c = u.c where t.c = 'a' and u.c = 'a '; select c from t where x > '' group by c having c = 'a' and c = 'a  ';
update t set id = id + 10 where c = 'a' and c = 'a ' returning id; begin; delete from t where c = 'a ' and c = 'a'; rollback;
select id from t where x::varchar(1) = 'a' and x = 'ab'; select count(*) from t where x::varchar(1) = 'a'::bpchar and x::varchar(1) = 'a '::bpchar;
create table k(c bpchar check (c = 'a'), x text collate ci check (x = 'a'), n numeric check (n::numeric(5,1) = 1.4)); insert into k values ('a ', 'A', 1.42); set constraint_exclusion = on;
select count(*) from k where c = 'a '; select count(*) from k where c = 'b'; select count(*) from k where x = 'A'; select count(*) from k where n = 1.42; select count(*) from k where n::numeric(5,1) = 1.5; explain (costs off) select * from k where c = 'b'; reset constraint_exclusion;
-- by partitions
create table l(x text) partition by list (x); create table l1 partition of l for values in ('ab'); create table l2 partition of l default; insert into l values ('ab'), ('a'), ('a '), ('b');
select x::varchar(1), count(*) from l where x::varchar(1) = 'a' group by 1; select count(*) from l where x::char(1) = 'a'; select count(*) from l where x::bpchar = 'a'; select count(*) from l where x::varchar = 'ab'; explain (costs off) select * from l where x::varchar = 'ab'; explain (costs off) select * from l where x = 'ab'::varchar;
create table h(v varchar(9)) partition by hash (v); create table h0 partition of h for values with (modulus 2, remainder 0); create table h1 partition of h for values with (modulus 2, remainder 1); insert into h select 'v' || g from generate_series(1, 20) g; insert into h values ('a'), ('a ');
select count(*) from h where v = 'a'::bpchar; select count(*) from h where v = 'a'; select count(*) from h where v::varchar(1) = 'v'; select count(*) from h where v::text = 'v7'; explain (costs off) select * from h where v::text = 'v7';
create table r(ts timestamp) partition by range (ts); create table r1 partition of r for values from (minvalue) to ('2020-01-01 10:00:00.2'); create table r2 partition of r for values from ('2020-01-01 10:00:00.2') to (maxvalue); insert into r values ('2020-01-01 10:00:00.4'), ('2020-01-01 10:00:00');
select count(*) from r where ts::timestamp(0) = '2020-01-01 10:00:00'; select count(*) from r where ts::timestamp(3) < '2020-01-01 10:00:00.4'; explain (costs off) select * from r where ts::timestamp(6) = '2020-01-01 10:00:00.4';
create table f(f float8) partition by list (f); create table f1 partition of f for values in (1.1); create table f2 partition of f default; insert into f values (1.1), (2); select count(*) from f where f::float4 = 1.1::float4; select count(*) from f where f = 1.1; select count(*) from f where f = 2::float4;
create table i(i int) partition by list (i); create table i1 partition of i for values in (1); create table i2 partition of i default; insert into i values (1), (2); select count(*) from i where i = 1::int8; explain (costs off) select * from i where i = 1::int8; select count(*) from i where i::numeric(3,-1) = 0;
drop table t, k, l, h, r, f, i; drop collation ci;

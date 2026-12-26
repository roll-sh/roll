-- ALTER TYPE ... RENAME VALUE: rows, partition bounds, materialized views and statistics that hold the label.
create type en as enum ('a', 'b', 'c'); create type ct as (e en, es en[]); create type er as range (subtype = en); create domain de as en;
create table t(id int primary key, e en, es en[], c ct, cs ct[], r er, m er[], mr er_multirange, d de, ds de[], g text generated always as (case when e = 'a' then 'is a' else 'not' end) stored);
insert into t(id, e, es, c, cs, r, m, mr, d, ds) values (1, 'a', '{a,b}', '(a,"{a,c}")', array['(a,{a})'::ct], '[a,b)', array['[a,c]'::er], '{[a,b)}', 'a', '{a}'), (2, 'b', null, null, null, null, null, null, null, null);
create index t_e on t(e); create index t_c on t(c); alter table t add column later en default 'a';
create table p(e en, v int) partition by list (e); create table p1 partition of p for values in ('a', 'b'); create table p2 partition of p default; insert into p values ('a', 1), ('c', 2);
create table q(e en, v int) partition by range (e); create table q1 partition of q for values from ('a') to ('b'); create table q2 partition of q for values from ('b') to (maxvalue); insert into q values ('a', 1), ('c', 2);
create materialized view mv as select e, c from t; create unique index on mv(e);
create temp table tt(e en, c ct); insert into tt values ('a', '(a,{b})');
analyze t;
alter type en rename value 'a' to 'a1';
select * from t order by id; select * from p order by v; select * from q order by v; select * from mv order by e; select * from tt;
select id from t where e = 'a1'; select id from t where r @> 'a1'::en; select id from t where later = 'a1' order by 1; select id from t where e < 'b';
select pg_get_expr(relpartbound, oid) from pg_class where relname in ('p1', 'q1', 'q2') order by relname; select pg_get_constraintdef(oid) from pg_constraint where false;
insert into p values ('a1', 3); insert into q values ('a1', 3); insert into t(id, e) values (3, 'a1') returning *; select tableoid::regclass, * from p order by v; select tableoid::regclass, * from q order by v;
select * from p where e = 'a1' order by v; select * from q where e < 'b' order by v; select most_common_vals from pg_stats where tablename = 't' and attname in ('e', 'later') order by attname;
explain (costs off) select * from p where e = 'a1'; insert into p values ('a', 4);

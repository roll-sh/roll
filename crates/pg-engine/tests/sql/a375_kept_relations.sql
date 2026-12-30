-- A statement that is kept goes on to mean the tables it was first analyzed with, when another takes the name in a schema that comes before.
create schema a375kr1; create schema a375kr2; set search_path = a375kr1, a375kr2; create table a375kr2.k (i int); insert into k values (1), (2); create sequence a375kr2.q; create table a375kr2.t (i int);
create view a375kr2.n as select (select count(*) from a375kr2.k) as first;
prepare i1 as insert into k values (5); prepare s1 as select count(*) from k; prepare s2(int) as select count(*) from k where i >= $1; prepare u1 as update k set i = i + 10 where i = 5; prepare d1 as delete from k where i = 15; prepare q1 as select nextval('q');
prepare m1 as merge into k using (values (1)) v (a) on i = a when matched then update set i = 100; prepare g1 as select 'k'::regclass::oid = 'a375kr2.k'::regclass::oid as x; prepare g2(text) as select $1::regclass::oid = 'a375kr2.k'::regclass::oid as x; prepare j1 as select count(*) from k a join k b using (i);
create function f1() returns bigint language plpgsql as 'begin insert into k values (5); return (select count(*) from k); end'; create function f2() returns bigint language plpgsql as 'begin insert into k values (5); return (select count(*) from k); end';
create function f3() returns bigint language sql volatile as 'insert into k values (5); select count(*) from k'; create function f4() returns bigint language sql stable as 'select count(*) from k'; create function f5() returns int language plpgsql as 'declare n int := 0; r record; begin for r in select * from k loop n := n + 1; end loop; return n; end';
create function f6() returns void language plpgsql as 'begin execute ''insert into k values (5)''; end'; create function f7() returns int language plpgsql as 'declare r k%rowtype; c k.i%type; begin select * into r from k order by i limit 1; c := r.i; return c; end';
create procedure p1() language sql as 'insert into k values (5)'; create function tf() returns trigger language plpgsql as 'begin insert into k values (5); return new; end'; create trigger g before insert on t for each row execute function tf();
select f1(), f3(), f4(), f5(), f7(); call p1(); insert into t values (1); execute s1; execute q1; select * from n; delete from k where i = 5;
create table a375kr1.k (i int, x text); insert into a375kr1.k values (7), (8), (9); create sequence a375kr1.q start 100;
-- into the first one all of it goes; f2, which didn't run before, is for the new one, as is what is executed as text
execute i1; execute s1; execute u1; execute d1; execute m1; execute j1; execute q1; execute g1; execute g2('k'); select * from n; select count(*) from a375kr1.k;
execute s2(1); execute s2(1); execute s2(1); execute s2(1); execute s2(1); execute s2(1); execute s2(1);
select f1(), f3(), f4(), f5(), f7(); call p1(); insert into t values (2); select * from n; select count(*) from a375kr1.k;
select f2(), f6(); select * from n; select count(*) from a375kr1.k; select count(*) from k;
-- what has it analyzed again: the first one altered, another path, a schema, DISCARD PLANS
alter table a375kr2.k add y int; execute s1; select f4(); execute g1; deallocate all;
prepare s1 as select count(*) from a375kr2.k; prepare s3 as select count(*) from t; create table a375kr1.t (i int); execute s3; set search_path = a375kr2; execute s3; set search_path = a375kr1, a375kr2; execute s3; execute s1;
drop table a375kr1.t; prepare s4 as select count(*) from t; create table a375kr1.t (i int); execute s4; create schema a375kr3; execute s4;
drop table a375kr1.t; prepare s5 as select count(*) from t; create table a375kr1.t (i int); execute s5; discard plans; execute s5;
drop table a375kr1.t; prepare s6 as select count(*) from t; execute s6; alter table t rename to z; create table a375kr2.t (i int); execute s6; drop table a375kr2.t; alter table z rename to t; execute s6;
create view a375kr1.t as select 1 as i union all select 2 union all select 3; execute s6; drop view a375kr1.t;
-- a temporary table comes first of all; the first one of a session makes its schema
create temp table t (i int); prepare s7 as select count(*) from k; execute s7; create temp table k (i int); execute s7; execute s6; discard plans; execute s7; drop table pg_temp.k, pg_temp.t;
-- in a transaction that is undone
prepare s8 as select count(*) from t; begin; create table a375kr1.t (i int); execute s8; rollback; execute s8; begin; alter table t add w int; execute s8; rollback; execute s8;
deallocate all; reset search_path; set client_min_messages = warning; drop schema a375kr1, a375kr2, a375kr3 cascade; reset client_min_messages;

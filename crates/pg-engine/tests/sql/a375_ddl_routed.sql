-- A partition is in use from the first row that an INSERT into its parent sends it: a function that the statement calls can't change it.
create function a375rt_f(n int, at int, q text) returns int language plpgsql as $$ begin if n = at then execute q; end if; return n; end $$;
create table a375rt (k int, z int) partition by range (k);
create table a375rt1 partition of a375rt for values from (0) to (100);
create table a375rt2 partition of a375rt for values from (100) to (200) partition by list (z);
create table a375rt2a partition of a375rt2 default;
insert into a375rt select a375rt_f(g, 4, 'create index on a375rt1 (k)'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'create unique index on a375rt1 (k)'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'alter table a375rt1 add unique (k)'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'alter table a375rt1 add primary key (k)'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'truncate a375rt1'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'drop table a375rt1'), g from generate_series(1, 7) g;
create index a375rt1_i on a375rt1 (z);
insert into a375rt select a375rt_f(g, 4, 'drop index a375rt1_i'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'reindex table a375rt1'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'cluster a375rt1 using a375rt1_i'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'alter table a375rt1 add check (k < 6)'), g from generate_series(1, 7) g;
insert into a375rt select a375rt_f(g, 4, 'alter table a375rt1 alter z set not null'), g from generate_series(1, 7) g;
insert into a375rt select 100 + a375rt_f(g, 4, 'truncate a375rt2a'), g from generate_series(1, 7) g;
insert into a375rt select 100 + a375rt_f(g, 4, 'truncate a375rt2'), g from generate_series(1, 7) g;
insert into a375rt select 100 + a375rt_f(g, 4, 'alter table a375rt2 add check (k < 105)'), g from generate_series(1, 7) g;
select count(*) from a375rt;
-- not before a row went there, and not after the statement
insert into a375rt select case when a375rt_f(g, 4, 'create unique index a375rt1_k on a375rt1 (k)') < 5 then 100 + g else g end, g from generate_series(1, 7) g;
insert into a375rt values (6, 0);
do $$ begin for i in 11..13 loop insert into a375rt values (i, i); execute 'alter table a375rt1 alter z set default ' || i; truncate a375rt2; end loop; end $$;
select tableoid::regclass, count(*) from a375rt group by 1 order by 1;
insert into a375rt1 select a375rt_f(g, 23, 'drop index a375rt1_i'), g from generate_series(21, 25) g;
update a375rt1 set z = a375rt_f(k, 6, 'reindex index a375rt1_i') + 100;
select a375rt_f(k, 6, 'reindex index a375rt1_i') from a375rt1 where k < 9 order by k;
-- a row that UPDATE moves, COPY's own trigger
create function a375rt_t() returns trigger language plpgsql as $$ begin if new.z = 12 then truncate a375rt2a; end if; return new; end $$;
create trigger t before insert or update on a375rt1 for each row execute function a375rt_t();
update a375rt set k = 100 + a375rt_f(k, 12, 'truncate a375rt2a') where k > 10;
insert into a375rt values (101, 1), (14, 12);
insert into a375rt values (14, 12), (101, 1);
select tableoid::regclass, * from a375rt order by 2, 3;
-- a unique or an exclusion constraint on the parent while a partition is only read
select a375rt_f(k, 6, 'alter table a375rt add constraint u unique (k, z)') from a375rt1 where k < 9 order by k;
select conrelid::regclass, conname from pg_constraint where contype = 'u' and conrelid::regclass::text like 'a375rt%' order by 1;
drop table a375rt;
-- an AFTER trigger, when all rows are written, may attach their table and give its parent a unique constraint; not drop an index
create function a375rt_a() returns trigger language plpgsql as $$ begin if to_regclass('a375rt_once') is null then create temp table a375rt_once (); execute tg_argv[0]; end if; return null; end $$;
create table a375rt (k int, z int) partition by range (k);
create index on a375rt (k);
create table a375rt1 (k int, z int);
create index a375rt1_z on a375rt1 (z);
create trigger t after insert on a375rt1 for each statement execute function a375rt_a('drop index a375rt1_z');
insert into a375rt1 select g, g from generate_series(1, 5) g;
drop trigger t on a375rt1;
begin;
create trigger t before insert on a375rt1 for each statement execute function a375rt_a('drop index a375rt1_z');
insert into a375rt1 select g, g from generate_series(1, 5) g;
rollback;
create trigger t after insert on a375rt1 for each row execute function a375rt_a('alter table a375rt attach partition a375rt1 for values from (0) to (4)');
insert into a375rt1 select g, g from generate_series(1, 5) g;
drop trigger t on a375rt1;
create trigger t after insert on a375rt1 for each row execute function a375rt_a('alter table a375rt attach partition a375rt1 for values from (0) to (100)');
with a as (insert into a375rt1 select g, g from generate_series(1, 5) g returning k), b as (insert into a375rt1 select g, g from generate_series(11, 15) g returning k) select count(*) from a, b;
drop trigger t on a375rt1;
drop table a375rt_once;
create trigger t after update on a375rt1 for each statement execute function a375rt_a('alter table a375rt add unique (k)');
update a375rt1 set k = k + 20;
insert into a375rt values (21, 1);
set enable_seqscan = off;
select count(*) from a375rt where k > 0;
reset enable_seqscan;
select conrelid::regclass, conname from pg_constraint where contype = 'u' and conrelid::regclass::text like 'a375rt%' order by 1;
drop table a375rt, a375rt_once;
drop function a375rt_t, a375rt_a;
-- a loop over a query that changes the table: it has run to its end, and the body may do what it likes; over one that reads it, not
create table a375rl (a int, b text); create table a375rl2 (a int);
create function a375rl_go(q text, body text, dyn bool default false) returns text language plpgsql as $$ declare n int := 0; begin truncate a375rl; insert into a375rl select g, 'x' from generate_series(1, 3) g;
  execute format('do $d$ declare r record; begin for r in %s loop if r.a = 2 then %s; end if; end loop; end $d$', case when dyn then format('execute %L', q) else q end, body); select count(*) into n from a375rl; return 'rows ' || n; exception when object_in_use then return sqlerrm; end $$;
select q, d, a375rl_go(q, 'truncate a375rl', d) as truncated, a375rl_go(q, 'alter table a375rl add c int; alter table a375rl drop c', d) as altered, a375rl_go(q, 'create index a375rl_i on a375rl (a); drop index a375rl_i', d) as indexed
  from unnest(array['insert into a375rl select g, ''n'' from generate_series(1, 3) g returning a', 'update a375rl set b = ''u'' returning a', 'delete from a375rl returning a', 'merge into a375rl t using generate_series(1, 3) g on g = t.a when matched then update set b = ''m'' returning t.a',
    'with w as (delete from a375rl returning a) select a from w', 'with w as (insert into a375rl2 values (1) returning a) select t.a from a375rl t, w', 'select a from a375rl', 'select a from a375rl for update', 'with w as (select a from a375rl) select a from w']) with ordinality q(q, n), unnest(array[false, true]) d order by n, d;
do $$ declare c cursor for select a from a375rl2; k int; begin insert into a375rl2 values (1), (2); open c; fetch c into k; truncate a375rl2; end $$;
-- the caller's statement is still writing it
create function a375rl_in(v int) returns int language plpgsql as $$ declare r record; begin for r in delete from a375rl where a = 100 returning a loop null; end loop; for r in with w as (insert into a375rl2 values (1) returning a) select a from w loop if v = 2 then truncate a375rl; end if; end loop; return v; end $$;
insert into a375rl select a375rl_in(g), 'x' from generate_series(1, 3) g;
drop table a375rl, a375rl2; drop function a375rl_go, a375rl_in, a375rt_f;

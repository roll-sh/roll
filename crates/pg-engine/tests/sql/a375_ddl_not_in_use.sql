-- What a statement has locked but not open, or not any more, is in nobody's way (a375_ddl_in_use has what is).
set client_min_messages = warning;
create table a375nu_t (a int, b text);
insert into a375nu_t values (1, 'x1'), (2, 'x2'), (3, 'x3');
create table a375nu_o (a int primary key);
insert into a375nu_o values (1), (2), (3);
create table a375nu_l (m text);
create function a375nu_f(q text) returns int language plpgsql as $$ begin execute q; return 1; end $$;
create procedure a375nu_commit() language plpgsql as $$ begin commit; end $$;
-- A loop's rows are kept as its transaction ends, and its tables closed.
create procedure a375nu_batch() language plpgsql as $$ declare r record; begin
  for r in select distinct a from a375nu_t order by a loop
    insert into a375nu_l select b from a375nu_t where a = r.a;
    delete from a375nu_t where a = r.a;
    commit;
    execute format('alter table a375nu_t add column c%s int', r.a);
    commit;
  end loop;
  truncate a375nu_t;
end $$;
call a375nu_batch();
select * from a375nu_t;
select * from a375nu_l;
alter table a375nu_t drop column c1, drop column c2, drop column c3;
insert into a375nu_t values (1, 'x1'), (2, 'x2'), (3, 'x3');
do $$ declare r record; s record; begin
  for r in execute 'select * from a375nu_t order by a' loop
    for s in select a from a375nu_o where a = r.a loop commit; alter table a375nu_t alter column b set default 'd'; alter table a375nu_o add column if not exists z int; end loop;
    alter table a375nu_t alter column b drop default;
  end loop;
  for r in select * from a375nu_t loop rollback; truncate a375nu_l; end loop;
  for r in select * from a375nu_t loop call a375nu_commit(); alter table a375nu_t add column if not exists e int; end loop;
end $$;
-- (Until then they are open, and what is read after it is.)
do $$ declare r record; begin for r in select * from a375nu_t loop commit; perform a375nu_f('truncate a375nu_t') from a375nu_t; end loop; end $$;
do $$ declare r record; s record; begin for r in select * from a375nu_t loop commit; for s in select * from a375nu_o loop truncate a375nu_o; end loop; end loop; end $$;
-- A deferred trigger as a loop commits.
create function a375nu_trg() returns trigger language plpgsql as $$ begin execute tg_argv[0]; return new; end $$;
create constraint trigger a375nu_g after insert on a375nu_l deferrable initially deferred for each row execute function a375nu_trg('truncate a375nu_o');
do $$ declare r record; begin for r in select * from a375nu_o order by a limit 1 loop insert into a375nu_l values ('q'); commit; end loop; end $$;
select count(*) from a375nu_o;
drop trigger a375nu_g on a375nu_l;
insert into a375nu_o values (1), (2), (3);
-- An event trigger at the end of a command: its query is over.
create function a375nu_end() returns event_trigger language plpgsql as $$ begin alter table a375nu_t add column if not exists z int; truncate a375nu_l; end $$;
create event trigger a375nu_ev on ddl_command_end when tag in ('CREATE TABLE AS', 'SELECT INTO', 'CREATE MATERIALIZED VIEW') execute function a375nu_end();
create table a375nu_n1 as select a from a375nu_t;
select a into a375nu_n2 from a375nu_t;
create materialized view a375nu_n3 as select a from a375nu_t;
do $$ begin create table a375nu_n4 as select t.a, l.m from a375nu_t t left join a375nu_l l on true; end $$;
create table a375nu_n5 as select a375nu_f('create table a375nu_n6 as select 1 as x') from a375nu_t limit 1;
-- (Not that of a statement it is run by.)
select a375nu_f('create table a375nu_n7 as select 1 as x') from a375nu_t limit 1;
drop event trigger a375nu_ev;
drop materialized view a375nu_n3;
-- The queries that rules make of one run one after another.
create rule a375nu_r as on insert to a375nu_o do also insert into a375nu_l select a375nu_f('alter table a375nu_o add column if not exists y int')::text;
insert into a375nu_o (a) values (5);
create or replace rule a375nu_r as on insert to a375nu_o do also (insert into a375nu_l select b from a375nu_t; select a375nu_f('truncate a375nu_t'));
insert into a375nu_o (a) values (6);
select count(*) from a375nu_t;
create or replace rule a375nu_r as on insert to a375nu_o do also insert into a375nu_l select a375nu_f('truncate a375nu_l')::text;
insert into a375nu_o (a) values (7);
drop rule a375nu_r on a375nu_o;
insert into a375nu_t values (1, 'x1'), (2, 'x2'), (3, 'x3');
-- The query that makes the text of an EXECUTE.
create table a375nu_q (q text);
insert into a375nu_q values ('do ''begin alter table a375nu_q add column if not exists n int; end''');
do $$ declare r record; begin
  execute (select q from a375nu_q);
  execute 'do ''begin truncate a375nu_q; end''';
  insert into a375nu_q values ('show work_mem');
  for r in execute (select q from a375nu_q) loop truncate a375nu_q; end loop;
end $$;
select * from a375nu_q;
-- What the plan doesn't read.
create table a375nu_p (k int, z text) partition by range (k);
create table a375nu_p1 partition of a375nu_p for values from (0) to (10);
create table a375nu_p2 partition of a375nu_p for values from (10) to (20);
insert into a375nu_p values (1, 'p1'), (11, 'p2');
select a375nu_f('truncate a375nu_o') from a375nu_t t left join a375nu_o o on o.a = t.a limit 1;
select a375nu_f('truncate a375nu_l') from a375nu_t where not exists (select from a375nu_l where false) limit 1;
select a375nu_f('truncate a375nu_l') from a375nu_t t left join (select * from a375nu_l where false) l on true limit 1;
select a375nu_f('create table a375nu_p3 partition of a375nu_p for values from (20) to (30)') from a375nu_p where k = 1;
select a375nu_f('alter table a375nu_p detach partition a375nu_p2') from a375nu_p where k = 1;
-- (What it does.)
select a375nu_f('truncate a375nu_l') from a375nu_t where a not in (select 5 from a375nu_l) limit 1;
insert into a375nu_l values ('r');
select a375nu_f('truncate a375nu_l') from a375nu_t where (select count(*) from a375nu_l) > 0 limit 1;
select a375nu_f('truncate a375nu_p1') from a375nu_p where k = 1;
with w as (select * from a375nu_l) select a375nu_f('truncate a375nu_l') from w a, w b;
update a375nu_t set b = a375nu_f('truncate a375nu_t')::text where a = 1;
-- A function's rows that were all made before.
create function a375nu_srf() returns setof int language sql volatile as $$ select a from a375nu_t $$;
select a375nu_f('alter table a375nu_t add column if not exists w int') from a375nu_srf() limit 1;
-- CLUSTER is refused too: it wrote the rows of the UPDATE that called it twice.
create index a375nu_x on a375nu_t (a);
update a375nu_t set a = a + 100 * a375nu_f('cluster a375nu_t using a375nu_x');
select count(*), count(distinct a) from a375nu_t;
cluster a375nu_t using a375nu_x;
drop table if exists a375nu_t, a375nu_o, a375nu_l, a375nu_q, a375nu_p, a375nu_p2, a375nu_n1, a375nu_n2, a375nu_n4, a375nu_n5, a375nu_n6, a375nu_n7;
drop function a375nu_f, a375nu_trg, a375nu_end, a375nu_srf;
drop procedure a375nu_commit, a375nu_batch;

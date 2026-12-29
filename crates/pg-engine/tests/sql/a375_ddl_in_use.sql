-- DDL of a function on a table that the query calling it reads or changes is refused (CheckTableNotInUse): the query went on
-- with the table as it was.
set client_min_messages = warning;
create table a375iu_t (a int, b text);
insert into a375iu_t values (1, 'x1'), (2, 'x2'), (3, 'x3');
create table a375iu_o (a int);
insert into a375iu_o values (1), (2);
create view a375iu_v as select a from a375iu_t;
create function a375iu_f(q text, v int default 2) returns int language plpgsql as $$ begin if v = 2 then execute q; end if; return v + 10; end $$;
create function a375iu_deep(q text) returns int language sql as 'select a375iu_f(q)';
create function a375iu_loop(q text) returns int language plpgsql as $$ declare r record; begin for r in select * from a375iu_t loop perform a from a375iu_o; execute q; end loop; return 1; end $$;
create function a375iu_dyn(q text) returns int language plpgsql as $$ declare r record; begin for r in execute 'select * from a375iu_t' loop execute q; end loop; return 1; end $$;
create function a375iu_open(q text) returns int language plpgsql as $$ declare c cursor for select * from a375iu_t; r record; begin open c; fetch c into r; execute q; return 1; end $$;
create function a375iu_forc(q text) returns int language plpgsql as $$ declare c cursor for select * from a375iu_t; begin for r in c loop execute q; end loop; return 1; end $$;
create function a375iu_ret(q text) returns setof int language plpgsql as $$ begin return query select a375iu_f(q) from a375iu_t; end $$;
create function a375iu_trg() returns trigger language plpgsql as $$ begin execute tg_argv[0]; return new; end $$;
-- What changes the rows.
update a375iu_t set a = a375iu_f('alter table a375iu_t alter column a type text', a);
update a375iu_t set a = a375iu_f('alter table a375iu_t alter column b type int using length(b)', a);
insert into a375iu_t select a375iu_f('alter table a375iu_t drop column a', a), 'n' from a375iu_o;
insert into a375iu_t values (a375iu_f('truncate a375iu_t'), 'n');
insert into a375iu_t values (a375iu_f('create unique index a375iu_x on a375iu_t (a)'), 'n');
delete from a375iu_t where a375iu_f('drop table a375iu_t cascade', a) = 12;
merge into a375iu_t t using a375iu_o o on t.a = o.a when matched then update set a = a375iu_f('alter table a375iu_o add column z int');
insert into a375iu_o select a from a375iu_t returning a375iu_f('alter table a375iu_o add column z int');
-- What reads them.
select a375iu_f('truncate a375iu_t', a) from a375iu_t;
select a375iu_deep('drop table a375iu_t cascade') from a375iu_v;
select (select a375iu_f('alter table a375iu_o add column z int') from a375iu_o limit 1) from a375iu_t;
select * from a375iu_ret('alter table a375iu_t rename column b to c');
select * from a375iu_ret('alter table a375iu_t add column z int');
with x as materialized (select * from a375iu_t) select a375iu_f('truncate a375iu_t') from x;
create table a375iu_new as select a375iu_f('truncate a375iu_t', a) from a375iu_t;
-- A parent isn't open itself, but its members that are read are.
create table a375iu_p (k int, z text) partition by range (k);
create table a375iu_p1 partition of a375iu_p for values from (0) to (10);
create table a375iu_p2 partition of a375iu_p for values from (10) to (20);
insert into a375iu_p values (1, 'p1'), (11, 'p2');
select a375iu_f('alter table a375iu_p add column n int') from a375iu_p where k = 11;
select a375iu_f('alter table a375iu_p alter column z type varchar') from a375iu_p;
select a375iu_f('alter table a375iu_p2 add check (k > 0)') from a375iu_p where k = 1;
select a375iu_f('alter table a375iu_p add check (k > 0)') from a375iu_p2;
insert into a375iu_p1 select a375iu_f('create unique index a375iu_px on a375iu_p (k)', g) - 10, 'n' from generate_series(1, 5) g;
update a375iu_p1 set z = a375iu_f('drop table a375iu_p cascade')::text;
do $$ declare r record; begin for r in select * from a375iu_p loop drop table a375iu_p; end loop; end $$;
-- (Triggers go down to the members without that, and a partition that has the index only gives it.)
select a375iu_f('alter table a375iu_p disable trigger all') from a375iu_p;
create index a375iu_i1 on a375iu_p1 (k);
create index a375iu_i2 on a375iu_p2 (k);
select a375iu_f('create index a375iu_px on a375iu_p (k)') from a375iu_p1;
create schema a375iu_s;
create table a375iu_s.x (a int);
insert into a375iu_s.x values (1);
select a375iu_f('drop schema a375iu_s cascade') from a375iu_s.x;
drop schema a375iu_s cascade;
drop table a375iu_p;
-- A loop's portal, a cursor.
select a375iu_loop('truncate a375iu_t');
select a375iu_dyn('truncate a375iu_t');
select a375iu_open('truncate a375iu_t');
select a375iu_forc('truncate a375iu_t');
-- Triggers: their table, and what the statement reads.
create trigger a375iu_g after insert on a375iu_o for each row execute function a375iu_trg('truncate a375iu_t');
insert into a375iu_o select a from a375iu_t;
insert into a375iu_o values (9);
select count(*) from a375iu_t;
drop trigger a375iu_g on a375iu_o;
insert into a375iu_t values (1, 'x1'), (2, 'x2'), (3, 'x3');
create constraint trigger a375iu_g after insert on a375iu_o deferrable initially deferred for each row execute function a375iu_trg('truncate a375iu_t');
begin;
insert into a375iu_o select a from a375iu_t limit 1;
select count(*) from a375iu_t;
commit;
select count(*) from a375iu_t;
drop trigger a375iu_g on a375iu_o;
truncate a375iu_o;
-- What isn't in the way: a statement that is over, one that doesn't name the table, a cursor that is closed.
insert into a375iu_o values (1), (2);
insert into a375iu_t values (1, 'x1'), (2, 'x2');
do $$ declare r record; c cursor for select * from a375iu_t; begin
  insert into a375iu_t values (3, 'x3');
  alter table a375iu_t add column d int default 5;
  for r in select * from a375iu_t loop null; end loop;
  alter table a375iu_t drop column d;
  open c; fetch c into r; close c;
  perform count(*) from a375iu_t;
  perform a375iu_f('truncate a375iu_t');
  insert into a375iu_t values (4, 'x4');
  for r in select a from a375iu_o loop execute format('alter table a375iu_t add column e%s int', r.a); end loop;
  if (select count(*) from a375iu_t) = 1 then perform a375iu_f('alter table a375iu_t drop column e1, drop column e2'); end if;
end $$;
select a375iu_f('truncate a375iu_t', a) from a375iu_o;
select * from a375iu_t;
create procedure a375iu_p() language plpgsql as $$ begin
  insert into a375iu_t values (5, 'x5'); commit;
  call a375iu_q(); insert into a375iu_t values (6, 'x6');
end $$;
create procedure a375iu_q() language plpgsql as $$ begin alter table a375iu_t add column d int default 5; end $$;
call a375iu_p();
select * from a375iu_t order by a;
create function a375iu_s() returns bigint language sql as $$ insert into a375iu_t values (7, 'x7'); select a375iu_f('alter table a375iu_t drop column d'); select count(*) from a375iu_t; $$;
select a375iu_s();
select a375iu_f('drop table if exists a375iu_tmp; create table a375iu_tmp as select * from a375iu_t', 2) from generate_series(1, 2);
begin;
declare c cursor for select a from a375iu_t order by a;
fetch c;
select a375iu_f('truncate a375iu_t');
rollback;
begin;
declare c cursor for select a from a375iu_t order by a;
fetch c;
close c;
select a375iu_f('truncate a375iu_t');
rollback;
-- A statement that is over, and then what isn't a query: CALL, DO, a deferred trigger as the transaction ends.
create procedure a375iu_tr() language plpgsql as $$ begin truncate a375iu_t; end $$;
create procedure a375iu_p2() language plpgsql as $$ begin insert into a375iu_t values (1, 'y'); call a375iu_tr(); insert into a375iu_t values (2, 'y'); do 'begin truncate a375iu_t; end'; end $$;
call a375iu_p2();
create procedure a375iu_p3() language sql as $$ insert into a375iu_t values (1, 'y'); call a375iu_tr(); insert into a375iu_t values (2, 'y'); do 'begin truncate a375iu_t; end'; $$;
call a375iu_p3();
begin;
insert into a375iu_t values (1, 'y');
call a375iu_tr();
insert into a375iu_t values (2, 'y');
do $$ begin truncate a375iu_t; end $$;
commit;
create constraint trigger a375iu_g after insert on a375iu_o deferrable initially deferred for each row execute function a375iu_trg('truncate a375iu_t');
insert into a375iu_t values (1, 'y'), (2, 'y');
insert into a375iu_o select a from a375iu_t;
select count(*) from a375iu_t;
drop trigger a375iu_g on a375iu_o;
do $$ begin
  begin update a375iu_t set a = a375iu_f('truncate a375iu_t'); exception when object_in_use then raise warning '%', sqlerrm; end;
  truncate a375iu_t;
end $$;
select count(*) from a375iu_t;
drop table a375iu_t, a375iu_o, a375iu_tmp cascade;
drop function a375iu_f, a375iu_deep, a375iu_loop, a375iu_dyn, a375iu_open, a375iu_forc, a375iu_ret, a375iu_trg, a375iu_s;
drop procedure a375iu_p, a375iu_q, a375iu_tr, a375iu_p2, a375iu_p3;

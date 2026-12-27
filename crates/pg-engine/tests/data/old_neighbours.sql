-- tests/data/old_neighbours.tar.gz: made by a build from before names format 2 (36d402362d): definitions beside an index and a view nobody can tell the meaning of (a field of theirs was renamed), and bodies that write a table with rules.
create type pt as (x int, y text); create table d (id int primary key, k pt, w int); create table s (id int, w int); create table g (id int, w int); create table mr (id int primary key, w int); create table lg (i int, t text);
insert into s values (1, 2); insert into d values (1, '(1,a)', 5), (2, '(2,b)', 6); insert into mr values (1, 1);
create index bad on d (((k).y)); create view badv as select id, (k).y as yy from d;
create view v3 as select id, upper(yy) as u from badv; create view v4 as select id, (select count(*) from badv) as n from s; create view v5 as select * from v3;
create procedure p1() begin atomic merge into d m using s on s.id = m.id when matched then update set w = s.w; end;
create procedure p2() begin atomic insert into d (id, w) values (1, 7) on conflict (id) do update set w = excluded.w; end;
create procedure p3() begin atomic update d set w = w + 1 where id = 1; end;
create procedure p4() begin atomic delete from d using s where s.id = d.id and s.w = 99; end;
create procedure p5() begin atomic insert into d (id, w) select id + 10, w from s; end;
create function f2() returns bigint begin atomic select count(*) from badv where lower(yy) = yy; end;
create rule r1 as on insert to g where new.w = 5 do also insert into d (id, w) values (new.id + 100, abs(new.w)); create rule r2 as on delete to g do also delete from d where id = old.id + 100;
create policy po on s using (exists (select from badv where badv.id = s.id));
create procedure m1() begin atomic merge into mr m using s on s.id = m.id when matched then update set w = abs(s.w - 9); insert into lg values (1, upper('m')); end;
create procedure m2() begin atomic insert into mr values (1, abs(-3)) on conflict (id) do update set w = greatest(mr.w, excluded.w); insert into lg values (2, lower('I')); end;
create rule rr as on update to mr do also insert into lg values (new.id, 'rule');
create function upper(varchar) returns text language sql immutable as $$ select 'late' $$; create function abs(bigint) returns bigint language sql immutable as 'select 0::bigint';
alter type pt rename attribute y to z;

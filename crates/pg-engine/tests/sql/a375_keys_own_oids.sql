-- A foreign key's triggers have oids that nothing made later gets, whatever became of the key: two shared one, and the key went with somebody's trigger.
set client_min_messages = warning;
create function a375ko_tf() returns trigger language plpgsql as $$ begin return new; end $$;
create table a375ko_o (a int);
create table a375ko_r (a varchar primary key);
create table a375ko_rp (a varchar primary key) partition by list (a);
create table a375ko_rp1 partition of a375ko_rp for values in ('1');
insert into a375ko_r values ('1'), ('2');
insert into a375ko_rp values ('1');
create procedure a375ko_after(what text) language plpgsql as $$ declare n int; k text; begin
  for i in 1..7 loop execute format('create trigger tg%s before insert on a375ko_o for each row execute function a375ko_tf()', i); end loop;
  select count(*) - count(distinct oid) into n from pg_trigger;
  drop trigger tg1 on a375ko_o;
  for i in 2..7 loop execute format('drop trigger tg%s on a375ko_o', i); end loop;
  select string_agg(conrelid::regclass || '.' || conname, ' ' order by conrelid::regclass::text, conname) into k from pg_constraint where contype = 'f' and conrelid::regclass::text like 'a375ko%';
  raise warning '%: % shared, keys %', what, n, k;
end $$;
-- not enforced as a column gets another type
create table a375ko_s (a int, d varchar(10));
alter table a375ko_s add constraint k foreign key (d) references a375ko_r not enforced;
alter table a375ko_s alter d type varchar(20);
alter table a375ko_s alter constraint k enforced;
call a375ko_after('type');
insert into a375ko_s values (1, '9');
alter table a375ko_s alter constraint k not enforced;
alter table a375ko_s alter d type varchar(30);
begin; alter table a375ko_s alter constraint k enforced; call a375ko_after('type again'); commit;
insert into a375ko_s values (1, '9');
-- a partitioned one, and one to a partitioned table
create table a375ko_p (a int, d varchar(10)) partition by range (a);
create table a375ko_p1 partition of a375ko_p for values from (0) to (10);
alter table a375ko_p add constraint k foreign key (d) references a375ko_rp not enforced;
alter table a375ko_p alter d type varchar(20);
create table a375ko_rp2 partition of a375ko_rp for values in ('2');
create table a375ko_p2 partition of a375ko_p for values from (10) to (20);
alter table a375ko_p alter constraint k enforced;
call a375ko_after('partitioned');
insert into a375ko_p values (1, '9');
insert into a375ko_p values (11, '9');
alter table a375ko_p alter constraint k not enforced;
alter table a375ko_p alter d type varchar(30);
alter table a375ko_p detach partition a375ko_p1;
alter table a375ko_p1 alter constraint k enforced;
call a375ko_after('detached');
insert into a375ko_p1 values (1, '9');
-- a partition's own key
create table a375ko_q (a int, d varchar(10)) partition by range (a);
create table a375ko_q1 partition of a375ko_q for values from (0) to (10);
alter table a375ko_q1 add constraint own foreign key (d) references a375ko_rp;
alter table a375ko_q detach partition a375ko_q1;
call a375ko_after('own key');
insert into a375ko_q1 values (1, '1');
insert into a375ko_q1 values (1, '9');
alter table a375ko_q1 drop constraint own;
insert into a375ko_q1 values (1, '9');
drop table a375ko_s, a375ko_p, a375ko_p1, a375ko_q, a375ko_q1, a375ko_r, a375ko_rp, a375ko_o;
drop procedure a375ko_after;
drop function a375ko_tf;

-- ALTER TABLE with a type change after an added column: what drops something comes first, then the type changes, then the rest, whatever order they are written in.
create schema a57p; set search_path = a57p, public; create type st as enum ('1', 'new');
create table t(id int, amount text default '0' not null, status text default 'new', total int generated always as (id * 2) stored, same int generated always as (id) stored, w int, k int generated always as identity, b text constraint cb check (b <> 'x'));
insert into t(id, status, w, b) values (1, '1', 1, '7');
alter table t add column note text, alter amount drop default, alter amount type numeric using amount::numeric, alter amount set default 0;
alter table t add column a1 int, alter status drop default, alter status type st using status::st, alter status set default 'new';
alter table t add column a2 int, drop column total, alter same drop expression, alter id type bigint;
alter table t add column a3 int, drop constraint cb, alter b type int using b::int, add constraint cb check (b > 0);
alter table t add column a4 int, alter k drop identity, alter k type bigint, alter amount drop not null, alter amount drop default, alter amount type text;
alter table t add column a5 int default 4, add column a6 numeric generated always as (w + 1) stored, alter w type numeric;
alter table t add column a7 int, alter a7 type bigint;
alter table t add column a7 int, drop column if exists a7, alter id type int;
insert into t(id, amount, k) values (2, null, 2) returning *;
insert into t(id, b, k) values (3, 0, 3);
select attname, atttypid::regtype, attnotnull, attgenerated, attidentity, pg_get_expr(adbin, adrelid) from pg_attribute left join pg_attrdef on adrelid = attrelid and adnum = attnum where attrelid = 't'::regclass and attnum > 0 and not attisdropped order by attnum;
create table p(a int, b text default '1') partition by list (a); create table p1 partition of p for values in (1); insert into p values (1);
alter table p add column d int, alter b drop default, alter b type int using b::int; select * from p1;
drop schema a57p cascade;

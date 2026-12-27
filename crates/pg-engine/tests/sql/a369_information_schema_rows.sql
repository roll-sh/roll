-- What information_schema shows of others' relations: a row only to who has a right the view's definition asks for.
create role a369i_ow; create role a369i_st; create role a369i_se; create role a369i_tr; create role a369i_co; create role a369i_me in role a369i_ow; create role a369i_rad in role pg_read_all_data; create role a369i_ni noinherit in role a369i_ow;
create schema a369i_s authorization a369i_ow; set role a369i_ow;
create domain a369i_s.d as int not null constraint dc check (value > 0);
create table a369i_s.p (id int constraint p_pk primary key, u text constraint p_u unique, chk int constraint p_chk check (chk > 0), dm a369i_s.d default 5, ar int[]);
create table a369i_s.c (a int constraint c_fk references a369i_s.p, b int not null);
create view a369i_s.v as select id, dm from a369i_s.p;
create table a369i_s.o (x int constraint o_pk primary key);
grant select on a369i_s.p, a369i_s.v to a369i_se; grant trigger on a369i_s.p to a369i_tr; grant select (id, u), update (chk) on a369i_s.p to a369i_co; grant references (a) on a369i_s.c to a369i_co; grant delete on a369i_s.c to public;
reset role;
create view a369i_all as
  select 'tables' as v, table_name || ' ' || table_type || ' ' || is_insertable_into as r from information_schema.tables where table_schema = 'a369i_s'
  union all select 'columns', table_name || '.' || column_name || ' ' || is_nullable || ' ' || coalesce(domain_name, '-') || ' ' || coalesce(column_default, '-') from information_schema.columns where table_schema = 'a369i_s'
  union all select 'table_constraints', table_name || ' ' || constraint_type from information_schema.table_constraints where table_schema = 'a369i_s'
  union all select 'key_column_usage', constraint_name || ' ' || table_name || '.' || column_name from information_schema.key_column_usage where table_schema = 'a369i_s'
  union all select 'constraint_column_usage', constraint_name || ' ' || table_name || '.' || column_name from information_schema.constraint_column_usage where table_schema = 'a369i_s'
  union all select 'check_constraints', check_clause from information_schema.check_constraints where constraint_schema = 'a369i_s'
  union all select 'data_type_privileges', object_name || ' ' || object_type || ' ' || dtd_identifier from information_schema.data_type_privileges where object_schema = 'a369i_s'
  union all select 'element_types', object_name || ' ' || collection_type_identifier from information_schema.element_types where object_schema = 'a369i_s'
  union all select 'views', table_name || ' ' || coalesce(view_definition, 'hidden') from information_schema.views where table_schema = 'a369i_s'
  union all select 'referential_constraints', constraint_name || ' ' || unique_constraint_name from information_schema.referential_constraints where constraint_schema = 'a369i_s';
grant select on a369i_all to public;
set role a369i_st; select v, count(*) from a369i_all group by v order by v collate "C"; select * from a369i_all order by v collate "C", r collate "C"; select count(*) from information_schema.tables where table_schema like 'a369i%'; select count(*) from information_schema.columns where table_name = 'p' and table_schema = 'a369i_s'; reset role;
set role a369i_se; select * from a369i_all order by v collate "C", r collate "C"; select table_name, column_name from information_schema.columns where table_name = 'v' and table_schema = 'a369i_s' order by 2; reset role;
set role a369i_tr; select * from a369i_all order by v collate "C", r collate "C"; reset role;
set role a369i_co; select * from a369i_all order by v collate "C", r collate "C"; select column_name from information_schema.columns where table_name = 'p' and table_schema = 'a369i_s' order by 1; reset role;
set role a369i_rad; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
set role a369i_ni; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
set role a369i_me; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
set role a369i_ow; select * from a369i_all order by v collate "C", r collate "C"; reset role;
select v, count(*) from a369i_all group by v order by v collate "C";
-- Rights that come and go between two reads.
set role a369i_st; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
grant a369i_ow to a369i_st; set role a369i_st; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
revoke a369i_ow from a369i_st; set role a369i_st; select v, count(*) from a369i_all group by v order by v collate "C"; reset role;
grant update (x) on a369i_s.o to a369i_st; set role a369i_st; select * from a369i_all order by v collate "C", r collate "C"; reset role;
alter table a369i_s.o owner to a369i_st; set role a369i_st; select * from a369i_all order by v collate "C", r collate "C"; reset role;
drop view a369i_all; drop schema a369i_s cascade; drop role a369i_ow, a369i_st, a369i_se, a369i_tr, a369i_co, a369i_me, a369i_rad, a369i_ni;

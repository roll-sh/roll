-- ALTER COLUMN TYPE under an exclusion constraint: its operator is the one of that name for the new type, which the index's class must have
create extension citext; create extension btree_gist; create extension pg_trgm; create schema o;
create table a(id int, x citext, y citext); insert into a values (1, 'a', 'a'), (2, 'A ', 'b');
alter table a add constraint ax exclude using btree (x with =);
alter table a add constraint ay exclude using btree (id with =, y citext_ops with =);
alter table a alter x type text;
alter table a alter y type varchar(9), alter id type bigint;
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'a'::regclass order by 1;
insert into a values (3, 'A', 'c'); insert into a values (4, 'a', 'd'); insert into a values (1, 'z', 'a');
alter table a alter x type citext;
delete from a where id = 3; alter table a alter x type citext;
insert into a values (5, 'A', 'e');
alter table a drop constraint ay; alter table a alter x type text; alter table a add unique (x); alter table a alter x type citext;
create table b(x text, v varchar, c char(5), i int);
alter table b add constraint bp exclude using btree (x text_pattern_ops with =);
alter table b alter x type citext;
alter table b alter x type varchar; alter table b drop constraint bp;
alter table b add constraint bg exclude using gist (x with =); alter table b alter x type citext; alter table b drop constraint bg;
alter table b add constraint bt exclude using gist (x gist_trgm_ops with =); alter table b alter x type citext; alter table b drop constraint bt;
alter table b add constraint bv exclude using btree (v varchar_ops with =); alter table b alter v type citext; alter table b drop constraint bv;
alter table b add constraint bc exclude using btree (c bpchar_pattern_ops with =); alter table b alter c type text; alter table b alter c type char(9);
alter table b add constraint bi exclude using gist (i with <>); alter table b alter i type bigint; alter table b alter i type numeric; alter table b alter i type text;
-- a made operator, written with its schema where the search_path doesn't find it
create function o.lt(int,int) returns bool language sql immutable as 'select abs($1)<abs($2)'; create function o.eq(int,int) returns bool language sql immutable as 'select abs($1)=abs($2)'; create function o.cmp(int,int) returns int language sql immutable as 'select btint4cmp(abs($1),abs($2))';
create operator o.= (leftarg=int,rightarg=int,function=o.eq,commutator=operator(o.=)); create operator class o.ab for type int using btree as operator 3 o.=, function 1 o.cmp(int,int);
create table c(i int, exclude using btree (i o.ab with operator(o.=)));
alter table c alter i type bigint; alter table c alter i type int; set search_path = o, pg_catalog, public; alter table c alter i type bigint; alter table c alter i type int; reset search_path;
insert into c values (5); insert into c values (-5);
-- of a partitioned table, and a key WITHOUT OVERLAPS
create table p(id int, x citext, exclude using btree (id with =, x with =)) partition by list (id); create table p1 partition of p for values in (1); insert into p values (1, 'a'), (1, 'b');
alter table p alter x type text; insert into p values (1, 'A'); insert into p values (1, 'a');
create table w(x text, r int4range, primary key (x, r without overlaps)); insert into w values ('a', '[1,5)'); alter table w alter x type varchar; alter table w alter r type int8range using int8range(lower(r), upper(r)); insert into w values ('a', '[4,6)');
drop table a, b, c, p, w; drop schema o cascade; drop extension citext; drop extension btree_gist; drop extension pg_trgm;

-- ALTER COLUMN TYPE under an index or an exclusion constraint over an expression: its class and operator follow the expression's new type, as a column's do
create extension btree_gist; create extension citext; create schema o;
create function o.lt(int,int) returns bool language sql immutable as 'select abs($1)<abs($2)'; create function o.eq(int,int) returns bool language sql immutable as 'select abs($1)=abs($2)'; create function o.cmp(int,int) returns int language sql immutable as 'select btint4cmp(abs($1),abs($2))';
create operator o.= (leftarg=int,rightarg=int,function=o.eq,commutator=operator(o.=)); create operator class o.ab for type int using btree as operator 3 o.=, function 1 o.cmp(int,int);
create table a(i int, t text, n int);
create index a_g on a using gist ((i + 0)); create index a_b on a ((i + 0) int4_ops, n); create index a_h on a using hash ((i * 2)); create index a_f on a ((length(t))); create index a_t on a ((t || 'x') text_pattern_ops);
alter table a add constraint a_x exclude using gist ((i + 0) with =, n with <>); alter table a add constraint a_y exclude using btree ((n - i) with =);
insert into a values (1, 'a', 1), (2, 'b', 2);
alter table a alter i type bigint;
select c.relname, a.attnum, o.opcname from pg_index x join pg_class c on c.oid = indexrelid join pg_attribute a on a.attrelid = c.oid join pg_opclass o on o.oid = indclass[a.attnum - 1] where indrelid = 'a'::regclass order by 1, 2;
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'a'::regclass and contype = 'x' order by 1;
insert into a values (1, 'c', 3); insert into a values (3000000000, 'c', 3); insert into a values (3000000001, 'c', 4); insert into a values (3000000000, 'd', 3);
alter table a alter t type varchar; alter table a alter i type numeric;
select c.relname, a.attnum, o.opcname from pg_index x join pg_class c on c.oid = indexrelid join pg_attribute a on a.attrelid = c.oid join pg_opclass o on o.oid = indclass[a.attnum - 1] where indrelid = 'a'::regclass order by 1, 2;
-- a class of one's own takes no other type, and the operator goes with it
create table b(i int, exclude using btree ((i + 0) o.ab with operator(o.=)));
insert into b values (5); insert into b values (-5); alter table b alter i type bigint; alter table b alter i type smallint;
create table c(i int); create unique index c_u on c ((i + 0) o.ab); alter table c alter i type bigint; insert into c values (5); insert into c values (-5);
create table d(x text, exclude using btree ((x || '') with =)); insert into d values ('a'), ('b'); alter table d alter x type citext; insert into d values ('A'); select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'd'::regclass;
-- a partition's primary key WITHOUT OVERLAPS made anew keeps its name
create table p(k int, r int4range, primary key (k, r without overlaps)) partition by list (k); create table p1 partition of p for values in (1); create table p2 partition of p default partition by hash (k); create table p20 partition of p2 for values with (modulus 1, remainder 0);
alter table p add unique (k, r without overlaps); insert into p values (1, '[1,5)'), (2, '[1,5)');
alter table p alter r type int8range using int8range(lower(r), upper(r)); select conrelid::regclass, conname, contype from pg_constraint where contype in ('p', 'u') and conrelid::regclass::text ~ '^p' order by 1, 2; insert into p values (1, '[4,6)');
drop table a, b, c, d, p; drop schema o cascade; drop extension citext; drop extension btree_gist;

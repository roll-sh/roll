-- One schema of the search path has the type a name means: the first with any type of it, a shell, an array type or a table's row type too.
create schema a375tn1; create schema a375tn2;
-- a shell type has no array type, and hides none
create type a375tn1.x; create type a375tn2._x as enum ('v');
set search_path = a375tn1, a375tn2;
create table made (c _x);
insert into made values ('v') returning c, pg_typeof(c);
select 'v'::_x, to_regtype('_x'), to_regtype('x'), to_regtype('x[]');
create table made2 (c x[]); select 'x[]'::regtype; select null::x[];
select 'x'::regtype;
alter type x rename to xx;
alter type x set schema a375tn2;
drop type x[];
drop type _x cascade;
select count(*) from pg_attribute where attrelid = 'made'::regclass and attnum > 0 and not attisdropped;
drop table made; drop type x;
-- an array type hides what is called as it further on
create type a375tn1.y as enum ('q'); create table a375tn2._y (z int, w text);
create table made (c _y);
insert into made values ('{q}') returning c, pg_typeof(c);
create function f(_y) returns text language sql as 'select $1::text';
select f('{q}'), pg_get_function_identity_arguments('f'::regproc);
create domain dy as _y; select '{q}'::dy, null::_y is null;
drop type _y;
alter type _y rename to yy;
select '_y'::regclass, (null::a375tn2._y) is null;
drop function f; drop domain dy; drop table made, a375tn2._y; drop type y;
-- an array type that moved aside for another type is found by the name it got
create type a375tn1.w as enum ('w1'); create type a375tn1._w as enum ('w2'); create type a375tn2.__w as enum ('further');
select '{w1}'::__w, 'w2'::_w, '{w2}'::_w[];
select typname, typelem::regtype from pg_type where typnamespace = 'a375tn1'::regnamespace and typelem <> 0 order by 1;
drop type _w; drop type a375tn2.__w; select '{w1}'::w[], to_regtype('_w'); create type a375tn2._w as enum ('two'); select 'two'::_w;
drop type a375tn2._w; drop type w;
-- an array type has none of its own
create type a375tn1.y as enum ('q'); create table made (c _y[]); select null::_y[]; select '_y[]'::regtype; select '{1}'::_int4, null::_int4[]; select '_int4[]'::regtype; select '{q}'::y[][], '{{q}}'::y[]; create domain dn as int; select null::_dn[]; select '{1}'::_dn, pg_typeof('{1}'::_dn);
drop type y; drop domain dn;
-- a type is shown without its schema where the name alone means it
create type a375tn2._tag as enum ('u'); create type a375tn1.tag as enum ('q'); create type a375tn2.box as enum ('b'); create type a375tn2.seq as enum ('s'); create sequence a375tn1.seq; create table a375tn1.rowt (i int); create type a375tn2.rowt as enum ('r'); create domain a375tn2.dd as int; create view a375tn1.dd as select 1 as z;
create table made (a a375tn2._tag, b a375tn2.box, c tag[], d a375tn2.seq, e a375tn2.rowt, f a375tn2._tag[], g a375tn2.dd, h rowt);
select attname, format_type(atttypid, atttypmod), to_regtype(format_type(atttypid, atttypmod)) = atttypid as same from pg_attribute where attrelid = 'made'::regclass and attnum > 0 order by attnum;
create view mv as select 'u'::a375tn2._tag as a, 'b'::a375tn2.box as b, '{q}'::tag[] as c, 1::a375tn2.dd as g; select pg_get_viewdef('mv'::regclass);
create function g(x a375tn2._tag default 'u'::a375tn2._tag, y a375tn2._tag default 'u', z a375tn2.box default 'b', w a375tn2.dd default 1) returns text language sql as 'select concat(x, y, z, w)'; select g(), 'g'::regproc::regprocedure;
select pg_get_function_arguments('g'::regproc);
drop view mv; drop table made; drop function g; drop view a375tn1.dd; drop domain a375tn2.dd; drop table rowt; drop sequence seq; drop type a375tn2._tag, tag, a375tn2.box, a375tn2.seq, a375tn2.rowt;
-- a composite type is a relation by its name: one called as a built-in type or an array type
create type a375tn2.money as (amount numeric, currency text); create type a375tn2.k as enum ('k'); create type a375tn1._k as (b int);
comment on column money.amount is 'units';
comment on column _k.b is 'of _k';
select 'money'::regclass, '_k'::regclass, col_description('a375tn2.money'::regclass, 1), col_description('_k'::regclass, 1);
alter type money add attribute note text;
create table a375tn2.t1 (a int); create type a375tn1.t1 as (a int);
comment on column t1.a is 'the type''s'; select col_description('a375tn1.t1'::regclass, 1), col_description('a375tn2.t1'::regclass, 1), 't1'::regclass = 'a375tn1.t1'::regclass;
drop type t1; comment on column t1.a is 'the table''s'; select col_description('t1'::regclass, 1);
drop table t1; drop type a375tn2.money, a375tn2.k, _k;
-- pg_catalog where the path has it
create type a375tn2.point as enum ('mine'); create type a375tn2.int4range as (z int);
select 'mine'::point;
set search_path = a375tn1, a375tn2, pg_catalog;
select 'mine'::point, null::int4range is null, '{mine}'::point[], 'mine'::a375tn2.point, '(1,2)'::pg_catalog.point, 1::int4;
create table made (p point, r int4range); select attname, atttypid::regtype from pg_attribute where attrelid = 'made'::regclass and attnum > 0 order by attnum;
set search_path = a375tn1, a375tn2;
select attname, atttypid::regtype from pg_attribute where attrelid = 'made'::regclass and attnum > 0 order by attnum;
drop table made; drop type a375tn2.point, a375tn2.int4range;
create type a375tn2."float" as enum ('f'); create type a375tn2."numeric" as enum ('n'); create type a375tn2.circle as enum ('c');
select 'float'::regtype, '"float"'::regtype, 'numeric'::regtype, '"numeric"'::regtype, 'circle'::regtype, 'circle[]'::regtype, 'pg_catalog.circle'::regtype, 'numeric(3,1)'::regtype;
set search_path = a375tn1, a375tn2, pg_catalog;
select 'float'::regtype, '"float"'::regtype, 'numeric'::regtype, '"numeric"'::regtype, 'circle'::regtype, 'circle[]'::regtype, 'pg_catalog.circle'::regtype, 'numeric(3,1)'::regtype, 1.5::numeric, 'n'::"numeric", 'c'::circle;
create table made (a pg_catalog.circle, b circle, c pg_catalog.circle[], d numeric, e "numeric", f pg_catalog.box); select attname, format_type(atttypid, atttypmod), to_regtype(format_type(atttypid, atttypmod)) = atttypid as same from pg_attribute where attrelid = 'made'::regclass and attnum > 0 order by attnum;
create view mv as select null::pg_catalog.circle as a, null::circle as b; select pg_get_viewdef('mv'::regclass); drop view mv; drop table made;
set search_path = a375tn1, a375tn2; drop type a375tn2."numeric", a375tn2.circle;
 select 'f'::"float", '1.5'::float, 'f'::a375tn2."float", to_regtype('"float"')::oid = 'a375tn2."float"'::regtype::oid as mine; drop type "float";
-- definitions keep their type when a name comes before it
create type a375tn2.status as enum ('open', 'done');
create function g1(x status default 'open') returns text language sql as 'select x::text';
create function g2(x _status default '{open}') returns text language sql as 'select x::text';
create table a375tn2.jobs (id int, tags _status default '{}'::_status, check (tags is distinct from '{done}'::_status));
create view a375tn2.jv as select '{open}'::_status as s, null::status as t;
create table a375tn1.status (id int);
select g1(), g2(), g1('done');
insert into jobs (id) values (1) returning *; insert into jobs values (2, '{open}');
insert into jobs values (3, '{done}');
select *, pg_typeof(s), pg_typeof(t) from jv;
select null::status is null, pg_typeof(null::status), pg_typeof(null::_status);
drop type status; alter type status rename to st; alter type a375tn1.status set schema public;
drop table a375tn1.status;
-- names cut at 63 bytes
create type a375tn2._aaaaaaaaaabbbbbbbbbbccccccccccddddddddddeeeeeeeeeeffffffffffgg as enum ('long');
create table a375tn1.aaaaaaaaaabbbbbbbbbbccccccccccddddddddddeeeeeeeeeeffffffffffggh (i int);
create table a375tn2.lg (c a375tn2._aaaaaaaaaabbbbbbbbbbccccccccccddddddddddeeeeeeeeeeffffffffffgg);
drop type _aaaaaaaaaabbbbbbbbbbccccccccccddddddddddeeeeeeeeeeffffffffffgg cascade;
select count(*) from pg_attribute where attrelid = 'a375tn2.lg'::regclass and attnum > 0 and not attisdropped;
reset search_path;
set client_min_messages = warning;
drop schema a375tn1, a375tn2 cascade;

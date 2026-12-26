-- The operators a construct implies (IN, BETWEEN, IS DISTINCT FROM, NULLIF, CASE x WHEN, LIKE, USING) in a stored definition
-- are those of the operands' own type, under any search path.
create extension citext;
create schema i56;
create table i56.t(id int primary key, c citext, d citext, check (c in ('ann', 'bob', 'cid')), check (c is distinct from 'zed'));
create view i56.v as select id, c in ('ANN', 'x') i, c between 'a' and 'B' b, c is distinct from 'ANN' ds, nullif(c, 'ANN') nu,
  case c when 'ANN' then 1 else 2 end cs, c like 'A%' li, c = any (array['ANN'::citext]) an, (c, id) = ('ANN'::citext, 1) r, c in (select d from i56.t) sub from i56.t;
create view i56.j as select a.id, b.id bid from i56.t a join (select id, d as c from i56.t) b using (c);
insert into i56.t values (1, 'Ann', 'BOB'), (2, 'Bob', 'ann');
create schema h56;
create function h56.no(citext, citext) returns bool language sql immutable as 'select false';
create function h56.no(text, text) returns bool language sql immutable as 'select false';
create operator h56.= (function = h56.no, leftarg = citext, rightarg = citext);
create operator h56.= (function = h56.no, leftarg = text, rightarg = text);
create operator h56.~~ (function = h56.no, leftarg = citext, rightarg = citext);
create operator h56.>= (function = h56.no, leftarg = citext, rightarg = citext);
set search_path = '';
select * from i56.v order by id;
select * from i56.j order by id;
insert into i56.t values (3, 'CID', 'x');
insert into i56.t values (4, 'dora', 'x');
set search_path = h56, pg_catalog, public;
select * from i56.v order by id;
select * from i56.j order by id;
insert into i56.t values (5, 'Cid', 'y');
insert into i56.t values (6, 'dora', 'x');
reset search_path;
-- Printed, an implied operator of another schema is named (generate_operator_name).
select pg_get_viewdef('i56.v');
set search_path = '';
select pg_get_viewdef('i56.v');
select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'i56.t'::regclass and contype = 'c' order by 1;
set search_path = h56, public;
select pg_get_viewdef('i56.v');
reset search_path;
-- OPERATOR(schema.op) ANY and with a sub-select use that schema's operator.
select 1 operator(pg_catalog.=) any (array[1, 2]), 'a'::citext operator(public.=) any (array['A'::citext]), 'a'::citext operator(h56.=) any (array['A'::citext]);
select 'a'::citext operator(public.=) any (select 'A'::citext), 'a'::citext operator(h56.=) any (select 'A'::citext);
select 1 operator(h56.=) any (array[1, 2]);
drop schema h56, i56 cascade;
drop extension citext;

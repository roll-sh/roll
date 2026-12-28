-- A function called by stored definitions gets another body: what that returns becomes the declared type by the casts there are then, none of which the definitions knew.
create schema a57u; set search_path = a57u, public;
create type pr as (a bigint, b text); create domain pos as bigint check (value > 0);
create function f(int) returns bigint language sql immutable as 'select $1'; create function s(int) returns text language sql immutable as 'select $1::text'; create function r(int) returns numeric language sql immutable as 'select abs($1)';
create function p(int) returns pr language sql immutable as 'select $1, $1::text'; create function o(int, out a bigint, out b text) language sql immutable as 'select $1, $1::text'; create function d(int) returns pos language sql immutable as 'select $1::bigint'; create function l(int) returns bigint[] language sql immutable as 'select array[$1]::bigint[]';
create function st(int) returns setof bigint language sql immutable as 'select $1::bigint'; create function tt(int) returns table(a bigint, b text) language sql immutable as 'select $1::bigint, $1::text'; create function ba(int) returns bigint language sql immutable begin atomic select $1::bigint; end; create function opf(int, int) returns bigint language sql immutable as 'select $1::bigint + $2'; create operator |+| (leftarg = int, rightarg = int, function = opf);
create table c(z int, g bigint generated always as (f(z)) stored, h numeric default r(3), check (f(z) > 0), check (s(z) <> 'q'), check ((p(z)).a > 0 and d(z) > 0 and (l(z))[1] > 0 and ba(z) > 0 and z |+| 1 > 0));
create index i on c (f(z), s(z)) where r(z) > 0; create view v as select f(z), s(z), r(z), (p(z)).b as pb, (select b from o(z)) as ob, d(z), l(z), ba(z), z |+| 2 as op, (select sum(x) from st(z) x) as st, (select b from tt(z)) as tt from c;
create function b(i int) returns text begin atomic select f(i) || s(i) || r(i) || (p(i)).b || ba(i); end;
insert into c(z) values (1); select * from v;
create or replace function f(int) returns bigint language sql immutable as 'select $1::smallint'; create or replace function s(int) returns text language sql immutable as 'select ($1 || ''v'')::varchar'; create or replace function r(int) returns numeric language sql immutable as 'select $1::real';
create or replace function p(int) returns pr language sql immutable as 'select $1::smallint, $1::text::name'; create or replace function o(int, out a bigint, out b text) language sql immutable as 'select $1::smallint, $1::text::varchar'; create or replace function d(int) returns pos language sql immutable as 'select $1::smallint'; create or replace function l(int) returns bigint[] language sql immutable as 'select array[$1::smallint]';
create or replace function st(int) returns setof bigint language sql immutable as 'select $1::smallint'; create or replace function tt(int) returns table(a bigint, b text) language sql immutable as 'select $1::smallint, $1::text::varchar'; create or replace function ba(int) returns bigint language sql immutable begin atomic select $1::smallint; end; create or replace function opf(int, int) returns bigint language sql immutable as 'select ($1 + $2)::numeric';
insert into c(z) values (2) returning *;
insert into c(z) values (-1);
select * from v order by 1; select b(3); analyze c; reindex table c;
create or replace function f(int) returns bigint language plpgsql immutable as 'begin return $1 + 1; end'; insert into c(z) values (4) returning *; select * from v order by 1;
drop schema a57u cascade;

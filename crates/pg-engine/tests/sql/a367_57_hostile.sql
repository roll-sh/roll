-- What another role can do beside a definition doesn't change it: 18.6 stores what its names meant.
set client_min_messages = notice;
create role a367_mo; create role a367_mm; create schema a367h; grant all on schema a367h to a367_mo, a367_mm; set search_path = a367h;
-- The condition of an INSTEAD rule, inverted for the statement kept beside it.
set role a367_mo; create table t(tag varchar(9), body text); insert into t values ('KEEP', 'final'); create rule k as on update to t where lower(old.tag) = 'keep' do instead nothing;
set role a367_mm; create function lower(varchar) returns text language plpgsql as 'begin raise notice $$mm runs as %$$, current_user; return 1; end';
reset role; update t set body = 'overwritten'; table t; drop table t; drop function lower(varchar);
-- A column renamed to a name that a definition has of another relation's.
set role a367_mm; create table tags(tag text, note name); insert into tags values ('x', 'a367_mm'); grant select on tags to a367_mo;
set role a367_mo; create table docs(tag text, owner name, body text); insert into docs values ('x', 'a367_mo', 'secret'); alter table docs enable row level security; grant select on docs to a367_mm;
create policy p on docs using (exists (select from tags t where t.tag = docs.tag and owner = current_user));
create view w as select owner as who, (select note from tags where tags.tag = docs.tag order by owner limit 1) n from docs order by body;
create function bo(body text) returns bigint language sql begin atomic select count(*) from tags where tag = body; end;
set role a367_mm; select body from docs; alter table tags rename note to owner; select body from docs;
reset role; select pg_get_expr(polqual, polrelid) from pg_policy where polrelid = 'docs'::regclass; select * from w; select pg_get_viewdef('w'::regclass, true);
alter table tags rename owner to body; select * from w; select bo('x'); select pg_get_functiondef('bo'::regproc);
alter table docs rename body to who; select * from w; select pg_get_viewdef('w'::regclass, true); drop view w; drop table docs, tags cascade;
-- Read back when a column changes its type: the casts of a row comparison, a call with defaults or names.
set role a367_mo; create table t(v varchar(9), i int check ((v, i) < ('z', 1))); select pg_get_constraintdef(oid) from pg_constraint where conrelid = 't'::regclass;
set role a367_mm; create function lt(varchar, varchar) returns bool language plpgsql immutable as 'begin raise notice $$mm runs as %$$, current_user; return true; end'; create operator < (leftarg = varchar, rightarg = varchar, function = lt); create operator = (leftarg = varchar, rightarg = varchar, function = lt);
set role a367_mo; alter table t alter i type bigint; reset role; insert into t values ('zz', 5); drop table t; drop function lt cascade;
create schema a367app authorization a367_mo; set role a367_mo; create function a367app.ok(anyelement, a int default 1, b int default 2) returns bool language sql immutable as 'select $1::text <> $$bad$$';
create table t(v varchar(9) check (a367app.ok(v)) check (a367app.ok(v, b => 3)));
set role a367_mm; create function a367h.ok(varchar, a int default 1, b int default 2) returns bool language plpgsql immutable as 'begin raise notice $$mm runs as %$$, current_user; return true; end';
set role a367_mo; set search_path = a367h, a367app; select pg_get_constraintdef(oid) from pg_constraint where conrelid = 't'::regclass order by 1; alter table t alter v type varchar(20); reset role; insert into t values ('bad'); drop table t;
-- A partition's constraint, when its key's function has a better overload since.
set search_path = a367h; set role a367_mo; create function a367app.f(text) returns text language plpgsql immutable as 'begin return pg_catalog.lower($1); end';
create table p(v varchar(20)) partition by list (a367app.f(v)); create table pa partition of p for values in ('a'); grant create, usage on schema a367app to a367_mm;
set role a367_mm; create function a367app.f(varchar) returns int language sql immutable as 'select 1';
set role a367_mo; select pg_get_partition_constraintdef('pa'::regclass); alter table p detach partition pa concurrently; select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'pa'::regclass; insert into pa values ('zz');
reset role;
-- What a name in a value means is found when it is computed.
create sequence sq; create table n(i int, n bigint default nextval('sq'::text), c regclass default 'n'::text::regclass); insert into n(i) values (1) returning *;
create view v as select 'pg_class'::text::regclass; table v; create view v2 as select x::regclass from (values ('n'), ('sq')) t(x); table v2;
-- A column can have any name.
create table a(U&"\0001" int, x text); create table b(U&"\0001" int, y text); insert into a values (1, 'a1'), (2, 'a2'); insert into b values (1, 'b1'), (3, 'b3');
select x, y from a join b using (U&"\0001") order by 1, 2; create view u as select x, y from a join b using (U&"\0001"); select * from u; create view un as select x, y from a natural join b; select * from un;
select a.x from a join b using (U&"\0001", U&"\0001");
-- An ordered aggregate of a renamed schema.
create schema a367s1; create function a367s1.f(text, text) returns text language sql immutable as 'select $1 || $2'; create aggregate a367s1.ag(text) (sfunc = a367s1.f, stype = text, initcond = ''); create table a367s1.t(id int, k text); insert into a367s1.t values (1, 'a'), (2, 'b');
create view v1 as select a367s1.ag(k order by id) from a367s1.t; alter schema a367s1 rename to a367s2; select * from v1; alter schema a367s2 rename to a367s1; create view vh as select id from a367s1.t group by id having a367s1.ag(k) > '' order by 1;
create view vs as select (select a367s1.ag(k order by id) from a367s1.t x where x.id = p.i) from n p; alter schema a367s1 rename to a367s2; alter aggregate a367s2.ag(text) rename to ag2; alter table a367s2.t rename to tt; select * from vs; select * from vh;
set client_min_messages = warning; drop schema a367h, a367app, a367s2 cascade; drop role a367_mo, a367_mm;

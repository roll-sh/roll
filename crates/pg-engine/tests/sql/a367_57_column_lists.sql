create schema a57l; set search_path = a57l;
-- A column that is dropped leaves the lists of column names a definition has for its FROM items, a table's and a function's; the others keep theirs.
create table a(u int, w text, x int); insert into a values (1, 'a', 2); create table b(u int); insert into b values (1); create table lg(r text); create table h(arr a[]); insert into h values (array[row(1, 'a', 2)::a]);
create function fa() returns setof a language sql as 'select * from a57l.a'; create function fb() returns setof a language plpgsql as 'begin return query select * from a57l.a; end';
create view v1 as select k.x from a k(u, w, x); create view v2 as select k.p, k.r from a k(p, q, r) where r > 0; create view v3 as select k.x from b join a k(u, w, x) using (u); create view v4 as select k.u from a k(u, w); create view v5 as select j.u, j.x from (a join b using (u)) j(u, w, x); create materialized view m1 as select k.x from a k(u, w, x);
create view f1 as select k.x from fa() k(u, w, x); create view f2 as select k.x, k.o from fb() with ordinality k(u, w, x, o); create view f3 as select k.x, k.g from rows from (fb(), generate_series(1, 2)) k(u, w, x, g); create view f4 as select k.x from h, unnest(h.arr) k(u, w, x);
create function g1() returns int begin atomic select k.x from a k(u, w, x); end; create rule r1 as on insert to b do also insert into lg select k.x::text from a k(u, w, x); create policy p1 on b using (exists (select from a k(u, w, x) where k.x = 2));
alter table a drop column w; alter table a add column z int default 9; alter table a rename column u to uu;
select * from v1; select * from v2; select * from v3; select * from v4; select * from v5; refresh materialized view m1; select * from f1; select * from f2; select * from f3; select * from f4; select g1(); insert into b values (2); select * from lg;
-- Each makes itself again from its own text.
do $$ declare v record; d text; begin for v in select c.oid, c.relname from pg_class c where relnamespace = 'a57l'::regnamespace and relkind = 'v' order by relname loop d := pg_get_viewdef(v.oid); execute 'drop view ' || v.relname; execute 'create view ' || v.relname || ' as ' || d; end loop; end $$;
select * from v1; select * from v2; select * from v3; select * from v4; select * from v5; select * from f1; select * from f2; select * from f3; select * from f4;
-- A column that goes from a parent goes from its children, and one that goes with its type; both columns of a cascade.
create type gone as enum ('g'); create table o(u int, g1 gone, w text, g2 gone, x int); create table oc() inherits (o); insert into oc values (1, 'g', 'a', 'g', 2); create view c1 as select k.t from oc k(p, q, r, s, t); create view c2 as select k.p, k.t from o k(p, q, r, s, t); create view c3 as select j.t from (oc join b using (u)) j(p, q, r, s, t); create function c4() returns int begin atomic select k.t from oc k(p, q, r, s, t); end; create view c5 as select k.t from unnest(array[1], (select array_agg(oc::o) from oc)) k(n, p, q, r, s, t);
drop type gone cascade; alter table o drop column w; select * from c1; select * from c2; select * from c3; select c4(); select * from c5; select pg_get_viewdef('c2'::regclass);
-- A list that names only the first columns, one of them as another is called: the other shows as x_1, wherever it is read.
create table s(u int, w text, x int); insert into s values (1, 'a', 2);
create function n1() returns setof text begin atomic select row(k.*)::text from s k(x); end; create function n2() returns setof text begin atomic select row(k.*)::text from (select * from s) k(x); end; create function n3() returns setof text begin atomic select row(k.*)::text from (s cross join (select 5 as v) z) k(w); end;
create function n4() returns table(p int, q text, r int) begin atomic select k.* from s k(x); end; create view n5 as select (select row(k.*)::text from s k(x)) as r;
select proname, pg_get_functiondef(oid) from pg_proc where pronamespace = 'a57l'::regnamespace and proname = 'n4'; select n1(), n2(), n3(), n4(), r from n5;
do $$ declare f record; d text; begin for f in select oid, proname from pg_proc where pronamespace = 'a57l'::regnamespace and proname ~ '^n[0-9]' order by proname loop d := pg_get_functiondef(f.oid); execute 'drop function ' || f.proname; execute d; end loop; d := pg_get_viewdef('n5'::regclass); drop view n5; execute 'create view n5 as ' || d; end $$;
select n1(), n2(), n3(), n4(), r from n5;
set client_min_messages = warning; drop schema a57l cascade;

-- A parameter of a SQL-standard function is what it is declared as, whatever column of the caller's stands at its number: one of a domain, an array of one, a varchar.
create schema a57q; set search_path = a57q, public;
create domain pos as int check (value > 0); create domain email as text check (value like '%@%'); create domain days as int[]; create table t(p pos, mail email, id int, ds days, ps pos[]); insert into t values (5, 'a@b', 1, '{1,2}', '{3,4}'), (7, 'c@d', 2, '{5}', '{6}');
create function f1(a int) returns int immutable language sql return a + 1; create function f2(a int, m text) returns text immutable begin atomic select m || a::text || coalesce(m, 'x'); end;
create function f3(a pos, b int) returns boolean immutable language sql return a = b and exists (select 1 where a < b + 1); create function f4(a int[], b int) returns int immutable begin atomic select x from unnest(a) x where x >= b order by x limit 1; end;
create function f5(a int, b text) returns setof int stable begin atomic select t.p from t where t.p >= a and t.mail <> b order by 1; end; create function f6(a int) returns int immutable language sql return f1(a) * (select max(z) from (values (a), (a + 1)) v(z));
select f1(p), f1(id), f2(p, mail), f2(id, 'x'), f3(p, p), f3(id, id), f4(ds, p), f4(ps, id), f6(p) from t order by id; select id, f5(id, mail) from t order by 1, 2;
select f1(p) from t where f1(p) > 6 group by f1(p) order by f1(p); select sum(f1(p)) filter (where f3(p, id + 4)), array_agg(f1(p) order by f1(p) desc) from t;
create view v as select f1(p) x, f2(p, mail) y from t; select * from v order by 1; create table c(p pos, q pos generated always as (f1(p)) stored, check (f1(p) < 100)); insert into c values (1) returning f1(p), f1(q); update c set p = f1(p) returning old.p, new.p, f1(new.p); insert into c values (99);
create index on t (f1(p)); create policy pl on t using (f1(p) > 6); create role a57q_r; grant usage on schema a57q to a57q_r; grant select on t to a57q_r; alter table t enable row level security; set role a57q_r; select p from t; reset role;
create rule r as on insert to c where f1(new.p) = 11 do also select f1(new.p); insert into c values (10); alter table t rename p to pp; alter domain pos rename to posi; select * from v order by 1; select f1(pp) from t order by 1;
-- A policy reads a virtual column of its table as its expression.
create table g(id int, ok boolean generated always as (id <= 2) virtual); insert into g values (1), (2), (3); create policy own on g using (ok); alter table g enable row level security; grant select, insert on g to a57q_r;
set role a57q_r; select id from g; explain (costs off) select id from g; insert into g values (4); reset role; alter table g alter ok set expression as (id >= 3); set role a57q_r; select id from g; reset role;
set client_min_messages = warning; drop schema a57q cascade; drop role a57q_r;

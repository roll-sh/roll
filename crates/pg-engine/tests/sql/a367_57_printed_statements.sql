-- Statements with OLD and NEW in RETURNING, system columns, a MERGE in WITH, jsonb targets, WITH TIES over a set operation: shown as they are, and made again from that.
create schema a57p; set search_path = a57p, public;
create table t(a int primary key, b text, j jsonb, arr int[]); create table u(a int, b text); insert into t values (1, 'one', '{}', '{1,2}'), (2, 'two', '{}', '{}'); insert into u values (1, 'eins'), (3, 'drei');
create function c01() returns setof int begin atomic insert into t(a, b) values (11, 'y') returning new.a; end;
create function c02() returns table(o text, n text, c text) begin atomic insert into t(a, b) values (1, 'uno') on conflict (a) do update set b = excluded.b where t.ctid is not null returning with (old as o, new as n) o.b, n.b, (select max(u.b) from u where u.a = n.a); end;
create function c03() returns setof t begin atomic insert into t(a, b) values (12, 'z') returning new.*; end;
create function c04() returns bigint begin atomic with w as (merge into t using u on t.a = u.a when matched then update set b = u.b when not matched then insert (a, b) values (u.a, u.b) returning merge_action() m, new.a) select count(*) from w; end;
create function c05() returns table(o text, n text) begin atomic update t set b = 'upd' where ctid = (select ctid from t where a = 2) returning old.b, new.b; end;
create function c06() returns table(k regclass, z boolean) begin atomic insert into t(a) values (15) returning tableoid::regclass, ctid is null; delete from t where a = 15 returning old.tableoid::regclass, old.ctid is null; end;
create function c07() returns void begin atomic update t set j['k']['l'] = '1', j[b] = '2', arr[1] = 9 where a = 1; insert into t(a, j['q']) values (13, '[]'); end;
create function c08() returns setof int begin atomic select a from t where a < 3 union all select a from u order by 1 fetch first 1 rows with ties; end;
create function c09() returns boolean return exists (select a from t union select a from u);
create function c10() returns setof int begin atomic values (1), (2) order by column1 desc limit 1; end;
create function c11(x xml) returns xml begin atomic select xmlroot(x, version '1.0', standalone yes); end;
create view v as select a from t union select a from u order by a offset 1 fetch first 1 rows with ties;
create table p(i int); create policy pl on p using (exists (select from t where t.ctid is not null and t.a = p.i and p.ctid is not null));
create rule r1 as on delete to u do instead insert into t(a, b) values (old.a + 100, 'rule') returning old.a, old.b;
create rule r2 as on delete to p do also update t set j['p'] = '7' where a = old.i;
select proname, pg_get_functiondef(oid) from pg_proc where pronamespace = 'a57p'::regnamespace and proname ~ '^c' order by 1;
select pg_get_viewdef('v'::regclass); select pg_get_expr(polqual, polrelid) from pg_policy where polname = 'pl'; select rulename, pg_get_ruledef(oid) from pg_rewrite where ev_class in ('u'::regclass, 'p'::regclass) order by 1;
do $$ declare f record; d text; e text; begin
  for f in select oid, proname from pg_proc where pronamespace = 'a57p'::regnamespace and proname ~ '^c' order by proname loop
    d := pg_get_functiondef(f.oid); execute 'drop function ' || f.oid::regprocedure; execute d;
    select pg_get_functiondef(p.oid) into e from pg_proc p where p.pronamespace = 'a57p'::regnamespace and p.proname = f.proname; raise notice '% made again, the same: %', f.proname, e = d;
  end loop;
  d := pg_get_viewdef('v'::regclass); drop view v; execute 'create view v as ' || d; raise notice 'v: %', pg_get_viewdef('v'::regclass) = d;
  select pg_get_expr(polqual, polrelid) into d from pg_policy where polname = 'pl'; drop policy pl on p; execute 'create policy pl on p using (' || d || ')'; select pg_get_expr(polqual, polrelid) into e from pg_policy where polname = 'pl'; raise notice 'pl: %', d = e;
  select pg_get_ruledef(oid) into d from pg_rewrite where rulename = 'r1'; drop rule r1 on u; execute d; select pg_get_ruledef(oid) into e from pg_rewrite where rulename = 'r1'; raise notice 'r1: %', d = e;
end $$;
select c01(); select * from c02(); select * from c03(); select c04(); select * from c05(); select c07(); select * from c08() order by 1; select c09(), c10(); select c11('<a/>'); select * from v;
select a, b, j, arr from t order by a; insert into p values (1); delete from p; delete from u where a = 3 returning *; select a, b, j from t where a in (1, 103) order by a; select * from c06();
-- A system column named without its table is the sub-select's own, not the policy's table's.
create table m(a int); create table s(a int); insert into m values (1), (2), (3); insert into s values (3), (2), (1); create role a57p_r; grant usage on schema a57p to a57p_r; grant select, update, delete, insert on m, s, u, p to a57p_r; alter table s enable row level security;
create policy one on s for select using (exists (select from m where ctid = '(0,3)' and m.a = s.a)); create policy two on s for delete using (a = (select a from m where ctid = '(0,3)')); create policy three on s for insert with check (a in (select a from m where ctid > '(0,1)'));
select polname, pg_get_expr(coalesce(polqual, polwithcheck), polrelid) from pg_policy where polrelid = 's'::regclass order by 1;
set role a57p_r; select a, ctid from s; delete from s returning a; insert into s values (1); insert into s values (2); reset role; select a from s order by a;
-- They follow a rename.
alter table t rename b to bb; alter table u rename a to aa; select pg_get_functiondef('c02'::regproc), pg_get_functiondef('c04'::regproc), pg_get_ruledef(oid) from pg_rewrite where rulename = 'r2'; select * from c02();
set client_min_messages = warning; drop schema a57p cascade; drop role a57p_r;

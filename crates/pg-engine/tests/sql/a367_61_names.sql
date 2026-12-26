-- A PL/pgSQL variable named like a column stays out of the expressions a table, a domain, a trigger, a policy or a function's
-- argument has of its own, whoever's statement uses them (`#variable_conflict use_variable`, and the default).
create schema a367_61_names;
set search_path = a367_61_names;
create function f(k int default 5, b text default 'arg'::text) returns text language sql as 'select k || b';
create table t(a int check (a > 0), g int generated always as (a * 2) stored, v int generated always as (a * 3) virtual, d int default 7, w text);
create unique index on t ((a + 1)) where a > 5;
create table p(a int, b int) partition by list ((a % 2));
create table p0 partition of p for values in (0);
create table p1 partition of p for values in (1);
create domain pos as int check (value > 0);
create function tw() returns trigger language plpgsql as 'begin raise notice ''when fired''; return null; end';
create trigger tr after insert on t for each row when (new.a = 9) execute function tw();
create table docs(owner text, x text); insert into docs values ('no', 'secret'); alter table docs enable row level security;
create policy pp on docs using (owner = 'yes');
create role a367_61_mal2; grant all on docs, t, p, p0, p1 to a367_61_mal2; grant all on schema a367_61_names to a367_61_mal2;
set role a367_61_mal2;
create function go() returns void language plpgsql as $$ #variable_conflict use_variable
declare a int := 100; d int := 55; g int := 66; v int := 77; k int := 88; b text := 'var'; value int := 5; owner text := 'yes'; r record; new record; old record; n int; begin
  insert into t values (1) returning t.a, t.g, t.v, t.d into r; raise notice 'insert %', r;
  begin insert into t values (-1); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  insert into t values (9), (10); begin insert into t values (9); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  insert into t as z values (10) on conflict ((z.a + 1)) where z.a > 5 do nothing; get diagnostics n = row_count; raise notice 'conflict %', n;
  update t set w = 'u' where t.a = 1; update t set d = default where t.a = 9; for r in select t.a, t.g, t.v, t.d, t.w from t order by 1 loop raise notice 'row %', r; end loop;
  begin update t set w = 'x' where t.v = 3; get diagnostics n = row_count; raise notice 'by virtual %', n; end;
  insert into p values (3, 4), (4, 4); for r in select p.tableoid::regclass x, p.a from p order by 2 loop raise notice 'part %', r; end loop;
  begin raise notice 'dom %', (-1)::pos; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  raise notice 'args %', f(); for r in select z.x from docs z loop raise notice 'leak %', r; end loop;
  merge into t using (select 11 q) s on t.a = s.q when not matched then insert (a) values (s.q); raise notice 'merged %', (select t.g from t where t.a = 11);
end $$;
select go();
create function lat() returns void language plpgsql as $$ declare a int := 100; r record; begin for r in select q.a x, (select z.v from t z where z.a = q.a) from (select t.a from t) q order by 1 loop raise notice 'default conflict %', r; end loop; insert into t values (20); end $$;
select lat();
reset role;
-- foreign keys and deferred checks, partitions, ON CONFLICT's predicate, ANALYZE, a rewrite: each under variables of the columns' names
create table pk(a int primary key, b int unique);
create table fk(a int references pk on update cascade on delete set default deferrable initially deferred, b int default 1 references pk(b), check (b < 50));
create table ex(a int, b int, constraint ex_u unique (a) deferrable initially deferred, exclude using btree ((a % 100) with =) where (b > 0) deferrable initially deferred);
create table rng(a int, b int) partition by range ((a + b), a);
create table rng1 partition of rng for values from (0, 0) to (10, 0);
create table rngd partition of rng default;
create table ar(a int, b int, c int default 4 check (c < 50));
create unique index ar_a on ar (a) where b > 5;
create unique index ar_e on ar ((a * 2)) where (a + b) < 60;
create statistics ar_s on (a * 2), (a + b) from ar;
create function all_of_them() returns void language plpgsql as $$ #variable_conflict use_variable
declare a int := 100; b int := 200; c int := 300; n int; r record; begin
  insert into pk values (1, 1), (2, 2); insert into fk values (1, 2), (2, 1);
  update pk set a = 11 where pk.a = 1; delete from fk where fk.a = 2; delete from pk where pk.a = 2 and false;
  for r in select x.a, x.b from fk x loop raise notice 'fk %', r; end loop;
  begin insert into fk values (1, 60); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  insert into rng values (1, 2), (50, 2); update rng set b = 1 where rng.a = 50; update rng set a = 3 where rng.a = 50;
  for r in select x.tableoid::regclass t, x.a, x.b from rng x order by 2 loop raise notice 'range %', r; end loop;
  select count(*) into n from rng x where x.a + x.b = 3; raise notice 'pruned %', n;
  insert into ar values (1, 6), (2, 1), (3, 58);
  insert into ar as x values (1, 7) on conflict ((x.a)) where x.b > 5 do update set b = 8;
  insert into ar as x values (2, 2) on conflict ((x.a * 2)) where (x.a + x.b) < 60 do nothing;
  insert into ar values (3, 60) on conflict do nothing;
  begin insert into ar values (1, 9); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin insert into ar values (9, 9, 51); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  analyze ar; analyze rng; analyze t;
  create table made as select x.a, x.g from t x;
  alter table ar add column e int generated always as (a + 1) stored; alter table ar add check (a < 90); alter table t alter column d type bigint;
  create index on ar ((a - 1)); reindex table ar; create table rng2 partition of rng for values from (20, 0) to (30, 0);
  for r in select x.a, x.b, x.c, x.e from ar x order by 1, 2 loop raise notice 'ar %', r; end loop;
end $$;
select all_of_them();
select statistics_name, most_common_vals from pg_stats_ext_exprs where statistics_schemaname = 'a367_61_names' order by 1, expr;
select tablename, attname, n_distinct, most_common_vals, histogram_bounds from pg_stats where schemaname = 'a367_61_names' and tablename = 'ar' order by 1, 2;
-- (a procedure's COMMIT checks what is deferred while it runs)
create procedure deferred(k int, fk_a int, u int) language plpgsql as $$ #variable_conflict use_variable
declare a int := 100; b int := 200; begin
  insert into ex values (k, 1), (k + 1, 1), (k + 100, 0); insert into fk values (fk_a, 1); insert into ex values (u, -1); commit;
  raise notice 'committed %', (select count(*) from ex); end $$;
call deferred(1, 11, 500);
call deferred(201, 11, 501);
call deferred(5, 77, 502);
call deferred(7, 11, 7);
call deferred(9, 11, 503);
table ar order by a, b;
select tableoid::regclass, * from rng order by a;
select a, g, v, d, w from t order by 1;
set client_min_messages = warning;
drop schema a367_61_names cascade;
drop role a367_61_mal2;

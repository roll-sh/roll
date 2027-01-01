-- `(expression).*` in PL/pgSQL is the row's columns, also where nothing else is selected.
create table os(id int, v text); insert into os values (1, 'z'); create function os_f() returns os language sql as 'select * from os';
do $$ declare r record; w os; t os; a int; b text; begin select * into t from os;
  execute 'select ($1).*' into r using t; raise notice '% %', r, r.v; execute 'select ($1).*' into a, b using t; raise notice '% %', a, b; execute 'select ($1).*' into w using t; raise notice '%', w;
  execute 'select ($1).*, 5 as x' into r using t; raise notice '% %', r, r.x; for r in execute 'select ($1).*' using t loop raise notice '% %', r, r.v; end loop;
  select (t).* into r; raise notice '%', r; select (os_f()).* into r; raise notice '%', r; select (os_f()).* into a, b; raise notice '% %', a, b; for w in select (t).* loop raise notice '%', w; end loop;
  select (t).v into r; raise notice '%', r; select t into r; raise notice '%', r; execute 'select $1' into r using t; raise notice '%', r; end $$;
create function os_g() returns setof os language plpgsql as $$ declare t os; begin select * into t from os; return query select (t).*; return query execute 'select ($1).*' using t; end $$;
select * from os_g();
create function os_t() returns trigger language plpgsql as $$ declare r record; begin execute 'select $1.*' using new into r; r.v := r.v || '!'; return r; end $$;
create trigger t before insert on os for each row execute function os_t(); insert into os values (2, 'x') returning *;
drop function os_f, os_g; drop table os; drop function os_t;

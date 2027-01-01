-- A FOR over a query without rows sets its variables to NULL: a composite one to a row of NULLs, others to NULL each.
create table nr_t(i int, b text); create type nr_c as (i int, b text); create domain nr_d as int not null;
create function nr(how int) returns text language plpgsql as $$
declare v nr_c; w nr_t%rowtype; r record; n int := 5; x text := 'x'; m int := 7; c refcursor;
begin
  if how = 1 then for v in select * from nr_t where false loop null; end loop;
  elsif how = 2 then for v in execute 'select * from nr_t where false' loop null; end loop;
  elsif how = 3 then v.i := 5; for v in select * from nr_t where false loop null; end loop;
  elsif how = 4 then for w in select * from nr_t where false loop null; end loop;
  elsif how = 5 then for r in select * from nr_t where false loop null; end loop; return coalesce(r::text, 'NULL') || ' ' || (r is null) || ' ' || coalesce(r.b, '-');
  elsif how = 6 then for n in select i from nr_t where false loop null; end loop;
  elsif how = 7 then for n, x in execute 'select * from nr_t where false' loop null; end loop;
  elsif how = 8 then for m in select 1 loop null; end loop;
  elsif how = 9 then for m in select g from generate_series(1, 3) g loop exit when m = 2; end loop;
  end if;
  return concat_ws(' | ', coalesce(v::text, 'NULL'), v is null, v is not distinct from null, coalesce(w::text, 'NULL'), coalesce(n::text, 'NULL'), coalesce(x, 'NULL'), m, found);
end $$;
select g, nr(g) from generate_series(0, 9) g;
do $$ declare d nr_d := 1; begin for d in select i from nr_t where false loop null; end loop; raise notice '%', d; end $$;
-- A row with a field of a NOT NULL domain: no domain has a say here either.
create table nr_n(i nr_d, b text); create type nr_cn as (i nr_d, b text); create domain nr_dc as nr_c check ((value).b is not null);
do $$ declare v nr_n; begin for v in select * from nr_n loop null; end loop; raise notice '%', v; end $$;
do $$ declare v nr_cn; begin for v in execute 'select * from nr_n' loop null; end loop; raise notice '%', v; end $$;
do $$ declare v nr_dc := row(1, 'x'); begin for v in select * from nr_t loop null; end loop; raise notice '%', v; end $$;
do $$ declare v nr_cn; c cursor for select * from nr_n; begin for r in c loop null; end loop; raise notice '%', v; end $$;
drop function nr; drop domain nr_dc; drop type nr_cn; drop table nr_n; drop table nr_t; drop type nr_c; drop domain nr_d;

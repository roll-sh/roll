-- Bulk inserts under CHECKs: which error of a row comes first, and that nothing of a statement that failed stays. Each into a table with an ordinary CHECK and one with a CHECK whose constant call runs at the first row; short, over a batch, and past where a load goes to runs of its own.
create function zero(int) returns int language plpgsql immutable as 'begin return 0; end';
create function told(int) returns int language plpgsql immutable as 'begin raise notice ''told''; return 0; end';
create table ref(i int primary key); insert into ref select g from generate_series(1, 13000) g;
create function tryit(what text, q text) returns text language plpgsql as $$
declare s text; c text; d text; begin execute q; get diagnostics s = row_count; return what || ': ' || s || ' rows'; exception when others then get stacked diagnostics c = constraint_name, d = pg_exception_detail; return what || ': ' || sqlstate || ' ' || sqlerrm || ' | ' || c || ' | ' || d; end $$;
create function shapes(chk text) returns setof text language plpgsql as $$
declare t text; n int; bad int; begin
  foreach n in array array[20, 700, 12500] loop
    bad := n - 5;
    foreach t in array array['i int not null, j int', 'i int primary key, j int', 'i int unique, j int not null', 'i int references ref, j int', 'i int, j int, g int generated always as (i / (j - 3)) stored', 'i int, j int not null, g int generated always as (j * 2) stored check (g > 0)'] loop
      execute 'create table t(' || t || ', constraint c check (i > ' || chk || '))';
      return next n || ' ' || t || ' -- ' || tryit('null and check', format('insert into t select case when g = %s then null else g end, case when g = %s then null else 1 end from generate_series(1, %s) g', bad, bad, n));
      return next tryit('check fails', format('insert into t select case when g = %s then -1 else g end, 1 from generate_series(1, %s) g', bad, n));
      return next tryit('check fails and j is null', format('insert into t select case when g = %s then -1 else g end, case when g = %s then null else 1 end from generate_series(1, %s) g', bad, bad, n));
      return next tryit('a null, then a check', format('insert into t select case when g = %s then -1 else g end, case when g = %s then null else 1 end from generate_series(1, %s) g', bad, bad - 2, n));
      return next tryit('a duplicate, then a check', format('insert into t select case g when %s then -1 when %s then 3 else g end, 1 from generate_series(1, %s) g', bad, bad - 2, n));
      return next tryit('a check, then a duplicate', format('insert into t select case g when %s then -1 when %s then 3 else g end, 1 from generate_series(1, %s) g', bad - 2, bad, n));
      return next tryit('not in ref, then a check', format('insert into t select case g when %s then -1 when %s then 99999 else g end, 1 from generate_series(1, %s) g', bad, bad - 2, n));
      return next tryit('the value fails', format('insert into t select 10 + 1 / (g - %s), 1 from generate_series(1, %s) g', bad, n));
      return next tryit('the generated column fails', format('insert into t select g, case when g = %s then 3 else 1 end from generate_series(1, %s) g', bad, n));
      return next (select 'left: ' || count(*) from t);
      return next tryit('good', format('insert into t select g, 1 from generate_series(1, %s) g', n));
      set local enable_seqscan = off;
      return next (select 'in it: ' || count(*) || ' ' || coalesce(sum(i), 0) || ' by index ' || (select count(*) from t where i = 7) from t);
      set local enable_seqscan = on;
      drop table t;
    end loop;
  end loop; end $$;
select * from shapes('0') s where s not like '%: 0 rows' ;
select count(*) from (select * from shapes('0') with ordinality) a join (select * from shapes('zero(1)') with ordinality) b using (ordinality) where a.shapes is distinct from b.shapes;
-- Triggers see, change and drop rows before the CHECK; AFTER ones fire for none of a failed statement.
create table log(what text);
create function bt() returns trigger language plpgsql as 'begin if new.i = 5 then new.i := -5; elsif new.i = 6 then return null; elsif new.i = -7 then new.i := 7; end if; return new; end';
create function att() returns trigger language plpgsql as 'begin insert into log values (tg_op || '' '' || new.i); return null; end';
create table tr(i int check (i > 0)); create trigger b before insert on tr for each row execute function bt();
insert into tr select g from generate_series(1, 9) g;
insert into tr select g from generate_series(6, 9) g;
insert into tr select -7 from generate_series(1, 2) g;
select i from tr order by i;
create table ta(i int check (i > told(1))); create trigger a after insert on ta for each row execute function att();
insert into ta select 3 - g from generate_series(1, 9) g;
select count(*) from log;
insert into ta select g from generate_series(1, 3) g;
select what from log order by what;
-- Partitions, a child, a view with a check of its own, and a table filled by its own rows.
create table pt(i int, k int, check (i > 0)) partition by list (k); create table pt1 partition of pt for values in (1); create table pt2 partition of pt (check (i < 500)) for values in (2);
insert into pt select g, 1 + g % 2 from generate_series(1, 700) g;
insert into pt select 3 - g, 1 from generate_series(1, 700) g;
insert into pt select g, g from generate_series(1, 700) g;
insert into pt1 select g, 1 + g / 600 from generate_series(1, 700) g;
insert into pt1 select 300 - g, 1 from generate_series(1, 700) g;
select count(*) from pt;
create table se(i int check (i < 40)); insert into se values (1), (2);
insert into se select i + 10 from se; insert into se select i + 10 from se; insert into se select i + 20 from se;
select count(*), max(i) from se;
create view vi as select * from se where i < 30 with check option;
insert into vi select g from generate_series(25, 45) g;
insert into vi select g from generate_series(35, 45) g order by g desc;
select count(*) from se;
-- Within a savepoint and an EXCEPTION block: what was before stays.
begin; insert into se select 5 from generate_series(1, 300); savepoint a; insert into se select g from generate_series(1, 300) g; rollback to a; select count(*) from se;
do $$ begin insert into se select g from generate_series(1, 30) g; begin insert into se select g from generate_series(1, 300) g; exception when check_violation then raise notice 'caught'; end; end $$;
select count(*) from se; commit; select count(*) from se;

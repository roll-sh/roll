-- A partition key's collation renamed or moved to another schema: rows stay where they are found, new ones go beside them.
create collation a367_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create collation a367_c from "C";
create table cp_h (k text collate a367_ci, n int) partition by hash (k);
create table cp_h0 partition of cp_h for values with (modulus 3, remainder 0);
create table cp_h1 partition of cp_h for values with (modulus 3, remainder 1);
create table cp_h2 partition of cp_h for values with (modulus 3, remainder 2);
create table cp_c (k text collate a367_c, n int) partition by hash (k);
create table cp_c0 partition of cp_c for values with (modulus 2, remainder 0);
create table cp_c1 partition of cp_c for values with (modulus 2, remainder 1);
create table cp_e (k text, n int) partition by hash ((k collate a367_ci));
create table cp_e0 partition of cp_e for values with (modulus 2, remainder 0);
create table cp_e1 partition of cp_e for values with (modulus 2, remainder 1);
create table cp_r (k text collate a367_ci, n int) partition by range (k);
create table cp_r0 partition of cp_r for values from (minvalue) to ('H');
create table cp_r1 partition of cp_r for values from ('h') to (maxvalue);
create table cp_l (k text collate a367_ci, n int) partition by list (k);
create table cp_l0 partition of cp_l for values in ('A', 'b', 'c');
create table cp_l1 partition of cp_l default;
create function cp_put(up boolean) returns void language plpgsql as $$
declare x text;
begin
  foreach x in array array['cp_h', 'cp_c', 'cp_e', 'cp_r', 'cp_l'] loop
    execute format('insert into %I select case when $1 and %L <> ''cp_c'' then upper(chr(97 + g)) else chr(97 + g) end, g from generate_series(0, 23) g', x, x) using up;
  end loop;
end $$;
create function cp_hits() returns table (tab text, hits int) language plpgsql as $$
declare i int; n int;
begin
  foreach tab in array array['cp_h', 'cp_c', 'cp_r', 'cp_l'] loop
    hits := 0;
    for i in 0..23 loop
      execute format('select count(*) from %I where k = %L', tab, chr(97 + i)) into n;
      hits := hits + n;
    end loop;
    return next;
  end loop;
end $$;
select cp_put(false);
select * from cp_hits();
alter collation a367_ci rename to a367_loose;
alter collation a367_c rename to a367_bytes;
select * from cp_hits();
select cp_put(true);
select * from cp_hits();
create schema cp_other;
alter collation a367_loose set schema cp_other;
alter collation a367_bytes set schema cp_other;
select * from cp_hits();
select count(*) from generate_series(0, 23) g, lateral (select 1 from cp_e where k collate cp_other.a367_loose = chr(97 + g)) x;
set enable_partitionwise_join = on;
select count(*) from cp_h a join cp_h b on a.k = b.k;
drop function cp_put(boolean), cp_hits();
drop table cp_h, cp_c, cp_e, cp_r, cp_l;
drop schema cp_other cascade;

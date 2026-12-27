-- a timestamp beside a timestamptz where the clocks change: each value is compared as its own instant
set timezone = 'Europe/Budapest';
create table tz (id int, l timestamp, t timestamptz, d date);
insert into tz select n, timestamp '2026-10-25 00:00' + n * interval '20 min', timestamptz '2026-10-24 22:00+00' + n * interval '20 min', date '2026-10-25' from generate_series(1, 15) n;
insert into tz select 100 + n, timestamp '2026-03-29 00:00' + n * interval '20 min', timestamptz '2026-03-28 23:00+00' + n * interval '20 min', date '2026-03-29' from generate_series(1, 15) n;
select id, l = t, l < t, l > t, d < t, timestamp_cmp_timestamptz(l, t) from tz order by id;
select string_agg(id::text, ' ' order by id) from tz where t < timestamp '2026-10-25 02:30';
select string_agg(id::text, ' ' order by id) from tz where t >= timestamp '2026-10-25 02:30';
select string_agg(id::text, ' ' order by id) from tz where l < timestamptz '2026-10-25 02:30+02';
select string_agg(id::text, ' ' order by id) from tz where l >= timestamptz '2026-10-25 02:30+01' and id < 100;
create index on tz (t); create index on tz (l);
set enable_seqscan = off; set enable_bitmapscan = off;
select string_agg(id::text, ' ' order by id) from tz where t < timestamp '2026-10-25 02:30';
select string_agg(id::text, ' ' order by id) from tz where t >= timestamp '2026-10-25 02:30';
select string_agg(id::text, ' ' order by id) from tz where l < timestamptz '2026-10-25 00:30+00';
reset all;
set timezone = 'XYZ+100'; set enable_seqscan = off; set enable_bitmapscan = off;
select timestamp '2026-01-01' = timestamptz '2026-01-05 04:00+00', timestamp '2026-01-01' < timestamptz '2026-01-05 04:00:01+00', timestamp '2026-01-01' > timestamptz '2026-01-05 03:00+00';
select string_agg(id::text, ' ' order by id) from tz where l < timestamptz '2026-10-29 05:00+00' and l > timestamptz '2026-10-29 03:00+00';
select string_agg(id::text, ' ' order by id) from tz where t < timestamp '2026-10-20 20:30' and t > timestamp '2026-10-20 18:30';
reset all; set timezone = 'Europe/Budapest';
select (timestamptz '2026-10-24 12:00+02', interval '1 day') overlaps (timestamptz '2026-10-25 12:30+02', timestamptz '2026-10-25 13:00+01');
-- casts past the target's range
select 92233720368547758::int8::money;
select 92233720368547759::int8::money;
select (-1)::int8::oid;
select 4294967295::int8::oid;
select 200::int4::"char";
select right('abcdef', -2147483648), right('abcdef', -2);
select overlay('abcdef' placing 'x' from 2147483647 for 2);
select array_fill(1, array[-1]);
select 1 << 33, 1 >> 33, 1::int8 << 65, 1::int2 << 17, -1 >> 31, 1 << -1;
select json_strip_nulls('{"a": 1.500, "b": null, "a": 2, "c": [1, null, {"d": null}]}'), json_strip_nulls('[1, null]', true);
-- hash functions follow the collations of what they hash
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create type ct as (a int, b text collate ci);
create type cr as range (subtype = text, collation = ci);
select hash_record(row(1, 'Ab')::ct) = hash_record(row(1, 'aB')::ct), hash_record_extended(row(1, 'Ab')::ct, 7) = hash_record_extended(row(1, 'aB')::ct, 7);
select hash_range('[Ab,c]'::cr) = hash_range('[aB,C]'::cr), hash_array(array['Ab', 'c'] collate ci) = hash_array(array['aB', 'C'] collate ci);
select hash_array(array['Ab', 'c']) = hash_array(array['aB', 'C']), hash_array(array['a', null, 'b']), hash_record(row(1, 'a'::text, null::int));
select hash_record(row('1.5'::money));
select hash_array('{}'::money[]);
select hash_record(row(row(1)));
-- functions behind operators, casts, aggregates and windows, by name
select int4send(1), textsend('aé'), numeric_send(12.50), textsend(null), array_send('{1,2}'::int[]), record_send(row(1, 'a'::text)), int4send(258)::text;
select uuid_send('00112233-4455-6677-8899-aabbccddeeff'), date_send('2026-01-01'), jsonb_send('{"a": 1}'), xidsend('7'), charsend('a'), regclasssend('pg_class');
select in_range(5, 3, 2, false, true), in_range(5, 3, 1, false, true), in_range(5::int8, 9::int8, 3::int8, true, true), in_range('nan'::float8, 1, 1, false, false);
select in_range(date '2026-01-31', date '2026-01-01', interval '1 month', false, true), in_range(1, 1, -1, false, true);
select "varchar"('abcdef', 7, true), "varchar"('abcdef', 7, false);
select "bpchar"('ab', 8, true) || '|', "numeric"(12.345, 655366), "bit"(5, 4), "bit"(5::int8, 0), varbit(b'10101', 3, true);
select "timestamp"(timestamp '2026-01-01 00:00:00.123456', 2), "time"(time '10:00:00.987654', 0), "interval"(interval '1 day 02:03:04.5678', 2147418114);
select float8_corr('{4,10,5,20,20,9}'), float8_covar_pop('{4,10,5,20,20,9}'), float8_covar_samp('{1,1,0,1,0,0}'), float8_regr_avgx('{4,10,5,20,20,9}'), float8_regr_avgy('{4,10,5,20,20,9}');
select float8_regr_r2('{4,10,5,20,20,9}'), float8_regr_slope('{4,10,5,20,20,9}'), float8_regr_intercept('{4,10,5,20,20,9}'), float8_regr_sxx('{4,10,5,20,20,9}'), float8_regr_syy('{0,0,0,0,0,0}');
select float8_corr('{1,2}');
select int4inc(41), int8_sum(null, 3), int8_sum(1.5, 3), int8_sum(1.5, null), int2int4_sum('{2,9}'), int2int4_sum('{0,0}'), int8inc_float8_float8(1, 2, 3);
select int4inc(2147483647);
select notlike('abc', 'a%'), notlike('abc'::name, 'b%'), notlike('\x61'::bytea, '\x62'::bytea), "like"('\x6162'::bytea, '\x6125'::bytea), similar_escape('a%', null), similar_escape(null, 'x'), similar_escape('a#%', '#');
select chareq('a', 'a'), charlt('a', 'b'), charge('a', 'b'), charne('a', 'b'), chargt('b', 'a'), charle('b', 'a');
select dexp(0), dlog1(1), dlog10(100), dround(2.5), dtrunc(-2.7), numeric_exp(1), numeric_ln(2), numeric_log(2, 8), numeric_sqrt(2), numeric_div_trunc(7.5, 2);
select dlog1(0);
select hashxid('7') = hashint4(7), hashxidextended('7', 3) = hashint4extended(7, 3), hashcid('7') = hashint4(7), gin_compare_jsonb('a', 'B'), btequalimage(25);
select btvarstrequalimage(25);
select bytea_larger('\x01', '\x02'), oidlarger(1, 4294967295), tidsmaller('(1,2)', '(1,3)'), network_larger('10.0.0.1', '10.0.0.2/8'), pg_lsn_smaller('0/1', '1/0'), timetz_larger('10:00+00', '11:00+01');
select aclinsert('{}', '=r/postgres'); select pg_extension_config_dump('pg_class', '');
-- an extension's type has statistics as any other
create extension citext;
create table mail (e citext, q tsquery, r citext[]);
insert into mail select case n % 3 when 0 then 'Ann@x.com' when 1 then 'ann@X.com' else 'u' || n || '@x.com' end, case n % 4 when 0 then 'a & b' else 'c' end::tsquery, array['A', 'b']::citext[] from generate_series(1, 300) n;
analyze mail;
select attname, n_distinct, lower(most_common_vals::text), most_common_freqs, array_length(histogram_bounds::text::text[], 1), correlation is null, lower(most_common_elems::text) from pg_stats where tablename = 'mail' order by 1;
select count(distinct hash_record(row(e))), count(distinct hash_array(r)) from mail;
explain (costs off, summary off) select * from mail where e = 'ANN@x.com';
-- REINDEX checks the rows of an exclusion constraint again
create function same(x int) returns int language sql immutable as 'select x';
create table ex (a int, constraint ex_same exclude using btree (same(a) with =));
insert into ex values (1), (2);
reindex table ex;
create or replace function same(x int) returns int language sql immutable as 'select 0';
-- (the error alone: its detail names the function with its schema, REINDEX having its own search_path)
do $$ declare q text; begin foreach q in array array['reindex table ex', 'reindex index ex_same'] loop
  begin execute q; raise notice '% went through', q; exception when exclusion_violation then raise notice '%: %', q, sqlerrm; end; end loop; end $$;
-- a path has the points on it: an open one those of its segments, a closed one what it goes round too
select pa, string_agg(pt::text, ' ' order by n) filter (where pa::path @> pt) as has, bool_and((pa::path @> pt) = (pt <@ pa::path)) as both
  from unnest(array['[(0,0),(1,1),(2,0)]', '((0,0),(1,1),(2,0))', '[(1,1)]', '((1,1))', '[(0,0),(2,0),(2,2),(0,2)]', '((0,0),(2,0),(2,2),(0,2))']) pa,
  unnest(array['(0,0)', '(1,1)', '(2,0)', '(0.5,0.5)', '(1,0)', '(1,0.5)', '(0,1)', '(3,0)', '(2,2)']::point[]) with ordinality x(pt, n) group by pa order by pa collate "C";

-- arithmetic as 18.6 rounds it, and infinite geometry
select corr(v,v), covar_pop(v,v), regr_slope(v,v), regr_r2(v,v), regr_sxx(v,v) from (values (1e100::float8),(0.1)) x(v);
select corr(v,v), regr_r2(v,v), regr_slope(v,v) from (values (1e100::float8),(0.1),(3)) x(v);
select corr(v,w), regr_sxy(v,w) from (values (0.1::float8,1::float8),(0.1,2),(0.1,3)) x(v,w);
select corr(0.1::float8, 0.1::float8), corr(v,v) from (values (0.1::float8),(0.1),(0.1)) x(v);
select corr(v,w) from (values (1e-200::float8,1e-200::float8),(2e-200,2e-200),(3e-200,5e-200)) x(v,w);
select corr(v,w) from (values (1e160::float8,1e150::float8),(2e160,2e150),(3e160,5e150)) x(v,w);
select point(0,0) <-> point(1,2.5), point(-1.5,3) <-> point(1,2), point(0.1,0.2) <-> point(3.3,4.4), '<(1,2),1>'::circle <-> point(-1.5,3);
select circle('(-1.5,3)', 'Infinity') >= circle('(0,0)', 'Infinity'), circle('(-1.5,3)', 'Infinity') <= circle('(0,0)', 'Infinity'), circle('(1,1)','Infinity') = circle('(0,0)','Infinity'), circle('(1,1)','Infinity') < circle('(0,0)','Infinity'), circle('(1,1)','Infinity') <> circle('(0,0)','Infinity'), circle('(1,1)','Infinity') > circle('(0,0)',1);
select box('(Infinity,1),(0,0)') >= box('(Infinity,1),(0,0)'), point('Infinity','1') ~= point('Infinity','1'), point('Infinity',1) << point('Infinity',2), box('(Infinity,2),(0,0)') && box('(Infinity,3),(0,0)'), box('(Infinity,2),(0,0)') @> box('(Infinity,1),(0,0)'), lseg('[(0,0),(Infinity,1)]') >= lseg('[(0,0),(Infinity,1)]');
select tsrange_subdiff('2024-02-29 23:59:59.999999','2024-03-31'), tstzrange_subdiff('2024-02-29 23:59:59.999999+00','2024-03-31+00'), numrange_subdiff(1.1, 0.3), numrange_subdiff('NaN',1), int8range_subdiff(9223372036854775807, -9223372036854775808), daterange_subdiff('infinity','2024-01-01'), tsrange_subdiff('infinity','-infinity'), int4range_subdiff(2147483647,-2147483648);

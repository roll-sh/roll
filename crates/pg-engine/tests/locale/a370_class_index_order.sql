-- An index whose order a class's function gives, citext's, calls it under the key's collation: an Incremental Sort, a merge join and a LIMIT count on that order.
CREATE DATABASE locale_cio LOCALE 'C' TEMPLATE template0;
\c locale_cio
create extension citext; create table t (c citext collate "en-US-x-icu", k citext, x text collate "en-US-x-icu", n int); insert into t select w, w, w, g from (select (array['ä','b','A','Z','_x','a-b','ab','Ä'])[g % 8 + 1] || (g * 7 % 60) w, g from generate_series(1, 2000) g) q; create index tc on t (c); create index tk on t (k); create index tx on t (x);
set enable_seqscan = off; set enable_bitmapscan = off;
explain (costs off) select n from t where c < 'b' order by c, n; select md5(string_agg(n::text, ',')) from (select n from t where c < 'b' order by c, n offset 0) q; select md5(string_agg(n::text, ',')) from (select n from t where k < 'b' order by k, n offset 0) q; select md5(string_agg(n::text, ',')) from (select n from t where x < 'b' order by x, n offset 0) q;
select md5(string_agg(n::text, ',')) from (select n from t where c is not null order by c, n desc limit 700) q; select md5(string_agg(n::text, ',')) from (select n from t where c > 'a' order by c desc, n limit 700) q; select string_agg(c, ' ') from (select distinct c from t where c > 'a' order by c limit 30) q; select sum(r * n) from (select n, rank() over (order by c, n) r from t where c < 'b') q;
set enable_hashjoin = off; set enable_nestloop = off; select count(*) from (select c from t where c < 'b' order by c limit 900) a join (select c from t where c > '_' order by c limit 300) b using (c); select md5(string_agg(n::text, ',')) from (select a.n from t a join t b on a.c = b.c and b.n < 90 where a.c < 'b' order by a.c, a.n, b.n offset 0) q;
reset all;
\c postgres
DROP DATABASE locale_cio;
CREATE DATABASE locale_ciu LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0;
\c locale_ciu
create extension citext; create table t (c citext collate "C", k citext, n int); insert into t select w, w, g from (select (array['ä','b','A','Z','_x','a-b','ab','Ä'])[g % 8 + 1] || (g * 7 % 60) w, g from generate_series(1, 2000) g) q; create index tc on t (c); create index tk on t (k); set enable_seqscan = off; set enable_bitmapscan = off;
select md5(string_agg(n::text, ',')) from (select n from t where c < 'b' order by c, n offset 0) q; select md5(string_agg(n::text, ',')) from (select n from t where k < 'b' order by k, n offset 0) q; select md5(string_agg(n::text, ',')) from (select n from t where c is not null order by c, n desc limit 700) q;
reset all;
\c postgres
DROP DATABASE locale_ciu;

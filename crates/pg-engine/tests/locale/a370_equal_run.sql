-- An index on (v, n) read for one v, whose equal values may have different bytes, gives the rows by n. An ORDER BY, a LIMIT, min, a window and a merge join count on it.
CREATE DATABASE locale_eqr LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0;
\c locale_eqr
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create table t (v text collate ci, a text[] collate ci, b bpchar[], c text, n int, m int); insert into t select w, array[w], array[(w || repeat(' ', g % 3))::bpchar], lower(w), g * 7919 % 4001, g from (select g, case when g % 2 = 0 then 'W' else 'w' end || g % 101 w from generate_series(1, 4000) g) q;
create index on t (v, n); create index on t (a, n); create index on t (b, n desc, m); create index on t (c, n); analyze t; set enable_seqscan = off; set enable_bitmapscan = off;
explain (costs off) select n from t where v = 'w7' order by n limit 5; select n from t where v = 'w7' order by n limit 5; select n from t where v = 'w7' order by n desc limit 5; select v, n from t where v = 'w7' order by v, n limit 5; select min(n), max(n) from t where v = 'w7';
select n from t where a = array['w7'] collate ci order by n limit 5; select n from t where b = array['w7'::bpchar] order by n limit 5; select n from t where b = array['w7'::bpchar] order by n desc, m limit 5; select n from t where c = 'w7' order by n limit 5;
select md5(string_agg(n || '.' || r, ',' order by r)) from (select n, row_number() over (order by n) r from t where v = 'w7') q; select distinct on (n) n from t where v = 'W7' and n > 3000 order by n limit 4; select n from t where v = 'w7' and n between 500 and 1500 order by n;
set enable_hashjoin = off; set enable_nestloop = off; select count(*), sum(n) from (select n from t where v = 'w7' order by n offset 0) x join (select n from t order by n offset 0) y using (n);
-- one column alone: equal strings in the order they were inserted
create index t1 on t (v); drop index t_v_n_idx; reset enable_hashjoin; reset enable_nestloop; select v, m from t where v = 'w7' and m < 1000;
reset all;
\c postgres
DROP DATABASE locale_eqr;

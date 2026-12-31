-- a DISTINCT planned sorted and run hashed: what is above it doesn't take its rows for sorted, and loses none
CREATE DATABASE locale_dn LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0;
\c locale_dn
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create domain dci as text collate ci;
create table r(d text, id int); insert into r select (array['a', 'A', 'b', 'B', '_x', 'e'])[1 + x % 6], x from generate_series(1, 14) x; create table t as select (array['a', 'A', 'b', 'B', '_x', 'e'])[1 + (x * 7) % 6] d, x id from generate_series(1, 9) x; vacuum analyze r; vacuum analyze t;
set enable_nestloop = off; set enable_sort = off; set enable_hashjoin = off; set enable_hashagg = off;
select count(*) from (select k from (select d::dci k, id from r) q where exists (select from (select d::dci k from r) j where j.k = q.k) intersect select a.k from (select distinct k, id from (select d::dci k, id from t) q) a join (select distinct k, id from (select d::dci k, id from t) q) b on a.k = b.k) z;
select count(*) from (select k from (select d::dci k, id from r) q where exists (select from (select d::dci k from r) j where j.k = q.k) except select a.k from (select distinct k, id from (select d::dci k, id from t) q) a join (select distinct k, id from (select d::dci k, id from t) q) b on a.k = b.k) z;
select count(*) from (select k from (select d k, id from r) q where exists (select from r j where j.d = q.k) intersect select a.k from (select distinct d k, id from t) a join (select distinct d k, id from t) b on a.k = b.k) z;
select array(select a.k from (select distinct d k, id from t) a join (select distinct d k, id from t) b on a.k = b.k order by a.k);
reset enable_sort; select count(*) from (select k from (select d::dci k, id from r) q where exists (select from (select d::dci k from r) j where j.k = q.k) intersect select a.k from (select distinct k, id from (select d::dci k, id from t) q) a join (select distinct k, id from (select d::dci k, id from t) q) b on a.k = b.k) z;
\c postgres
DROP DATABASE locale_dn;

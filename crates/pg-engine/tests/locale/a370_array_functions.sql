-- Functions over arrays, composites and thresholds called by name go by the call's collation, as the operators do; without one they fail, but only where
-- strings are compared.
CREATE DATABASE locale_af LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0;
\c locale_af
create collation ci (provider=icu, locale='und-u-ks-level2', deterministic=false);
create type cc as (a text collate "en-US-x-icu", b int);
create table w(i int, a text[] collate "en-US-x-icu", b text[] collate "en-US-x-icu", c text collate "en-US-x-icu", v varchar(3)[] collate "en-US-x-icu", p char(3)[] collate "en-US-x-icu", x text[] collate "C");
insert into w values (1,'{B}','{a}','B','{B}','{B}','{B}'),(2,'{ä}','{b}','ä','{ä}','{ä}','{ä}'),(3,'{a,B}','{a,a}','a','{a}','{a}','{a}');
select i, btarraycmp(a,b), array_larger(a,b), array_smaller(a,b), array_lt(a,b), array_le(a,b), array_gt(a,b), array_ge(a,b), array_eq(a,b), array_ne(a,b) from w order by i;
select i, array_larger(v,b::varchar[]), btarraycmp(p,b::char(3)[]), array_larger(x,'{a}'), btarraycmp(x,'{a}') from w order by i;
select array_eq(array['B' collate ci],array['b']), array_ne(array['B' collate ci],array['b']), array_le(array['B' collate ci],array['b']), btarraycmp(array['B' collate ci],array['b']), array_larger(array['B' collate ci],array['a']);
select i, width_bucket(c,b), width_bucket(c,'{a,b,c}'::text[]), width_bucket(c collate "C",'{a,b,c}'::text[]), width_bucket(c collate ci,'{a,b,c}'::text[]) from w order by i;
select width_bucket('B'::varchar collate ci,'{a,b,c}'::varchar[]), width_bucket('ä' collate "en-US-x-icu",'{a,b,c}'), width_bucket(row('B',1)::cc,array[row('a',1)::cc,row('b',1)::cc]);
select record_eq(row('B',1)::cc,row('b',1)::cc), record_lt(row('B',1)::cc,row('a',1)::cc), record_gt(row('B',1)::cc,row('a',1)::cc), array_lt(array[row('B',1)::cc],array[row('a',1)::cc]), array_gt(array[row('B',1)::cc],array[row('a',1)::cc]);
select btrecordcmp(row('B',1)::cc,row('a',1)::cc), record_larger(row('B',1)::cc,row('a',1)::cc)::text, record_smaller(row('B',1)::cc,row('a',1)::cc)::text, pg_typeof(record_larger(row(1),row(2)));
create view wv as select width_bucket(c collate ci,array['a','b','c']) w, array_eq(a,b) e from w;
select pg_get_viewdef('wv'::regclass); select * from wv order by w, e;
-- Two collations: which one isn't known.
select array_eq(a,x) from w order by i;
select array_ne(a,x) from w order by i;
select array_lt(a,x) from w order by i;
select array_ge(a,x) from w order by i;
select btarraycmp(a,x) from w order by i;
select array_larger(a,x) from w order by i;
select array_smaller(a,x) from w order by i;
select width_bucket(c,x) from w order by i;
select array_sort(a||x) from w order by i;
select array_position(a,x[1]) from w order by i;
select array_positions(a,x[1]) from w order by i;
select array_remove(a,x[1]) from w order by i;
select array_replace(a,x[1],'q') from w order by i;
select a && x from w order by i;
select a @> x from w order by i;
select a <@ x from w order by i;
select arraycontains(a,x) from w order by i;
select arraycontained(a,x) from w order by i;
select arrayoverlap(a,x) from w order by i;
select string_to_array(c,x[1]) from w order by i;
select hash_array(a||x) from w order by i;
select hash_array_extended(a||x,1) from w order by i;
select hashtext(c||x[1]) from w order by i;
select hashtextextended(c||x[1],1) from w order by i;
-- Nothing is compared here.
select a[2:1] = x, a = x[2:1], a[2:1] <> x from w order by i;
select array_eq(a[2:1],x), array_ne(a,x||x[1]||x[1]), btarraycmp(a[2:1],x), array_larger(a,x[2:1]) from w order by i;
select a[2:1] && x, a @> x[2:1], a <@ x[2:1] from w order by i;
select width_bucket(c,x[2:1]), array_position(a[2:1],x[1]), array_remove(a[2:1],x[1]), array_position(a||x,null) from w order by i;
select array_sort(a[1:1]||x[2:1]), array_sort((a||x)[1:1]), string_to_array('' collate "en-US-x-icu",x[1]), array_append(a,x[1]), cardinality(a||x) from w order by i;
\c postgres
DROP DATABASE locale_af;

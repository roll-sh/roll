-- A conversion that goes by a setting isn't immutable over a constant either.
create table t(a int, d date, x text);
create type c as (a int, b text);
create index on t ((('2024-01-06'::date)::text || a::text));
create index on t ((d::text));
create table g(a int, v text generated always as (('2024-01-06'::date)::text) stored);
create table p(a int) partition by range ((('2024-01-06'::date)::text || a::text));
create index on t (a) where x > ('2024-01-06'::date)::text;
create index on t ((length(('(,)'::c)::text) + a));
create index on t (((1.5::float8)::text || x));
create index on t (((5)::text || x));
create index on t ((extract(epoch from '2024-01-06 00:00+00'::timestamptz) + a));
create index on t (('2024-01-06 00:00+00'::timestamptz::date - d));
create index on t ((to_char('2024-01-06'::date, 'YYYY') || x));
create index on t (((array['2024-01-06'::date])::text || x));
create index on t ((concat('2024-01-06'::date, x)));
create index on t ((('2024-01-06'::text)::date - d));
-- One that doesn't is.
create index fixed on t ((('5'::int)::text || x));
create index named on t (((1.5::numeric)::int4 + a));
create table g2(a int, v date generated always as ('2024-01-06'::date) stored);
insert into g2 values (1);
select * from g2;
select indexrelid::regclass, pg_get_expr(indexprs, indrelid) from pg_index where indrelid = 't'::regclass order by 1;

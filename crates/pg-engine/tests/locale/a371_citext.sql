-- aggregates made with CREATE AGGREGATE and an extension's C functions compare under their arguments' collation, the database's ICU default too
create database locale_a371b template template0 locale_provider icu icu_locale 'en-US' locale 'C';
\c locale_a371b
create extension citext; create table t(k citext, k2 text collate "C", u citext collate "C", g int); insert into t select v, v, v, i % 2 from unnest(array['_a','a','A','b','B','é','Z','ab']) with ordinality q(v, i);
select citext_smaller('Z','é'), citext_larger('Z','é'), 'é'::citext < 'Z'::citext, citext_lt('é','Z'), citext_cmp('é','Z'), citext_lt('é' collate "C",'Z');
select min(k), max(k), min(u), max(u) from t; select g, min(k), max(k) from t group by g order by g; select max(k) over (order by g), g from t order by g, 1 limit 3; select max(k collate "C"), max(k2::citext) from t;
create function gr(text, text) returns text language sql immutable as 'select greatest($1, $2)'; create aggregate mx(text) (sfunc = gr, stype = text); select mx(k2), mx(k::text), mx(k2 collate "en-x-icu"), mx(k::text collate "C") from t;
create function gp(text, text) returns text language plpgsql immutable as 'begin if $1 is null or $2 > $1 then return $2; end if; return $1; end'; create aggregate mp(text) (sfunc = gp, stype = text); select mp(k2), mp(k::text), mp(k2 collate "en-x-icu"), mp(k::text collate "C") from t; select mp(k::text) over (order by g rows between 1 preceding and current row) from t;
\c postgres
drop database locale_a371b;

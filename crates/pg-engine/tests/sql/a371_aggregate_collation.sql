-- an aggregate made with CREATE AGGREGATE runs its functions under the collation its arguments derive, and so does an extension's C function called by its name
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create extension citext;
create table ag(c text collate ci, d text collate "en-x-icu", k text, u citext collate "en-x-icu", g int); insert into ag select v, v, v, v, i % 2 from unnest(array['_a', 'a', 'A', 'b', 'B', 'é', 'Z', 'ab']) with ordinality q(v, i);
create function gs(text, text) returns text language sql immutable as 'select greatest($1, $2)'; create aggregate mxs(text) (sfunc = gs, stype = text);
create function gp(text, text) returns text language plpgsql immutable as 'begin if $1 is null or $2 > $1 then return $2; end if; return $1; end'; create aggregate mxp(text) (sfunc = gp, stype = text);
select mxs(k), mxs(d), mxs(k collate "en-x-icu"), mxs(d collate "C") from ag;
select mxp(k), mxp(d), mxp(k collate "en-x-icu"), mxp(d collate "C") from ag;
select g, mxs(d), mxp(d) from ag group by g order by g;
select mxs(k), mxp(k) from (select k, c from ag) q; select mxs(k collate "en-x-icu") over (order by g) m, g from ag order by g limit 5;
create function ne(int, text) returns int language plpgsql immutable as $$begin return $1 + (case when $2 = 'A' then 1 else 0 end); end$$; create aggregate cnt_a(text) (sfunc = ne, stype = int, initcond = '0'); select cnt_a(k), cnt_a(c), cnt_a(k collate ci) from ag;
create function fin(text) returns text language sql immutable as $$select case when $1 < 'Z' then 'below Z' else 'not below' end$$; create aggregate mxf(text) (sfunc = gs, stype = text, finalfunc = fin); select mxf(k) filter (where k = 'é'), mxf(d) filter (where k = 'é') from ag;
select min(u), max(u), min(u collate "C"), max(u collate "C") from ag;
select citext_smaller('Z' collate "en-x-icu", 'é'), citext_smaller('Z', 'é'), citext_lt('é' collate "en-x-icu", 'Z'), citext_lt('é', 'Z'), citext_cmp('é' collate "en-x-icu", 'Z');
drop aggregate mxs(text), mxp(text), cnt_a(text), mxf(text); drop function gs, gp, ne, fin; drop table ag; drop extension citext; drop collation ci;

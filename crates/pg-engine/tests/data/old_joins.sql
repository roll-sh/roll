-- tests/data/old_joins.tar.gz: made by the build of b30449cf09 (catalog format 6), which kept the word NATURAL in all but views: a rename that changed the common columns joined other rows. (`old_defs.rs`)
create role oj_u; create schema oj; set search_path = oj; grant usage on schema oj to oj_u;
create table p(u int, w text, x int); create table b(u int, w text, q int); create table c(u int, r int); create table lg(s text); create table o(a int); create table go(s text);
insert into p values (1, 'w', 3), (2, 'v', 4); insert into b values (1, 'w', 30), (2, 'z', 4); insert into c values (1, 3), (2, 9); insert into o values (1), (2);
create view v as select count(*) n from p natural join b;
create function body() returns bigint language sql begin atomic select count(*) from p natural join b natural join c; select count(*) from p natural join b; end;
create function wide() returns bigint language sql begin atomic select count(*) from (p natural full join b) k(u, w, xx, qq) where k.u is not null; end;
create function writes() returns void language sql begin atomic insert into lg select 'b' || count(*) from p natural join b; delete from lg using p natural join b where lg.s = 'b9'; end;
create policy pol on o using (exists (select from p natural join b where p.u = o.a)); alter table o enable row level security;
create rule r as on insert to go do also insert into lg select 'r' || count(*) from p natural left join b where b.u is not null;
create rule rq as on insert to go where exists (select from p natural join b where p.u = 2) do also insert into lg values ('never');
grant select on all tables in schema oj to oj_u;

-- tests/data/old_rows.tar.gz: made by the build of b30449cf09 (catalog format 6), which stored a star over the table's own row as it was written: a rule's `VALUES (new.*)`, an index's, a CHECK's and a statistics object's `ROW(t.*)`.
create table base(id int, b text, c int); create table log(x text, y text, z text); create view v as select id, b, c from base; create view w as select id, b, c from base;
create rule ins as on insert to v do instead insert into base values (new.*); create rule listed as on insert to w do instead insert into base(id, b, c) values (new.*), (new.id + 10, new.b, new.c);
create rule del as on delete to base do also insert into log values (old.*); create rule upd as on update to base do also insert into log values (old.id, new.b, 'upd');
create table more(id int, b text); create table more_log(id int, b text, what text); create rule ins as on insert to more do also insert into more_log values (new.*, 'more');
create table s(id int, b text, constraint k check (row(s.*) is not null)); create index si on s (id) where row(s.*) is not null; create index se on s ((row((s).*, 1) is null)); create statistics st on (row(s.*)::text), id from s; insert into s values (1, 'x');
insert into base values (7, 'old', 7);

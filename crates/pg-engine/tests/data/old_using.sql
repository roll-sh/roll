-- tests/data/old_using.tar.gz: a build from before a367-62 made this, and the columns added at the end broke its views.
create table a(id int, v int, y int); create table d(id int, x text, k int, y int, v int); create table c(id int, k int);
insert into a values (1, 2, 3), (5, 5, 5); insert into d values (1, 'x', 9, 3, 2), (2, 'z', 8, 7, 1); insert into c values (1, 4), (6, 6);
create view w1 as select a.id, t.x from a join d t(id, x) using (id); create view w2 as select t.k, v from a join d t(id, x, k, y, v) using (id, v, y);
create view w3 as select t.b from a join d t(id, b) using (id, v); create view w4 as select id, t.w, c.k from a t(id, w) join c using (id);
create view w5 as select id, a.v, t.x from a full join d t(id, x) using (id); create view w6 as select id, a.v, t.x, u.k from a join d t(id, x) using (id) join c u(id, k) using (id);
create view w7 as select a.id from a join d using (id); create view w8 as select id, k_1 from (select id, k as k_1 from d) q join c using (id);
alter table d add column z int default 1; alter table a add column z int default 2; create view w9 as select * from a t(id, p, q) natural join c u(id, r);

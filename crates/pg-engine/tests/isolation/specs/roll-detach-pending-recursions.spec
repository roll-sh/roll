# A parent's ALTER TABLE while a partition's detach is pending: SET NOT NULL and ADD CONSTRAINT
# leave the partition out (find_inheritance_children), so FINALIZE fails matching the parent's
# constraints with the partition's (RemoveInheritance: an internal error, the detach left
# pending) until the parent's go too; DROP CONSTRAINT of a foreign key takes the partition's
# copy with it all the same (pg_depend, not the partition list).

setup
{
  CREATE TABLE dpr_r (id int PRIMARY KEY);
  INSERT INTO dpr_r VALUES (1);
  CREATE TABLE dpr_p (a int, d int, e int, CONSTRAINT dpr_fk FOREIGN KEY (a) REFERENCES dpr_r (id)) PARTITION BY LIST (a);
  CREATE TABLE dpr_c PARTITION OF dpr_p FOR VALUES IN (1);
  INSERT INTO dpr_p VALUES (1, 1, 1);
}

teardown
{
  DROP TABLE IF EXISTS dpr_p, dpr_c, dpr_r;
}

session s1
step s1b        { BEGIN; }
step s1s        { SELECT count(*) FROM dpr_p; }
step s1c        { COMMIT; }

session s2
step s2detach   { ALTER TABLE dpr_p DETACH PARTITION dpr_c CONCURRENTLY; }
step s2nn       { ALTER TABLE dpr_p ALTER COLUMN d SET NOT NULL; }
step s2dropnn   { ALTER TABLE dpr_p ALTER COLUMN d DROP NOT NULL; }
step s2ck       { ALTER TABLE dpr_p ADD CONSTRAINT dpr_ck CHECK (e > 0); }
step s2dropck   { ALTER TABLE dpr_p DROP CONSTRAINT dpr_ck; }
step s2dropfk   { ALTER TABLE dpr_p DROP CONSTRAINT dpr_fk; }
step s2cons     { SELECT conname, contype FROM pg_constraint WHERE conrelid = 'dpr_c'::regclass ORDER BY 1; }
step s2final    { ALTER TABLE dpr_p DETACH PARTITION dpr_c FINALIZE; }
step s2pending  { SELECT count(*) AS pending FROM pg_inherits WHERE inhrelid = 'dpr_c'::regclass AND inhdetachpending; }

session s3
step s3cancel   { SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE 'ALTER TABLE dpr_p DETACH%CONCURRENTLY%' AND pid <> pg_backend_pid(); }

# the parent's new not-null reaches no partition pending detach; FINALIZE fails until it goes
permutation s1b s1s s2detach s3cancel s1c s2nn s2cons s2final s2pending s2dropnn s2final s2pending
# a new CHECK constraint likewise
permutation s1b s1s s2detach s3cancel s1c s2ck s2cons s2final s2pending s2dropck s2final s2pending
# a dropped foreign key's partition copy goes with it
permutation s1b s1s s2detach s3cancel s1c s2dropfk s2cons s2final s2cons

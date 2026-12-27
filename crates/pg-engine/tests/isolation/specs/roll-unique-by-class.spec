# A unique index by a made btree operator class (here: of absolute values): a writer of an equal key, which
# isn't the same value, waits for the other's transaction as at any unique index; ON CONFLICT too.

setup
{
  CREATE FUNCTION uc_cmp(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT btint4cmp(abs($1), abs($2))';
  CREATE FUNCTION uc_lt(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT abs($1) < abs($2)';
  CREATE FUNCTION uc_le(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT abs($1) <= abs($2)';
  CREATE FUNCTION uc_eq(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT abs($1) = abs($2)';
  CREATE FUNCTION uc_ge(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT abs($1) >= abs($2)';
  CREATE FUNCTION uc_gt(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT abs($1) > abs($2)';
  CREATE OPERATOR |<| (LEFTARG = int, RIGHTARG = int, FUNCTION = uc_lt);
  CREATE OPERATOR |<=| (LEFTARG = int, RIGHTARG = int, FUNCTION = uc_le);
  CREATE OPERATOR |=| (LEFTARG = int, RIGHTARG = int, FUNCTION = uc_eq);
  CREATE OPERATOR |>=| (LEFTARG = int, RIGHTARG = int, FUNCTION = uc_ge);
  CREATE OPERATOR |>| (LEFTARG = int, RIGHTARG = int, FUNCTION = uc_gt);
  CREATE OPERATOR CLASS uc_ops FOR TYPE int USING btree AS
    OPERATOR 1 |<|, OPERATOR 2 |<=|, OPERATOR 3 |=|, OPERATOR 4 |>=|, OPERATOR 5 |>|, FUNCTION 1 uc_cmp(int, int);
  CREATE TABLE r_uc (k int, n int);
  CREATE UNIQUE INDEX r_uc_u ON r_uc (k uc_ops);
  INSERT INTO r_uc VALUES (1, 0), (2, 0);
  CREATE TABLE r_two (k int, m int);
  CREATE UNIQUE INDEX r_two_k ON r_two (k uc_ops);
  CREATE UNIQUE INDEX r_two_m ON r_two (m uc_ops);
}

teardown
{
  DROP TABLE r_uc, r_two;
  DROP OPERATOR FAMILY uc_ops USING btree;
  DROP OPERATOR |<| (int, int), |<=| (int, int), |=| (int, int), |>=| (int, int), |>| (int, int);
  DROP FUNCTION uc_cmp(int, int), uc_lt(int, int), uc_le(int, int), uc_eq(int, int), uc_ge(int, int), uc_gt(int, int);
}

session s1
setup           { BEGIN; }
step s1ins      { INSERT INTO r_uc VALUES (5, 1); }
step s1upd      { UPDATE r_uc SET k = 6 WHERE k = 1; }
step s1del      { DELETE FROM r_uc WHERE k = 2; }
step s1non      { UPDATE r_uc SET n = 9 WHERE k = 2; }
step s1two      { INSERT INTO r_two VALUES (5, 100); }
step s1c        { COMMIT; }
step s1r        { ROLLBACK; }

session s2
setup           { BEGIN; }
step s2far      { INSERT INTO r_uc VALUES (7, 2); }
step s2same     { INSERT INTO r_uc VALUES (-5, 2); }
step s2old      { INSERT INTO r_uc VALUES (-1, 2); }
step s2new      { INSERT INTO r_uc VALUES (-6, 2); }
step s2two      { INSERT INTO r_uc VALUES (-2, 2); }
step s2upd      { UPDATE r_uc SET k = -5 WHERE k = 1; }
step s2non      { INSERT INTO r_uc VALUES (-5, 2) ON CONFLICT DO NOTHING; }
step s2ups      { INSERT INTO r_uc VALUES (-5, 2) ON CONFLICT (k) DO UPDATE SET n = r_uc.n + 10 RETURNING *; }
step s2twoups   { INSERT INTO r_uc VALUES (-2, 2) ON CONFLICT (k) DO UPDATE SET n = r_uc.n + 10 RETURNING *; }
step s2swapped  { INSERT INTO r_two VALUES (-100, -5); }
step s2second   { INSERT INTO r_two VALUES (7, -100); }
step s2c        { COMMIT; }

session s3
step s3show     { SELECT * FROM r_uc ORDER BY abs(k); }

session s4
step s4same     { INSERT INTO r_uc VALUES (5, 4); }
step s4other    { INSERT INTO r_uc VALUES (8, 4); }

permutation s1ins s2far s1c s2c s3show
permutation s1ins s2same s1c s2c s3show
permutation s1ins s2same s1r s2c s3show
permutation s1upd s2old s1c s2c s3show
permutation s1upd s2old s1r s2c s3show
permutation s1upd s2new s1c s2c s3show
permutation s1upd s2new s1r s2c s3show
permutation s1del s2two s1c s2c s3show
permutation s1del s2two s1r s2c s3show
permutation s1non s2two s1c s2c s3show
permutation s1ins s2upd s1c s2c s3show
permutation s1ins s2upd s1r s2c s3show
permutation s1ins s2non s1c s2c s3show
permutation s1ins s2non s1r s2c s3show
permutation s1ins s2ups s1c s2c s3show
permutation s1ins s2ups s1r s2c s3show
permutation s1del s2twoups s1c s2c s3show
permutation s1non s2twoups s1c s2c s3show
# (Another writer comes in while one waits: of the same key, which waits too, and of another, which doesn't. Which of two
# goes in when the first rolls back is anyone's guess: tests/app_concurrency.rs.)
permutation s1ins s2same s4same(s2same) s1c s2c s3show
permutation s1ins s2same s4other s1r s2c s3show
permutation s1ins s4other s2same s1c s2c s3show
# (Each index's entries are its own.)
permutation s1two s2swapped s1c s2c
permutation s1two s2second s1c s2c
permutation s1two s2second s1r s2c

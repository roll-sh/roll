-- A missing source row is NULL. A real row of NULLs is still a composite.
CREATE TABLE dst (id int, note text);
CREATE TABLE src (k int, label text, qty int);
INSERT INTO dst VALUES (1, 'one'), (2, 'two');
INSERT INTO src VALUES (1, 'matched', 5), (NULL, NULL, NULL);
MERGE INTO dst t USING src s ON t.id = s.k
  WHEN MATCHED THEN UPDATE SET note = s.label
  WHEN NOT MATCHED BY SOURCE THEN DELETE
  WHEN NOT MATCHED BY TARGET THEN INSERT VALUES (3, 'added')
  RETURNING merge_action(), s, label, old, new, *;
MERGE INTO dst t USING (VALUES (1, 'changed')) s(k, v) ON t.id = s.k
  WHEN MATCHED THEN UPDATE SET note = s.v
  WHEN NOT MATCHED BY SOURCE THEN UPDATE SET note = 'absent'
  RETURNING t.id, s, s::text, s.*;

-- Both the ordinal and the descriptor identifier retain the attribute number.
ALTER TABLE src DROP COLUMN label;
ALTER TABLE src ADD COLUMN replacement text;
SELECT column_name, ordinal_position, dtd_identifier
FROM information_schema.columns
WHERE table_schema = 'public' AND table_name = 'src' ORDER BY ordinal_position;
ALTER TABLE src DROP COLUMN k;
ALTER TABLE src ADD COLUMN k int;
SELECT column_name, ordinal_position, dtd_identifier
FROM information_schema.columns
WHERE table_schema = 'public' AND table_name = 'src' ORDER BY ordinal_position;

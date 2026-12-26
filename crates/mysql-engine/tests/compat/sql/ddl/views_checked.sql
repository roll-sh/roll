-- Rows into a join view WITH CHECK OPTION: none passes.
CREATE TABLE a (id INT PRIMARY KEY, n INT);
CREATE TABLE b (id INT PRIMARY KEY, a_id INT, m INT);
INSERT INTO a VALUES (1, 10), (2, 20);
CREATE VIEW j AS SELECT a.id aid, a.n, b.id bid, b.a_id, b.m FROM a JOIN b ON b.a_id = a.id WHERE a.n > 5 AND b.m < 100 WITH CHECK OPTION;
INSERT INTO j (bid, a_id, m) VALUES (1, 1, 50);
INSERT INTO j (aid, n) VALUES (3, 30);
INSERT IGNORE INTO j (aid, n) VALUES (3, 30);
INSERT INTO j (aid, n) SELECT 3, 30 FROM a WHERE id > 7;
INSERT INTO b VALUES (1, 1, 50);
UPDATE j SET m = 60;
UPDATE j SET m = 600;
SELECT * FROM j;

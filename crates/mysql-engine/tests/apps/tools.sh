# mysqldump, mysql, mysqlshow, mysqlcheck, mysqlimport's client: what the command line tools ask.
export LD_LIBRARY_PATH=~/ref/mysql/lib; B=~/ref/mysql/bin; A="--no-defaults -h127.0.0.1 -P3307 -utools -papp-pw"; O=~/apps/out; D=tools
$B/mysql $A $D <<'S'
CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, s VARCHAR(20) DEFAULT 'x', b BLOB, d DECIMAL(5,2), f FLOAT, t TIMESTAMP NULL, j JSON, e ENUM('q','r'), g INT AS (d * 2) VIRTUAL, bt BIT(3), KEY (s)) COMMENT='it''s';
INSERT INTO a (s, b, d, f, t, j, e, bt) VALUES ('it''s\n', x'00ff27', 1.5, 0.1, '2024-01-01 00:00:00', '{"a": [1, "é"]}', 'q', 5), (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
CREATE TABLE b (id INT PRIMARY KEY, a_id INT, CONSTRAINT ba FOREIGN KEY (a_id) REFERENCES a (id) ON DELETE CASCADE);
INSERT INTO b VALUES (1, 1);
CREATE VIEW v AS SELECT a.id, s FROM a JOIN b ON b.a_id = a.id;
DELIMITER //
CREATE TRIGGER tr BEFORE INSERT ON b FOR EACH ROW BEGIN SET NEW.a_id = COALESCE(NEW.a_id, 1); END//
CREATE PROCEDURE p(IN x INT) BEGIN SELECT x; END//
CREATE FUNCTION fn(x INT) RETURNS INT DETERMINISTIC RETURN x + 1//
CREATE EVENT ev ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM b//
S
$B/mysqldump $A --single-transaction --routines --triggers --events $D > $O/dump_full.sql; echo dump $?
$B/mysqldump $A --no-data $D > /dev/null; $B/mysqldump $A --skip-extended-insert --complete-insert --hex-blob --no-tablespaces --set-gtid-purged=OFF $D a > $O/dump_plain.sql; $B/mysqldump $A --databases $D --skip-lock-tables --column-statistics=0 > /dev/null; $B/mysqldump $A --tab=/nope $D >/dev/null 2>&1
$B/mysql $A -e 'DROP DATABASE IF EXISTS tools_copy; CREATE DATABASE tools_copy'; $B/mysql $A tools_copy < $O/dump_full.sql; echo load $?
$B/mysqldump $A --routines --triggers --events tools_copy > $O/dump_again.sql; diff <(grep -v '^--' $O/dump_full.sql) <(grep -v '^--' $O/dump_again.sql) > /dev/null; echo same $?
$B/mysqlshow $A; $B/mysqlshow $A $D; $B/mysqlshow $A $D a; $B/mysqlshow $A --status $D; $B/mysqlcheck $A $D; $B/mysqladmin $A ping status; $B/mysqladmin $A processlist extended-status variables > /dev/null
$B/mysql --no-defaults -h127.0.0.1 -P3307 -uroot ${ROLL_ROOT_PASSWORD:+-p$ROLL_ROOT_PASSWORD} -e 'SET GLOBAL local_infile=1'; printf 'status\nshow tables;\ndescribe a;\nhelp select\n' | $B/mysql $A $D > /dev/null; printf 'id\ts\n7\tseven\n' > /tmp/a.txt; $B/mysqlimport $A --local --ignore-lines=1 --columns=id,s $D /tmp/a.txt; echo OK

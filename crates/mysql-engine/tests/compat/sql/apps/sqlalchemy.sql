CREATE DATABASE `sqlalchemy`;
s1: USE `sqlalchemy`;
s1: SET NAMES utf8mb4;
s1: SET AUTOCOMMIT = 0;
s1: SET NAMES utf8mb4;
s1: SELECT VERSION();
s1: SELECT DATABASE();
s1: SELECT @@transaction_isolation;
s1: SELECT @@sql_mode;
s1: SELECT @@lower_case_table_names;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`users`;
s1: DESCRIBE `sqlalchemy`.`posts`;
s1: CREATE TABLE users (
	id INTEGER NOT NULL AUTO_INCREMENT, 
	name VARCHAR(50) NOT NULL COMMENT 'n', 
	age INTEGER NOT NULL DEFAULT '0', 
	j JSON, 
	at DATETIME DEFAULT (now()), 
	big LONGTEXT, 
	t TINYINT(1), 
	k ENUM('a','b'), 
	n NUMERIC(10, 3), 
	f FLOAT, 
	lb BLOB, 
	PRIMARY KEY (id), 
	CONSTRAINT ck_age CHECK (age >= 0), 
	UNIQUE (name)
)ENGINE=InnoDB COMMENT='people';
s1: CREATE INDEX ix_name_age ON users (name, age);
s1: CREATE TABLE posts (
	id BIGINT NOT NULL AUTO_INCREMENT, 
	user_id INTEGER NOT NULL, 
	title VARCHAR(80) NOT NULL, 
	d DATE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(user_id) REFERENCES users (id) ON DELETE CASCADE
);
s1: COMMIT;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`users`;
s1: DESCRIBE `sqlalchemy`.`posts`;
s1: COMMIT;
s1: ROLLBACK;
s1: CREATE VIEW v AS SELECT id, name FROM users;
s1: COMMIT;
s1: ROLLBACK;
s1: ROLLBACK;
s1: SHOW schemas;
s1: ROLLBACK;
s1: SHOW FULL TABLES FROM `sqlalchemy`;
s1: ROLLBACK;
s1: SHOW FULL TABLES FROM `sqlalchemy`;
s1: ROLLBACK;
s1: SHOW CREATE TABLE `v`;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`users`;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`nope`;
s1: ROLLBACK;
s1: SHOW CREATE TABLE `users`;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: SHOW CREATE TABLE `posts`;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: ROLLBACK;
s1: SHOW CREATE TABLE `posts`;
s1: SHOW CREATE TABLE `users`;
s1: SHOW CREATE TABLE `v`;
s1: DESCRIBE `v`;
s1: ROLLBACK;
s1: INSERT INTO users (name, age, j, big, t, k, n, f, lb) VALUES ('a', 3, '{\"x\": [1, null]}', NULL, NULL, NULL, 1.5, 0.1e0, X'00ff');
s1: INSERT INTO users (name, big, t, k, n, f, lb) VALUES ('b', NULL, NULL, NULL, NULL, NULL, NULL);
s1: INSERT INTO posts (user_id, title, d) VALUES (1, 'p', '2024-02-29');
s1: INSERT INTO posts (user_id, title, d) VALUES (1, 'q', NULL);
s1: COMMIT;
s1: ROLLBACK;
s1: SELECT users.id, users.name, users.age, users.j, users.at, users.big, users.t, users.k, users.n, users.f, users.lb 
FROM users 
WHERE users.name IN ('a', 'b') ORDER BY users.id;
s1: SELECT posts.user_id, posts.id, posts.title, posts.d 
FROM posts 
WHERE posts.user_id IN (1, 2);
s1: SELECT users.id, users.name, users.age, users.j, users.at, users.big, users.t, users.k, users.n, users.f, users.lb, posts_1.id AS id_1, posts_1.user_id, posts_1.title, posts_1.d 
FROM users LEFT OUTER JOIN posts AS posts_1 ON users.id = posts_1.user_id;
s1: SELECT users.name, count(posts.id) AS count_1, row_number() OVER (ORDER BY users.id) AS anon_1 
FROM users LEFT OUTER JOIN posts ON users.id = posts.user_id GROUP BY users.id 
HAVING count(posts.id) >= 0;
s1: INSERT INTO users (name, age) VALUES ('a', 9) AS new ON DUPLICATE KEY UPDATE age = VALUES(age) + 1;
s1: SELECT users.id 
FROM users 
WHERE users.name LIKE 'b%';
s1: UPDATE users SET age=(users.age + 1) WHERE users.name LIKE 'b%';
s1: SELECT users.id, users.name, users.age, users.j, users.at, users.big, users.t, users.k, users.n, users.f, users.lb 
FROM users 
WHERE users.id = 1 FOR UPDATE;
s1: SELECT posts.id, posts.user_id, posts.title, posts.d 
FROM posts 
WHERE 1 = posts.user_id;
s1: DELETE FROM posts WHERE posts.id = 1;
s1: DELETE FROM posts WHERE posts.id = 2;
s1: DELETE FROM users WHERE users.id = 1;
s1: COMMIT;
s1: ROLLBACK;
s1: SAVEPOINT sa_savepoint_1;
s1: INSERT INTO users (name, big, t, k, n, f, lb) VALUES ('c', NULL, NULL, NULL, NULL, NULL, NULL);
s1: RELEASE SAVEPOINT sa_savepoint_1;
s1: SELECT users.id 
FROM users UNION SELECT posts.id 
FROM posts;
s1: WITH q AS 
(SELECT users.id AS id, users.name AS name, users.age AS age, users.j AS j, users.at AS at, users.big AS big, users.t AS t, users.k AS k, users.n AS n, users.f AS f, users.lb AS lb 
FROM users)
 SELECT q.id 
FROM q 
 LIMIT 1, 1;
s1: SELECT EXTRACT(year FROM users.at) AS anon_1, json_extract(users.j, '$.x') AS json_extract_1 
FROM users;
s1: ROLLBACK;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`alembic_version`;
s1: CREATE TABLE alembic_version (
	version_num VARCHAR(32) NOT NULL, 
	CONSTRAINT alembic_version_pkc PRIMARY KEY (version_num)
);
s1: ALTER TABLE users ADD COLUMN nick VARCHAR(20) DEFAULT 'z';
s1: ALTER TABLE users CHANGE nick nn VARCHAR(30) NOT NULL;
s1: CREATE INDEX ix_nn ON users (nn);
s1: DROP INDEX ix_nn ON users;
s1: ALTER TABLE users DROP COLUMN nn;
s1: ALTER TABLE posts ADD CONSTRAINT uq_t UNIQUE (title);
s1: ALTER TABLE posts DROP INDEX uq_t;
s1: COMMIT;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`frame`;
s1: CREATE TABLE frame (
	`index` BIGINT, 
	a BIGINT, 
	b TEXT, 
	c FLOAT(53)
);
s1: CREATE INDEX ix_frame_index ON frame (`index`);
s1: INSERT INTO frame (`index`, a, b, c) VALUES (0, 1, 'x', 1.5e0),(1, 2, NULL, 2.5e0);
s1: COMMIT;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`SELECT * FROM frame`;
s1: SELECT * FROM frame;
s1: ROLLBACK;
s1: DESCRIBE `sqlalchemy`.`posts`;
s1: DROP TABLE posts;
s1: COMMIT;
s1: ROLLBACK;

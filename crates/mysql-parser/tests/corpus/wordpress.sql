SET NAMES utf8mb4
--;
SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci'
--;
SELECT @@SESSION.sql_mode
--;
SET SESSION sql_mode='NO_ENGINE_SUBSTITUTION'
--;
SHOW FULL COLUMNS FROM `wp_options`
--;
SHOW TABLES LIKE 'wp\_users'
--;
DESCRIBE wp_posts;
--;
SELECT option_name, option_value FROM wp_options WHERE autoload IN ( 'yes', 'on', 'auto-on', 'auto' )
--;
SELECT option_value FROM wp_options WHERE option_name = 'can_compress_scripts' LIMIT 1
--;
INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_doing_cron', '1700000000.1234', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`)
--;
UPDATE `wp_options` SET `option_value` = 'a:1:{s:3:\"foo\";s:5:\"it\'s\\\";}' WHERE `option_name` = 'cron'
--;
CREATE TABLE wp_users (
  ID bigint(20) unsigned NOT NULL auto_increment,
  user_login varchar(60) NOT NULL default '',
  user_registered datetime NOT NULL default '0000-00-00 00:00:00',
  user_status int(11) NOT NULL default '0',
  display_name varchar(250) NOT NULL default '',
  PRIMARY KEY  (ID),
  KEY user_login_key (user_login),
  KEY user_nicename (user_nicename),
  KEY user_email (user_email)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci
--;
CREATE TABLE wp_termmeta (
	meta_id bigint(20) unsigned NOT NULL auto_increment,
	term_id bigint(20) unsigned NOT NULL default '0',
	meta_key varchar(255) default NULL,
	meta_value longtext,
	PRIMARY KEY  (meta_id),
	KEY term_id (term_id),
	KEY meta_key (meta_key(191))
) DEFAULT CHARACTER SET utf8mb4
--;
SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (1,2,3)
) AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish' OR wp_posts.post_status = 'private')))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10
--;
SELECT FOUND_ROWS()
--;
SELECT p.ID, p.* FROM $wpdb->posts AS p
--;
SELECT  t.term_id, tr.object_id FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id WHERE tt.taxonomy IN ('category', 'post_tag', 'post_format') AND tr.object_id IN (1, 5) ORDER BY t.name ASC
--;
SELECT post_id, meta_key, meta_value FROM wp_postmeta WHERE post_id IN (1,2) ORDER BY meta_id ASC
--;
SELECT YEAR(post_date) AS `year`, MONTH(post_date) AS `month`, count(ID) as posts FROM wp_posts  WHERE post_type = 'post' AND post_status = 'publish' GROUP BY YEAR(post_date), MONTH(post_date) ORDER BY post_date DESC
--;
SELECT comment_approved, COUNT( * ) AS total FROM wp_comments GROUP BY comment_approved
--;
SELECT autoload, COUNT(*) FROM wp_options WHERE option_name LIKE '\_site\_transient\_%' AND option_name NOT LIKE '%x%' GROUP BY autoload
--;
SELECT wp_users.* FROM wp_users INNER JOIN wp_usermeta ON ( wp_users.ID = wp_usermeta.user_id ) WHERE 1=1 AND ( ( ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"administrator\"%' ) ) ) ORDER BY user_login ASC
--;
DELETE a, b FROM wp_options a, wp_options b
			WHERE a.option_name LIKE '\\_transient\\_%'
			AND a.option_name NOT LIKE '\\_transient\\_timeout_%'
			AND b.option_name = CONCAT( '_transient_timeout_', SUBSTRING( a.option_name, 12 ) )
			AND b.option_value < 1700000000
--;
SELECT DISTINCT meta_key FROM wp_postmeta WHERE meta_key NOT BETWEEN '_' AND '_z' HAVING meta_key NOT LIKE '\\_%' ORDER BY meta_key LIMIT 30
--;
SELECT ID, post_name, post_parent, post_type FROM wp_posts WHERE post_name IN ('sample-page') AND post_type IN ('page','attachment')
--;
ALTER TABLE wp_users ADD COLUMN `user_activation_key` varchar(255) NOT NULL default ''
--;
ALTER TABLE wp_options CHANGE COLUMN `option_name` option_name varchar(191) NOT NULL default ''
--;
ALTER TABLE wp_comments ADD KEY `comment_author_email` (`comment_author_email`(10))
--;
SHOW VARIABLES LIKE 'character\_set\_%'
--;
SHOW INDEX FROM wp_posts;
--;
SELECT CAST(wp_postmeta.meta_value AS SIGNED) + 0 AS v FROM wp_postmeta ORDER BY wp_postmeta.meta_value+0 DESC, RAND() LIMIT 5
--;
SELECT comment_ID FROM wp_comments WHERE ( ( comment_approved = '1' OR ( user_id = 1 AND comment_approved = '0' ) ) ) AND comment_post_ID = 1 AND comment_parent = 0 ORDER BY comment_date_gmt ASC, comment_ID ASC
--;
SELECT DISTINCT YEAR( post_date ) AS year, MONTH( post_date ) AS month FROM wp_posts WHERE post_type = 'post' ORDER BY post_date DESC
--;
SELECT u.ID FROM wp_users u WHERE u.user_login = 'admin' AND u.user_pass = MD5('x') OR u.user_email REGEXP '^a.*@'
--;
REPLACE INTO wp_woocommerce_sessions (session_key, session_value, session_expiry) VALUES ('t_1', 'a:0:{}', UNIX_TIMESTAMP() + 60)
--;
SELECT GET_LOCK('wp-lock', 0)
--;
SHOW TABLE STATUS
--;
OPTIMIZE TABLE wp_posts, wp_options
--;
CHECK TABLE wp_posts EXTENDED
--;
SELECT table_name AS "table", ROUND((data_length + index_length) / 1024 / 1024, 2) "size" FROM information_schema.TABLES WHERE table_schema = DATABASE() ORDER BY (data_length + index_length) DESC

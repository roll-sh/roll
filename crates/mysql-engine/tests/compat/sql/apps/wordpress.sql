CREATE DATABASE `wordpress`;
s1: SET NAMES utf8mb4;
s1: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s1: SELECT @@SESSION.sql_mode;
s1: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s1: USE `wordpress`;
s1: SELECT option_value FROM wp_options WHERE option_name = 'siteurl';
s1: DESCRIBE wp_users;
s1: DESCRIBE wp_usermeta;
s1: DESCRIBE wp_posts;
s1: DESCRIBE wp_comments;
s1: DESCRIBE wp_links;
s1: DESCRIBE wp_options;
s1: DESCRIBE wp_postmeta;
s1: DESCRIBE wp_terms;
s1: DESCRIBE wp_term_taxonomy;
s1: DESCRIBE wp_term_relationships;
s1: DESCRIBE wp_termmeta;
s1: DESCRIBE wp_commentmeta;
s1: SELECT option_value FROM wp_options WHERE option_name = 'siteurl' LIMIT 1;
s1: SELECT option_value FROM wp_options WHERE option_name = 'siteurl' LIMIT 1;
s1: SELECT option_value FROM wp_options WHERE option_name = 'siteurl';
s1: DESCRIBE wp_users;
s1: DESCRIBE wp_usermeta;
s1: DESCRIBE wp_posts;
s1: DESCRIBE wp_comments;
s1: DESCRIBE wp_links;
s1: DESCRIBE wp_options;
s1: DESCRIBE wp_postmeta;
s1: DESCRIBE wp_terms;
s1: DESCRIBE wp_term_taxonomy;
s1: DESCRIBE wp_term_relationships;
s1: DESCRIBE wp_termmeta;
s1: DESCRIBE wp_commentmeta;
s1: DESCRIBE wp_users;
s1: DESCRIBE wp_usermeta;
s1: DESCRIBE wp_posts;
s1: DESCRIBE wp_comments;
s1: DESCRIBE wp_links;
s1: DESCRIBE wp_options;
s1: DESCRIBE wp_postmeta;
s1: DESCRIBE wp_terms;
s1: DESCRIBE wp_term_taxonomy;
s1: DESCRIBE wp_term_relationships;
s1: DESCRIBE wp_termmeta;
s1: DESCRIBE wp_commentmeta;
s1: DESCRIBE wp_users;
s1: DESCRIBE wp_usermeta;
s1: DESCRIBE wp_termmeta;
s1: DESCRIBE wp_terms;
s1: DESCRIBE wp_term_taxonomy;
s1: DESCRIBE wp_term_relationships;
s1: DESCRIBE wp_commentmeta;
s1: DESCRIBE wp_comments;
s1: DESCRIBE wp_links;
s1: DESCRIBE wp_options;
s1: DESCRIBE wp_postmeta;
s1: DESCRIBE wp_posts;
s1: CREATE TABLE wp_users (
	ID bigint(20) unsigned NOT NULL auto_increment,
	user_login varchar(60) NOT NULL default '',
	user_pass varchar(255) NOT NULL default '',
	user_nicename varchar(50) NOT NULL default '',
	user_email varchar(100) NOT NULL default '',
	user_url varchar(100) NOT NULL default '',
	user_registered datetime NOT NULL default '0000-00-00 00:00:00',
	user_activation_key varchar(255) NOT NULL default '',
	user_status int(11) NOT NULL default '0',
	display_name varchar(250) NOT NULL default '',
	PRIMARY KEY  (ID),
	KEY user_login_key (user_login),
	KEY user_nicename (user_nicename),
	KEY user_email (user_email)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_usermeta (
	umeta_id bigint(20) unsigned NOT NULL auto_increment,
	user_id bigint(20) unsigned NOT NULL default '0',
	meta_key varchar(255) default NULL,
	meta_value longtext,
	PRIMARY KEY  (umeta_id),
	KEY user_id (user_id),
	KEY meta_key (meta_key(191))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_termmeta (
	meta_id bigint(20) unsigned NOT NULL auto_increment,
	term_id bigint(20) unsigned NOT NULL default '0',
	meta_key varchar(255) default NULL,
	meta_value longtext,
	PRIMARY KEY  (meta_id),
	KEY term_id (term_id),
	KEY meta_key (meta_key(191))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_terms (
 term_id bigint(20) unsigned NOT NULL auto_increment,
 name varchar(200) NOT NULL default '',
 slug varchar(200) NOT NULL default '',
 term_group bigint(10) NOT NULL default 0,
 PRIMARY KEY  (term_id),
 KEY slug (slug(191)),
 KEY name (name(191))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_term_taxonomy (
 term_taxonomy_id bigint(20) unsigned NOT NULL auto_increment,
 term_id bigint(20) unsigned NOT NULL default 0,
 taxonomy varchar(32) NOT NULL default '',
 description longtext NOT NULL,
 parent bigint(20) unsigned NOT NULL default 0,
 count bigint(20) NOT NULL default 0,
 PRIMARY KEY  (term_taxonomy_id),
 UNIQUE KEY term_id_taxonomy (term_id,taxonomy),
 KEY taxonomy (taxonomy)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_term_relationships (
 object_id bigint(20) unsigned NOT NULL default 0,
 term_taxonomy_id bigint(20) unsigned NOT NULL default 0,
 term_order int(11) NOT NULL default 0,
 PRIMARY KEY  (object_id,term_taxonomy_id),
 KEY term_taxonomy_id (term_taxonomy_id)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_commentmeta (
	meta_id bigint(20) unsigned NOT NULL auto_increment,
	comment_id bigint(20) unsigned NOT NULL default '0',
	meta_key varchar(255) default NULL,
	meta_value longtext,
	PRIMARY KEY  (meta_id),
	KEY comment_id (comment_id),
	KEY meta_key (meta_key(191))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_comments (
	comment_ID bigint(20) unsigned NOT NULL auto_increment,
	comment_post_ID bigint(20) unsigned NOT NULL default '0',
	comment_author tinytext NOT NULL,
	comment_author_email varchar(100) NOT NULL default '',
	comment_author_url varchar(200) NOT NULL default '',
	comment_author_IP varchar(100) NOT NULL default '',
	comment_date datetime NOT NULL default '0000-00-00 00:00:00',
	comment_date_gmt datetime NOT NULL default '0000-00-00 00:00:00',
	comment_content text NOT NULL,
	comment_karma int(11) NOT NULL default '0',
	comment_approved varchar(20) NOT NULL default '1',
	comment_agent varchar(255) NOT NULL default '',
	comment_type varchar(20) NOT NULL default 'comment',
	comment_parent bigint(20) unsigned NOT NULL default '0',
	user_id bigint(20) unsigned NOT NULL default '0',
	PRIMARY KEY  (comment_ID),
	KEY comment_post_ID (comment_post_ID),
	KEY comment_approved_date_gmt (comment_approved,comment_date_gmt),
	KEY comment_date_gmt (comment_date_gmt),
	KEY comment_parent (comment_parent),
	KEY comment_author_email (comment_author_email(10))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_links (
	link_id bigint(20) unsigned NOT NULL auto_increment,
	link_url varchar(255) NOT NULL default '',
	link_name varchar(255) NOT NULL default '',
	link_image varchar(255) NOT NULL default '',
	link_target varchar(25) NOT NULL default '',
	link_description varchar(255) NOT NULL default '',
	link_visible varchar(20) NOT NULL default 'Y',
	link_owner bigint(20) unsigned NOT NULL default '1',
	link_rating int(11) NOT NULL default '0',
	link_updated datetime NOT NULL default '0000-00-00 00:00:00',
	link_rel varchar(255) NOT NULL default '',
	link_notes mediumtext NOT NULL,
	link_rss varchar(255) NOT NULL default '',
	PRIMARY KEY  (link_id),
	KEY link_visible (link_visible)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_options (
	option_id bigint(20) unsigned NOT NULL auto_increment,
	option_name varchar(191) NOT NULL default '',
	option_value longtext NOT NULL,
	autoload varchar(20) NOT NULL default 'yes',
	PRIMARY KEY  (option_id),
	UNIQUE KEY option_name (option_name),
	KEY autoload (autoload)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_postmeta (
	meta_id bigint(20) unsigned NOT NULL auto_increment,
	post_id bigint(20) unsigned NOT NULL default '0',
	meta_key varchar(255) default NULL,
	meta_value longtext,
	PRIMARY KEY  (meta_id),
	KEY post_id (post_id),
	KEY meta_key (meta_key(191))
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: CREATE TABLE wp_posts (
	ID bigint(20) unsigned NOT NULL auto_increment,
	post_author bigint(20) unsigned NOT NULL default '0',
	post_date datetime NOT NULL default '0000-00-00 00:00:00',
	post_date_gmt datetime NOT NULL default '0000-00-00 00:00:00',
	post_content longtext NOT NULL,
	post_title text NOT NULL,
	post_excerpt text NOT NULL,
	post_status varchar(20) NOT NULL default 'publish',
	comment_status varchar(20) NOT NULL default 'open',
	ping_status varchar(20) NOT NULL default 'open',
	post_password varchar(255) NOT NULL default '',
	post_name varchar(200) NOT NULL default '',
	to_ping text NOT NULL,
	pinged text NOT NULL,
	post_modified datetime NOT NULL default '0000-00-00 00:00:00',
	post_modified_gmt datetime NOT NULL default '0000-00-00 00:00:00',
	post_content_filtered longtext NOT NULL,
	post_parent bigint(20) unsigned NOT NULL default '0',
	guid varchar(255) NOT NULL default '',
	menu_order int(11) NOT NULL default '0',
	post_type varchar(20) NOT NULL default 'post',
	post_mime_type varchar(100) NOT NULL default '',
	comment_count bigint(20) NOT NULL default '0',
	PRIMARY KEY  (ID),
	KEY post_name (post_name(191)),
	KEY type_status_date (post_type,post_status,post_date,ID),
	KEY post_parent (post_parent),
	KEY post_author (post_author),
	KEY type_status_author (post_type,post_status,post_author)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci;
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('cron', 'long text of 208', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: SHOW FULL COLUMNS FROM `wp_options`;
s1: UPDATE `wp_options` SET `option_value` = 'long text of 389', `autoload` = 'on' WHERE `option_name` = 'cron';
s1: UPDATE `wp_options` SET `option_value` = 'long text of 569', `autoload` = 'on' WHERE `option_name` = 'cron';
s1: SELECT option_name FROM wp_options WHERE option_name in ( 'siteurl', 'home', 'blogname', 'blogdescription', 'users_can_register', 'admin_email', 'start_of_week', 'use_balanceTags', 'use_smilies', 'require_name_email', 'comments_notify', 'posts_per_rss', 'rss_use_excerpt', 'mailserver_url', 'mailserver_login', 'mailserver_pass', 'mailserver_port', 'default_category', 'default_comment_status', 'default_ping_status', 'default_pingback_flag', 'posts_per_page', 'date_format', 'time_format', 'links_updated_date_format', 'comment_moderation', 'moderation_notify', 'permalink_structure', 'rewrite_rules', 'hack_file', 'blog_charset', 'moderation_keys', 'active_plugins', 'category_base', 'ping_sites', 'comment_max_links', 'gmt_offset', 'default_email_category', 'recently_edited', 'template', 'stylesheet', 'comment_registration', 'html_type', 'use_trackback', 'default_role', 'db_version', 'uploads_use_yearmonth_folders', 'upload_path', 'blog_public', 'default_link_category', 'show_on_front', 'tag_base', 'show_avatars', 'avatar_rating', 'upload_url_path', 'thumbnail_size_w', 'thumbnail_size_h', 'thumbnail_crop', 'medium_size_w', 'medium_size_h', 'avatar_default', 'large_size_w', 'large_size_h', 'image_default_link_type', 'image_default_size', 'image_default_align', 'close_comments_for_old_posts', 'close_comments_days_old', 'thread_comments', 'thread_comments_depth', 'page_comments', 'comments_per_page', 'default_comments_page', 'comment_order', 'sticky_posts', 'widget_categories', 'widget_text', 'widget_rss', 'uninstall_plugins', 'timezone_string', 'page_for_posts', 'page_on_front', 'default_post_format', 'link_manager_enabled', 'finished_splitting_shared_terms', 'site_icon', 'medium_large_size_w', 'medium_large_size_h', 'wp_page_for_privacy_policy', 'show_comments_cookies_opt_in', 'admin_email_lifespan', 'disallowed_keys', 'comment_previously_approved', 'auto_plugin_theme_update_emails', 'auto_update_core_dev', 'auto_update_core_minor', 'auto_update_core_major', 'wp_force_deactivated_plugins', 'wp_attachment_pages_enabled', 'wp_notes_notify', 'wp_random_base', 'initial_db_version' );
s1: INSERT INTO wp_options (option_name, option_value, autoload) VALUES ('siteurl', 'http://127.0.0.1:8181', 'on'), ('home', 'http://127.0.0.1:8181', 'on'), ('blogname', 'My Site', 'on'), ('blogdescription', '', 'on'), ('users_can_register', '0', 'on'), ('admin_email', 'you@example.com', 'on'), ('start_of_week', '1', 'on'), ('use_balanceTags', '0', 'on'), ('use_smilies', '1', 'on'), ('require_name_email', '1', 'on'), ('comments_notify', '1', 'on'), ('posts_per_rss', '10', 'on'), ('rss_use_excerpt', '0', 'on'), ('mailserver_url', 'mail.example.com', 'on'), ('mailserver_login', 'login@example.com', 'on'), ('mailserver_pass', '', 'on'), ('mailserver_port', '110', 'on'), ('default_category', '1', 'on'), ('default_comment_status', 'open', 'on'), ('default_ping_status', 'open', 'on'), ('default_pingback_flag', '1', 'on'), ('posts_per_page', '10', 'on'), ('date_format', 'F j, Y', 'on'), ('time_format', 'g:i a', 'on'), ('links_updated_date_format', 'F j, Y g:i a', 'on'), ('comment_moderation', '0', 'on'), ('moderation_notify', '1', 'on'), ('permalink_structure', '', 'on'), ('rewrite_rules', '', 'on'), ('hack_file', '0', 'on'), ('blog_charset', 'UTF-8', 'on'), ('moderation_keys', '', 'off'), ('active_plugins', 'a:0:{}', 'on'), ('category_base', '', 'on'), ('ping_sites', 'https://rpc.pingomatic.com/', 'on'), ('comment_max_links', '2', 'on'), ('gmt_offset', '0', 'on'), ('default_email_category', '1', 'on'), ('recently_edited', '', 'off'), ('template', 'ipsum', 'on'), ('stylesheet', 'ipsum', 'on'), ('comment_registration', '0', 'on'), ('html_type', 'text/html', 'on'), ('use_trackback', '0', 'on'), ('default_role', 'subscriber', 'on'), ('db_version', '64486', 'on'), ('uploads_use_yearmonth_folders', '1', 'on'), ('upload_path', '', 'on'), ('blog_public', '1', 'on'), ('default_link_category', '2', 'on'), ('show_on_front', 'posts', 'on'), ('tag_base', '', 'on'), ('show_avatars', '1', 'on'), ('avatar_rating', 'G', 'on'), ('upload_url_path', '', 'on'), ('thumbnail_size_w', '150', 'on'), ('thumbnail_size_h', '150', 'on'), ('thumbnail_crop', '1', 'on'), ('medium_size_w', '300', 'on'), ('medium_size_h', '300', 'on'), ('avatar_default', 'mystery', 'on'), ('large_size_w', '1024', 'on'), ('large_size_h', '1024', 'on'), ('image_default_link_type', 'none', 'on'), ('image_default_size', '', 'on'), ('image_default_align', '', 'on'), ('close_comments_for_old_posts', '0', 'on'), ('close_comments_days_old', '14', 'on'), ('thread_comments', '1', 'on'), ('thread_comments_depth', '5', 'on'), ('page_comments', '0', 'on'), ('comments_per_page', '50', 'on'), ('default_comments_page', 'newest', 'on'), ('comment_order', 'asc', 'on'), ('sticky_posts', 'a:0:{}', 'on'), ('widget_categories', 'a:0:{}', 'on'), ('widget_text', 'a:0:{}', 'on'), ('widget_rss', 'a:0:{}', 'on'), ('uninstall_plugins', 'a:0:{}', 'off'), ('timezone_string', '', 'on'), ('page_for_posts', '0', 'on'), ('page_on_front', '0', 'on'), ('default_post_format', '0', 'on'), ('link_manager_enabled', '0', 'on'), ('finished_splitting_shared_terms', '1', 'on'), ('site_icon', '0', 'on'), ('medium_large_size_w', '768', 'on'), ('medium_large_size_h', '0', 'on'), ('wp_page_for_privacy_policy', '0', 'on'), ('show_comments_cookies_opt_in', '1', 'on'), ('admin_email_lifespan', '1813827130', 'on'), ('disallowed_keys', '', 'off'), ('comment_previously_approved', '1', 'on'), ('auto_plugin_theme_update_emails', 'a:0:{}', 'off'), ('auto_update_core_dev', 'enabled', 'on'), ('auto_update_core_minor', 'enabled', 'on'), ('auto_update_core_major', 'enabled', 'on'), ('wp_force_deactivated_plugins', 'a:0:{}', 'on'), ('wp_attachment_pages_enabled', '0', 'on'), ('wp_notes_notify', '1', 'on'), ('wp_random_base', '', 'on'), ('initial_db_version', '64486', 'on');
s1: SELECT autoload FROM wp_options WHERE option_name = 'blodotgsping_url';
s1: SELECT autoload FROM wp_options WHERE option_name = 'bodyterminator';
s1: DELETE FROM wp_options WHERE option_name REGEXP '^rss_[0-9a-f]{32}(_ts)?$';
s1: DELETE a, b FROM wp_options a, wp_options b
			WHERE a.option_name LIKE '\\_transient\\_%'
			AND a.option_name NOT LIKE '\\_transient\\_timeout\\_%'
			AND b.option_name = CONCAT( '_transient_timeout_', SUBSTRING( a.option_name, 12 ) )
			AND b.option_value < 1798275130;
s1: DELETE a, b FROM wp_options a, wp_options b
				WHERE a.option_name LIKE '\\_site\\_transient\\_%'
				AND a.option_name NOT LIKE '\\_site\\_transient\\_timeout\\_%'
				AND b.option_name = CONCAT( '_site_transient_timeout_', SUBSTRING( a.option_name, 17 ) )
				AND b.option_value < 1798275130;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('wp_user_roles', 'long text of 3399', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: SELECT autoload FROM wp_options WHERE option_name = 'blogname' LIMIT 1;
s1: UPDATE `wp_options` SET `option_value` = 'T' WHERE `option_name` = 'blogname';
s1: SELECT autoload FROM wp_options WHERE option_name = 'admin_email' LIMIT 1;
s1: UPDATE `wp_options` SET `option_value` = 'r@x.io' WHERE `option_name` = 'admin_email';
s1: UPDATE `wp_options` SET `option_value` = '1' WHERE `option_name` = 'blog_public';
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('fresh_site', '1', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: SELECT * FROM wp_users WHERE user_login = 'root' LIMIT 1;
s1: SELECT * FROM wp_users WHERE user_login = 'root' LIMIT 1;
s1: SELECT ID FROM wp_users WHERE user_nicename = 'root' AND user_login != 'root' LIMIT 1;
s1: SELECT * FROM wp_users WHERE user_email = 'r@x.io' LIMIT 1;
s1: SHOW FULL COLUMNS FROM `wp_users`;
s1: INSERT INTO `wp_users` (`user_pass`, `user_nicename`, `user_email`, `user_url`, `user_registered`, `user_activation_key`, `display_name`, `user_login`) VALUES ('$wp$2y$12$jx1ppzyjIQ9Bq4dJI487F.KA/TMVnCIFTyfLYqX40fmfpP/Eu16Ri', 'root', 'r@x.io', '', '2026-12-26 08:52:11', '', 'root', 'root');
s1: SELECT * FROM wp_users WHERE ID = '1' LIMIT 1;
s1: SELECT user_id, meta_key, meta_value FROM wp_usermeta WHERE user_id IN (1) ORDER BY umeta_id ASC;
s1: SHOW FULL COLUMNS FROM `wp_usermeta`;
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'nickname', 'root');
s1: SELECT user_id, meta_key, meta_value FROM wp_usermeta WHERE user_id IN (1) ORDER BY umeta_id ASC;
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'first_name', '');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'last_name', '');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'description', '');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'rich_editing', 'true');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'syntax_highlighting', 'true');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'infinite_scrolling', 'true');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'comment_shortcuts', 'false');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'admin_color', 'modern');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'use_ssl', '0');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'show_admin_bar_front', 'true');
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'locale', '');
s1: SELECT umeta_id FROM wp_usermeta WHERE meta_key = 'wp_capabilities' AND user_id = 1;
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'wp_capabilities', 'a:1:{s:10:\"subscriber\";b:1;}');
s1: SELECT umeta_id FROM wp_usermeta WHERE meta_key = 'wp_user_level' AND user_id = 1;
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'wp_user_level', '0');
s1: SELECT COUNT(ID) as c FROM wp_users;
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('user_count', '1', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: SELECT * FROM wp_users WHERE ID = '1' LIMIT 1;
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'dismissed_wp_pointers', '');
s1: UPDATE `wp_usermeta` SET `meta_value` = 'a:1:{s:13:\"administrator\";b:1;}' WHERE `user_id` = 1 AND `meta_key` = 'wp_capabilities';
s1: UPDATE `wp_usermeta` SET `meta_value` = '10' WHERE `user_id` = 1 AND `meta_key` = 'wp_user_level';
s1: SELECT ID FROM wp_users WHERE user_nicename = 'root' AND user_login != 'root' LIMIT 1;
s1: UPDATE `wp_users` SET `user_pass` = '$wp$2y$12$jx1ppzyjIQ9Bq4dJI487F.KA/TMVnCIFTyfLYqX40fmfpP/Eu16Ri', `user_nicename` = 'root', `user_email` = 'r@x.io', `user_url` = 'http://127.0.0.1:8181', `user_registered` = '2026-12-26 08:52:11', `user_activation_key` = '', `display_name` = 'root' WHERE `ID` = 1;
s1: SHOW FULL COLUMNS FROM `wp_terms`;
s1: INSERT INTO `wp_terms` (`term_id`, `name`, `slug`, `term_group`) VALUES (1, 'Uncategorized', 'uncategorized', 0);
s1: SHOW FULL COLUMNS FROM `wp_term_taxonomy`;
s1: INSERT INTO `wp_term_taxonomy` (`term_id`, `taxonomy`, `description`, `parent`, `count`) VALUES (1, 'category', '', 0, 1);
s1: SHOW FULL COLUMNS FROM `wp_posts`;
s1: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_excerpt`, `post_title`, `post_name`, `post_modified`, `post_modified_gmt`, `guid`, `comment_count`, `to_ping`, `pinged`, `post_content_filtered`) VALUES (1, '2026-12-26 08:52:11', '2026-12-26 08:52:11', '<!-- wp:paragraph -->\n<p>Welcome to WordPress. This is your first post. Edit or delete it, then start writing!</p>\n<!-- /wp:paragraph -->', '', 'Hello world!', 'hello-world', '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'http://127.0.0.1:8181/?p=1', 1, '', '', '');
s1: INSERT INTO `wp_term_relationships` (`term_taxonomy_id`, `object_id`) VALUES (1, 1);
s1: SHOW FULL COLUMNS FROM `wp_comments`;
s1: INSERT INTO `wp_comments` (`comment_post_ID`, `comment_author`, `comment_author_email`, `comment_author_url`, `comment_date`, `comment_date_gmt`, `comment_content`, `comment_type`) VALUES (1, 'A WordPress Commenter', 'wapuu@wordpress.example', 'https://wordpress.org/', '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'long text of 217', 'comment');
s1: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_excerpt`, `comment_status`, `post_title`, `post_name`, `post_modified`, `post_modified_gmt`, `guid`, `post_type`, `to_ping`, `pinged`, `post_content_filtered`) VALUES (1, '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'long text of 1379', '', 'closed', 'Sample Page', 'sample-page', '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'http://127.0.0.1:8181/?page_id=2', 'page', '', '', '');
s1: SHOW FULL COLUMNS FROM `wp_postmeta`;
s1: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (2, '_wp_page_template', 'default');
s1: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_excerpt`, `comment_status`, `post_title`, `post_name`, `post_modified`, `post_modified_gmt`, `guid`, `post_type`, `post_status`, `to_ping`, `pinged`, `post_content_filtered`) VALUES (1, '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'long text of 5643', '', 'closed', 'Privacy Policy', 'privacy-policy', '2026-12-26 08:52:11', '2026-12-26 08:52:11', 'http://127.0.0.1:8181/?page_id=3', 'page', 'draft', '', '', '');
s1: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (3, '_wp_page_template', 'default');
s1: UPDATE `wp_options` SET `option_value` = '3' WHERE `option_name` = 'wp_page_for_privacy_policy';
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_block', 'long text of 928', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('sidebars_widgets', 'long text of 218', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s1: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'show_welcome_panel', '1');
s1: UPDATE `wp_options` SET `option_value` = '/%year%/%monthnum%/%day%/%postname%/' WHERE `option_name` = 'permalink_structure';
s1: SELECT ID, post_name, post_parent, post_type
		FROM wp_posts
		WHERE post_name IN ('random')
		AND post_type IN ('page','attachment')
		ORDER BY
			post_status = 'publish' DESC,
			post_status IN ('draft', 'pending', 'auto-draft') ASC, ID ASC;
s1: UPDATE `wp_options` SET `option_value` = 'long text of 8856' WHERE `option_name` = 'rewrite_rules';
s1: SELECT ID, post_name, post_parent, post_type
		FROM wp_posts
		WHERE post_name IN ('hello-world')
		AND post_type IN ('post','attachment')
		ORDER BY
			post_status = 'publish' DESC,
			post_status IN ('draft', 'pending', 'auto-draft') ASC, ID ASC;
s1: SELECT * FROM wp_posts WHERE ID = 1 LIMIT 1;
s1: UPDATE `wp_options` SET `option_value` = '/index.php/%year%/%monthnum%/%day%/%postname%/' WHERE `option_name` = 'permalink_structure';
s1: UPDATE `wp_options` SET `option_value` = 'long text of 9548' WHERE `option_name` = 'rewrite_rules';
s1: UPDATE `wp_options` SET `option_value` = '' WHERE `option_name` = 'permalink_structure';
s1: UPDATE `wp_options` SET `option_value` = '' WHERE `option_name` = 'rewrite_rules';
s1 leaves;
s2: SET NAMES utf8mb4;
s2: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s2: SELECT @@SESSION.sql_mode;
s2: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s2: USE `wordpress`;
s2: SELECT option_name, option_value FROM wp_options WHERE autoload IN ( 'yes', 'on', 'auto-on', 'auto' );
s2: SHOW FULL COLUMNS FROM `wp_options`;
s2: UPDATE `wp_options` SET `option_value` = 'long text of 759', `autoload` = 'on' WHERE `option_name` = 'cron';
s2: UPDATE `wp_options` SET `option_value` = 'long text of 949', `autoload` = 'on' WHERE `option_name` = 'cron';
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_pages', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_calendar', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_archives', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_media_audio', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_media_image', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_media_gallery', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_media_video', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_meta', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_search', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_recent-posts', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_recent-comments', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_tag_cloud', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_nav_menu', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('widget_custom_html', 'a:1:{s:12:\"_multiwidget\";i:1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SELECT option_name, option_value FROM wp_options WHERE option_name IN ('_transient_wp_core_block_css_files','_transient_timeout_wp_core_block_css_files');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_wp_core_block_css_files', 'long text of 25664', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: UPDATE `wp_options` SET `option_value` = 'long text of 1141', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: UPDATE `wp_options` SET `option_value` = 'long text of 1321', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SELECT option_name, option_value FROM wp_options WHERE option_name IN ('_site_transient_wp_theme_files_patterns-5745bc44553ffe775622ee3b0fe68c5c','_site_transient_timeout_wp_theme_files_patterns-5745bc44553ffe775622ee3b0fe68c5c');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_timeout_wp_theme_files_patterns-5745bc44553ffe775622ee3b0fe68c5c', '1798276936', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_wp_theme_files_patterns-5745bc44553ffe775622ee3b0fe68c5c', 'long text of 22876', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category') AND t.term_id IN ( 1 )
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT t.*, tt.* FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id WHERE t.term_id IN (1);
s2: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name = 'post-1' AND wp_posts.ID NOT IN (0) AND wp_posts.post_type IN ('post', 'page', 'attachment') AND ((wp_posts.post_status = 'trash'))
					 
					 ORDER BY wp_posts.post_date DESC;
s2: SELECT post_name FROM wp_posts WHERE post_name = 'post-1' AND post_type = 'post' AND ID != 0 LIMIT 1;
s2: SHOW FULL COLUMNS FROM `wp_posts`;
s2: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (0, '2026-12-26 08:52:17', '2026-12-26 08:52:17', 'body 1', '', 'Post 1', '', 'publish', 'post', 'open', 'open', '', 'post-1', '', '', '2026-12-26 08:52:17', '2026-12-26 08:52:17', 0, 0, '', '');
s2: SELECT * FROM wp_posts WHERE ID = 4 LIMIT 1;
s2: SELECT DISTINCT t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('category') AND tr.object_id IN (4);
s2: SELECT term_taxonomy_id FROM wp_term_relationships WHERE object_id = 4 AND term_taxonomy_id = 1;
s2: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (4, 1);
s2: SELECT COUNT(*) FROM wp_term_relationships, wp_posts WHERE wp_posts.ID = wp_term_relationships.object_id AND post_status IN ('publish') AND post_type IN ('post') AND term_taxonomy_id = 1;
s2: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 1;
s2: SELECT term_id, taxonomy FROM wp_term_taxonomy WHERE term_taxonomy_id IN (1);
s2: SELECT DISTINCT t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('post_tag') AND tr.object_id IN (4);
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.slug IN ('a')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.name IN ('a')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.name IN ('a') AND tt.parent = '0'
			 ORDER BY t.name ASC;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE t.slug IN ('a')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE t.name IN ('a')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SHOW FULL COLUMNS FROM `wp_terms`;
s2: INSERT INTO `wp_terms` (`name`, `slug`, `term_group`) VALUES ('a', 'a', 0);
s2: SELECT tt.term_taxonomy_id FROM wp_term_taxonomy AS tt INNER JOIN wp_terms AS t ON tt.term_id = t.term_id WHERE tt.taxonomy = 'post_tag' AND t.term_id = 2;
s2: SHOW FULL COLUMNS FROM `wp_term_taxonomy`;
s2: INSERT INTO `wp_term_taxonomy` (`term_id`, `taxonomy`, `description`, `parent`, `count`) VALUES (2, 'post_tag', '', 0, 0);
s2: SELECT t.term_id, t.slug, tt.term_taxonomy_id, tt.taxonomy FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON ( tt.term_id = t.term_id ) WHERE t.slug = 'a' AND tt.parent = 0 AND tt.taxonomy = 'post_tag' AND t.term_id < 2 AND tt.term_taxonomy_id != 2;
s2: SELECT term_taxonomy_id FROM wp_term_relationships WHERE object_id = 4 AND term_taxonomy_id = 2;
s2: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (4, 2);
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.slug IN ('b')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.name IN ('b')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.name IN ('b') AND tt.parent = '0'
			 ORDER BY t.name ASC;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE t.slug IN ('b')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE t.name IN ('b')
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s2: INSERT INTO `wp_terms` (`name`, `slug`, `term_group`) VALUES ('b', 'b', 0);
s2: SELECT tt.term_taxonomy_id FROM wp_term_taxonomy AS tt INNER JOIN wp_terms AS t ON tt.term_id = t.term_id WHERE tt.taxonomy = 'post_tag' AND t.term_id = 3;
s2: INSERT INTO `wp_term_taxonomy` (`term_id`, `taxonomy`, `description`, `parent`, `count`) VALUES (3, 'post_tag', '', 0, 0);
s2: SELECT t.term_id, t.slug, tt.term_taxonomy_id, tt.taxonomy FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON ( tt.term_id = t.term_id ) WHERE t.slug = 'b' AND tt.parent = 0 AND tt.taxonomy = 'post_tag' AND t.term_id < 3 AND tt.term_taxonomy_id != 3;
s2: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (4, 3);
s2: SELECT COUNT(*) FROM wp_term_relationships, wp_posts WHERE wp_posts.ID = wp_term_relationships.object_id AND post_status IN ('publish') AND post_type IN ('post') AND term_taxonomy_id = 2;
s2: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 2;
s2: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 3;
s2: SELECT term_id, taxonomy FROM wp_term_taxonomy WHERE term_taxonomy_id IN (2, 3);
s2: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=4' WHERE `ID` = 4;
s2: SELECT DISTINCT t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('category') AND tr.object_id IN (4)
			 ORDER BY t.name ASC;
s2: SELECT t.*, tt.* FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id WHERE t.term_id IN (1);
s2: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 1;
s2: SELECT DISTINCT t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('post_tag') AND tr.object_id IN (4)
			 ORDER BY t.name ASC;
s2: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 2;
s2: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 3;
s2: SELECT 1 as test FROM wp_posts WHERE post_type = 'post' AND post_status = 'publish' LIMIT 1;
s2: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('wp_calendar_block_has_published_posts', '1', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s2: UPDATE `wp_options` SET `option_value` = '0', `autoload` = 'off' WHERE `option_name` = 'fresh_site';
s2: SELECT COUNT(*) FROM wp_postmeta WHERE meta_key = '_pingme' AND post_id = 4;
s2: SHOW FULL COLUMNS FROM `wp_postmeta`;
s2: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (4, '_pingme', '1');
s2: SELECT COUNT(*) FROM wp_postmeta WHERE meta_key = '_encloseme' AND post_id = 4;
s2: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (4, '_encloseme', '1');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: UPDATE `wp_options` SET `option_value` = 'long text of 1451', `autoload` = 'on' WHERE `option_name` = 'cron';
s2 leaves;
s3: SET NAMES utf8mb4;
s3: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s3: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s3: USE `wordpress`;
s3: SELECT option_name, option_value FROM wp_options WHERE autoload IN ( 'yes', 'on', 'auto-on', 'auto' );
s3: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category') AND t.term_id IN ( 1 )
			 ORDER BY t.term_id ASC
			 LIMIT 1;
s3: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name = 'post-2' AND wp_posts.ID NOT IN (0) AND wp_posts.post_type IN ('post', 'page', 'attachment') AND ((wp_posts.post_status = 'trash'))
					 
					 ORDER BY wp_posts.post_date DESC;
s3: SELECT post_name FROM wp_posts WHERE post_name = 'post-2' AND post_type = 'post' AND ID != 0 LIMIT 1;
s3: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (0, '2026-12-26 08:52:20', '2026-12-26 08:52:20', 'body 2', '', 'Post 2', '', 'publish', 'post', 'open', 'open', '', 'post-2', '', '', '2026-12-26 08:52:20', '2026-12-26 08:52:20', 0, 0, '', '');
s3: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (5, 1);
s3: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 1;
s3: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (5, 2);
s3: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (5, 3);
s3: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 2;
s3: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 3;
s3: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=5' WHERE `ID` = 5;
s3: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 1;
s3: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 2;
s3: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 3;
s3: SELECT 1 as test FROM wp_posts WHERE post_type = 'post' AND post_status = 'publish' LIMIT 1;
s3: UPDATE `wp_options` SET `option_value` = '1' WHERE `option_name` = 'wp_calendar_block_has_published_posts';
s3: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (5, '_pingme', '1');
s3: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (5, '_encloseme', '1');
s3 leaves;
s4: SET NAMES utf8mb4;
s4: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s4: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s4: USE `wordpress`;
s4: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (0, '2026-12-26 08:52:23', '2026-12-26 08:52:23', 'body 3', '', 'Post 3', '', 'publish', 'post', 'open', 'open', '', 'post-3', '', '', '2026-12-26 08:52:23', '2026-12-26 08:52:23', 0, 0, '', '');
s4: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (6, 1);
s4: UPDATE `wp_term_taxonomy` SET `count` = 4 WHERE `term_taxonomy_id` = 1;
s4: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (6, 2);
s4: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (6, 3);
s4: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 2;
s4: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 3;
s4: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=6' WHERE `ID` = 6;
s4: UPDATE `wp_term_taxonomy` SET `count` = 4 WHERE `term_taxonomy_id` = 1;
s4: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 2;
s4: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 3;
s4: UPDATE `wp_options` SET `option_value` = '1' WHERE `option_name` = 'wp_calendar_block_has_published_posts';
s4: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (6, '_pingme', '1');
s4: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (6, '_encloseme', '1');
s4 leaves;
s5: SET NAMES utf8mb4;
s5: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s5: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s5: USE `wordpress`;
s5: SELECT post_id, meta_key, meta_value FROM wp_postmeta WHERE post_id IN (4) ORDER BY meta_id ASC;
s5: SELECT meta_id FROM wp_postmeta WHERE meta_key = 'k' AND post_id = 4;
s5: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (4, 'k', 'v');
s5 leaves;
s6: SET NAMES utf8mb4;
s6: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s6: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s6: USE `wordpress`;
s6: SELECT post_id, meta_key, meta_value FROM wp_postmeta WHERE post_id IN (4) ORDER BY meta_id ASC;
s6: UPDATE `wp_posts` SET `post_author` = 0, `post_date` = '2026-12-26 08:52:17', `post_date_gmt` = '2026-12-26 08:52:17', `post_content` = 'body 1', `post_content_filtered` = '', `post_title` = 'It\'s', `post_excerpt` = '', `post_status` = 'publish', `post_type` = 'post', `comment_status` = 'open', `ping_status` = 'open', `post_password` = '', `post_name` = 'post-1', `to_ping` = '', `pinged` = '', `post_modified` = '2026-12-26 08:52:31', `post_modified_gmt` = '2026-12-26 08:52:31', `post_parent` = 0, `menu_order` = 0, `post_mime_type` = '', `guid` = 'http://127.0.0.1:8181/?p=4' WHERE `ID` = 4;
s6: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC;
s6: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (0, '2026-12-26 08:52:31', '2026-12-26 08:52:31', 'body 1', '', 'It\'s', '', 'inherit', 'revision', 'closed', 'closed', '', '4-revision-v1', '', '', '2026-12-26 08:52:31', '2026-12-26 08:52:31', 4, 0, '', '');
s6: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=7' WHERE `ID` = 7;
s6 leaves;
s7: SET NAMES utf8mb4;
s7: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s7: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s7: USE `wordpress`;
s7: SHOW FULL COLUMNS FROM `wp_comments`;
s7: INSERT INTO `wp_comments` (`comment_post_ID`, `comment_author_IP`, `comment_author`, `comment_author_email`, `comment_author_url`, `comment_date`, `comment_date_gmt`, `comment_content`, `comment_karma`, `comment_approved`, `comment_agent`, `comment_type`, `comment_parent`, `user_id`) VALUES (4, '', 'me', '', '', '2026-12-26 08:52:35', '2026-12-26 08:52:35', 'hi', 0, '1', '', 'comment', 0, 0);
s7: SELECT COUNT(*) FROM wp_comments WHERE comment_post_ID = 4 AND comment_approved = '1' AND comment_type NOT IN ( 'note', 'reaction' );
s7: UPDATE `wp_posts` SET `comment_count` = 1 WHERE `ID` = 4;
s7: SELECT * FROM wp_comments WHERE comment_ID = 2 LIMIT 1;
s7 leaves;
s8: SET NAMES utf8mb4;
s8: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s8: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s8: USE `wordpress`;
s8: INSERT INTO `wp_terms` (`name`, `slug`, `term_group`) VALUES ('news', 'news', 0);
s8: INSERT INTO `wp_term_taxonomy` (`term_id`, `taxonomy`, `description`, `parent`, `count`) VALUES (4, 'category', '', 0, 0);
s8: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category')
			 ORDER BY t.term_id ASC;
s8: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('category_children', 'a:0:{}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s8 leaves;
s9: SET NAMES utf8mb4;
s9: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s9: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s9: USE `wordpress`;
s9: SELECT * FROM wp_users WHERE user_email = 'b@x.io' LIMIT 1;
s9: SHOW FULL COLUMNS FROM `wp_users`;
s9: INSERT INTO `wp_users` (`user_pass`, `user_nicename`, `user_email`, `user_url`, `user_registered`, `user_activation_key`, `display_name`, `user_login`) VALUES ('$wp$2y$12$QLTEw9r0xizRBlsGOJCvuOHBVRBPWNUKGU6Hffc5ejA8bx9LiMxRO', 'bob', 'b@x.io', '', '2026-12-26 08:52:43', '', 'bob', 'bob');
s9: SHOW FULL COLUMNS FROM `wp_usermeta`;
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'nickname', 'bob');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'first_name', '');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'last_name', '');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'description', '');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'rich_editing', 'true');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'syntax_highlighting', 'true');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'infinite_scrolling', 'true');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'comment_shortcuts', 'false');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'admin_color', 'modern');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'use_ssl', '0');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'show_admin_bar_front', 'true');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'locale', '');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'wp_capabilities', 'a:1:{s:6:\"editor\";b:1;}');
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'wp_user_level', '7');
s9: SELECT COUNT(ID) as c FROM wp_users;
s9: UPDATE `wp_options` SET `option_value` = '2', `autoload` = 'off' WHERE `option_name` = 'user_count';
s9: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (2, 'dismissed_wp_pointers', '');
s9 leaves;
s10: SET NAMES utf8mb4;
s10: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s10: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s10: USE `wordpress`;
s10: UPDATE `wp_options` SET `option_value` = 'new' WHERE `option_name` = 'blogdescription';
s10 leaves;
s11: SET NAMES utf8mb4;
s11: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s11: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s11: USE `wordpress`;
s11: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND (((wp_posts.post_title LIKE '%body%') OR (wp_posts.post_excerpt LIKE '%body%') OR (wp_posts.post_content LIKE '%body%')))  AND (wp_posts.post_password = '')  AND wp_posts.post_type IN ('post', 'page', 'attachment') AND ((wp_posts.post_status <> 'trash' AND wp_posts.post_status <> 'auto-draft'))
					 
					 ORDER BY wp_posts.post_title LIKE '%body%' DESC, wp_posts.post_date DESC;
s11 leaves;
s12: SET NAMES utf8mb4;
s12: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s12: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s12: USE `wordpress`;
s12: SELECT * FROM wp_posts WHERE ID = 5;
s12: SELECT meta_id FROM wp_postmeta WHERE meta_key = '_wp_trash_meta_status' AND post_id = 5;
s12: DELETE FROM wp_term_relationships WHERE object_id = 5 AND term_taxonomy_id IN ('1');
s12: UPDATE `wp_term_taxonomy` SET `count` = 3 WHERE `term_taxonomy_id` = 1;
s12: DELETE FROM wp_term_relationships WHERE object_id = 5 AND term_taxonomy_id IN ('2', '3');
s12: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 2;
s12: UPDATE `wp_term_taxonomy` SET `count` = 2 WHERE `term_taxonomy_id` = 3;
s12: SELECT ID FROM wp_posts WHERE post_parent = 5 AND post_type = 'revision';
s12: UPDATE `wp_posts` SET `post_parent` = 0 WHERE `post_parent` = 5 AND `post_type` = 'attachment';
s12: SELECT comment_ID FROM wp_comments WHERE comment_post_ID = 5 ORDER BY comment_ID DESC;
s12: SELECT meta_id FROM wp_postmeta WHERE post_id = 5;
s12: SELECT * FROM wp_postmeta WHERE meta_id = 5;
s12: DELETE FROM `wp_postmeta` WHERE `meta_id` = 5;
s12: SELECT * FROM wp_postmeta WHERE meta_id = 6;
s12: DELETE FROM `wp_postmeta` WHERE `meta_id` = 6;
s12: SELECT   wp_posts.*
					 FROM wp_posts  INNER JOIN wp_postmeta ON ( wp_posts.ID = wp_postmeta.post_id )
					 WHERE 1=1  AND ( 
  ( wp_postmeta.meta_key = '_menu_item_object_id' AND wp_postmeta.meta_value = '5' )
) AND wp_posts.post_type = 'nav_menu_item' AND ((wp_posts.post_status <> 'trash' AND wp_posts.post_status <> 'auto-draft'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s12: UPDATE `wp_options` SET `option_value` = '1' WHERE `option_name` = 'wp_calendar_block_has_published_posts';
s12: DELETE FROM `wp_posts` WHERE `ID` = 5;
s12 leaves;
s13: SET NAMES utf8mb4;
s13: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s13: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s13: USE `wordpress`;
s13: SELECT ID FROM wp_posts WHERE post_author = 2;
s13: UPDATE `wp_posts` SET `post_author` = 1 WHERE `post_author` = 2;
s13: SELECT link_id FROM wp_links WHERE link_owner = 2;
s13: UPDATE `wp_links` SET `link_owner` = 1 WHERE `link_owner` = 2;
s13: SELECT umeta_id FROM wp_usermeta WHERE user_id = 2;
s13: SELECT * FROM wp_usermeta WHERE umeta_id = 17;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 17;
s13: SELECT * FROM wp_usermeta WHERE umeta_id = 18;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 18;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 19;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 20;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 21;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 22;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 23;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 24;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 25;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 26;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 27;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 28;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 29;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 30;
s13: DELETE FROM `wp_usermeta` WHERE `umeta_id` = 31;
s13: DELETE FROM `wp_users` WHERE `ID` = 2;
s13: UPDATE `wp_options` SET `option_value` = '1', `autoload` = 'off' WHERE `option_name` = 'user_count';
s13 leaves;
s14: SET NAMES utf8mb4;
s14: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s14: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s14: USE `wordpress`;
s14: DELETE a, b FROM wp_options a, wp_options b
						WHERE a.option_name LIKE '\\_transient\\_%'
						AND a.option_name NOT LIKE '\\_transient\\_timeout\\_%'
						AND b.option_name = CONCAT( '_transient_timeout_', SUBSTRING( a.option_name, 12 ) );
s14: DELETE FROM wp_options WHERE option_name LIKE '\\_transient\\_%';
s14 leaves;
s15: SET NAMES utf8mb4;
s15: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s15: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s15: USE `wordpress`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s15: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_wp_core_block_css_files', 'long text of 25664', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s15: SHOW TABLES WHERE `Tables_in_wordpress` IN ('wp_users', 'wp_usermeta', 'wp_posts', 'wp_comments', 'wp_links', 'wp_options', 'wp_postmeta', 'wp_terms', 'wp_term_taxonomy', 'wp_term_relationships', 'wp_termmeta', 'wp_commentmeta');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s15: SELECT SUM(data_length) AS data_length, SUM(index_length) AS index_length FROM information_schema.TABLES where table_schema = 'wordpress' and Table_Name = 'wp_commentmeta' GROUP BY Table_Name LIMIT 1;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s15: SELECT SUM(data_length) AS data_length, SUM(index_length) AS index_length FROM information_schema.TABLES where table_schema = 'wordpress' and Table_Name = 'wp_comments' GROUP BY Table_Name LIMIT 1;
s15 leaves;
s16: SET NAMES utf8mb4;
s16: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s16: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s16: USE `wordpress`;
s16: SHOW TABLES WHERE `Tables_in_wordpress` IN ('wp_users', 'wp_usermeta', 'wp_posts', 'wp_comments', 'wp_links', 'wp_options', 'wp_postmeta', 'wp_terms', 'wp_term_taxonomy', 'wp_term_relationships', 'wp_termmeta', 'wp_commentmeta');
s16: SHOW FULL TABLES WHERE Table_Type = "VIEW";
s16: DESCRIBE `wp_commentmeta`;
s16: SELECT SUM( `meta_key` LIKE BINARY '%body%' ), MAX( `meta_key` REGEXP '^[aiO]:[1-9]' ), SUM( `meta_value` LIKE BINARY '%body%' ), MAX( `meta_value` REGEXP '^[aiO]:[1-9]' ) FROM `wp_commentmeta`;
s16: DESCRIBE `wp_comments`;
s16: SELECT SUM( `comment_author` LIKE BINARY '%body%' ), MAX( `comment_author` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_author_email` LIKE BINARY '%body%' ), MAX( `comment_author_email` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_author_url` LIKE BINARY '%body%' ), MAX( `comment_author_url` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_author_IP` LIKE BINARY '%body%' ), MAX( `comment_author_IP` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_content` LIKE BINARY '%body%' ), MAX( `comment_content` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_approved` LIKE BINARY '%body%' ), MAX( `comment_approved` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_agent` LIKE BINARY '%body%' ), MAX( `comment_agent` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_type` LIKE BINARY '%body%' ), MAX( `comment_type` REGEXP '^[aiO]:[1-9]' ) FROM `wp_comments`;
s16: DESCRIBE `wp_links`;
s16: SELECT SUM( `link_url` LIKE BINARY '%body%' ), MAX( `link_url` REGEXP '^[aiO]:[1-9]' ), SUM( `link_name` LIKE BINARY '%body%' ), MAX( `link_name` REGEXP '^[aiO]:[1-9]' ), SUM( `link_image` LIKE BINARY '%body%' ), MAX( `link_image` REGEXP '^[aiO]:[1-9]' ), SUM( `link_target` LIKE BINARY '%body%' ), MAX( `link_target` REGEXP '^[aiO]:[1-9]' ), SUM( `link_description` LIKE BINARY '%body%' ), MAX( `link_description` REGEXP '^[aiO]:[1-9]' ), SUM( `link_visible` LIKE BINARY '%body%' ), MAX( `link_visible` REGEXP '^[aiO]:[1-9]' ), SUM( `link_rel` LIKE BINARY '%body%' ), MAX( `link_rel` REGEXP '^[aiO]:[1-9]' ), SUM( `link_notes` LIKE BINARY '%body%' ), MAX( `link_notes` REGEXP '^[aiO]:[1-9]' ), SUM( `link_rss` LIKE BINARY '%body%' ), MAX( `link_rss` REGEXP '^[aiO]:[1-9]' ) FROM `wp_links`;
s16: DESCRIBE `wp_options`;
s16: SELECT SUM( `option_name` LIKE BINARY '%body%' ), MAX( `option_name` REGEXP '^[aiO]:[1-9]' ), SUM( `option_value` LIKE BINARY '%body%' ), MAX( `option_value` REGEXP '^[aiO]:[1-9]' ), SUM( `autoload` LIKE BINARY '%body%' ), MAX( `autoload` REGEXP '^[aiO]:[1-9]' ) FROM `wp_options`;
s16: SELECT `option_id` FROM `wp_options` WHERE `option_value` LIKE BINARY '%body%' ORDER BY `option_id` ASC LIMIT 1000;
s16: SELECT `option_value` FROM `wp_options` WHERE `option_id` = 125;
s16: SELECT `option_id` FROM `wp_options` WHERE `option_value` LIKE BINARY '%body%' AND ( ( `option_id` > 125 ) ) ORDER BY `option_id` ASC LIMIT 1000;
s16: DESCRIBE `wp_postmeta`;
s16: SELECT SUM( `meta_key` LIKE BINARY '%body%' ), MAX( `meta_key` REGEXP '^[aiO]:[1-9]' ), SUM( `meta_value` LIKE BINARY '%body%' ), MAX( `meta_value` REGEXP '^[aiO]:[1-9]' ) FROM `wp_postmeta`;
s16: DESCRIBE `wp_posts`;
s16: SELECT SUM( `post_content` LIKE BINARY '%body%' ), MAX( `post_content` REGEXP '^[aiO]:[1-9]' ), SUM( `post_title` LIKE BINARY '%body%' ), MAX( `post_title` REGEXP '^[aiO]:[1-9]' ), SUM( `post_excerpt` LIKE BINARY '%body%' ), MAX( `post_excerpt` REGEXP '^[aiO]:[1-9]' ), SUM( `post_status` LIKE BINARY '%body%' ), MAX( `post_status` REGEXP '^[aiO]:[1-9]' ), SUM( `comment_status` LIKE BINARY '%body%' ), MAX( `comment_status` REGEXP '^[aiO]:[1-9]' ), SUM( `ping_status` LIKE BINARY '%body%' ), MAX( `ping_status` REGEXP '^[aiO]:[1-9]' ), SUM( `post_password` LIKE BINARY '%body%' ), MAX( `post_password` REGEXP '^[aiO]:[1-9]' ), SUM( `post_name` LIKE BINARY '%body%' ), MAX( `post_name` REGEXP '^[aiO]:[1-9]' ), SUM( `to_ping` LIKE BINARY '%body%' ), MAX( `to_ping` REGEXP '^[aiO]:[1-9]' ), SUM( `pinged` LIKE BINARY '%body%' ), MAX( `pinged` REGEXP '^[aiO]:[1-9]' ), SUM( `post_content_filtered` LIKE BINARY '%body%' ), MAX( `post_content_filtered` REGEXP '^[aiO]:[1-9]' ), SUM( `guid` LIKE BINARY '%body%' ), MAX( `guid` REGEXP '^[aiO]:[1-9]' ), SUM( `post_type` LIKE BINARY '%body%' ), MAX( `post_type` REGEXP '^[aiO]:[1-9]' ), SUM( `post_mime_type` LIKE BINARY '%body%' ), MAX( `post_mime_type` REGEXP '^[aiO]:[1-9]' ) FROM `wp_posts`;
s16: SELECT `ID` FROM `wp_posts` WHERE `post_content` LIKE BINARY '%body%' ORDER BY `ID` ASC LIMIT 1000;
s16: SELECT `post_content` FROM `wp_posts` WHERE `ID` = 4;
s16: SELECT `post_content` FROM `wp_posts` WHERE `ID` = 6;
s16: SELECT `ID` FROM `wp_posts` WHERE `post_content` LIKE BINARY '%body%' AND ( ( `ID` > 7 ) ) ORDER BY `ID` ASC LIMIT 1000;
s16: DESCRIBE `wp_term_relationships`;
s16: DESCRIBE `wp_term_taxonomy`;
s16: SELECT SUM( `taxonomy` LIKE BINARY '%body%' ), MAX( `taxonomy` REGEXP '^[aiO]:[1-9]' ), SUM( `description` LIKE BINARY '%body%' ), MAX( `description` REGEXP '^[aiO]:[1-9]' ) FROM `wp_term_taxonomy`;
s16: DESCRIBE `wp_termmeta`;
s16: SELECT SUM( `meta_key` LIKE BINARY '%body%' ), MAX( `meta_key` REGEXP '^[aiO]:[1-9]' ), SUM( `meta_value` LIKE BINARY '%body%' ), MAX( `meta_value` REGEXP '^[aiO]:[1-9]' ) FROM `wp_termmeta`;
s16: DESCRIBE `wp_terms`;
s16: SELECT SUM( `name` LIKE BINARY '%body%' ), MAX( `name` REGEXP '^[aiO]:[1-9]' ), SUM( `slug` LIKE BINARY '%body%' ), MAX( `slug` REGEXP '^[aiO]:[1-9]' ) FROM `wp_terms`;
s16: DESCRIBE `wp_usermeta`;
s16: SELECT SUM( `meta_key` LIKE BINARY '%body%' ), MAX( `meta_key` REGEXP '^[aiO]:[1-9]' ), SUM( `meta_value` LIKE BINARY '%body%' ), MAX( `meta_value` REGEXP '^[aiO]:[1-9]' ) FROM `wp_usermeta`;
s16: DESCRIBE `wp_users`;
s16: SELECT SUM( `user_login` LIKE BINARY '%body%' ), MAX( `user_login` REGEXP '^[aiO]:[1-9]' ), SUM( `user_nicename` LIKE BINARY '%body%' ), MAX( `user_nicename` REGEXP '^[aiO]:[1-9]' ), SUM( `user_email` LIKE BINARY '%body%' ), MAX( `user_email` REGEXP '^[aiO]:[1-9]' ), SUM( `user_url` LIKE BINARY '%body%' ), MAX( `user_url` REGEXP '^[aiO]:[1-9]' ), SUM( `user_activation_key` LIKE BINARY '%body%' ), MAX( `user_activation_key` REGEXP '^[aiO]:[1-9]' ), SUM( `display_name` LIKE BINARY '%body%' ), MAX( `display_name` REGEXP '^[aiO]:[1-9]' ) FROM `wp_users`;
s16 leaves;
s17: SET NAMES utf8mb4;
s17: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s17: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s17: USE `wordpress`;
s17 leaves;
s18: SET NAMES utf8mb4;
s18: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s18: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s18: USE `wordpress`;
s18: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_timeout_doing_cron', '1798275249', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s18: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_doing_cron', '1798275189.6411418914794921875000', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1622', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1432', `autoload` = 'on' WHERE `option_name` = 'cron';
s18: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('recovery_keys', 'a:0:{}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1624', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1451', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1650', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1451', `autoload` = 'on' WHERE `option_name` = 'cron';
s18: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ( 
  wp_posts.post_modified < '2026-12-25 08:53:09'
) AND wp_posts.post_type = 'user_request' AND ((wp_posts.post_status = 'request-pending'))
					 
					 ORDER BY wp_posts.post_date DESC;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s18: UPDATE `wp_options` SET `option_value` = 'long text of 1321', `autoload` = 'on' WHERE `option_name` = 'cron';
s18: SELECT   wp_posts.ID
					 FROM wp_posts  INNER JOIN wp_postmeta ON ( wp_posts.ID = wp_postmeta.post_id )
					 WHERE 1=1  AND ( 
  wp_postmeta.meta_key = '_pingme'
) AND wp_posts.post_type IN ('attachment', 'custom_css', 'customize_changeset', 'nav_menu_item', 'oembed_cache', 'page', 'post', 'revision', 'user_request', 'wp_block', 'wp_font_face', 'wp_font_family', 'wp_global_styles', 'wp_navigation', 'wp_template', 'wp_template_part') AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s18: DELETE FROM wp_postmeta WHERE meta_id IN( 7 );
s18: DELETE FROM wp_postmeta WHERE meta_id IN( 3 );
s18: SELECT   wp_posts.ID
					 FROM wp_posts  INNER JOIN wp_postmeta ON ( wp_posts.ID = wp_postmeta.post_id )
					 WHERE 1=1  AND ( 
  wp_postmeta.meta_key = '_encloseme'
) AND wp_posts.post_type IN ('attachment', 'custom_css', 'customize_changeset', 'nav_menu_item', 'oembed_cache', 'page', 'post', 'revision', 'user_request', 'wp_block', 'wp_font_face', 'wp_font_family', 'wp_global_styles', 'wp_navigation', 'wp_template', 'wp_template_part') AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s18: DELETE FROM wp_postmeta WHERE meta_id IN( 8 );
s18: DELETE FROM wp_postmeta WHERE meta_id IN( 4 );
s18: DELETE FROM `wp_options` WHERE `option_name` = '_transient_doing_cron';
s18: DELETE FROM `wp_options` WHERE `option_name` = '_transient_timeout_doing_cron';
s18 leaves;
s19: SET NAMES utf8mb4;
s19: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s19: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s19: USE `wordpress`;
s19: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10;
s19: SELECT FOUND_ROWS();
s19: SELECT wp_posts.* FROM wp_posts WHERE ID IN (6,4,1);
s19: SELECT DISTINCT t.term_id, tr.object_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('category', 'post_tag', 'post_format') AND tr.object_id IN (6, 4, 1)
			 ORDER BY t.name ASC;
s19: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('wp_theme') AND t.name IN ('ipsum')
			 
			 LIMIT 1;
s19: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name IN ('front-page') AND ( 
  0 = 1
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s19: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name IN ('home','index') AND ( 
  0 = 1
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 2;
s19: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ( 
  0 = 1
) AND wp_posts.post_type = 'wp_global_styles' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s19: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'wp_navigation' AND ((wp_posts.post_status = 'publish'))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s19: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('nav_menu')
			 ORDER BY t.name ASC;
s19: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (0, '2026-12-26 08:53:16', '2026-12-26 08:53:16', '<!-- wp:page-list /-->', '', 'Main', '', 'publish', 'wp_navigation', 'closed', 'closed', '', 'navigation', '', '', '2026-12-26 08:53:16', '2026-12-26 08:53:16', 0, 0, '', '');
s19: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=8' WHERE `ID` = 8;
s19: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'wp_navigation' AND ((wp_posts.post_status = 'publish'))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s19: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'page' AND ((wp_posts.post_status = 'publish'))
					 
					 ORDER BY wp_posts.menu_order ASC, wp_posts.post_title ASC;
s19: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('wp_theme') AND t.name IN ('ipsum')
			 
			 LIMIT 1;
s19: SELECT * FROM wp_users WHERE ID IN (1);
s19: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name = 'ipsum' AND wp_posts.post_type = 'custom_css' AND ((wp_posts.post_status = 'publish' OR wp_posts.post_status = 'future' OR wp_posts.post_status = 'draft' OR wp_posts.post_status = 'pending' OR wp_posts.post_status = 'trash' OR wp_posts.post_status = 'auto-draft' OR wp_posts.post_status = 'inherit' OR wp_posts.post_status = 'request-pending' OR wp_posts.post_status = 'request-confirmed' OR wp_posts.post_status = 'request-failed' OR wp_posts.post_status = 'request-completed' OR wp_posts.post_status = 'private'))
					 
					 ORDER BY wp_posts.post_date DESC;
s19: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('theme_mods_ipsum', 'a:1:{s:18:\"custom_css_post_id\";i:-1;}', 'auto') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s19: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_transient_wp_styles_for_blocks', 'long text of 26915', 'on') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s19 leaves;
s20: SET NAMES utf8mb4;
s20: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s20: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s20: USE `wordpress`;
s20: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.ID = 4 AND wp_posts.post_type = 'post'
					 
					 ORDER BY wp_posts.post_date DESC;
s20: SELECT DISTINCT t.term_id, tr.object_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER JOIN wp_term_relationships AS tr ON tr.term_taxonomy_id = tt.term_taxonomy_id
			 WHERE tt.taxonomy IN ('category', 'post_tag', 'post_format') AND tr.object_id IN (4)
			 ORDER BY t.name ASC;
s20: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ( 
  0 = 1
) AND wp_posts.post_type = 'wp_global_styles' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s20: SELECT wp_posts.* FROM wp_posts WHERE ID IN (8);
s20: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'page' AND ((wp_posts.post_status = 'publish'))
					 
					 ORDER BY wp_posts.menu_order ASC, wp_posts.post_title ASC;
s20: SELECT SQL_CALC_FOUND_ROWS wp_comments.comment_ID
			 FROM wp_comments 
			 WHERE ( comment_approved = '1' ) AND comment_post_ID = 4 AND comment_type NOT IN ('note', 'reaction') AND comment_parent = 0
			 
			 ORDER BY wp_comments.comment_date_gmt ASC, wp_comments.comment_ID ASC;
s20: SELECT wp_comments.* FROM wp_comments WHERE comment_ID IN (2);
s20: SELECT  wp_comments.comment_ID
			 FROM wp_comments 
			 WHERE ( comment_approved = '1' ) AND comment_post_ID = 4 AND comment_parent IN ( 2 ) AND comment_type NOT IN ('note', 'reaction')
			 
			 ORDER BY wp_comments.comment_date_gmt ASC, wp_comments.comment_ID ASC;
s20: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.ID NOT IN (4) AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 3;
s20: SELECT FOUND_ROWS();
s20: SELECT * FROM wp_users WHERE ID IN (1);
s20 leaves;
s21: SET NAMES utf8mb4;
s21: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s21: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s21: USE `wordpress`;
s21: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND (((wp_posts.post_title LIKE '%text%') OR (wp_posts.post_excerpt LIKE '%text%') OR (wp_posts.post_content LIKE '%text%')))  AND (wp_posts.post_password = '')  AND ((wp_posts.post_type = 'attachment' AND (wp_posts.post_status = 'publish')) OR (wp_posts.post_type = 'page' AND (wp_posts.post_status = 'publish')) OR (wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 
					 ORDER BY wp_posts.post_title LIKE '%text%' DESC, wp_posts.post_date DESC
					 LIMIT 0, 10;
s21 leaves;
s22: SET NAMES utf8mb4;
s22: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s22: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s22: USE `wordpress`;
s22: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category') AND t.term_id IN ( 1 );
s22: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (1)
) AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10;
s22: SELECT FOUND_ROWS();
s22 leaves;
s23: SET NAMES utf8mb4;
s23: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s23: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s23: USE `wordpress`;
s23: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_tag') AND t.slug IN ('a')
			 
			 LIMIT 1;
s23: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (2)
) AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10;
s23: SELECT FOUND_ROWS();
s23 leaves;
s24: SET NAMES utf8mb4;
s24: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s24: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s24: USE `wordpress`;
s24: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND YEAR(wp_posts.post_date)=2026 AND MONTH(wp_posts.post_date)=12 AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10;
s24: SELECT FOUND_ROWS();
s24 leaves;
s25: SET NAMES utf8mb4;
s25: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s25: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s25: USE `wordpress`;
s25: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish')))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 10;
s25: SELECT FOUND_ROWS();
s25: SELECT post_modified_gmt FROM wp_posts WHERE post_status = 'publish' AND post_type IN ('post', 'page', 'attachment') ORDER BY post_modified_gmt DESC LIMIT 1;
s25: SELECT post_date_gmt FROM wp_posts WHERE post_status = 'publish' AND post_type IN ('post', 'page', 'attachment') ORDER BY post_date_gmt DESC LIMIT 1;
s25 leaves;
s26: SET NAMES utf8mb4;
s26: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s26: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s26: USE `wordpress`;
s26: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'post' AND ((wp_posts.post_status = 'publish'))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 2;
s26: SELECT FOUND_ROWS();
s26: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 6  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC
					 LIMIT 0, 1;
s26: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC
					 LIMIT 0, 1;
s26: SELECT FOUND_ROWS();
s26 leaves;
s27: SET NAMES utf8mb4;
s27: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s27: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s27: USE `wordpress`;
s27: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.ID = 999 AND wp_posts.post_type = 'post'
					 
					 ORDER BY wp_posts.post_date DESC;
s27 leaves;
s28: SET NAMES utf8mb4;
s28: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s28: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s28: USE `wordpress`;
s28: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'session_tokens', 'long text of 209');
s28 leaves;
s29: SET NAMES utf8mb4;
s29: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s29: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s29: USE `wordpress`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: UPDATE `wp_options` SET `option_value` = 'long text of 1498', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: UPDATE `wp_options` SET `option_value` = 'long text of 1662', `autoload` = 'on' WHERE `option_name` = 'cron';
s29: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( comment_approved = '1' ) AND comment_type NOT IN ('note', 'reaction');
s29: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( comment_approved = '0' ) AND comment_type NOT IN ('note', 'reaction');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: UPDATE `wp_options` SET `option_value` = 'long text of 1828', `autoload` = 'on' WHERE `option_name` = 'cron';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: UPDATE `wp_options` SET `option_value` = 'long text of 1979', `autoload` = 'on' WHERE `option_name` = 'cron';
s29: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_update_core', 'O:8:\"stdClass\":3:{s:7:\"updates\";a:0:{}s:15:\"version_checked\";s:3:\"7.2\";s:12:\"last_checked\";i:1798275201;}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'wordpress' AND TABLE_NAME IN ('wp_users','wp_usermeta','wp_posts','wp_comments','wp_links','wp_options','wp_postmeta','wp_terms','wp_term_taxonomy','wp_term_relationships','wp_termmeta','wp_commentmeta') AND ENGINE = 'MyISAM';
s29: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_update_plugins', 'O:8:\"stdClass\":1:{s:12:\"last_checked\";i:1798275201;}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s29: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_timeout_theme_roots', '1798277001', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s29: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_theme_roots', 'long text of 165', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s29: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_update_themes', 'O:8:\"stdClass\":1:{s:12:\"last_checked\";i:1798275202;}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s29: SELECT post_status, COUNT(*) AS num_posts
			FROM wp_posts
			WHERE post_type = 'post'
		 GROUP BY post_status;
s29: SELECT post_status, COUNT(*) AS num_posts
			FROM wp_posts
			WHERE post_type = 'page'
		 GROUP BY post_status;
s29: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_type = 'post' AND ((wp_posts.post_status = 'future'))
					 
					 ORDER BY wp_posts.post_date ASC
					 LIMIT 0, 5;
s29: SELECT  wp_comments.comment_ID
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type NOT IN ('note', 'reaction')
			 
			 ORDER BY wp_comments.comment_date_gmt DESC
			 LIMIT 0,25;
s29: SELECT wp_comments.* FROM wp_comments WHERE comment_ID IN (2,1);
s29: SELECT  wp_comments.comment_ID
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type NOT IN ('note', 'reaction')
			 
			 ORDER BY wp_comments.comment_date_gmt DESC
			 LIMIT 25,50;
s29: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type NOT IN ('note', 'reaction') AND user_id = 1;
s29: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (1, '2026-12-26 08:53:22', '0000-00-00 00:00:00', '', '', 'Auto Draft', '', 'auto-draft', 'post', 'open', 'open', '', '', '', '', '2026-12-26 08:53:22', '0000-00-00 00:00:00', 0, 0, '', '');
s29: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=9' WHERE `ID` = 9;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s29: UPDATE `wp_options` SET `option_value` = 'long text of 2168', `autoload` = 'on' WHERE `option_name` = 'cron';
s29: INSERT INTO `wp_usermeta` (`user_id`, `meta_key`, `meta_value`) VALUES (1, 'wp_dashboard_quick_press_last_post_id', '9');
s29: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_author IN (1)  AND wp_posts.post_type = 'post' AND ((wp_posts.post_status = 'draft'))
					 
					 ORDER BY wp_posts.post_modified DESC
					 LIMIT 0, 4;
s29 leaves;
s30: SET NAMES utf8mb4;
s30: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s30: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s30: USE `wordpress`;
s30: SELECT COUNT( 1 )
				FROM wp_posts
				WHERE post_type = 'post'
				AND post_status NOT IN ( 'trash','auto-draft','inherit','request-pending','request-confirmed','request-failed','request-completed' )
				AND post_author = 1;
s30: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND ((wp_posts.post_type = 'post' AND (wp_posts.post_status = 'publish' OR wp_posts.post_status = 'future' OR wp_posts.post_status = 'draft' OR wp_posts.post_status = 'pending' 
OR wp_posts.post_status = 'private')))
					 
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 20;
s30: SELECT FOUND_ROWS();
s30: SELECT DISTINCT YEAR( post_date ) AS year, MONTH( post_date ) AS month
					FROM wp_posts
					WHERE post_type = 'post'
					AND post_status != 'auto-draft' AND post_status != 'trash'
					ORDER BY post_date DESC;
s30: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category')
			 ORDER BY t.name ASC;
s30: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('post_format') AND tt.count > 0
			 ORDER BY t.name ASC;
s30: SELECT comment_post_ID, COUNT(comment_ID) as num_comments FROM wp_comments WHERE comment_post_ID IN ( '6', '4', '1' ) AND comment_approved = '0' AND comment_type NOT IN ( 'note', 'reaction' ) GROUP BY comment_post_ID;
s30: SELECT wp_users.ID,wp_users.user_login,wp_users.display_name
				 FROM wp_users INNER JOIN wp_usermeta ON ( wp_users.ID = wp_usermeta.user_id )
				 WHERE 1=1 AND ( 
  ( 
    ( 
      ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"edit\\_posts\"%' ) 
      OR 
      ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"administrator\"%' ) 
      OR 
      ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"editor\"%' ) 
      OR 
      ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"author\"%' ) 
      OR 
      ( wp_usermeta.meta_key = 'wp_capabilities' AND wp_usermeta.meta_value LIKE '%\"contributor\"%' )
    )
  )
)
				 ORDER BY display_name ASC;
s30: SELECT  t.term_id
			 FROM wp_terms AS t  INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id
			 WHERE tt.taxonomy IN ('category') AND tt.count > 0
			 ORDER BY tt.count DESC
			 LIMIT 10;
s30: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND ( 
  0 = 1
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s30 leaves;
s31: SET NAMES utf8mb4;
s31: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s31: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s31: USE `wordpress`;
s31: INSERT INTO `wp_posts` (`post_author`, `post_date`, `post_date_gmt`, `post_content`, `post_content_filtered`, `post_title`, `post_excerpt`, `post_status`, `post_type`, `comment_status`, `ping_status`, `post_password`, `post_name`, `to_ping`, `pinged`, `post_modified`, `post_modified_gmt`, `post_parent`, `menu_order`, `post_mime_type`, `guid`) VALUES (1, '2026-12-26 08:53:23', '2026-12-26 08:53:23', '{\"version\": 3, \"isGlobalStylesUserThemeJSON\": true }', '', 'Custom Styles', '', 'publish', 'wp_global_styles', 'closed', 'closed', '', 'wp-global-styles-ipsum', '', '', '2026-12-26 08:53:23', '2026-12-26 08:53:23', 0, 0, '', '');
s31: INSERT INTO `wp_terms` (`name`, `slug`, `term_group`) VALUES ('ipsum', 'ipsum', 0);
s31: INSERT INTO `wp_term_taxonomy` (`term_id`, `taxonomy`, `description`, `parent`, `count`) VALUES (5, 'wp_theme', '', 0, 0);
s31: INSERT INTO `wp_term_relationships` (`object_id`, `term_taxonomy_id`) VALUES (10, 5);
s31: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 5;
s31: UPDATE `wp_posts` SET `guid` = 'http://127.0.0.1:8181/?p=10' WHERE `ID` = 10;
s31: UPDATE `wp_term_taxonomy` SET `count` = 1 WHERE `term_taxonomy_id` = 5;
s31: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC
					 LIMIT 0, 1;
s31: SELECT FOUND_ROWS();
s31: SELECT   wp_posts.*
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC;
s31: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 10  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC
					 LIMIT 0, 1;
s31: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND wp_posts.post_name IN ('index','single','single-post','single-post-post-1','singular') AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 5;
s31: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND wp_posts.post_name IN ('single') AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish' OR wp_posts.post_status = 'draft' OR wp_posts.post_status = 'trash' OR wp_posts.post_status = 'auto-draft'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s31: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND wp_posts.post_name IN ('front-page','home','index') AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 3;
s31: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND wp_posts.post_name IN ('index') AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish' OR wp_posts.post_status = 'draft' OR wp_posts.post_status = 'trash' OR wp_posts.post_status = 'auto-draft'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s31: SELECT   wp_posts.*
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template_part' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s31: SELECT   wp_posts.*
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_template' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC;
s31: INSERT INTO `wp_postmeta` (`post_id`, `meta_key`, `meta_value`) VALUES (4, '_edit_lock', '1798275204:1');
s31: SELECT   wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_name = '4-autosave-v1' AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC;
s31: SELECT DISTINCT YEAR( post_date ) AS year, MONTH( post_date ) AS month
				FROM wp_posts
				WHERE post_type = 'attachment'
				ORDER BY post_date DESC;
s31: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_global_styles' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s31: SELECT SQL_CALC_FOUND_ROWS  wp_posts.ID
					 FROM wp_posts 
					 WHERE 1=1  AND wp_posts.post_parent = 4  AND wp_posts.post_type = 'revision' AND ((wp_posts.post_status = 'inherit'))
					 
					 ORDER BY wp_posts.post_date DESC, wp_posts.ID DESC
					 LIMIT 0, 1;
s31: SELECT FOUND_ROWS();
s31 leaves;
s32: SET NAMES utf8mb4;
s32: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s32: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s32: USE `wordpress`;
s32: SELECT DISTINCT YEAR( post_date ) AS year, MONTH( post_date ) AS month
				FROM wp_posts
				WHERE post_type = 'attachment'
				ORDER BY post_date DESC;
s32: SELECT   wp_posts.ID
					 FROM wp_posts  LEFT JOIN wp_term_relationships ON (wp_posts.ID = wp_term_relationships.object_id)
					 WHERE 1=1  AND ( 
  wp_term_relationships.term_taxonomy_id IN (5)
) AND wp_posts.post_type = 'wp_global_styles' AND ((wp_posts.post_status = 'publish'))
					 GROUP BY wp_posts.ID
					 ORDER BY wp_posts.post_date DESC
					 LIMIT 0, 1;
s32 leaves;
s33: SET NAMES utf8mb4;
s33: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s33: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s33: USE `wordpress`;
s33: SELECT comment_post_ID, COUNT(comment_ID) as num_comments FROM wp_comments WHERE comment_post_ID IN ( '4', '1' ) AND comment_approved = '0' AND comment_type NOT IN ( 'note', 'reaction' ) GROUP BY comment_post_ID;
s33: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type NOT IN ('note', 'reaction');
s33: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type NOT IN ('note', 'reaction') AND user_id = 1;
s33: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type IN ('', 'comment') AND comment_type NOT IN ('note', 'reaction');
s33: SELECT  COUNT(*)
			 FROM wp_comments 
			 WHERE ( ( comment_approved = '0' OR comment_approved = '1' ) ) AND comment_type IN ('pingback', 'trackback') AND comment_type NOT IN ('note', 'reaction');
s33 leaves;
s34: SET NAMES utf8mb4;
s34: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s34: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s34: USE `wordpress`;
s34: SELECT SQL_CALC_FOUND_ROWS wp_users.ID
				 FROM wp_users
				 WHERE 1=1
				 ORDER BY user_login ASC
				 LIMIT 0, 20;
s34: SELECT FOUND_ROWS();
s34: SELECT COUNT(NULLIF(`meta_value` LIKE '%\"administrator\"%', false)), COUNT(NULLIF(`meta_value` LIKE '%\"editor\"%', false)), COUNT(NULLIF(`meta_value` LIKE '%\"author\"%', false)), COUNT(NULLIF(`meta_value` LIKE '%\"contributor\"%', false)), COUNT(NULLIF(`meta_value` LIKE '%\"subscriber\"%', false)), COUNT(NULLIF(`meta_value` = 'a:0:{}', false)), COUNT(*)
			FROM wp_usermeta
			INNER JOIN wp_users ON user_id = ID
			WHERE meta_key = 'wp_capabilities';
s34: SELECT post_author, COUNT(*) FROM wp_posts WHERE ( ( post_type = 'post' AND ( post_status = 'publish' OR post_status = 'private' ) ) ) AND post_author IN (1) GROUP BY post_author;
s34 leaves;
s35: SET NAMES utf8mb4;
s35: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s35: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s35: USE `wordpress`;
s35 leaves;
s36: SET NAMES utf8mb4;
s36: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s36: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s36: USE `wordpress`;
s36: UPDATE `wp_options` SET `option_value` = 'O:8:\"stdClass\":1:{s:12:\"last_checked\";i:1798275208;}', `autoload` = 'off' WHERE `option_name` = '_site_transient_update_plugins';
s36: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('_site_transient_wp_plugin_dependencies_plugin_data', 'a:0:{}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s36: INSERT INTO `wp_options` (`option_name`, `option_value`, `autoload`) VALUES ('recently_activated', 'a:0:{}', 'off') ON DUPLICATE KEY UPDATE `option_name` = VALUES(`option_name`), `option_value` = VALUES(`option_value`), `autoload` = VALUES(`autoload`);
s36 leaves;
s37: SET NAMES utf8mb4;
s37: SET NAMES 'utf8mb4' COLLATE 'utf8mb4_unicode_520_ci';
s37: SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
s37: USE `wordpress`;
s37: SELECT VERSION();
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s37: SELECT TABLE_NAME AS 'table', TABLE_ROWS AS 'rows', SUM(data_length + index_length) as 'bytes' FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'wordpress' AND TABLE_NAME IN ('wp_comments','wp_options','wp_posts','wp_terms','wp_users') GROUP BY TABLE_NAME;
s37 leaves;

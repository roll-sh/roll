CREATE DATABASE `django`;
s1: USE `django`;
s1: SET NAMES utf8mb4;
s1: SET AUTOCOMMIT = 0;
s1: SET AUTOCOMMIT = 1;
s1: SELECT VERSION(),
                       @@sql_mode,
                       @@default_storage_engine,
                       @@sql_auto_is_null,
                       @@lower_case_table_names,
                       CONVERT_TZ('2001-01-01 01:00:00', 'UTC', 'UTC') IS NOT NULL;
s1: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s1: SELECT VERSION(),
                       @@sql_mode,
                       @@default_storage_engine,
                       @@sql_auto_is_null,
                       @@lower_case_table_names,
                       CONVERT_TZ('2001-01-01 01:00:00', 'UTC', 'UTC') IS NOT NULL;
s1 leaves;
s2: USE `django`;
s2: SET NAMES utf8mb4;
s2: SET AUTOCOMMIT = 0;
s2: SET AUTOCOMMIT = 1;
s2: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SELECT
                table_name,
                table_type,
                table_comment
            FROM information_schema.tables
            WHERE table_schema = DATABASE();
s2 leaves;
s3: USE `django`;
s3: SET NAMES utf8mb4;
s3: SET AUTOCOMMIT = 0;
s3: SET AUTOCOMMIT = 1;
s3: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s3 leaves;
s4: USE `django`;
s4: SET NAMES utf8mb4;
s4: SET AUTOCOMMIT = 0;
s4: SET AUTOCOMMIT = 1;
s4: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT
                table_name,
                table_type,
                table_comment
            FROM information_schema.tables
            WHERE table_schema = DATABASE();
s4: CREATE TABLE `django_migrations` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `app` varchar(255) NOT NULL, `name` varchar(255) NOT NULL, `applied` datetime(6) NOT NULL);
s4: CREATE TABLE `django_content_type` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `name` varchar(100) NOT NULL, `app_label` varchar(100) NOT NULL, `model` varchar(100) NOT NULL);
s4: ALTER TABLE `django_content_type` ADD CONSTRAINT `django_content_type_app_label_model_76bd3d3b_uniq` UNIQUE (`app_label`, `model`);
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('contenttypes', '0001_initial', '2026-12-26 08:42:42.233755');
s4: CREATE TABLE `auth_permission` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `name` varchar(50) NOT NULL, `content_type_id` integer NOT NULL, `codename` varchar(100) NOT NULL);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT engine
            FROM information_schema.tables
            WHERE
                table_name = 'auth_permission' AND
                table_schema = DATABASE();
s4: CREATE TABLE `auth_group` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `name` varchar(80) NOT NULL UNIQUE);
s4: CREATE TABLE `auth_group_permissions` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `group_id` integer NOT NULL, `permission_id` integer NOT NULL);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT engine
            FROM information_schema.tables
            WHERE
                table_name = 'auth_group_permissions' AND
                table_schema = DATABASE();
s4: CREATE TABLE `auth_user` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `password` varchar(128) NOT NULL, `last_login` datetime(6) NOT NULL, `is_superuser` bool NOT NULL, `username` varchar(30) NOT NULL UNIQUE, `first_name` varchar(30) NOT NULL, `last_name` varchar(30) NOT NULL, `email` varchar(75) NOT NULL, `is_staff` bool NOT NULL, `is_active` bool NOT NULL, `date_joined` datetime(6) NOT NULL);
s4: CREATE TABLE `auth_user_groups` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `user_id` integer NOT NULL, `group_id` integer NOT NULL);
s4: CREATE TABLE `auth_user_user_permissions` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `user_id` integer NOT NULL, `permission_id` integer NOT NULL);
s4: ALTER TABLE `auth_permission` ADD CONSTRAINT `auth_permission_content_type_id_codename_01ab375a_uniq` UNIQUE (`content_type_id`, `codename`);
s4: ALTER TABLE `auth_permission` ADD CONSTRAINT `auth_permission_content_type_id_2f476e4b_fk_django_co` FOREIGN KEY (`content_type_id`) REFERENCES `django_content_type` (`id`);
s4: ALTER TABLE `auth_group_permissions` ADD CONSTRAINT `auth_group_permissions_group_id_permission_id_0cd325b0_uniq` UNIQUE (`group_id`, `permission_id`);
s4: ALTER TABLE `auth_group_permissions` ADD CONSTRAINT `auth_group_permissions_group_id_b120cbf9_fk_auth_group_id` FOREIGN KEY (`group_id`) REFERENCES `auth_group` (`id`);
s4: ALTER TABLE `auth_group_permissions` ADD CONSTRAINT `auth_group_permissio_permission_id_84c5c92e_fk_auth_perm` FOREIGN KEY (`permission_id`) REFERENCES `auth_permission` (`id`);
s4: ALTER TABLE `auth_user_groups` ADD CONSTRAINT `auth_user_groups_user_id_group_id_94350c0c_uniq` UNIQUE (`user_id`, `group_id`);
s4: ALTER TABLE `auth_user_groups` ADD CONSTRAINT `auth_user_groups_user_id_6a12ed8b_fk_auth_user_id` FOREIGN KEY (`user_id`) REFERENCES `auth_user` (`id`);
s4: ALTER TABLE `auth_user_groups` ADD CONSTRAINT `auth_user_groups_group_id_97559544_fk_auth_group_id` FOREIGN KEY (`group_id`) REFERENCES `auth_group` (`id`);
s4: ALTER TABLE `auth_user_user_permissions` ADD CONSTRAINT `auth_user_user_permissions_user_id_permission_id_14a6b632_uniq` UNIQUE (`user_id`, `permission_id`);
s4: ALTER TABLE `auth_user_user_permissions` ADD CONSTRAINT `auth_user_user_permissions_user_id_a95ead1b_fk_auth_user_id` FOREIGN KEY (`user_id`) REFERENCES `auth_user` (`id`);
s4: ALTER TABLE `auth_user_user_permissions` ADD CONSTRAINT `auth_user_user_permi_permission_id_1fbb5f2c_fk_auth_perm` FOREIGN KEY (`permission_id`) REFERENCES `auth_permission` (`id`);
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0001_initial', '2026-12-26 08:42:44.031840');
s4: CREATE TABLE `django_admin_log` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `action_time` datetime(6) NOT NULL, `object_id` longtext NULL, `object_repr` varchar(200) NOT NULL, `action_flag` smallint UNSIGNED NOT NULL CHECK (`action_flag` >= 0), `change_message` longtext NOT NULL, `content_type_id` integer NULL, `user_id` integer NOT NULL);
s4: ALTER TABLE `django_admin_log` ADD CONSTRAINT `django_admin_log_content_type_id_c4bce8eb_fk_django_co` FOREIGN KEY (`content_type_id`) REFERENCES `django_content_type` (`id`);
s4: ALTER TABLE `django_admin_log` ADD CONSTRAINT `django_admin_log_user_id_c564eba6_fk_auth_user_id` FOREIGN KEY (`user_id`) REFERENCES `auth_user` (`id`);
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('admin', '0001_initial', '2026-12-26 08:42:44.792050');
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('admin', '0002_logentry_remove_auto_add', '2026-12-26 08:42:44.823491');
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('admin', '0003_logentry_add_action_flag_choices', '2026-12-26 08:42:44.834988');
s4: ALTER TABLE `django_content_type` MODIFY `name` varchar(100) NULL;
s4: SET AUTOCOMMIT = 0;
s4: COMMIT;
s4: SET AUTOCOMMIT = 1;
s4: ALTER TABLE `django_content_type` DROP COLUMN `name`;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('contenttypes', '0002_remove_content_type_name', '2026-12-26 08:42:45.199188');
s4: ALTER TABLE `auth_permission` MODIFY `name` varchar(255) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0002_alter_permission_name_max_length', '2026-12-26 08:42:45.489689');
s4: ALTER TABLE `auth_user` MODIFY `email` varchar(254) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0003_alter_user_email_max_length', '2026-12-26 08:42:45.513619');
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0004_alter_user_username_opts', '2026-12-26 08:42:45.520936');
s4: ALTER TABLE `auth_user` MODIFY `last_login` datetime(6) NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0005_alter_user_last_login_null', '2026-12-26 08:42:45.548669');
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0006_require_contenttypes_0002', '2026-12-26 08:42:45.550013');
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0007_alter_validators_add_error_messages', '2026-12-26 08:42:45.556889');
s4: ALTER TABLE `auth_user` MODIFY `username` varchar(150) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0008_alter_user_username_max_length', '2026-12-26 08:42:45.683391');
s4: ALTER TABLE `auth_user` MODIFY `last_name` varchar(150) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0009_alter_user_last_name_max_length', '2026-12-26 08:42:45.912106');
s4: ALTER TABLE `auth_group` MODIFY `name` varchar(150) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0010_alter_group_name_max_length', '2026-12-26 08:42:45.991134');
s4: COMMIT;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0011_update_proxy_permissions', '2026-12-26 08:42:46.078345');
s4: ALTER TABLE `auth_user` MODIFY `first_name` varchar(150) NOT NULL;
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('auth', '0012_alter_user_first_name_max_length', '2026-12-26 08:42:46.293182');
s4: CREATE TABLE `django_session` (`session_key` varchar(40) NOT NULL PRIMARY KEY, `session_data` longtext NOT NULL, `expire_date` datetime(6) NOT NULL);
s4: CREATE INDEX `django_session_expire_date_a5c62663` ON `django_session` (`expire_date`);
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('sessions', '0001_initial', '2026-12-26 08:42:46.376239');
s4: CREATE TABLE `shopapp_tag` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `t` varchar(20) NOT NULL);
s4: CREATE TABLE `shopapp_cat` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `name` varchar(50) NOT NULL UNIQUE, `up_id` bigint NULL);
s4: CREATE TABLE `shopapp_item` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `sku` varchar(50) NOT NULL, `price` numeric(9, 2) NOT NULL, `n` integer UNSIGNED NOT NULL CHECK (`n` >= 0), `on` bool NOT NULL, `at` datetime(6) NOT NULL, `day` date NULL, `d` bigint NULL, `x` json NOT NULL, `u` char(32) NULL, `b` longblob NULL, `f` double precision NULL, `cat_id` bigint NOT NULL, CONSTRAINT `n_pos` CHECK (`n` >= 0), CONSTRAINT `cat_sku` UNIQUE (`cat_id`, `sku`));
s4: CREATE TABLE `shopapp_item_tags` (`id` bigint AUTO_INCREMENT NOT NULL PRIMARY KEY, `item_id` bigint NOT NULL, `tag_id` bigint NOT NULL);
s4: CREATE INDEX `shopapp_tag_t_6d2f9cbf` ON `shopapp_tag` (`t`);
s4: ALTER TABLE `shopapp_cat` ADD CONSTRAINT `shopapp_cat_up_id_49b34e0d_fk_shopapp_cat_id` FOREIGN KEY (`up_id`) REFERENCES `shopapp_cat` (`id`);
s4: ALTER TABLE `shopapp_item` ADD CONSTRAINT `shopapp_item_cat_id_01cd1ff4_fk_shopapp_cat_id` FOREIGN KEY (`cat_id`) REFERENCES `shopapp_cat` (`id`);
s4: CREATE INDEX `shopapp_item_sku_25384c9c` ON `shopapp_item` (`sku`);
s4: CREATE INDEX `price_n` ON `shopapp_item` (`price` DESC, `n`);
s4: ALTER TABLE `shopapp_item_tags` ADD CONSTRAINT `shopapp_item_tags_item_id_tag_id_585c3d9a_uniq` UNIQUE (`item_id`, `tag_id`);
s4: ALTER TABLE `shopapp_item_tags` ADD CONSTRAINT `shopapp_item_tags_item_id_2abede81_fk_shopapp_item_id` FOREIGN KEY (`item_id`) REFERENCES `shopapp_item` (`id`);
s4: ALTER TABLE `shopapp_item_tags` ADD CONSTRAINT `shopapp_item_tags_tag_id_941a99bd_fk_shopapp_tag_id` FOREIGN KEY (`tag_id`) REFERENCES `shopapp_tag` (`id`);
s4: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('shopapp', '0001_initial', '2026-12-26 08:42:48.065638');
s4: SELECT `django_migrations`.`id`, `django_migrations`.`app`, `django_migrations`.`name`, `django_migrations`.`applied` FROM `django_migrations`;
s4: SELECT `django_content_type`.`model` AS `model` FROM `django_content_type` WHERE `django_content_type`.`app_label` = 'admin';
s4: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('admin', 'logentry');
s4: SELECT `django_content_type`.`id`, `django_content_type`.`app_label`, `django_content_type`.`model` FROM `django_content_type` WHERE (`django_content_type`.`app_label` = 'admin' AND `django_content_type`.`model` IN ('logentry'));
s4: SELECT `auth_permission`.`content_type_id` AS `content_type`, `auth_permission`.`codename` AS `codename` FROM `auth_permission` INNER JOIN `django_content_type` ON (`auth_permission`.`content_type_id` = `django_content_type`.`id`) WHERE `auth_permission`.`content_type_id` IN (1) ORDER BY `django_content_type`.`app_label` ASC, `django_content_type`.`model` ASC, 2 ASC;
s4: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add log entry', 1, 'add_logentry'), ('Can change log entry', 1, 'change_logentry'), ('Can delete log entry', 1, 'delete_logentry'), ('Can view log entry', 1, 'view_logentry');
s4: SELECT `django_content_type`.`model` AS `model` FROM `django_content_type` WHERE `django_content_type`.`app_label` = 'admin';
s4: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('auth', 'group'), ('auth', 'permission'), ('auth', 'user');
s4: SELECT `django_content_type`.`id`, `django_content_type`.`app_label`, `django_content_type`.`model` FROM `django_content_type` WHERE (`django_content_type`.`app_label` = 'auth' AND `django_content_type`.`model` IN ('group', 'permission', 'user'));
s4: SELECT `auth_permission`.`content_type_id` AS `content_type`, `auth_permission`.`codename` AS `codename` FROM `auth_permission` INNER JOIN `django_content_type` ON (`auth_permission`.`content_type_id` = `django_content_type`.`id`) WHERE `auth_permission`.`content_type_id` IN (2, 3, 4) ORDER BY `django_content_type`.`app_label` ASC, `django_content_type`.`model` ASC, 2 ASC;
s4: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add permission', 3, 'add_permission'), ('Can change permission', 3, 'change_permission'), ('Can delete permission', 3, 'delete_permission'), ('Can view permission', 3, 'view_permission'), ('Can add group', 2, 'add_group'), ('Can change group', 2, 'change_group'), ('Can delete group', 2, 'delete_group'), ('Can view group', 2, 'view_group'), ('Can add user', 4, 'add_user'), ('Can change user', 4, 'change_user'), ('Can delete user', 4, 'delete_user'), ('Can view user', 4, 'view_user');
s4: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('contenttypes', 'contenttype');
s4: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add content type', 5, 'add_contenttype'), ('Can change content type', 5, 'change_contenttype'), ('Can delete content type', 5, 'delete_contenttype'), ('Can view content type', 5, 'view_contenttype');
s4: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('sessions', 'session');
s4: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add session', 6, 'add_session'), ('Can change session', 6, 'change_session'), ('Can delete session', 6, 'delete_session'), ('Can view session', 6, 'view_session');
s4: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('shopapp', 'cat'), ('shopapp', 'item'), ('shopapp', 'tag');
s4: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add tag', 9, 'add_tag'), ('Can change tag', 9, 'change_tag'), ('Can delete tag', 9, 'delete_tag'), ('Can view tag', 9, 'view_tag'), ('Can add cat', 7, 'add_cat'), ('Can change cat', 7, 'change_cat'), ('Can delete cat', 7, 'delete_cat'), ('Can view cat', 7, 'view_cat'), ('Can add item', 8, 'add_item'), ('Can change item', 8, 'change_item'), ('Can delete item', 8, 'delete_item'), ('Can view item', 8, 'view_item');
s4 leaves;
s5: USE `django`;
s5: SET NAMES utf8mb4;
s5: SET AUTOCOMMIT = 0;
s5: SET AUTOCOMMIT = 1;
s5: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s5 leaves;
s6: USE `django`;
s6: SET NAMES utf8mb4;
s6: SET AUTOCOMMIT = 0;
s6: SET AUTOCOMMIT = 1;
s6: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s6: SELECT `django_migrations`.`id`, `django_migrations`.`app`, `django_migrations`.`name`, `django_migrations`.`applied` FROM `django_migrations`;
s6 leaves;
s7: USE `django`;
s7: SET NAMES utf8mb4;
s7: SET AUTOCOMMIT = 0;
s7: SET AUTOCOMMIT = 1;
s7: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s7 leaves;
s8: USE `django`;
s8: SET NAMES utf8mb4;
s8: SET AUTOCOMMIT = 0;
s8: SET AUTOCOMMIT = 1;
s8: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s8: ALTER TABLE `shopapp_item` DROP CHECK `n_pos`;
-- unordered
s8: SELECT kc.`constraint_name`, kc.`column_name`,
                kc.`referenced_table_name`, kc.`referenced_column_name`,
                c.`constraint_type`
            FROM
                information_schema.key_column_usage AS kc,
                information_schema.table_constraints AS c
            WHERE
                kc.table_schema = DATABASE() AND
                (
                    kc.referenced_table_schema = DATABASE() OR
                    kc.referenced_table_schema IS NULL
                ) AND
                c.table_schema = kc.table_schema AND
                c.constraint_name = kc.constraint_name AND
                c.constraint_type != 'CHECK' AND
                kc.table_name = 'shopapp_item'
            ORDER BY kc.`ordinal_position`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s8: SELECT  table_collation
            FROM    information_schema.tables
            WHERE   table_schema = DATABASE()
            AND     table_name = 'shopapp_item';
s8: SELECT
                column_name, data_type, character_maximum_length,
                numeric_precision, numeric_scale, extra, column_default,
                CASE
                    WHEN collation_name = 'utf8mb4_0900_ai_ci' THEN NULL
                    ELSE collation_name
                END AS collation_name,
                CASE
                    WHEN column_type LIKE '% unsigned' THEN 1
                    ELSE 0
                END AS is_unsigned,
                column_comment
            FROM information_schema.columns
            WHERE table_name = 'shopapp_item' AND table_schema = DATABASE();
s8: SELECT * FROM `shopapp_item` LIMIT 1;
s8: SELECT cc.constraint_name, cc.check_clause
                    FROM
                        information_schema.check_constraints AS cc,
                        information_schema.table_constraints AS tc
                    WHERE
                        cc.constraint_schema = DATABASE() AND
                        tc.table_schema = cc.constraint_schema AND
                        cc.constraint_name = tc.constraint_name AND
                        tc.constraint_type = 'CHECK' AND
                        tc.table_name = 'shopapp_item';
s8: SHOW INDEX FROM `shopapp_item`;
s8: ALTER TABLE `shopapp_item` DROP CHECK `shopapp_item_chk_1`;
s8: ALTER TABLE `shopapp_item` RENAME COLUMN `n` TO `qty`;
s8: ALTER TABLE `shopapp_item` ADD CONSTRAINT `shopapp_item_qty_107884ba_check` CHECK (`qty` >= 0);
-- unordered
s8: SELECT kc.`constraint_name`, kc.`column_name`,
                kc.`referenced_table_name`, kc.`referenced_column_name`,
                c.`constraint_type`
            FROM
                information_schema.key_column_usage AS kc,
                information_schema.table_constraints AS c
            WHERE
                kc.table_schema = DATABASE() AND
                (
                    kc.referenced_table_schema = DATABASE() OR
                    kc.referenced_table_schema IS NULL
                ) AND
                c.table_schema = kc.table_schema AND
                c.constraint_name = kc.constraint_name AND
                c.constraint_type != 'CHECK' AND
                kc.table_name = 'shopapp_item'
            ORDER BY kc.`ordinal_position`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s8: SELECT  table_collation
            FROM    information_schema.tables
            WHERE   table_schema = DATABASE()
            AND     table_name = 'shopapp_item';
s8: SELECT
                column_name, data_type, character_maximum_length,
                numeric_precision, numeric_scale, extra, column_default,
                CASE
                    WHEN collation_name = 'utf8mb4_0900_ai_ci' THEN NULL
                    ELSE collation_name
                END AS collation_name,
                CASE
                    WHEN column_type LIKE '% unsigned' THEN 1
                    ELSE 0
                END AS is_unsigned,
                column_comment
            FROM information_schema.columns
            WHERE table_name = 'shopapp_item' AND table_schema = DATABASE();
s8: SELECT * FROM `shopapp_item` LIMIT 1;
s8: SELECT cc.constraint_name, cc.check_clause
                    FROM
                        information_schema.check_constraints AS cc,
                        information_schema.table_constraints AS tc
                    WHERE
                        cc.constraint_schema = DATABASE() AND
                        tc.table_schema = cc.constraint_schema AND
                        cc.constraint_name = tc.constraint_name AND
                        tc.constraint_type = 'CHECK' AND
                        tc.table_name = 'shopapp_item';
s8: SHOW INDEX FROM `shopapp_item`;
s8: ALTER TABLE `shopapp_item` DROP CHECK `shopapp_item_qty_107884ba_check`;
s8: ALTER TABLE `shopapp_item` MODIFY `qty` bigint NOT NULL;
s8: SELECT * FROM `shopapp_tag` LIMIT 1;
s8: SHOW INDEX FROM `shopapp_tag`;
s8: DROP INDEX `shopapp_tag_t_6d2f9cbf` ON `shopapp_tag`;
s8: ALTER TABLE `shopapp_tag` MODIFY `t` varchar(40) NOT NULL;
s8: ALTER TABLE `shopapp_tag` ADD COLUMN `z` integer NULL;
s8: ALTER TABLE `shopapp_tag` DROP COLUMN `z`;
s8: ALTER TABLE `shopapp_item` RENAME INDEX `price_n` TO `price_q`;
s8: INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('shopapp', '0002_more', '2026-12-26 08:43:10.208179');
s8 leaves;
s9: USE `django`;
s9: SET NAMES utf8mb4;
s9: SET AUTOCOMMIT = 0;
s9: SET AUTOCOMMIT = 1;
s9: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s9: SELECT
                kcu.column_name,
                kcu.referenced_column_name,
                kcu.referenced_table_name,
                rc.delete_rule
            FROM
                information_schema.key_column_usage kcu
            JOIN
                information_schema.referential_constraints rc
                ON rc.constraint_name = kcu.constraint_name
                AND rc.constraint_schema = kcu.constraint_schema
            WHERE kcu.table_name = 'auth_group'
                AND kcu.table_schema = DATABASE()
                AND kcu.referenced_table_schema = DATABASE()
                AND kcu.referenced_table_name IS NOT NULL
                AND kcu.referenced_column_name IS NOT NULL;
s9: SELECT * FROM `auth_group` LIMIT 1;
s9: SHOW INDEX FROM `auth_group`;
s9: SELECT * FROM `auth_group` LIMIT 1;
s9: SHOW INDEX FROM `auth_group`;
s9: SELECT
                kcu.column_name,
                kcu.referenced_column_name,
                kcu.referenced_table_name,
                rc.delete_rule
            FROM
                information_schema.key_column_usage kcu
            JOIN
                information_schema.referential_constraints rc
                ON rc.constraint_name = kcu.constraint_name
                AND rc.constraint_schema = kcu.constraint_schema
            WHERE kcu.table_name = 'auth_group_permissions'
                AND kcu.table_schema = DATABASE()
                AND kcu.referenced_table_schema = DATABASE()
                AND kcu.referenced_table_name IS NOT NULL
                AND kcu.referenced_column_name IS NOT NULL;
s9: SELECT * FROM `auth_group_permissions` LIMIT 1;
s9: SHOW INDEX FROM `auth_group_permissions`;
s9: SELECT * FROM `auth_group_permissions` LIMIT 1;
s9: SHOW INDEX FROM `auth_group_permissions`;
s9: SELECT * FROM `auth_permission` LIMIT 1;
s9: SHOW INDEX FROM `auth_permission`;
s9: SELECT * FROM `auth_permission` LIMIT 1;
s9: SHOW INDEX FROM `auth_permission`;
s9: SELECT * FROM `django_content_type` LIMIT 1;
s9: SHOW INDEX FROM `django_content_type`;
s9: SELECT * FROM `auth_user` LIMIT 1;
s9: SHOW INDEX FROM `auth_user`;
s9: SELECT * FROM `auth_user` LIMIT 1;
s9: SHOW INDEX FROM `auth_user`;
s9: SELECT * FROM `auth_user_groups` LIMIT 1;
s9: SHOW INDEX FROM `auth_user_groups`;
s9: SELECT * FROM `auth_user_groups` LIMIT 1;
s9: SHOW INDEX FROM `auth_user_groups`;
s9: SELECT * FROM `auth_user_user_permissions` LIMIT 1;
s9: SHOW INDEX FROM `auth_user_user_permissions`;
s9: SELECT * FROM `auth_user_user_permissions` LIMIT 1;
s9: SHOW INDEX FROM `auth_user_user_permissions`;
s9: SELECT * FROM `django_admin_log` LIMIT 1;
s9: SHOW INDEX FROM `django_admin_log`;
s9: SELECT * FROM `django_admin_log` LIMIT 1;
s9: SHOW INDEX FROM `django_admin_log`;
s9: SELECT * FROM `django_content_type` LIMIT 1;
s9: SHOW INDEX FROM `django_content_type`;
s9: SELECT * FROM `django_migrations` LIMIT 1;
s9: SHOW INDEX FROM `django_migrations`;
s9: SELECT * FROM `django_migrations` LIMIT 1;
s9: SHOW INDEX FROM `django_migrations`;
s9: SELECT * FROM `django_session` LIMIT 1;
s9: SHOW INDEX FROM `django_session`;
s9: SELECT * FROM `django_session` LIMIT 1;
s9: SHOW INDEX FROM `django_session`;
s9: SELECT * FROM `shopapp_cat` LIMIT 1;
s9: SHOW INDEX FROM `shopapp_cat`;
s9: SELECT * FROM `shopapp_cat` LIMIT 1;
s9: SHOW INDEX FROM `shopapp_cat`;
s9: SELECT * FROM `shopapp_item_tags` LIMIT 1;
s9: SHOW INDEX FROM `shopapp_item_tags`;
s9: SELECT * FROM `shopapp_item_tags` LIMIT 1;
s9: SHOW INDEX FROM `shopapp_item_tags`;
s9: SELECT * FROM `shopapp_tag` LIMIT 1;
s9: SHOW INDEX FROM `shopapp_tag`;
s9 leaves;
s10: USE `django`;
s10: SET NAMES utf8mb4;
s10: SET AUTOCOMMIT = 0;
s10: SET AUTOCOMMIT = 1;
s10: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s10 leaves;
s11: USE `django`;
s11: SET NAMES utf8mb4;
s11: SET AUTOCOMMIT = 0;
s11: SET AUTOCOMMIT = 1;
s11: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s11 leaves;
s12: USE `django`;
s12: SET NAMES utf8mb4;
s12: SET AUTOCOMMIT = 0;
s12: SET AUTOCOMMIT = 1;
s12: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s12: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` WHERE `auth_user`.`username` = 'root' LIMIT 21;
s12: INSERT INTO `auth_user` (`password`, `last_login`, `is_superuser`, `username`, `first_name`, `last_name`, `email`, `is_staff`, `is_active`, `date_joined`) VALUES ('pbkdf2_sha256$1500000$uVUkQbYwxkG5OGmpNO5l9m$LwEiKIDtmtoXvtzf0K0xgTwc64bbzUrc3PzRM33QzPQ=', NULL, 1, 'root', '', '', 'r@x.io', 1, 1, '2026-12-26 08:43:35.677972');
s12 leaves;
s13: USE `django`;
s13: SET NAMES utf8mb4;
s13: SET AUTOCOMMIT = 0;
s13: SET AUTOCOMMIT = 1;
s13: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s13 leaves;
s14: USE `django`;
s14: SET NAMES utf8mb4;
s14: SET AUTOCOMMIT = 0;
s14: SET AUTOCOMMIT = 1;
s14: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s14: INSERT INTO `shopapp_cat` (`name`, `up_id`) VALUES ('a', NULL);
s14: INSERT INTO `shopapp_cat` (`name`, `up_id`) VALUES ('b', 1);
s14: INSERT INTO `shopapp_tag` (`t`) VALUES ('x');
s14: INSERT INTO `shopapp_item` (`cat_id`, `sku`, `price`, `qty`, `on`, `at`, `day`, `d`, `x`, `u`, `b`, `f`) VALUES (1, 's1', 9.99, 1, 1, '2026-12-26 08:43:38.525730', '2024-05-06', 3600000000, '{\"k\": [1, {\"z\": \"\\u00e9\"}]}', '00000000000000000000000000000007', _binary X'0001', 0.1e0);
s14: SET AUTOCOMMIT = 0;
s14: INSERT IGNORE INTO `shopapp_item_tags` (`item_id`, `tag_id`) VALUES (1, 1);
s14: COMMIT;
s14: SET AUTOCOMMIT = 1;
s14: INSERT INTO `shopapp_item` (`cat_id`, `sku`, `price`, `qty`, `on`, `at`, `day`, `d`, `x`, `u`, `b`, `f`) VALUES (2, 'b0', 0, 1, 1, '2026-12-26 08:43:38.530340', NULL, NULL, '{}', NULL, NULL, NULL), (2, 'b1', 1, 1, 1, '2026-12-26 08:43:38.530364', NULL, NULL, '{}', NULL, NULL, NULL), (2, 'b2', 2, 1, 1, '2026-12-26 08:43:38.530370', NULL, NULL, '{}', NULL, NULL, NULL);
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f`, `shopapp_cat`.`id`, `shopapp_cat`.`name`, `shopapp_cat`.`up_id` FROM `shopapp_item` INNER JOIN `shopapp_cat` ON (`shopapp_item`.`cat_id` = `shopapp_cat`.`id`) WHERE (`shopapp_cat`.`name` LIKE '%A%' AND `shopapp_item`.`price` > 1) ORDER BY `shopapp_item`.`price` DESC LIMIT 5;
s14: SELECT (`shopapp_item_tags`.`item_id`) AS `_prefetch_related_val_item_id`, `shopapp_tag`.`id`, `shopapp_tag`.`t` FROM `shopapp_tag` INNER JOIN `shopapp_item_tags` ON (`shopapp_tag`.`id` = `shopapp_item_tags`.`tag_id`) WHERE `shopapp_item_tags`.`item_id` IN (1);
s14: SELECT `shopapp_cat`.`id`, `shopapp_cat`.`name`, `shopapp_cat`.`up_id`, COUNT(`shopapp_item`.`id`) AS `n`, SUM(`shopapp_item`.`price`) AS `s`, MAX(`shopapp_item`.`at`) AS `m` FROM `shopapp_cat` LEFT OUTER JOIN `shopapp_item` ON (`shopapp_cat`.`id` = `shopapp_item`.`cat_id`) GROUP BY `shopapp_cat`.`id` HAVING COUNT(`shopapp_item`.`id`) > 0 ORDER BY NULL;
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE JSON_EXTRACT(`shopapp_item`.`x`, '$.\"k\"[0]') = JSON_EXTRACT('1', '$');
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE JSON_EXTRACT(`shopapp_item`.`x`, '$.\"k\"[1].\"z\"') = JSON_EXTRACT('\"\\u00e9\"', '$');
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE (`shopapp_item`.`day` IS NULL AND REGEXP_LIKE(`shopapp_item`.`sku`, '^b', 'c') AND `shopapp_item`.`sku` LIKE BINARY 'b%');
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE (DATE(`shopapp_item`.`at`) >= '2020-01-01' AND `shopapp_item`.`day` BETWEEN '2024-01-01' AND '2024-12-31');
s14: SELECT ROW_NUMBER() OVER (PARTITION BY `shopapp_item`.`cat_id` ORDER BY `shopapp_item`.`price`) AS `r`, LOWER(`shopapp_item`.`sku`) AS `l`, CONCAT_WS('', `shopapp_item`.`sku`, CONCAT_WS('', '-', `shopapp_cat`.`name`)) AS `cc`, CAST(DATE_FORMAT(`shopapp_item`.`at`, '%Y-%m-01 00:00:00') AS DATETIME) AS `mo` FROM `shopapp_item` INNER JOIN `shopapp_cat` ON (`shopapp_item`.`cat_id` = `shopapp_cat`.`id`);
s14: SELECT COUNT(DISTINCT `shopapp_item`.`cat_id`) AS `n`, AVG(`shopapp_item`.`price`) AS `price__avg`, STDDEV_POP(`shopapp_item`.`price`) AS `price__stddev` FROM `shopapp_item`;
s14: UPDATE `shopapp_item` SET `qty` = (`shopapp_item`.`qty` + 1), `price` = CASE WHEN (`shopapp_item`.`sku` = 'b1') THEN 5 ELSE `shopapp_item`.`price` END WHERE `shopapp_item`.`cat_id` = 2;
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE (`shopapp_item`.`cat_id` = 1 AND `shopapp_item`.`sku` = 'n') LIMIT 21;
s14: INSERT INTO `shopapp_item` (`cat_id`, `sku`, `price`, `qty`, `on`, `at`, `day`, `d`, `x`, `u`, `b`, `f`) VALUES (1, 'n', 1, 1, 1, '2026-12-26 08:43:38.563120', NULL, NULL, '{}', NULL, NULL, NULL);
s14: COMMIT;
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE (`shopapp_item`.`cat_id` = 1 AND `shopapp_item`.`sku` = 'n') LIMIT 21 FOR UPDATE;
s14: UPDATE `shopapp_item` SET `price` = 2, `at` = '2026-12-26 08:43:38.563120', `day` = NULL WHERE `shopapp_item`.`id` = 5;
s14: COMMIT;
s14: INSERT INTO `shopapp_cat` (`name`, `up_id`) VALUES ('a', NULL) AS new ON DUPLICATE KEY UPDATE `name` = new.`name`;
s14: INSERT IGNORE INTO `shopapp_cat` (`name`, `up_id`) VALUES ('a', NULL);
s14: SELECT `shopapp_cat`.`id`, `shopapp_cat`.`name`, `shopapp_cat`.`up_id` FROM `shopapp_cat` WHERE EXISTS(SELECT 1 AS `a` FROM `shopapp_item` `U0` WHERE (`U0`.`cat_id` = (`shopapp_cat`.`id`) AND `U0`.`price` >= 2) LIMIT 1);
s14: (SELECT `shopapp_item`.`id` AS `id` FROM `shopapp_item`) UNION (SELECT `shopapp_tag`.`id` AS `id` FROM `shopapp_tag`);
s14: SELECT DISTINCT CAST(DATE_FORMAT(`shopapp_item`.`at`, '%Y-%m-01') AS DATE) AS `datefield` FROM `shopapp_item` WHERE `shopapp_item`.`at` IS NOT NULL ORDER BY 1 ASC;
s14: SELECT DISTINCT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE NOT (EXISTS(SELECT 1 AS `a` FROM `shopapp_item_tags` `U1` INNER JOIN `shopapp_tag` `U2` ON (`U1`.`tag_id` = `U2`.`id`) WHERE (`U2`.`t` = 'x' AND `U1`.`item_id` = (`shopapp_item`.`id`)) LIMIT 1));
s14: SELECT 1 AS `a` FROM `shopapp_item` LIMIT 1;
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE `shopapp_item`.`id` IN (1, 2);
s14: SELECT * FROM shopapp_item WHERE id = 1;
s14: SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_item`.`qty`, `shopapp_item`.`on`, `shopapp_item`.`at`, `shopapp_item`.`day`, `shopapp_item`.`d`, `shopapp_item`.`x`, `shopapp_item`.`u`, `shopapp_item`.`b`, `shopapp_item`.`f` FROM `shopapp_item` WHERE `shopapp_item`.`id` = 1 FOR UPDATE SKIP LOCKED;
s14: SAVEPOINT `s139294285338496_x1`;
s14: SELECT `shopapp_item`.`id` FROM `shopapp_item` WHERE `shopapp_item`.`cat_id` IN (2);
s14: DELETE FROM `shopapp_item_tags` WHERE `shopapp_item_tags`.`item_id` IN (2, 3, 4);
s14: UPDATE `shopapp_cat` SET `up_id` = NULL WHERE `shopapp_cat`.`up_id` IN (2);
s14: DELETE FROM `shopapp_item` WHERE `shopapp_item`.`id` IN (4, 3, 2);
s14: DELETE FROM `shopapp_cat` WHERE `shopapp_cat`.`id` IN (2);
s14: RELEASE SAVEPOINT `s139294285338496_x1`;
s14: COMMIT;
s14: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` WHERE `auth_user`.`username` = 'root' LIMIT 21;
s14: SELECT 1 AS `a` FROM `django_session` WHERE `django_session`.`session_key` = 'x7snfcmxadwthxar5dtrptoj2ooncbw6' LIMIT 1;
s14: INSERT INTO `django_session` (`session_key`, `session_data`, `expire_date`) VALUES ('x7snfcmxadwthxar5dtrptoj2ooncbw6', 'e30:1xhNNK:yda5NX1o3SdeR3v_qZigjloeZyNcVlS9u1B5RGhm3KQ', '2027-01-09 08:43:38.905350');
s14: COMMIT;
s14: SELECT `django_session`.`session_key`, `django_session`.`session_data`, `django_session`.`expire_date` FROM `django_session` WHERE (`django_session`.`expire_date` > '2026-12-26 08:43:38.910629' AND `django_session`.`session_key` = 'x7snfcmxadwthxar5dtrptoj2ooncbw6') LIMIT 21;
s14: SELECT 1 AS `a` FROM `django_session` WHERE `django_session`.`session_key` = '4r9v6d4ynfmfyuyah0ao3u66hjkh1249' LIMIT 1;
s14: INSERT INTO `django_session` (`session_key`, `session_data`, `expire_date`) VALUES ('4r9v6d4ynfmfyuyah0ao3u66hjkh1249', 'e30:1xhNNK:yda5NX1o3SdeR3v_qZigjloeZyNcVlS9u1B5RGhm3KQ', '2027-01-09 08:43:38.917542');
s14: COMMIT;
s14: SELECT `django_session`.`session_key`, `django_session`.`session_data`, `django_session`.`expire_date` FROM `django_session` WHERE `django_session`.`session_key` = 'x7snfcmxadwthxar5dtrptoj2ooncbw6' LIMIT 21;
s14: DELETE FROM `django_session` WHERE `django_session`.`session_key` IN ('x7snfcmxadwthxar5dtrptoj2ooncbw6');
s14: UPDATE `auth_user` SET `last_login` = '2026-12-26 08:43:38.926122' WHERE `auth_user`.`id` = 1;
s14: UPDATE `django_session` SET `session_data` = '.eJxVjEEOwiAUBe_C2hAo-EGX7nsG8uCDVE2blHZlvLsh6UK3b2beWwTsWw17y2uYWFyFFqffLSI989wBPzDfF5mWeVunKLsiD9rkuHB-3Q7376Ci1V5DI5VYEnnrzsZzoYvVykJxhgHgHLuoiTMXZQzFMjAhgzF4R5TE5wsWwDlF:1xhNNK:9dg-5A20p-s1N1dneAjV3dT8Ry-iKvhLmF7mpq7dTAg', `expire_date` = '2027-01-09 08:43:38.928011' WHERE `django_session`.`session_key` = '4r9v6d4ynfmfyuyah0ao3u66hjkh1249';
s14: COMMIT;
s14: SELECT `django_session`.`session_key`, `django_session`.`session_data`, `django_session`.`expire_date` FROM `django_session` WHERE (`django_session`.`expire_date` > '2026-12-26 08:43:38.953476' AND `django_session`.`session_key` = '4r9v6d4ynfmfyuyah0ao3u66hjkh1249') LIMIT 21;
s14: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` WHERE `auth_user`.`id` = 1 LIMIT 21;
s14: SELECT `django_admin_log`.`id`, `django_admin_log`.`action_time`, `django_admin_log`.`user_id`, `django_admin_log`.`content_type_id`, `django_admin_log`.`object_id`, `django_admin_log`.`object_repr`, `django_admin_log`.`action_flag`, `django_admin_log`.`change_message`, `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined`, `django_content_type`.`id`, `django_content_type`.`app_label`, `django_content_type`.`model` FROM `django_admin_log` INNER JOIN `auth_user` ON (`django_admin_log`.`user_id` = `auth_user`.`id`) LEFT OUTER JOIN `django_content_type` ON (`django_admin_log`.`content_type_id` = `django_content_type`.`id`) WHERE `django_admin_log`.`user_id` = 1 ORDER BY `django_admin_log`.`action_time` DESC LIMIT 10;
s14: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` WHERE `auth_user`.`id` = 1 LIMIT 21;
s14: SELECT `auth_group`.`id`, `auth_group`.`name` FROM `auth_group` ORDER BY `auth_group`.`name` ASC;
s14: SELECT COUNT(*) AS `__count` FROM `auth_user`;
s14: SELECT COUNT(*) AS `__count` FROM `auth_user`;
s14: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` ORDER BY `auth_user`.`username` ASC;
s14: SELECT `auth_group`.`id`, `auth_group`.`name` FROM `auth_group` INNER JOIN `auth_user_groups` ON (`auth_group`.`id` = `auth_user_groups`.`group_id`) WHERE `auth_user_groups`.`user_id` = 1;
s14: SELECT `auth_permission`.`id`, `auth_permission`.`name`, `auth_permission`.`content_type_id`, `auth_permission`.`codename` FROM `auth_permission` INNER JOIN `auth_user_user_permissions` ON (`auth_permission`.`id` = `auth_user_user_permissions`.`permission_id`) INNER JOIN `django_content_type` ON (`auth_permission`.`content_type_id` = `django_content_type`.`id`) WHERE `auth_user_user_permissions`.`user_id` = 1 ORDER BY `django_content_type`.`app_label` ASC, `django_content_type`.`model` ASC, `auth_permission`.`codename` ASC;
s14: SELECT `django_content_type`.`id`, `django_content_type`.`app_label`, `django_content_type`.`model` FROM `django_content_type` WHERE (`django_content_type`.`app_label` = 'auth' AND `django_content_type`.`model` = 'user') LIMIT 21;
s14: SELECT `auth_group`.`id`, `auth_group`.`name` FROM `auth_group` ORDER BY `auth_group`.`name` ASC;
s14: SELECT `auth_permission`.`id`, `auth_permission`.`name`, `auth_permission`.`content_type_id`, `auth_permission`.`codename`, `django_content_type`.`id`, `django_content_type`.`app_label`, `django_content_type`.`model` FROM `auth_permission` INNER JOIN `django_content_type` ON (`auth_permission`.`content_type_id` = `django_content_type`.`id`) ORDER BY `django_content_type`.`app_label` ASC, `django_content_type`.`model` ASC, `auth_permission`.`codename` ASC;
s14: SELECT COUNT(*) AS `__count` FROM `auth_user` WHERE (`auth_user`.`is_staff` = 1 AND (`auth_user`.`username` LIKE '%roo%' OR `auth_user`.`first_name` LIKE '%roo%' OR `auth_user`.`last_name` LIKE '%roo%' OR `auth_user`.`email` LIKE '%roo%'));
s14: SELECT `auth_user`.`id`, `auth_user`.`password`, `auth_user`.`last_login`, `auth_user`.`is_superuser`, `auth_user`.`username`, `auth_user`.`first_name`, `auth_user`.`last_name`, `auth_user`.`email`, `auth_user`.`is_staff`, `auth_user`.`is_active`, `auth_user`.`date_joined` FROM `auth_user` WHERE (`auth_user`.`is_staff` = 1 AND (`auth_user`.`username` LIKE '%roo%' OR `auth_user`.`first_name` LIKE '%roo%' OR `auth_user`.`last_name` LIKE '%roo%' OR `auth_user`.`email` LIKE '%roo%')) ORDER BY `auth_user`.`username` ASC;
s14 leaves;
s15: USE `django`;
s15: SET NAMES utf8mb4;
s15: SET AUTOCOMMIT = 0;
s15: SET AUTOCOMMIT = 1;
s15: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s15 leaves;
s16: USE `django`;
s16: SET NAMES utf8mb4;
s16: SET AUTOCOMMIT = 0;
s16: SET AUTOCOMMIT = 1;
s16: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s16: SET AUTOCOMMIT = 0;
s16: DELETE FROM `django_session` WHERE `django_session`.`expire_date` < '2026-12-26 08:43:59.358778';
s16: COMMIT;
s16: SET AUTOCOMMIT = 1;
s16 leaves;
s17: USE `django`;
s17: SET NAMES utf8mb4;
s17: SET AUTOCOMMIT = 0;
s17: SET AUTOCOMMIT = 1;
s17: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s17 leaves;
s18: USE `django`;
s18: SET NAMES utf8mb4;
s18: SET AUTOCOMMIT = 0;
s18: SET AUTOCOMMIT = 1;
s18: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s18 leaves;
s19: USE `django`;
s19: SET NAMES utf8mb4;
s19: SET AUTOCOMMIT = 0;
s19: SET AUTOCOMMIT = 1;
s19: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s19 leaves;
s20: USE `django`;
s20: SET NAMES utf8mb4;
s20: SET AUTOCOMMIT = 0;
s20: SET AUTOCOMMIT = 1;
s20: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s20: SET AUTOCOMMIT = 0;
s20: SET FOREIGN_KEY_CHECKS = 0;
s20: TRUNCATE `shopapp_tag`;
s20: TRUNCATE `auth_group_permissions`;
s20: TRUNCATE `auth_permission`;
s20: TRUNCATE `django_session`;
s20: TRUNCATE `shopapp_cat`;
s20: TRUNCATE `auth_user`;
s20: TRUNCATE `shopapp_item_tags`;
s20: TRUNCATE `auth_group`;
s20: TRUNCATE `django_admin_log`;
s20: TRUNCATE `shopapp_item`;
s20: TRUNCATE `auth_user_user_permissions`;
s20: TRUNCATE `auth_user_groups`;
s20: TRUNCATE `django_content_type`;
s20: SET FOREIGN_KEY_CHECKS = 1;
s20: COMMIT;
s20: SET AUTOCOMMIT = 1;
s20: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('admin', 'logentry');
s20: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add log entry', 1, 'add_logentry'), ('Can change log entry', 1, 'change_logentry'), ('Can delete log entry', 1, 'delete_logentry'), ('Can view log entry', 1, 'view_logentry');
s20: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('auth', 'group'), ('auth', 'permission'), ('auth', 'user');
s20: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add permission', 3, 'add_permission'), ('Can change permission', 3, 'change_permission'), ('Can delete permission', 3, 'delete_permission'), ('Can view permission', 3, 'view_permission'), ('Can add group', 2, 'add_group'), ('Can change group', 2, 'change_group'), ('Can delete group', 2, 'delete_group'), ('Can view group', 2, 'view_group'), ('Can add user', 4, 'add_user'), ('Can change user', 4, 'change_user'), ('Can delete user', 4, 'delete_user'), ('Can view user', 4, 'view_user');
s20: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('contenttypes', 'contenttype');
s20: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add content type', 5, 'add_contenttype'), ('Can change content type', 5, 'change_contenttype'), ('Can delete content type', 5, 'delete_contenttype'), ('Can view content type', 5, 'view_contenttype');
s20: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('sessions', 'session');
s20: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add session', 6, 'add_session'), ('Can change session', 6, 'change_session'), ('Can delete session', 6, 'delete_session'), ('Can view session', 6, 'view_session');
s20: INSERT INTO `django_content_type` (`app_label`, `model`) VALUES ('shopapp', 'cat'), ('shopapp', 'item'), ('shopapp', 'tag');
s20: INSERT INTO `auth_permission` (`name`, `content_type_id`, `codename`) VALUES ('Can add cat', 7, 'add_cat'), ('Can change cat', 7, 'change_cat'), ('Can delete cat', 7, 'delete_cat'), ('Can view cat', 7, 'view_cat'), ('Can add item', 8, 'add_item'), ('Can change item', 8, 'change_item'), ('Can delete item', 8, 'delete_item'), ('Can view item', 8, 'view_item'), ('Can add tag', 9, 'add_tag'), ('Can change tag', 9, 'change_tag'), ('Can delete tag', 9, 'delete_tag'), ('Can view tag', 9, 'view_tag');
s20 leaves;
s21: USE `django`;
s21: SET NAMES utf8mb4;
s21: SET AUTOCOMMIT = 0;
s21: SET AUTOCOMMIT = 1;
s21: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s21 leaves;
s22: USE `django`;
s22: SET NAMES utf8mb4;
s22: SET AUTOCOMMIT = 0;
s22: SET AUTOCOMMIT = 1;
s22: SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED;
s22: ALTER TABLE `shopapp_item` RENAME INDEX `price_q` TO `price_n`;
s22: ALTER TABLE `shopapp_tag` ADD COLUMN `z` integer NULL;
s22: ALTER TABLE `shopapp_tag` DROP COLUMN `z`;
s22: ALTER TABLE `shopapp_tag` MODIFY `t` varchar(20) NOT NULL;
s22: CREATE INDEX `shopapp_tag_t_6d2f9cbf` ON `shopapp_tag` (`t`);
s22: ALTER TABLE `shopapp_item` MODIFY `qty` integer UNSIGNED NOT NULL;
s22: ALTER TABLE `shopapp_item` ADD CONSTRAINT `shopapp_item_qty_107884ba_check` CHECK (`qty` >= 0);
s22: ALTER TABLE `shopapp_item` DROP CHECK `shopapp_item_qty_107884ba_check`;
s22: ALTER TABLE `shopapp_item` RENAME COLUMN `qty` TO `n`;
s22: ALTER TABLE `shopapp_item` ADD CONSTRAINT `shopapp_item_n_58d8e1f3_check` CHECK (`n` >= 0);
s22: ALTER TABLE `shopapp_item` ADD CONSTRAINT `n_pos` CHECK (`n` >= 0);
s22: SET AUTOCOMMIT = 0;
s22: DELETE FROM `django_migrations` WHERE (`django_migrations`.`app` = 'shopapp' AND `django_migrations`.`name` = '0002_more');
s22: COMMIT;
s22: SET AUTOCOMMIT = 1;
s22: DROP TABLE `shopapp_item_tags` CASCADE;
s22: DROP TABLE `shopapp_item` CASCADE;
s22: DROP TABLE `shopapp_cat` CASCADE;
s22: DROP TABLE `shopapp_tag` CASCADE;
s22: DELETE FROM `django_migrations` WHERE (`django_migrations`.`app` = 'shopapp' AND `django_migrations`.`name` = '0001_initial');
s22: COMMIT;
s22 leaves;

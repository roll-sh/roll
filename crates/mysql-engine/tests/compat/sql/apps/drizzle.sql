CREATE DATABASE `drizzle`;
s1: USE `drizzle`;
s1: select * from information_schema.columns
	where table_schema = 'drizzle' and table_name != '__drizzle_migrations'
	order by table_name, ordinal_position;
s1: select * from INFORMATION_SCHEMA.STATISTICS
	WHERE INFORMATION_SCHEMA.STATISTICS.TABLE_SCHEMA = 'drizzle' and INFORMATION_SCHEMA.STATISTICS.INDEX_NAME != 'PRIMARY';
s1: SELECT table_name, column_name, ordinal_position
  FROM information_schema.table_constraints t
  LEFT JOIN information_schema.key_column_usage k
  USING(constraint_name,table_schema,table_name)
  WHERE t.constraint_type='PRIMARY KEY'
      and table_name != '__drizzle_migrations'
      AND t.table_schema = 'drizzle'
      ORDER BY ordinal_position;
s1: SELECT 
      kcu.TABLE_SCHEMA,
      kcu.TABLE_NAME,
      kcu.CONSTRAINT_NAME,
      kcu.COLUMN_NAME,
      kcu.REFERENCED_TABLE_SCHEMA,
      kcu.REFERENCED_TABLE_NAME,
      kcu.REFERENCED_COLUMN_NAME,
      rc.UPDATE_RULE,
      rc.DELETE_RULE
  FROM 
      INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
  LEFT JOIN 
      information_schema.referential_constraints rc 
      ON kcu.CONSTRAINT_NAME = rc.CONSTRAINT_NAME
  WHERE kcu.TABLE_SCHEMA = 'drizzle' AND kcu.CONSTRAINT_NAME != 'PRIMARY' 
      AND kcu.REFERENCED_TABLE_NAME IS NOT NULL;
s1: select * from INFORMATION_SCHEMA.VIEWS WHERE table_schema = 'drizzle';
s1: SELECT 
    tc.table_name, 
    tc.constraint_name, 
    cc.check_clause
FROM 
    information_schema.table_constraints tc
JOIN 
    information_schema.check_constraints cc 
    ON tc.constraint_name = cc.constraint_name
WHERE 
    tc.constraint_schema = 'drizzle'
AND 
    tc.constraint_type = 'CHECK';
s1: CREATE TABLE `posts` (
	`id` bigint AUTO_INCREMENT NOT NULL,
	`user_id` int NOT NULL,
	`title` varchar(200) NOT NULL,
	`body` text,
	`price` decimal(10,2) DEFAULT '0.00',
	`at` datetime,
	CONSTRAINT `posts_id` PRIMARY KEY(`id`)
);
s1: CREATE TABLE `users` (
	`id` int AUTO_INCREMENT NOT NULL,
	`email` varchar(255) NOT NULL,
	`name` varchar(100),
	`role` enum('admin','user') NOT NULL DEFAULT 'user',
	`active` boolean NOT NULL DEFAULT true,
	`meta` json,
	`created_at` timestamp NOT NULL DEFAULT (now()),
	`updated_at` timestamp DEFAULT (now()) ON UPDATE CURRENT_TIMESTAMP,
	CONSTRAINT `users_id` PRIMARY KEY(`id`),
	CONSTRAINT `users_email` UNIQUE(`email`)
);
s1: ALTER TABLE `posts` ADD CONSTRAINT `posts_user_id_users_id_fk` FOREIGN KEY (`user_id`) REFERENCES `users`(`id`) ON DELETE cascade ON UPDATE no action;
s1: CREATE INDEX `posts_user` ON `posts` (`user_id`,`title`);
s2: USE `drizzle`;
s2: select * from information_schema.columns
	where table_schema = 'drizzle' and table_name != '__drizzle_migrations'
	order by table_name, ordinal_position;
s2: select * from INFORMATION_SCHEMA.STATISTICS
	WHERE INFORMATION_SCHEMA.STATISTICS.TABLE_SCHEMA = 'drizzle' and INFORMATION_SCHEMA.STATISTICS.INDEX_NAME != 'PRIMARY';
s2: SELECT table_name, column_name, ordinal_position
  FROM information_schema.table_constraints t
  LEFT JOIN information_schema.key_column_usage k
  USING(constraint_name,table_schema,table_name)
  WHERE t.constraint_type='PRIMARY KEY'
      and table_name != '__drizzle_migrations'
      AND t.table_schema = 'drizzle'
      ORDER BY ordinal_position;
s2: SELECT 
      kcu.TABLE_SCHEMA,
      kcu.TABLE_NAME,
      kcu.CONSTRAINT_NAME,
      kcu.COLUMN_NAME,
      kcu.REFERENCED_TABLE_SCHEMA,
      kcu.REFERENCED_TABLE_NAME,
      kcu.REFERENCED_COLUMN_NAME,
      rc.UPDATE_RULE,
      rc.DELETE_RULE
  FROM 
      INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
  LEFT JOIN 
      information_schema.referential_constraints rc 
      ON kcu.CONSTRAINT_NAME = rc.CONSTRAINT_NAME
  WHERE kcu.TABLE_SCHEMA = 'drizzle' AND kcu.CONSTRAINT_NAME != 'PRIMARY' 
      AND kcu.REFERENCED_TABLE_NAME IS NOT NULL;
s2: select * from INFORMATION_SCHEMA.VIEWS WHERE table_schema = 'drizzle';
s2: SELECT 
    tc.table_name, 
    tc.constraint_name, 
    cc.check_clause
FROM 
    information_schema.table_constraints tc
JOIN 
    information_schema.check_constraints cc 
    ON tc.constraint_name = cc.constraint_name
WHERE 
    tc.constraint_schema = 'drizzle'
AND 
    tc.constraint_type = 'CHECK';
s2: select count(*) as count from `users`;
s2: CREATE TABLE `tags` (
	`id` int NOT NULL,
	`label` varchar(20),
	CONSTRAINT `tags_id` PRIMARY KEY(`id`)
);
s2: ALTER TABLE `users` MODIFY COLUMN `name` varchar(120) DEFAULT 'x';
s3: USE `drizzle`;
s4: USE `drizzle`;
s4: insert into `users` (`id`, `email`, `name`, `role`, `active`, `meta`, `created_at`) values (default, 'a@x.io', 'A', 'admin', default, '{\"k\":[1,\"two\"]}', default), (default, 'b@x.io', default, default, default, default, default);
s4: insert into `users` (`id`, `email`, `name`, `role`, `active`, `meta`, `created_at`) values (default, 'a@x.io', default, default, default, default, default) on duplicate key update `name` = 'A2';
s4: insert into `posts` (`id`, `user_id`, `title`, `body`, `price`) values (default, 1, 'one', default, '9.99'), (default, 1, 'two', default, default), (default, 2, 'it\'s', default, default);
s4: select `id`, `email`, `name`, `role`, `active`, `meta`, `created_at` from `users` where (`users`.`active` = true and (`users`.`email` like '%x.io' or `users`.`name` is null)) order by `users`.`id` desc limit 10;
s4: select `users`.`email`, count(`posts`.`id`), sum(`posts`.`price`) from `users` left join `posts` on `posts`.`user_id` = `users`.`id` group by `users`.`id` having count(`posts`.`id`) > 0 order by `users`.`email` asc;
s4: select `users`.`id`, `users`.`email`, `users`.`name`, `users`.`role`, `users`.`active`, `users`.`meta`, `users`.`created_at`, `users_posts`.`data` as `posts` from `users` `users` left join lateral (select coalesce(json_arrayagg(json_array(`users_posts`.`id`, `users_posts`.`user_id`, `users_posts`.`title`, `users_posts`.`body`, `users_posts`.`price`)), json_array()) as `data` from (select *, row_number() over (order by `users_posts`.`id` desc) from `posts` `users_posts` where `users_posts`.`user_id` = `users`.`id` limit 1) `users_posts`) `users_posts` on true where `users`.`id` in (1, 2);
s4: select `posts`.`id`, `posts`.`user_id`, `posts`.`title`, `posts`.`body`, `posts`.`price`, `posts_user`.`data` as `user` from `posts` `posts` left join lateral (select json_array(`posts_user`.`id`, `posts_user`.`email`, `posts_user`.`name`, `posts_user`.`role`, `posts_user`.`active`, `posts_user`.`meta`, `posts_user`.`created_at`) as `data` from (select * from `users` `posts_user` where `posts_user`.`id` = `posts`.`user_id` limit 1) `posts_user`) `posts_user` on true limit 1;
s4: set transaction isolation level read committed;
s4: begin;
s4: update `users` set `name` = concat(`users`.`name`, '!') where `users`.`id` = 1;
s4: savepoint sp1;
s4: delete from `posts` where `posts`.`id` = 3;
s4: release savepoint sp1;
s4: commit;
s4: with `sq` as (select `id` from `users`) select `id` from `sq`;
s4: select `id`, `email`, `name`, `role`, `active`, `meta`, `created_at` from `users` where `users`.`id` = 1 for update;
s4 leaves;

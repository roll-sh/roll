set names 'utf8mb4' collate 'utf8mb4_unicode_ci', session sql_mode='ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES'
--;
set session transaction isolation level read committed
--;
use `laravel`;
--;
select exists (select 1 from information_schema.tables where table_schema = schema() and table_name = 'migrations' and table_type in ('BASE TABLE', 'SYSTEM VERSIONED')) as `exists`
--;
create table `migrations` (`id` int unsigned not null auto_increment primary key, `migration` varchar(255) not null, `batch` int not null) default character set utf8mb4 collate 'utf8mb4_unicode_ci'
--;
create table `users` (`id` bigint unsigned not null auto_increment primary key, `email` varchar(255) not null, `email_verified_at` timestamp null, `options` json null, `created_at` timestamp null, `score` double(8, 2) as (`a` * 2) stored, `kind` enum('a', 'b''c') not null default 'a') default character set utf8mb4 collate 'utf8mb4_unicode_ci' engine = InnoDB
--;
alter table `users` add unique `users_email_unique`(`email`)
--;
alter table `posts` add constraint `posts_user_id_foreign` foreign key (`user_id`) references `users` (`id`) on delete cascade on update set null
--;
alter table `users` add `votes` int not null after `email`, add `deleted_at` timestamp null
--;
alter table `users` drop `votes`, drop index `users_email_unique`
--;
alter table `users` modify `name` varchar(50) not null comment 'a comment'
--;
alter table `users` rename column `a` to `b`
--;
rename table `from` to `to`
--;
drop table if exists `users`
--;
alter table `t` add fulltext `t_body_fulltext`(`body`) with parser ngram, algorithm=inplace, lock=none
--;
select * from `users` where `email` = ? and `users`.`deleted_at` is null limit 1
--;
select count(*) as aggregate from `users` where (`votes` > ? or `name` = ?) and not exists (select * from `posts` where `users`.`id` = `posts`.`user_id`)
--;
insert into `users` (`email`, `name`) values (?, ?), (?, ?)
--;
insert ignore into `users` (`email`) values (?)
--;
insert into `users` (`email`, `votes`) values (?, ?) on duplicate key update `votes` = `votes` + 1, `name` = values(`name`)
--;
insert into `users` (`email`, `votes`) values (?, ?) as laravel_upsert_alias on duplicate key update `votes` = `laravel_upsert_alias`.`votes`
--;
insert into `t` () values ()
--;
update `users` inner join `posts` on `users`.`id` = `posts`.`user_id` set `votes` = ?, `options` = json_set(`options`, '$."enabled"', ?) where `users`.`id` = ?
--;
update `users` set `votes` = `votes` + 1, `users`.`updated_at` = ? where `id` = ? order by `id` desc limit 3
--;
delete `users` from `users` inner join `contacts` on `users`.`id` = `contacts`.`id` where `users`.`email` = ?
--;
delete from `sessions` where `last_activity` <= ? order by `id` limit 10
--;
select * from `jobs` where `queue` = ? and ((`reserved_at` is null and `available_at` <= ?) or (`reserved_at` <= ?)) order by `id` asc limit 1 FOR UPDATE SKIP LOCKED
--;
select * from `users` where json_unquote(json_extract(`options`, '$."language"')) = ? and json_contains(`options`, ?, '$."languages"') and json_length(`options`, '$."languages"') > ?
--;
select * from `users` where `options`->'$.language' = ? and `options`->>'$.language' in (?, ?)
--;
select * from (select *, row_number() over (partition by `user_id` order by `created_at` desc) as `laravel_row` from `posts`) as `laravel_table` where `laravel_row` <= 3 order by `laravel_row`
--;
(select * from `users`) union all (select * from `admins`) order by `id` asc limit 10 offset 5
--;
select `department`, sum(price) as total_sales from `orders` group by `department` having sum(price) > ?
--;
select * from `users` where date(`created_at`) = ? and year(`created_at`) = ? and time(`created_at`) > ?
--;
select * from `users` where match (`bio`) against (? in natural language mode) and `users`.`id` between ? and ?
--;
select * from `users` where (`a`, `b`) in ((?, ?), (?, ?)) order by rand() limit 1 lock in share mode
--;
select * from `users` cross join `colors` left join lateral (select * from `posts` where `user_id` = `users`.`id` limit 3) as `latest` on true
--;
truncate table `users`
--;
select column_name as `name`, data_type as `type_name`, column_type as `type`, collation_name as `collation`, is_nullable as `nullable`, column_default as `default`, column_comment as `comment`, generation_expression as `expression`, extra as `extra` from information_schema.columns where table_schema = 'laravel' and table_name = 'users' order by ordinal_position asc
--;
select index_name as `name`, group_concat(column_name order by seq_in_index) as `columns`, index_type as `type`, not non_unique as `unique` from information_schema.statistics where table_schema = schema() and table_name = 't' group by index_name, index_type, non_unique
--;
SET FOREIGN_KEY_CHECKS=0;
--;
START TRANSACTION
--;
SAVEPOINT trans2
--;
ROLLBACK TO SAVEPOINT trans2
--;
create or replace view `v` as select * from `users`
--;
explain select * from `users`
--;
kill 5

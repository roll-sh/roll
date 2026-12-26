# roll mysql beside MySQL 8.4.13

`ROLL_COMPAT=accept` (tests/compat.rs) writes this file: what is wrong by cause, those that stop most
applications first. The engine doesn't run statements yet (2026-12-26): only the parser is compared, and it reads and refuses
exactly what MySQL does in all of these. This is what waits for the engine.

The scripts under `apps/` are what these programs sent to the real server, taken from its general log:
WordPress, Laravel, Django, Rails (Active Record), Prisma, Drizzle, TypeORM, knex and Sequelize (`nodeorms`),
SQLAlchemy with Alembic and pandas, GORM, Metabase, phpMyAdmin (`pma`), and mysqldump with the other command line
tools (`tools`). Texts longer than 160 characters are replaced, and of reads of one shape two are kept.

| script | statements |
| --- | ---: |
| apps/django | 430 |
| apps/drizzle | 41 |
| apps/gorm | 81 |
| apps/laravel | 209 |
| apps/metabase | 82 |
| apps/nodeorms | 76 |
| apps/pma | 283 |
| apps/prisma | 188 |
| apps/rails | 124 |
| apps/sqlalchemy | 112 |
| apps/tools | 351 |
| apps/typeorm | 90 |
| apps/wordpress | 708 |
| basic/auto_increment | 40 |
| basic/defaults | 40 |
| basic/keys | 29 |
| basic/prepared | 38 |
| basic/tables | 49 |
| basic/writes | 50 |
| ddl/alter | 32 |
| ddl/foreign_keys | 34 |
| ddl/partitions_fulltext | 18 |
| ddl/programs | 34 |
| ddl/users | 23 |
| ddl/views | 21 |
| meta/show | 41 |
| query/groups | 25 |
| query/joins | 35 |
| query/order | 32 |
| query/subqueries | 40 |
| txn/deadlock | 11 |
| txn/implicit | 49 |
| txn/locks | 92 |
| txn/sessions | 50 |
| types/collations | 38 |
| types/compare | 25 |
| types/functions | 22 |
| types/json | 29 |
| types/strict | 49 |

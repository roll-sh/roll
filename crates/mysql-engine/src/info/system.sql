-- Tables of the server's own schemas that applications read, as a real 8.4.13 describes them.
CREATE TABLE mysql.columns_priv (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Db` char(64) COLLATE utf8mb3_bin NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Table_name` char(64) COLLATE utf8mb3_bin NOT NULL,
  `Column_name` char(64) COLLATE utf8mb3_bin NOT NULL,
  `Timestamp` timestamp NOT NULL,
  `Column_priv` set('Select','Insert','Update','References') COLLATE utf8mb3_general_ci NOT NULL,
  PRIMARY KEY (Host, User, Db, Table_name, Column_name)
);
CREATE TABLE mysql.db (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Db` char(64) COLLATE utf8mb3_bin NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Select_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Insert_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Update_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Delete_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Drop_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Grant_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `References_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Index_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Alter_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_tmp_table_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Lock_tables_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_view_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Show_view_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_routine_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Alter_routine_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Execute_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Event_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Trigger_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  PRIMARY KEY (Host, User, Db)
);
CREATE TABLE mysql.default_roles (
  `HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  `DEFAULT_ROLE_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `DEFAULT_ROLE_USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  PRIMARY KEY (HOST, USER, DEFAULT_ROLE_HOST, DEFAULT_ROLE_USER)
);
CREATE TABLE mysql.func (
  `name` char(64) COLLATE utf8mb3_bin NOT NULL,
  `ret` tinyint NOT NULL,
  `dl` char(128) COLLATE utf8mb3_bin NOT NULL,
  `type` enum('function','aggregate') COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE mysql.global_grants (
  `USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  `HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `PRIV` char(32) COLLATE utf8mb3_general_ci NOT NULL,
  `WITH_GRANT_OPTION` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  PRIMARY KEY (USER, HOST, PRIV)
);
CREATE TABLE mysql.innodb_index_stats (
  `database_name` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `table_name` varchar(199) COLLATE utf8mb3_bin NOT NULL,
  `index_name` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `last_update` timestamp NOT NULL,
  `stat_name` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `stat_value` bigint unsigned NOT NULL,
  `sample_size` bigint unsigned,
  `stat_description` varchar(1024) COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE mysql.innodb_table_stats (
  `database_name` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `table_name` varchar(199) COLLATE utf8mb3_bin NOT NULL,
  `last_update` timestamp NOT NULL,
  `n_rows` bigint unsigned NOT NULL,
  `clustered_index_size` bigint unsigned NOT NULL,
  `sum_of_other_index_sizes` bigint unsigned NOT NULL
);
CREATE TABLE mysql.plugin (
  `name` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `dl` varchar(128) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE mysql.procs_priv (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Db` char(64) COLLATE utf8mb3_bin NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Routine_name` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Routine_type` enum('FUNCTION','PROCEDURE') COLLATE utf8mb3_bin NOT NULL,
  `Grantor` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `Proc_priv` set('Execute','Alter Routine','Grant') COLLATE utf8mb3_general_ci NOT NULL,
  `Timestamp` timestamp NOT NULL,
  PRIMARY KEY (Host, User, Db, Routine_name, Routine_type),
  KEY Grantor (Grantor)
);
CREATE TABLE mysql.proxies_priv (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Proxied_host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Proxied_user` char(32) COLLATE utf8mb3_bin NOT NULL,
  `With_grant` tinyint(1) NOT NULL,
  `Grantor` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `Timestamp` timestamp NOT NULL,
  PRIMARY KEY (Host, User, Proxied_host, Proxied_user),
  KEY Grantor (Grantor)
);
CREATE TABLE mysql.role_edges (
  `FROM_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `FROM_USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  `TO_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `TO_USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  `WITH_ADMIN_OPTION` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  PRIMARY KEY (FROM_HOST, FROM_USER, TO_HOST, TO_USER)
);
CREATE TABLE mysql.servers (
  `Server_name` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Db` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Username` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Password` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Port` int NOT NULL,
  `Socket` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Wrapper` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Owner` char(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE mysql.tables_priv (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `Db` char(64) COLLATE utf8mb3_bin NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Table_name` char(64) COLLATE utf8mb3_bin NOT NULL,
  `Grantor` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `Timestamp` timestamp NOT NULL,
  `Table_priv` set('Select','Insert','Update','Delete','Create','Drop','Grant','References','Index','Alter','Create View','Show view','Trigger') COLLATE utf8mb3_general_ci NOT NULL,
  `Column_priv` set('Select','Insert','Update','References') COLLATE utf8mb3_general_ci NOT NULL,
  PRIMARY KEY (Host, User, Db, Table_name),
  KEY Grantor (Grantor)
);
CREATE TABLE mysql.time_zone (
  `Time_zone_id` int unsigned NOT NULL,
  `Use_leap_seconds` enum('Y','N') COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE mysql.time_zone_name (
  `Name` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `Time_zone_id` int unsigned NOT NULL
);
CREATE TABLE mysql.user (
  `Host` char(255) COLLATE ascii_general_ci NOT NULL,
  `User` char(32) COLLATE utf8mb3_bin NOT NULL,
  `Select_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Insert_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Update_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Delete_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Drop_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Reload_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Shutdown_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Process_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `File_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Grant_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `References_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Index_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Alter_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Show_db_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Super_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_tmp_table_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Lock_tables_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Execute_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Repl_slave_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Repl_client_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_view_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Show_view_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_routine_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Alter_routine_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_user_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Event_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Trigger_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_tablespace_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `ssl_type` enum('','ANY','X509','SPECIFIED') COLLATE utf8mb3_general_ci NOT NULL,
  `ssl_cipher` blob NOT NULL,
  `x509_issuer` blob NOT NULL,
  `x509_subject` blob NOT NULL,
  `max_questions` int unsigned NOT NULL,
  `max_updates` int unsigned NOT NULL,
  `max_connections` int unsigned NOT NULL,
  `max_user_connections` int unsigned NOT NULL,
  `plugin` char(64) COLLATE utf8mb3_bin NOT NULL,
  `authentication_string` text COLLATE utf8mb3_bin,
  `password_expired` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `password_last_changed` timestamp,
  `password_lifetime` smallint unsigned,
  `account_locked` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Create_role_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Drop_role_priv` enum('N','Y') COLLATE utf8mb3_general_ci NOT NULL,
  `Password_reuse_history` smallint unsigned,
  `Password_reuse_time` smallint unsigned,
  `Password_require_current` enum('N','Y') COLLATE utf8mb3_general_ci,
  `User_attributes` json,
  PRIMARY KEY (Host, User)
);
CREATE TABLE performance_schema.data_locks (
  `ENGINE` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `ENGINE_LOCK_ID` varchar(128) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `ENGINE_TRANSACTION_ID` bigint unsigned,
  `THREAD_ID` bigint unsigned,
  `EVENT_ID` bigint unsigned,
  `OBJECT_SCHEMA` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `OBJECT_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `PARTITION_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `SUBPARTITION_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `INDEX_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `OBJECT_INSTANCE_BEGIN` bigint unsigned NOT NULL,
  `LOCK_TYPE` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `LOCK_MODE` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `LOCK_STATUS` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `LOCK_DATA` varchar(8192) COLLATE utf8mb4_0900_ai_ci
);
CREATE TABLE performance_schema.events_statements_summary_by_digest (
  `SCHEMA_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `DIGEST` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `DIGEST_TEXT` longtext COLLATE utf8mb4_0900_ai_ci,
  `COUNT_STAR` bigint unsigned NOT NULL,
  `SUM_TIMER_WAIT` bigint unsigned NOT NULL,
  `MIN_TIMER_WAIT` bigint unsigned NOT NULL,
  `AVG_TIMER_WAIT` bigint unsigned NOT NULL,
  `MAX_TIMER_WAIT` bigint unsigned NOT NULL,
  `SUM_LOCK_TIME` bigint unsigned NOT NULL,
  `SUM_ERRORS` bigint unsigned NOT NULL,
  `SUM_WARNINGS` bigint unsigned NOT NULL,
  `SUM_ROWS_AFFECTED` bigint unsigned NOT NULL,
  `SUM_ROWS_SENT` bigint unsigned NOT NULL,
  `SUM_ROWS_EXAMINED` bigint unsigned NOT NULL,
  `SUM_CREATED_TMP_DISK_TABLES` bigint unsigned NOT NULL,
  `SUM_CREATED_TMP_TABLES` bigint unsigned NOT NULL,
  `SUM_SELECT_FULL_JOIN` bigint unsigned NOT NULL,
  `SUM_SELECT_FULL_RANGE_JOIN` bigint unsigned NOT NULL,
  `SUM_SELECT_RANGE` bigint unsigned NOT NULL,
  `SUM_SELECT_RANGE_CHECK` bigint unsigned NOT NULL,
  `SUM_SELECT_SCAN` bigint unsigned NOT NULL,
  `SUM_SORT_MERGE_PASSES` bigint unsigned NOT NULL,
  `SUM_SORT_RANGE` bigint unsigned NOT NULL,
  `SUM_SORT_ROWS` bigint unsigned NOT NULL,
  `SUM_SORT_SCAN` bigint unsigned NOT NULL,
  `SUM_NO_INDEX_USED` bigint unsigned NOT NULL,
  `SUM_NO_GOOD_INDEX_USED` bigint unsigned NOT NULL,
  `SUM_CPU_TIME` bigint unsigned NOT NULL,
  `MAX_CONTROLLED_MEMORY` bigint unsigned NOT NULL,
  `MAX_TOTAL_MEMORY` bigint unsigned NOT NULL,
  `COUNT_SECONDARY` bigint unsigned NOT NULL,
  `FIRST_SEEN` timestamp(6) NOT NULL,
  `LAST_SEEN` timestamp(6) NOT NULL,
  `QUANTILE_95` bigint unsigned NOT NULL,
  `QUANTILE_99` bigint unsigned NOT NULL,
  `QUANTILE_999` bigint unsigned NOT NULL,
  `QUERY_SAMPLE_TEXT` longtext COLLATE utf8mb4_0900_ai_ci,
  `QUERY_SAMPLE_SEEN` timestamp(6) NOT NULL,
  `QUERY_SAMPLE_TIMER_WAIT` bigint unsigned NOT NULL
);
CREATE TABLE performance_schema.global_status (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` varchar(1024) COLLATE utf8mb4_0900_ai_ci,
  PRIMARY KEY (`VARIABLE_NAME`)
);
CREATE TABLE performance_schema.global_variables (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` varchar(1024) COLLATE utf8mb4_0900_ai_ci,
  PRIMARY KEY (`VARIABLE_NAME`)
);
CREATE TABLE performance_schema.metadata_locks (
  `OBJECT_TYPE` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `OBJECT_SCHEMA` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `OBJECT_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `OBJECT_INSTANCE_BEGIN` bigint unsigned NOT NULL,
  `LOCK_TYPE` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `LOCK_DURATION` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `LOCK_STATUS` varchar(32) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `SOURCE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `OWNER_THREAD_ID` bigint unsigned,
  `OWNER_EVENT_ID` bigint unsigned,
  PRIMARY KEY (`OBJECT_INSTANCE_BEGIN`),
  KEY `OBJECT_TYPE` (`OBJECT_TYPE`, `OBJECT_SCHEMA`, `OBJECT_NAME`, `COLUMN_NAME`),
  KEY `OWNER_THREAD_ID` (`OWNER_THREAD_ID`, `OWNER_EVENT_ID`)
);
CREATE TABLE performance_schema.persisted_variables (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` varchar(1024) COLLATE utf8mb4_0900_ai_ci
);
CREATE TABLE performance_schema.processlist (
  `ID` bigint unsigned NOT NULL,
  `USER` varchar(32) COLLATE utf8mb4_0900_ai_ci,
  `HOST` varchar(261) COLLATE ascii_general_ci,
  `DB` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `COMMAND` varchar(16) COLLATE utf8mb4_0900_ai_ci,
  `TIME` bigint,
  `STATE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `INFO` longtext COLLATE utf8mb4_0900_ai_ci,
  `EXECUTION_ENGINE` enum('PRIMARY','SECONDARY') COLLATE utf8mb4_0900_ai_ci,
  PRIMARY KEY (`ID`)
);
CREATE TABLE performance_schema.session_connect_attrs (
  `PROCESSLIST_ID` bigint unsigned NOT NULL,
  `ATTR_NAME` varchar(32) COLLATE utf8mb4_bin NOT NULL,
  `ATTR_VALUE` varchar(1024) COLLATE utf8mb4_bin,
  `ORDINAL_POSITION` int,
  PRIMARY KEY (`PROCESSLIST_ID`, `ATTR_NAME`)
);
CREATE TABLE performance_schema.session_account_connect_attrs (
  `PROCESSLIST_ID` bigint unsigned NOT NULL,
  `ATTR_NAME` varchar(32) COLLATE utf8mb4_bin NOT NULL,
  `ATTR_VALUE` varchar(1024) COLLATE utf8mb4_bin,
  `ORDINAL_POSITION` int,
  PRIMARY KEY (`PROCESSLIST_ID`, `ATTR_NAME`)
);
CREATE TABLE performance_schema.session_status (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` varchar(1024) COLLATE utf8mb4_0900_ai_ci,
  PRIMARY KEY (`VARIABLE_NAME`)
);
CREATE TABLE performance_schema.session_variables (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` varchar(1024) COLLATE utf8mb4_0900_ai_ci,
  PRIMARY KEY (`VARIABLE_NAME`)
);
CREATE TABLE performance_schema.threads (
  `THREAD_ID` bigint unsigned NOT NULL,
  `NAME` varchar(128) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `TYPE` varchar(10) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `PROCESSLIST_ID` bigint unsigned,
  `PROCESSLIST_USER` varchar(32) COLLATE utf8mb4_0900_ai_ci,
  `PROCESSLIST_HOST` varchar(255) COLLATE ascii_general_ci,
  `PROCESSLIST_DB` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `PROCESSLIST_COMMAND` varchar(16) COLLATE utf8mb4_0900_ai_ci,
  `PROCESSLIST_TIME` bigint,
  `PROCESSLIST_STATE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `PROCESSLIST_INFO` longtext COLLATE utf8mb4_0900_ai_ci,
  `PARENT_THREAD_ID` bigint unsigned,
  `ROLE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `INSTRUMENTED` enum('YES','NO') COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `HISTORY` enum('YES','NO') COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `CONNECTION_TYPE` varchar(16) COLLATE utf8mb4_0900_ai_ci,
  `THREAD_OS_ID` bigint unsigned,
  `RESOURCE_GROUP` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `EXECUTION_ENGINE` enum('PRIMARY','SECONDARY') COLLATE utf8mb4_0900_ai_ci,
  `CONTROLLED_MEMORY` bigint unsigned NOT NULL,
  `MAX_CONTROLLED_MEMORY` bigint unsigned NOT NULL,
  `TOTAL_MEMORY` bigint unsigned NOT NULL,
  `MAX_TOTAL_MEMORY` bigint unsigned NOT NULL,
  `TELEMETRY_ACTIVE` enum('YES','NO') COLLATE utf8mb4_0900_ai_ci NOT NULL,
  PRIMARY KEY (`THREAD_ID`),
  KEY `PROCESSLIST_ID` (`PROCESSLIST_ID`),
  KEY `THREAD_OS_ID` (`THREAD_OS_ID`),
  KEY `NAME` (`NAME`),
  KEY `PROCESSLIST_ACCOUNT` (`PROCESSLIST_USER`, `PROCESSLIST_HOST`),
  KEY `PROCESSLIST_HOST` (`PROCESSLIST_HOST`),
  KEY `RESOURCE_GROUP` (`RESOURCE_GROUP`)
);
CREATE TABLE performance_schema.user_variables_by_thread (
  `THREAD_ID` bigint unsigned NOT NULL,
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_VALUE` longblob
);
CREATE TABLE performance_schema.variables_info (
  `VARIABLE_NAME` varchar(64) COLLATE utf8mb4_0900_ai_ci NOT NULL,
  `VARIABLE_SOURCE` enum('COMPILED','GLOBAL','SERVER','EXPLICIT','EXTRA','USER','LOGIN','COMMAND_LINE','PERSISTED','DYNAMIC') COLLATE utf8mb4_0900_ai_ci,
  `VARIABLE_PATH` varchar(1024) COLLATE utf8mb4_0900_ai_ci,
  `MIN_VALUE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `MAX_VALUE` varchar(64) COLLATE utf8mb4_0900_ai_ci,
  `SET_TIME` timestamp(6),
  `SET_USER` char(32) COLLATE utf8mb4_bin,
  `SET_HOST` char(255) COLLATE ascii_general_ci
);

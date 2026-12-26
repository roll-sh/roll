SHOW STATUS LIKE 'Threads_connected';
-- volatile: Value
SHOW GLOBAL STATUS LIKE 'uptime';
-- volatile: Value
SHOW SESSION STATUS WHERE Variable_name IN ('Questions', 'Com_select', 'Uptime', 'Connections', 'Bytes_sent', 'Last_query_cost', 'Ssl_cipher', 'Ssl_version', 'Max_used_connections', 'Aborted_connects', 'Slow_queries');
SHOW STATUS LIKE 'nothing%';
-- volatile: VARIABLE_VALUE
SELECT * FROM performance_schema.session_status WHERE VARIABLE_NAME IN ('Questions', 'Threads_connected', 'Uptime') ORDER BY 1;
-- volatile: VARIABLE_VALUE
SELECT * FROM performance_schema.global_status WHERE VARIABLE_NAME IN ('Questions', 'Threads_connected', 'Uptime') ORDER BY 1;
FLUSH STATUS;
-- volatile: PROCESSLIST_ID ATTR_VALUE
SELECT * FROM performance_schema.session_connect_attrs WHERE ATTR_NAME = '_client_name';
-- volatile: PROCESSLIST_ID ATTR_VALUE
SELECT * FROM performance_schema.session_account_connect_attrs WHERE ATTR_NAME = '_client_name' AND PROCESSLIST_ID = CONNECTION_ID();
CREATE TABLE t (at TIMESTAMP NULL, d DATETIME);
SET time_zone = '+00:00';
INSERT INTO t VALUES ('2026-06-01 12:00:00', '2026-06-01 12:00:00');
SET time_zone = '+05:30';
SELECT at, d, UNIX_TIMESTAMP(at), at = '2026-06-01 17:30:00', CONCAT(at) FROM t;
SET time_zone = '+00:00';
SELECT * FROM t;
SET time_zone = 'nowhere';
SELECT @@time_zone, @@session.time_zone = @@global.time_zone;
LOCK TABLES t READ;
SELECT GET_LOCK('l', 0);
-- volatile: OBJECT_INSTANCE_BEGIN SOURCE OWNER_THREAD_ID OWNER_EVENT_ID
SELECT * FROM performance_schema.metadata_locks WHERE OBJECT_TYPE IN ('TABLE', 'USER LEVEL LOCK') AND OBJECT_SCHEMA <=> IF(OBJECT_TYPE = 'TABLE', 'test', NULL) ORDER BY OBJECT_TYPE;

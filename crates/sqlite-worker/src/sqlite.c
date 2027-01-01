/*
** SQLite as roll sqlite's worker runs it: the whole library, private to this file, and the few functions the worker
** calls, as roll_sqlite3_*. (rolld has another copy, rusqlite's: the two must not share a symbol.)
*/
#define SQLITE_API static
#define SQLITE_EXTERN

#define SQLITE_THREADSAFE 2 /* a connection stays on its thread */
#define SQLITE_TEMP_STORE 3 /* no temporary files */
#define SQLITE_MAX_MMAP_SIZE 0
#define SQLITE_DEFAULT_FOREIGN_KEYS 1
#define SQLITE_OMIT_SHARED_CACHE 1
#define SQLITE_ENABLE_API_ARMOR 1
#define SQLITE_ENABLE_COLUMN_METADATA 1
#define SQLITE_ENABLE_DBSTAT_VTAB 1
#define SQLITE_ENABLE_FTS3 1
#define SQLITE_ENABLE_FTS3_PARENTHESIS 1
#define SQLITE_ENABLE_FTS5 1
#define SQLITE_ENABLE_GEOPOLY 1
#define SQLITE_ENABLE_MATH_FUNCTIONS 1
#define SQLITE_ENABLE_RTREE 1
#define SQLITE_ENABLE_STAT4 1
#define SQLITE_ENABLE_STMT_SCANSTATUS 1 /* rows read */
#define SQLITE_SOUNDEX 1
#define HAVE_ISNAN 1
#define HAVE_LOCALTIME_R 1
#define HAVE_USLEEP 1

/* Scan status also times every opcode, which costs more than most opcodes: only its row counts are used. */
#define SQLITE_HWTIME_H
#include "sqlite3.c"
static sqlite3_uint64 sqlite3Hwtime(void){ return 0; }

extern int sqlite3_vec_init(sqlite3*, char**, const sqlite3_api_routines*);

#define W(ret, name, params, args) ret roll_##name params { return name args; }
#define V(name, params, args) void roll_##name params { name args; }

W(int, sqlite3_open_v2, (const char *f, sqlite3 **db, int flags, const char *vfs), (f, db, flags, vfs))
W(int, sqlite3_close, (sqlite3 *db), (db))
W(int, sqlite3_prepare_v3, (sqlite3 *db, const char *z, int n, unsigned f, sqlite3_stmt **s, const char **tail), (db, z, n, f, s, tail))
W(int, sqlite3_step, (sqlite3_stmt *s), (s))
W(int, sqlite3_reset, (sqlite3_stmt *s), (s))
W(int, sqlite3_finalize, (sqlite3_stmt *s), (s))
W(int, sqlite3_exec, (sqlite3 *db, const char *z), (db, z, 0, 0, 0))
W(int, sqlite3_bind_null, (sqlite3_stmt *s, int i), (s, i))
W(int, sqlite3_bind_int64, (sqlite3_stmt *s, int i, sqlite3_int64 v), (s, i, v))
W(int, sqlite3_bind_double, (sqlite3_stmt *s, int i, double v), (s, i, v))
/* (Bound without a copy: the caller keeps the bytes until the statement is finalized.) */
W(int, sqlite3_bind_text64, (sqlite3_stmt *s, int i, const char *z, sqlite3_uint64 n), (s, i, z, n, SQLITE_STATIC, SQLITE_UTF8))
W(int, sqlite3_bind_blob64, (sqlite3_stmt *s, int i, const void *z, sqlite3_uint64 n), (s, i, z, n, SQLITE_STATIC))
W(int, sqlite3_bind_parameter_count, (sqlite3_stmt *s), (s))
W(const char*, sqlite3_bind_parameter_name, (sqlite3_stmt *s, int i), (s, i))
W(int, sqlite3_column_count, (sqlite3_stmt *s), (s))
W(const char*, sqlite3_column_name, (sqlite3_stmt *s, int i), (s, i))
W(const char*, sqlite3_column_decltype, (sqlite3_stmt *s, int i), (s, i))
W(int, sqlite3_column_type, (sqlite3_stmt *s, int i), (s, i))
W(sqlite3_int64, sqlite3_column_int64, (sqlite3_stmt *s, int i), (s, i))
W(double, sqlite3_column_double, (sqlite3_stmt *s, int i), (s, i))
W(const unsigned char*, sqlite3_column_text, (sqlite3_stmt *s, int i), (s, i))
W(const void*, sqlite3_column_blob, (sqlite3_stmt *s, int i), (s, i))
W(int, sqlite3_column_bytes, (sqlite3_stmt *s, int i), (s, i))
W(int, sqlite3_stmt_readonly, (sqlite3_stmt *s), (s))
W(int, sqlite3_stmt_isexplain, (sqlite3_stmt *s), (s))
W(int, sqlite3_extended_errcode, (sqlite3 *db), (db))
W(const char*, sqlite3_errmsg, (sqlite3 *db), (db))
W(sqlite3_int64, sqlite3_changes64, (sqlite3 *db), (db))
W(sqlite3_int64, sqlite3_total_changes64, (sqlite3 *db), (db))
W(sqlite3_int64, sqlite3_last_insert_rowid, (sqlite3 *db), (db))
W(int, sqlite3_get_autocommit, (sqlite3 *db), (db))
V(sqlite3_interrupt, (sqlite3 *db), (db))
V(sqlite3_progress_handler, (sqlite3 *db, int n, int (*f)(void*), void *p), (db, n, f, p))
W(int, sqlite3_set_authorizer, (sqlite3 *db, int (*f)(void*, int, const char*, const char*, const char*, const char*), void *p), (db, f, p))
W(int, sqlite3_busy_handler, (sqlite3 *db, int (*f)(void*, int), void *p), (db, f, p))
W(int, sqlite3_limit, (sqlite3 *db, int id, int v), (db, id, v))
W(sqlite3_int64, sqlite3_hard_heap_limit64, (sqlite3_int64 n), (n))
W(sqlite3_int64, sqlite3_soft_heap_limit64, (sqlite3_int64 n), (n))
W(void*, sqlite3_malloc64, (sqlite3_uint64 n), (n))

int roll_sqlite3_db_config(sqlite3 *db, int op, int on){ return sqlite3_db_config(db, op, on, (int*)0); }
/* (It says what went wrong there, whether anybody wants to know or not.) */
int roll_sqlite3_vec(sqlite3 *db){
  char *why = 0;
  int rc = sqlite3_vec_init(db, &why, &sqlite3Apis);
  sqlite3_free(why);
  return rc;
}

/* The most pages the database may have. What it has already stays, also if that's more. */
void roll_sqlite3_max_pages(sqlite3 *db, unsigned int most){
  sqlite3_mutex_enter(db->mutex);
  sqlite3BtreeMaxPageCount(db->aDb[0].pBt, most);
  sqlite3_mutex_leave(db->mutex);
}

/* The connection has a new user, whose counts these are. */
void roll_sqlite3_set_counts(sqlite3 *db, sqlite3_int64 rowid, sqlite3_int64 changes, sqlite3_int64 total){
  db->lastRowid = rowid;
  db->nChange = changes;
  db->nTotalChange = total;
}

/* What SQLite allocates is counted with all else that the worker holds (`worker/memory.rs`), which may refuse it. */
extern int roll_sqlite_memory_take(sqlite3_uint64 n);
extern void roll_sqlite_memory_give(sqlite3_uint64 n);
static sqlite3_mem_methods uncounted;
static void *countedMalloc(int n){
  void *p;
  if( !roll_sqlite_memory_take(n) ) return 0;
  p = uncounted.xMalloc(n);
  roll_sqlite_memory_give(p ? n - uncounted.xSize(p) : n);
  return p;
}
static void countedFree(void *p){
  int n = uncounted.xSize(p);
  uncounted.xFree(p);
  roll_sqlite_memory_give(n);
}
static void *countedRealloc(void *p, int n){
  int had = uncounted.xSize(p);
  void *q;
  if( n>had && !roll_sqlite_memory_take(n-had) ) return 0;
  q = uncounted.xRealloc(p, n);
  if( q ) had += (n>had ? n-had : 0) - uncounted.xSize(q);
  else had = n>had ? n-had : 0;
  roll_sqlite_memory_give(had);
  return q;
}
static int counted(void){
  sqlite3_mem_methods m;
  int rc = sqlite3_config(SQLITE_CONFIG_GETMALLOC, &uncounted);
  if( rc!=SQLITE_OK ) return rc;
  m = uncounted;
  m.xMalloc = countedMalloc;
  m.xFree = countedFree;
  m.xRealloc = countedRealloc;
  return sqlite3_config(SQLITE_CONFIG_MALLOC, &m);
}

/* The one file system there is from now on: SQLite's own are gone, by name too. */
int roll_sqlite3_only_vfs(sqlite3_vfs *vfs){
  sqlite3_vfs *old;
  int rc = counted();
  if( rc==SQLITE_OK ) rc = sqlite3_initialize();
  if( rc!=SQLITE_OK ) return rc;
  while( (old = sqlite3_vfs_find(0))!=0 ) sqlite3_vfs_unregister(old);
  return sqlite3_vfs_register(vfs, 1);
}

/* How many rows the statement's loops visited since it was prepared. */
sqlite3_int64 roll_sqlite3_rows_read(sqlite3_stmt *s){
  sqlite3_int64 sum = 0, n = 0;
  int i;
  for(i=0; sqlite3_stmt_scanstatus_v2(s, i, SQLITE_SCANSTAT_NVISIT, SQLITE_SCANSTAT_COMPLEX, &n)==0; i++){
    if( n>0 ) sum += n;
  }
  return sum;
}

/* How many entries of indexes a program wrote. A cursor that it opened to write is an index's, not one of its own temporary
** tables'; the entries of a WITHOUT ROWID table's own index are its rows, which are counted as changes. */
static void index_entries(const Op *aOp, int nOp, u64 *inserted, u64 *deleted){
  int i, j;
  for(i=0; i<nOp; i++){
    const Op *op = &aOp[i];
    if( op->opcode!=OP_IdxInsert && op->opcode!=OP_IdxDelete ) continue;
    if( op->nExec==0 || (op->opcode==OP_IdxInsert && (op->p5 & OPFLAG_NCHANGE)) ) continue;
    for(j=0; j<nOp && !(aOp[j].opcode==OP_OpenWrite && aOp[j].p1==op->p1); j++){}
    if( j<nOp ) *(op->opcode==OP_IdxInsert ? inserted : deleted) += op->nExec;
  }
}

/* The same for a statement that ran, with its triggers and foreign keys. One that's moved counts once. */
sqlite3_int64 roll_sqlite3_index_rows(sqlite3_stmt *s){
  Vdbe *v = (Vdbe*)s;
  SubProgram *p;
  u64 inserted = 0, deleted = 0;
  index_entries(v->aOp, v->nOp, &inserted, &deleted);
  for(p=v->pProgram; p; p=p->pNext) index_entries(p->aOp, p->nOp, &inserted, &deleted);
  return (sqlite3_int64)(inserted>deleted ? inserted : deleted);
}

/* A function for the tests of the confinement: what a tenant could do had SQLite a bug that ran their code. */
W(int, sqlite3_create_function_v2, (sqlite3 *db, const char *z, int n, void (*f)(sqlite3_context*, int, sqlite3_value**)), (db, z, n, SQLITE_UTF8, 0, f, 0, 0, 0))
W(const unsigned char*, sqlite3_value_text, (sqlite3_value *v), (v))
V(sqlite3_result_text, (sqlite3_context *c, const char *z, int n), (c, z, n, SQLITE_TRANSIENT))

//! The worker's own SQLite (`src/sqlite.c`).

use libsqlite3_sys::{sqlite3, sqlite3_context, sqlite3_stmt, sqlite3_value, sqlite3_vfs};
use std::ffi::{c_char, c_double, c_int, c_uint, c_void};

pub type Authorizer = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, *const c_char, *const c_char, *const c_char) -> c_int;
pub type Function = unsafe extern "C" fn(*mut sqlite3_context, c_int, *mut *mut sqlite3_value);

macro_rules! functions {
    ($($link:literal $name:ident($($arg:ident: $t:ty),*) $(-> $ret:ty)?;)*) => {
        unsafe extern "C" { $(#[link_name = $link] pub fn $name($($arg: $t),*) $(-> $ret)?;)* }
    };
}

functions! {
    "roll_sqlite3_open_v2" open_v2(file: *const c_char, db: *mut *mut sqlite3, flags: c_int, vfs: *const c_char) -> c_int;
    "roll_sqlite3_close" close(db: *mut sqlite3) -> c_int;
    "roll_sqlite3_prepare_v3" prepare_v3(db: *mut sqlite3, sql: *const c_char, n: c_int, flags: c_uint, stmt: *mut *mut sqlite3_stmt, tail: *mut *const c_char) -> c_int;
    "roll_sqlite3_step" step(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_reset" reset(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_finalize" finalize(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_exec" exec(db: *mut sqlite3, sql: *const c_char) -> c_int;
    "roll_sqlite3_bind_null" bind_null(s: *mut sqlite3_stmt, i: c_int) -> c_int;
    "roll_sqlite3_bind_int64" bind_int64(s: *mut sqlite3_stmt, i: c_int, v: i64) -> c_int;
    "roll_sqlite3_bind_double" bind_double(s: *mut sqlite3_stmt, i: c_int, v: c_double) -> c_int;
    "roll_sqlite3_bind_text64" bind_text64(s: *mut sqlite3_stmt, i: c_int, z: *const c_char, n: u64) -> c_int;
    "roll_sqlite3_bind_blob64" bind_blob64(s: *mut sqlite3_stmt, i: c_int, z: *const c_void, n: u64) -> c_int;
    "roll_sqlite3_bind_parameter_count" bind_parameter_count(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_bind_parameter_name" bind_parameter_name(s: *mut sqlite3_stmt, i: c_int) -> *const c_char;
    "roll_sqlite3_column_count" column_count(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_column_name" column_name(s: *mut sqlite3_stmt, i: c_int) -> *const c_char;
    "roll_sqlite3_column_decltype" column_decltype(s: *mut sqlite3_stmt, i: c_int) -> *const c_char;
    "roll_sqlite3_column_type" column_type(s: *mut sqlite3_stmt, i: c_int) -> c_int;
    "roll_sqlite3_column_int64" column_int64(s: *mut sqlite3_stmt, i: c_int) -> i64;
    "roll_sqlite3_column_double" column_double(s: *mut sqlite3_stmt, i: c_int) -> c_double;
    "roll_sqlite3_column_text" column_text(s: *mut sqlite3_stmt, i: c_int) -> *const u8;
    "roll_sqlite3_column_blob" column_blob(s: *mut sqlite3_stmt, i: c_int) -> *const c_void;
    "roll_sqlite3_column_bytes" column_bytes(s: *mut sqlite3_stmt, i: c_int) -> c_int;
    "roll_sqlite3_stmt_readonly" stmt_readonly(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_stmt_isexplain" stmt_isexplain(s: *mut sqlite3_stmt) -> c_int;
    "roll_sqlite3_extended_errcode" extended_errcode(db: *mut sqlite3) -> c_int;
    "roll_sqlite3_errmsg" errmsg(db: *mut sqlite3) -> *const c_char;
    "roll_sqlite3_changes64" changes64(db: *mut sqlite3) -> i64;
    "roll_sqlite3_total_changes64" total_changes64(db: *mut sqlite3) -> i64;
    "roll_sqlite3_last_insert_rowid" last_insert_rowid(db: *mut sqlite3) -> i64;
    "roll_sqlite3_max_pages" max_pages(db: *mut sqlite3, most: c_uint);
    "roll_sqlite3_set_counts" set_counts(db: *mut sqlite3, last_insert_rowid: i64, changes: i64, total_changes: i64);
    "roll_sqlite3_get_autocommit" get_autocommit(db: *mut sqlite3) -> c_int;
    "roll_sqlite3_interrupt" interrupt(db: *mut sqlite3);
    "roll_sqlite3_progress_handler" progress_handler(db: *mut sqlite3, n: c_int, f: unsafe extern "C" fn(*mut c_void) -> c_int, p: *mut c_void);
    "roll_sqlite3_set_authorizer" set_authorizer(db: *mut sqlite3, f: Authorizer, p: *mut c_void) -> c_int;
    "roll_sqlite3_busy_handler" busy_handler(db: *mut sqlite3, f: unsafe extern "C" fn(*mut c_void, c_int) -> c_int, p: *mut c_void) -> c_int;
    "roll_sqlite3_limit" limit(db: *mut sqlite3, id: c_int, v: c_int) -> c_int;
    "roll_sqlite3_hard_heap_limit64" hard_heap_limit64(n: i64) -> i64;
    "roll_sqlite3_soft_heap_limit64" soft_heap_limit64(n: i64) -> i64;
    "roll_sqlite3_malloc64" malloc64(n: u64) -> *mut c_void;
    "roll_sqlite3_db_config" db_config(db: *mut sqlite3, op: c_int, on: c_int) -> c_int;
    "roll_sqlite3_vec" vec(db: *mut sqlite3) -> c_int;
    "roll_sqlite3_only_vfs" only_vfs(vfs: *mut sqlite3_vfs) -> c_int;
    "roll_sqlite3_rows_read" rows_read(s: *mut sqlite3_stmt) -> i64;
    "roll_sqlite3_index_rows" index_rows(s: *mut sqlite3_stmt) -> i64;
    "roll_sqlite3_create_function_v2" create_function(db: *mut sqlite3, name: *const c_char, args: c_int, f: Function) -> c_int;
    "roll_sqlite3_value_text" value_text(v: *mut sqlite3_value) -> *const u8;
    "roll_sqlite3_result_text" result_text(c: *mut sqlite3_context, z: *const c_char, n: c_int);
}

unsafe extern "C" {
    /// libc's, which the libc crate leaves out.
    pub fn tzset();
}

/// A C string SQLite gave, or nothing for NULL.
///
/// # Safety
/// `z` is NULL or a NUL-terminated string that lives as long as this call.
pub unsafe fn text(z: *const c_char) -> Option<String> {
    (!z.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(z) }.to_string_lossy().into_owned())
}

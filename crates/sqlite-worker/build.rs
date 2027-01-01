//! Compiles the worker's own SQLite: the sources of `libsqlite3-sys` (the SQLite the rest of roll uses), with every symbol private
//! to `src/sqlite.c`, so both can be in rolld. A build flag for the shared copy would do less and reach every other product.

fn main() {
    let sqlite = std::env::var("DEP_SQLITE3_INCLUDE").expect("libsqlite3-sys says where its bundled sources are");
    for f in ["build.rs", "src/sqlite.c", "vendor/sqlite-vec/sqlite-vec.c"] {
        println!("cargo:rerun-if-changed={f}");
    }
    let build = |file: &str| {
        let mut b = cc::Build::new();
        // (Optimised in a debug build too: tests run real queries.)
        b.file(file).include(&sqlite).opt_level(2).warnings(false);
        // A variable that nobody set is never what was on the stack before: nothing, and something that fails at once in tests.
        let unset = if std::env::var("PROFILE").is_ok_and(|p| p == "release") { "zero" } else { "pattern" };
        b.flag_if_supported(format!("-ftrivial-auto-var-init={unset}"));
        b
    };
    build("src/sqlite.c").compile("roll_sqlite");
    // As a loadable extension: it calls SQLite through the table of functions it's given, never a global symbol.
    build("vendor/sqlite-vec/sqlite-vec.c").define("SQLITE_VEC_OMIT_FS", None).define("SQLITE_VEC_STATIC", None).define("sqlite3_api", "roll_sqlite_vec_api").compile("roll_sqlite_vec");
    println!("cargo:rustc-link-lib=m");
}

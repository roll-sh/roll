//! A node alone can keep its objects in a directory (`--data`) instead of a bucket. What a product acknowledges, or lets go
//! of elsewhere because it is stored, has to be on the disk then, as it is in a bucket: every product opens its store with
//! `pg_storage::Objects::new_durable`. This test finds those that don't.

/// Who may open one that isn't fsynced, and why, by file (once for each opening in it).
const ONLY_READ_OR_TESTS: [(&str, &str); 10] = [
    ("code-control/src/agents/sandbox/machines.rs", "reads releases"),
    ("nosql-sstable-import/src/source.rs", "reads a backup"),
    ("nosql-storage/src/lib.rs", "`test_objects`"),
    ("redis-server/src/persist.rs", "`test_objects`"),
    ("rolld/src/pg_engine.rs", "reads a release, from a bucket"),
    ("rolld/src/supervise.rs", "reads releases; its reports are written anew all the time"),
    ("rolld/src/supervise.rs", "reads a release, on a thread that gives way"),
    ("search-server/src/bin/search-dev.rs", "a tool for measuring"),
    ("search-store/src/lib.rs", "`test_objects`"),
    ("search-store/src/lib.rs", "clears what earlier tests left"),
];

#[test]
fn what_a_product_stores_in_a_directory_is_on_the_disk() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (mut found, mut walk) = (Vec::new(), vec![crates.to_path_buf()]);
    while let Some(dir) = walk.pop() {
        for path in std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()) {
            let name = path.strip_prefix(crates).unwrap().to_str().unwrap().to_string();
            if path.is_dir() {
                if !["/tests", "/benches", "/examples", "/target"].iter().any(|d| name.ends_with(d)) {
                    walk.push(path);
                }
                continue;
            }
            // (Not this file, and not the store's own.)
            if !name.contains("/src/") || !name.ends_with(".rs") || [file!(), "crates/pg-storage/src/objects.rs"].iter().any(|f| f.ends_with(&name)) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // (Tests stand last in a file. A mere `mod tests;` may stand anywhere.)
            let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
            let unsynced = |l: &&str| l.contains("Objects::new(") || l.contains("LocalFileSystem::new") && !l.contains(".with_fsync(true)");
            found.extend(code.lines().filter(|l| !l.trim_start().starts_with("//")).filter(unsynced).map(|_| name.clone()));
        }
    }
    found.sort();
    let allowed: Vec<&str> = ONLY_READ_OR_TESTS.iter().map(|(file, _)| *file).collect();
    assert_eq!(found, allowed, "a product opens its store with `Objects::new_durable`; one that only reads is listed here with why");
}

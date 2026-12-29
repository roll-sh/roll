//! SQL: binding (pg_query AST → plans), expressions, functions and operators.

pub mod binder;
pub mod costs;
pub mod deparse;
pub mod joins;
pub mod paths;
pub mod explain;
pub mod expr;
pub mod extstat;
pub mod func;
pub mod literals;
pub mod nodewalk;
pub mod parse;
pub mod plan;
pub(crate) mod nodeexprs;
pub(crate) mod vet;
pub mod nodetree;
pub mod ruleutils;
pub mod scs;
pub mod srvlit;

#[cfg(test)]
mod generated {
    /// `nodewalk.rs` is what `tools/gen_nodewalk.py` makes of the pg_query this crate builds with. A
    /// hand edit of the file, or a pg_query bump without running the generator again, would leave a
    /// node type's field out of the walks without a sign: the statement templates and the binder's
    /// search for a system column rely on their seeing every node.
    #[test]
    fn nodewalk_is_its_generators_output() {
        use std::process::Command;
        let dir = env!("CARGO_MANIFEST_DIR");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let meta = Command::new(cargo)
            .args(["metadata", "--format-version", "1", "--offline"])
            .current_dir(dir)
            .output()
            .expect("cargo metadata");
        assert!(meta.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&meta.stderr));
        let meta: serde_json::Value = serde_json::from_slice(&meta.stdout).expect("cargo metadata's JSON");
        let manifest = meta["packages"]
            .as_array()
            .and_then(|p| p.iter().find(|p| p["name"] == "pg_query"))
            .and_then(|p| p["manifest_path"].as_str())
            .expect("pg_query among the packages");
        let protobuf = std::path::Path::new(manifest).with_file_name("src").join("protobuf.rs");
        let made = Command::new("python3")
            .arg("-I")
            .arg(format!("{dir}/tools/gen_nodewalk.py"))
            .arg(&protobuf)
            .output()
            .expect("python3 tools/gen_nodewalk.py");
        assert!(made.status.success(), "gen_nodewalk.py: {}", String::from_utf8_lossy(&made.stderr));
        assert!(
            made.stdout == include_bytes!("nodewalk.rs"),
            "src/sql/nodewalk.rs is not tools/gen_nodewalk.py's output for {}: run \
             `python3 tools/gen_nodewalk.py <that file> > src/sql/nodewalk.rs`",
            protobuf.display()
        );
    }
}

//! Compile `watch/main.rs` for Linux (no std, no libc: rustc and the linker it ships are all it
//! needs) and embed it. On Linux that's this host's own target; elsewhere (a Mac, whose Docker
//! runs Linux of the same architecture) it needs `rustup target add <arch>-unknown-linux-gnu`.
//! When it can't be built, checks run unwatched and say so, and the build goes on.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=watch/main.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let out = PathBuf::from(env("OUT_DIR")).join("roll-watch");
    let target = match env("CARGO_CFG_TARGET_ARCH").as_str() {
        a @ ("x86_64" | "aarch64") => format!("{a}-unknown-linux-gnu"),
        _ => return none(&out, "roll-watch runs on x86-64 and arm64"),
    };
    let flags = ["panic=abort", "opt-level=3", "strip=symbols", "relocation-model=static", "linker=rust-lld", "linker-flavor=ld.lld", "link-arg=-static", "link-arg=--gc-sections"];
    let mut c = Command::new(env("RUSTC"));
    c.args(["--edition", "2024", "--crate-name", "roll_watch", "--crate-type", "bin", "--target", &target]);
    for f in flags {
        c.args(["-C", f]);
    }
    c.arg("-o").arg(&out).arg("watch/main.rs");
    // Cargo's own flags are for the host's crates.
    match c.env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS").output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let said = String::from_utf8_lossy(&o.stderr);
            let why = said.lines().find(|l| l.starts_with("error")).unwrap_or("rustc failed").to_string();
            none(&out, &format!("couldn't build it for {target} ({why}); `rustup target add {target}` usually fixes that"))
        }
        Err(e) => none(&out, &format!("couldn't run rustc: {e}")),
    }
}

fn none(out: &PathBuf, why: &str) {
    println!("cargo:warning=roll CI's checks will run unwatched from this build: {why}");
    std::fs::write(out, b"").expect("writing OUT_DIR");
}

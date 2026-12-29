// Shared build-script fragment: included by the three executable crates' build.rs.
// Not a crate; it lives outside kvs3-common so ordinary commits do not rebuild
// every crate just to refresh the build identifier.

use std::{env, path::Path, process::Command};

/// Paths that determine artifact contents; docs and tests do not count as dirty.
const INPUTS: [&str; 6] = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "pyproject.toml", "crates", "python"];

fn valid(id: &str) -> bool {
    let core = id.strip_suffix("-dirty").unwrap_or(id);
    core.len() == 40 && core.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // Do not take optional locks: cargo runs three build scripts in parallel, and
    // git status would otherwise contend on index.lock and rewrite the index while
    // a developer is committing.
    let o = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").arg("-C").arg(root).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn from_git(root: &Path, krate: &Path) -> Option<String> {
    // A source tarball unpacked inside another repo would otherwise pick up the
    // outer repository's commit: reject unless the top-level directory is this workspace.
    let top = git(root, &["rev-parse", "--show-toplevel"])?;
    if Path::new(&top).canonicalize().ok()? != root { return None; }
    // Commit changes logs/HEAD, not .git/HEAD; --git-path works with worktrees.
    for p in ["HEAD", "logs/HEAD"] {
        if let Some(f) = git(root, &["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={}", root.join(f).display());
        }
    }
    // Watch only directories this crate compiles plus shared inputs; watching all of
    // crates/ would rebuild all three executable crates on any unrelated edit.
    println!("cargo:rerun-if-changed={}", krate.display());
    for d in ["crates/kvs3-common", "crates/build-support", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", root.join(d).display());
    }
    let head = git(root, &["rev-parse", "HEAD"])?;
    let mut st = vec!["status", "--porcelain", "--"];
    st.extend(INPUTS); // includes untracked files: maturin packs new files under python/
    let dirty = git(root, &st)?;
    Some(if dirty.is_empty() { head } else { format!("{head}-dirty") })
}

pub fn emit() {
    println!("cargo:rerun-if-env-changed=KVS3_BUILD_ID");
    let dir = env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let krate = Path::new(&dir);
    let root = krate.join("../..").canonicalize().expect("workspace root");
    let id = match env::var("KVS3_BUILD_ID").map(|v| v.trim().to_string()) {
        Ok(v) if valid(&v) => v,
        Ok(v) if !v.is_empty() => panic!("KVS3_BUILD_ID={v:?} 不是 40 位小写十六进制提交号（可带 -dirty）"),
        _ => from_git(&root, krate).unwrap_or_else(|| {
            panic!("无法确定构建标识：不是 git 工作区，且未设置 KVS3_BUILD_ID=<40 位提交号>")
        }),
    };
    println!("cargo:rustc-env=KVS3_BUILD_ID={id}");
}
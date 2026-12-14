//! Copies the two Docker build contexts into `resources/stack/` (bundled as Tauri
//! resources) before tauri-build validates the resource paths. Never hand-copy them.

use std::fs;
use std::path::Path;

const EXCLUDE: &[&str] = &[
    ".agent",
    ".git",
    "node_modules",
    "data",
    "temp",
    "test",
    "__pycache__",
    ".pytest_cache",
    "result",
];

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create resource dir");
    let mut entries: Vec<_> = fs::read_dir(src)
        .expect("read build context")
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        if EXCLUDE.iter().any(|x| name == *x) {
            continue;
        }
        let ft = e.file_type().expect("file type");
        let target = dst.join(&name);
        if ft.is_dir() {
            copy_tree(&e.path(), &target);
        } else if ft.is_file() {
            fs::copy(e.path(), &target).expect("copy resource");
        }
    }
}

fn main() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = manifest.join("..").join("..");
    let out = manifest.join("resources").join("stack");
    for (src, name) in [
        (repo.join("images").join("translator"), "translator"),
        (repo.join("services").join("biboo"), "biboo"),
    ] {
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = out.join(name);
        if dst.exists() {
            fs::remove_dir_all(&dst).expect("clear old resources");
        }
        if src.is_dir() {
            copy_tree(&src, &dst);
        } else {
            fs::create_dir_all(&dst).expect("create resource dir");
            println!("cargo:warning=build context {} is missing", src.display());
        }
    }
    tauri_build::build()
}

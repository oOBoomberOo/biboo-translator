//! The library folder: a marker file says Biboo made it, and "delete my library" on
//! uninstall removes only what Biboo and Suwayomi put there, and only when the marker is
//! present.

use std::path::{Path, PathBuf};

pub const MARKER: &str = ".biboo-library";

/// Folders and files of a library that Biboo or Suwayomi create.
const KNOWN_DIRS: &[&str] = &[
    "downloads",
    "local",
    "extensions",
    "backups",
    "bin",
    "cache",
    "logs",
    "webUI",
    "settings",
    "thumbnails",
    "tmp",
    "temp",
];
const KNOWN_FILES: &[&str] = &["server.conf", MARKER];

fn is_known_file(name: &str) -> bool {
    KNOWN_FILES.contains(&name) || name.starts_with("database.")
}

/// Writes the marker when the folder is Biboo's: inside the app's data folder, or holding
/// Suwayomi's database (a library Biboo set up, moved or imported).
pub fn ensure_marker(library: &Path, app_root: &Path) -> std::io::Result<()> {
    let marker = library.join(MARKER);
    if marker.exists() {
        return Ok(());
    }
    if crate::ops::is_inside(library, app_root) || library.join("database.mv.db").is_file() {
        std::fs::write(marker, b"This folder is a Biboo library.\n")?;
    }
    Ok(())
}

/// What a purge would delete, or None when the folder must not be touched: a relative
/// path, a drive root, or no marker.
pub fn purge_targets(library: &Path) -> Option<Vec<PathBuf>> {
    if !library.is_absolute() || library.parent().is_none() || !library.join(MARKER).is_file() {
        return None;
    }
    let mut out: Vec<PathBuf> = std::fs::read_dir(library)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                KNOWN_DIRS.iter().any(|k| k.eq_ignore_ascii_case(&name))
            } else {
                is_known_file(&name)
            }
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    Some(out)
}

/// Deletes the library's known content; the folder itself only when nothing else is
/// left in it. Returns whether anything was deleted.
pub fn purge(library: &Path) -> bool {
    let Some(targets) = purge_targets(library) else {
        return false;
    };
    for t in &targets {
        let r = if t.is_dir() {
            std::fs::remove_dir_all(t)
        } else {
            std::fs::remove_file(t)
        };
        if let Err(e) = r {
            tracing::warn!(path = %t.display(), %e, "could not delete part of the library");
        }
    }
    // Only succeeds when empty.
    let _ = std::fs::remove_dir(library);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(root: &Path) -> PathBuf {
        let lib = root.join("Manga");
        for d in ["downloads/mangas/Src/Spy", "local/Spy", "settings", "webUI"] {
            std::fs::create_dir_all(lib.join(d)).unwrap();
        }
        std::fs::write(lib.join("database.mv.db"), b"db").unwrap();
        std::fs::write(lib.join("server.conf"), b"conf").unwrap();
        lib
    }

    #[test]
    fn no_marker_no_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let lib = library(dir.path());
        // A user profile also has a "downloads" folder: never enough on its own.
        assert!(purge_targets(&lib).is_none());
        assert!(!purge(&lib));
        assert!(lib.join("database.mv.db").exists());
    }

    #[test]
    fn purge_removes_only_known_content() {
        let dir = tempfile::tempdir().unwrap();
        let lib = library(dir.path());
        ensure_marker(&lib, &dir.path().join("elsewhere")).unwrap();
        std::fs::write(lib.join("My notes.txt"), b"mine").unwrap();
        std::fs::create_dir_all(lib.join("Photos")).unwrap();
        assert!(purge(&lib));
        assert!(lib.join("My notes.txt").exists());
        assert!(lib.join("Photos").exists());
        assert!(!lib.join("downloads").exists() && !lib.join("database.mv.db").exists());
        assert!(!lib.join(MARKER).exists());
    }

    #[test]
    fn purge_removes_the_folder_when_it_is_empty_after() {
        let dir = tempfile::tempdir().unwrap();
        let lib = library(dir.path());
        ensure_marker(&lib, &dir.path().join("elsewhere")).unwrap();
        assert!(purge(&lib));
        assert!(!lib.exists());
    }

    #[test]
    fn marker_only_for_biboo_libraries_and_never_on_roots() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("Documents");
        std::fs::create_dir_all(plain.join("downloads")).unwrap();
        ensure_marker(&plain, &dir.path().join("app")).unwrap();
        assert!(
            !plain.join(MARKER).exists(),
            "no database, outside the app folder"
        );
        let inside = dir.path().join("app").join("library");
        std::fs::create_dir_all(&inside).unwrap();
        ensure_marker(&inside, &dir.path().join("app")).unwrap();
        assert!(inside.join(MARKER).exists());
        assert!(purge_targets(Path::new("relative\\lib")).is_none());
        assert!(purge_targets(Path::new("C:\\")).is_none());
    }
}

//! Blank-page detection. manga-image-translator's sticky streaming flag produced 1x1
//! placeholder pages; any page under 16px on a side is treated as broken.

use std::path::{Path, PathBuf};

use crate::fsutil;

pub const MIN_SIDE: usize = 16;

/// Dimensions from the image header only (no full decode).
pub fn dimensions(path: &Path) -> Option<(usize, usize)> {
    imagesize::size(path).ok().map(|s| (s.width, s.height))
}

pub fn dimensions_of(bytes: &[u8]) -> Option<(usize, usize)> {
    imagesize::blob_size(bytes)
        .ok()
        .map(|s| (s.width, s.height))
}

pub fn is_blank_size(w: usize, h: usize) -> bool {
    w < MIN_SIDE || h < MIN_SIDE
}

/// True when the page could be read and is not an image (empty, truncated, other
/// content) or is smaller than 16px on a side.
///
/// A page that cannot be read at all (sharing violation, a drive that dropped out, a
/// file deleted meanwhile) is not blank: a blank verdict deletes the translated chapter,
/// and a transient error must not do that. The next scan looks at it again.
pub fn is_blank_page(path: &Path) -> bool {
    match imagesize::size(path) {
        Ok(s) => is_blank_size(s.width, s.height),
        // The file ended before its header did: readable, not an image.
        Err(imagesize::ImageError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            true
        }
        Err(imagesize::ImageError::IoError(e)) => {
            tracing::warn!(page = %path.display(), error = %e, "could not read a translated page; not treating it as blank");
            false
        }
        Err(_) => true,
    }
}

/// A chapter folder is broken when any of its page images is blank.
pub fn chapter_is_blank(chapter_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(chapter_dir) else {
        return false;
    };
    rd.filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && fsutil::is_image(p))
        .any(|p| is_blank_page(&p))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlankChapterDir {
    pub series: String,
    pub chapter: String,
    pub path: PathBuf,
}

/// Every completed chapter under `<local>/<Series>/<Chapter>/` that contains a blank page.
/// `skip` lets callers avoid rescanning chapters they already checked.
pub fn find_blank_chapters(local_dir: &Path, skip: &dyn Fn(&Path) -> bool) -> Vec<BlankChapterDir> {
    let mut out = Vec::new();
    for series in fsutil::subdirs(local_dir) {
        let sdir = local_dir.join(&series);
        for chapter in fsutil::subdirs(&sdir) {
            let cdir = sdir.join(&chapter);
            if !cdir.join("completed").exists() || skip(&cdir) {
                continue;
            }
            if chapter_is_blank(&cdir) {
                out.push(BlankChapterDir {
                    series: series.clone(),
                    chapter,
                    path: cdir,
                });
            }
        }
    }
    out
}

/// Whether the downloaded original of a translated chapter is still there, i.e. the
/// watcher can translate it again: `<downloads>/<Source>/<Series>/<Chapter>/` with images,
/// or `<Chapter>.cbz` when Suwayomi downloads chapters as CBZ.
pub fn original_exists(downloads_mangas: &Path, series: &str, chapter: &str) -> bool {
    fsutil::subdirs(downloads_mangas).iter().any(|source| {
        let dir = downloads_mangas.join(source).join(series).join(chapter);
        let cbz = downloads_mangas
            .join(source)
            .join(series)
            .join(format!("{chapter}.cbz"));
        if cbz.is_file() {
            return true;
        }
        std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .any(|e| fsutil::is_image(&e.path()))
            })
            .unwrap_or(false)
    })
}

/// Deletes translated chapters with blank pages so the watcher translates them again,
/// but only those whose downloaded original still exists; the others are kept as they
/// are (deleting them would lose the chapter for good). Returns the deleted chapters.
pub fn repair_blank_chapters(
    local_dir: &Path,
    downloads_mangas: &Path,
    skip: &dyn Fn(&Path) -> bool,
) -> Vec<BlankChapterDir> {
    let mut out = Vec::new();
    for b in find_blank_chapters(local_dir, skip) {
        if !original_exists(downloads_mangas, &b.series, &b.chapter) {
            tracing::warn!(series = %b.series, chapter = %b.chapter, "blank translated pages, but the original pages are gone; keeping the chapter");
            continue;
        }
        tracing::warn!(series = %b.series, chapter = %b.chapter, "blank translated pages; translating again");
        if std::fs::remove_dir_all(&b.path).is_ok() {
            out.push(b);
        }
    }
    out
}

/// Counts translated pages and completed chapters per series under `local_dir`.
pub fn translated_counts(local_dir: &Path) -> std::collections::HashMap<String, (u32, u64)> {
    let mut map = std::collections::HashMap::new();
    for series in fsutil::subdirs(local_dir) {
        let sdir = local_dir.join(&series);
        let mut chapters = 0u32;
        let mut pages = 0u64;
        for chapter in fsutil::subdirs(&sdir) {
            let cdir = sdir.join(&chapter);
            if !cdir.join("completed").exists() {
                continue;
            }
            chapters += 1;
            pages += std::fs::read_dir(&cdir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| fsutil::is_image(&e.path()))
                        .count() as u64
                })
                .unwrap_or(0);
        }
        map.insert(fsutil::container_name(&series), (chapters, pages));
    }
    map
}

#[cfg(test)]
pub(crate) mod test_png {
    /// A valid PNG header (signature + IHDR) of the given size; enough for header parsers.
    pub fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0]);
        v.extend_from_slice(&[0, 0, 0, 0]); // CRC (not checked by header readers)
        v
    }
}

#[cfg(test)]
mod tests {
    use super::test_png::png;
    use super::*;

    #[test]
    fn one_by_one_is_blank_full_page_is_not() {
        assert_eq!(dimensions_of(&png(1, 1)), Some((1, 1)));
        assert!(is_blank_size(1, 1));
        assert_eq!(dimensions_of(&png(764, 1200)), Some((764, 1200)));
        assert!(!is_blank_size(764, 1200));
        assert!(is_blank_size(800, 15));
        assert!(!is_blank_size(16, 16));
    }

    #[test]
    fn finds_only_completed_blank_chapters() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path();
        let mk = |series: &str, chapter: &str, pages: &[(u32, u32)], completed: bool| {
            let d = local.join(series).join(chapter);
            std::fs::create_dir_all(&d).unwrap();
            for (i, (w, h)) in pages.iter().enumerate() {
                std::fs::write(d.join(format!("{i:03}.jpg.png")), png(*w, *h)).unwrap();
            }
            if completed {
                std::fs::write(d.join("completed"), b"").unwrap();
            }
        };
        mk("Biboo Repro", "Chapter 1", &[(764, 1200), (1, 1)], true);
        mk("Good", "Chapter 1", &[(764, 1200), (764, 1200)], true);
        mk("Unfinished", "Chapter 2", &[(1, 1)], false);
        std::fs::write(local.join("Good").join("cover.jpg"), png(1, 1)).unwrap();

        let found = find_blank_chapters(local, &|_| false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].series, "Biboo Repro");
        assert_eq!(found[0].chapter, "Chapter 1");

        let counts = translated_counts(local);
        assert_eq!(counts["Good"], (1, 2));
        assert_eq!(counts["Unfinished"], (0, 0));
    }

    #[test]
    fn counts_use_the_container_title_for_remapped_folder_names() {
        // Docker's Windows bind mount stores `|` (illegal on NTFS) as U+F07C.
        let dir = tempfile::tempdir().unwrap();
        let d = dir
            .path()
            .join("[Pixiv \u{F07C} Twitter] Zetu")
            .join("Chapter");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("001.png.png"), png(764, 1200)).unwrap();
        std::fs::write(d.join("completed"), b"").unwrap();
        let counts = translated_counts(dir.path());
        assert_eq!(counts.get("[Pixiv | Twitter] Zetu"), Some(&(1, 1)));
    }

    #[test]
    fn repair_keeps_chapters_whose_original_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("local");
        let downloads = dir.path().join("downloads").join("mangas");
        for series in ["Has Original", "Original Gone"] {
            let d = local.join(series).join("Chapter 1");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("001.png.png"), png(764, 1200)).unwrap();
            std::fs::write(d.join("002.png.png"), png(1, 1)).unwrap();
            std::fs::write(d.join("completed"), b"").unwrap();
        }
        let src = downloads
            .join("Rawkuma (JA)")
            .join("Has Original")
            .join("Chapter 1");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("001.png"), png(764, 1200)).unwrap();

        let repaired = repair_blank_chapters(&local, &downloads, &|_| false);
        assert_eq!(
            repaired
                .iter()
                .map(|b| b.series.as_str())
                .collect::<Vec<_>>(),
            ["Has Original"]
        );
        assert!(!local.join("Has Original").join("Chapter 1").exists());
        assert!(local
            .join("Original Gone")
            .join("Chapter 1")
            .join("001.png.png")
            .exists());
    }

    #[test]
    fn undecodable_page_is_blank_but_a_page_that_cannot_be_read_is_not() {
        let dir = tempfile::tempdir().unwrap();
        // Readable, not an image: blank.
        let p = dir.path().join("x.png");
        std::fs::write(&p, b"not an image").unwrap();
        assert!(is_blank_page(&p));
        let empty = dir.path().join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(is_blank_page(&empty));
        let truncated = dir.path().join("truncated.png");
        std::fs::write(&truncated, &png(764, 1200)[..12]).unwrap();
        assert!(is_blank_page(&truncated));

        // I/O errors: not blank, so a transient error never deletes a chapter.
        assert!(!is_blank_page(&dir.path().join("deleted-meanwhile.png")));
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let locked = dir.path().join("locked.png");
            std::fs::write(&locked, png(1, 1)).unwrap();
            assert!(is_blank_page(&locked));
            // Another program holds the file without sharing it.
            let _hold = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&locked)
                .unwrap();
            assert!(!is_blank_page(&locked), "sharing violation is not blank");
        }
    }
}

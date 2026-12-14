//! Verified, resumable folder copy, used by import and by "move library".
//!
//! The source is only ever read. Every file is copied to `<name>.bdpart`, flushed and
//! renamed; its SHA-256 is taken from the bytes read and checked again against the copy
//! in a separate verify pass. A JSON manifest records finished files so an interrupted
//! copy continues where it stopped.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub rel: String,
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub copied: bool,
    /// Modification time of the source when it was copied (ns since the epoch): a later
    /// run copies the file again when it changed, even at the same size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_mtime: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub source: String,
    pub target: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Copying,
    Verifying,
}

pub struct CopyJob<'a> {
    pub source: &'a Path,
    pub target: &'a Path,
    pub manifest_path: &'a Path,
    /// (relative path, is_dir) -> skip?
    pub skip: &'a dyn Fn(&Path, bool) -> bool,
    /// Extra free space to keep on the target drive.
    pub margin: u64,
    pub cancel: &'a AtomicBool,
}

const PART: &str = "bdpart";

fn rel_string(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Files to copy and their total size, without copying anything.
pub fn plan(source: &Path, skip: &dyn Fn(&Path, bool) -> bool) -> AppResult<Vec<Entry>> {
    let files =
        fsutil::walk_files(source, skip).map_err(|e| AppError::io("listing files to copy", e))?;
    for (rel, is_dir) in skipped_links(source, skip) {
        tracing::warn!(
            path = %source.join(&rel).display(),
            kind = if is_dir { "folder" } else { "file" },
            "not copied: this is a link (symlink or junction) to another place, and links are not followed"
        );
    }
    Ok(files
        .into_iter()
        .map(|(rel, size)| Entry {
            rel: rel_string(&rel),
            size,
            sha256: String::new(),
            copied: false,
            source_mtime: None,
        })
        .collect())
}

/// Symlinks and junctions under `source` that `fsutil::walk_files` leaves out, as
/// (relative path, points to a folder). Only for the log: a library that keeps a series
/// on another drive through a junction would otherwise lose it without a trace.
/// Follows the same rules as the walk: nothing inside a skipped folder or behind a link.
fn skipped_links(source: &Path, skip: &dyn Fn(&Path, bool) -> bool) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(rd) = fs::read_dir(source.join(&rel)) else {
            continue;
        };
        for entry in rd.filter_map(|e| e.ok()) {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let child = rel.join(entry.file_name());
            if ft.is_symlink() {
                // metadata() follows the link; a dangling one counts as a file.
                let is_dir = fs::metadata(entry.path())
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                out.push((child, is_dir));
            } else if ft.is_dir() && !skip(&child, true) {
                stack.push(child);
            }
        }
    }
    out.sort();
    out
}

fn ns(t: SystemTime) -> Option<u64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos() as u64)
}

fn mtime_ns(p: &Path) -> Option<u64> {
    mtime(p).and_then(ns)
}

fn save_manifest(path: &Path, m: &Manifest) -> AppResult<()> {
    fsutil::atomic_write_json(path, m).map_err(|e| AppError::io("saving copy progress", e))
}

fn cancelled() -> AppError {
    AppError::new(ErrorCode::Internal, "The copy was stopped.").with_detail("cancelled")
}

fn mtime(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Copies one file, hashing what was read. Retries when the source changed underneath
/// (e.g. a database another program is writing). Returns size, SHA-256 and the source's
/// modification time that the copied bytes belong to (the same before and after the read).
fn copy_file(src: &Path, dst: &Path) -> std::io::Result<(u64, String, Option<u64>)> {
    let mut last_err = None;
    for _ in 0..3 {
        let before = (fs::metadata(src)?.len(), mtime(src));
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let part = dst.with_extension(match dst.extension() {
            Some(e) => format!("{}.{PART}", e.to_string_lossy()),
            None => PART.to_string(),
        });
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        {
            let mut r = fs::File::open(src)?;
            let mut w = fs::File::create(&part)?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                w.write_all(&buf[..n])?;
                written += n as u64;
            }
            w.sync_all()?;
        }
        let after = (fs::metadata(src)?.len(), mtime(src));
        if before != after || written != after.0 {
            let _ = fs::remove_file(&part);
            last_err = Some(std::io::Error::other(format!(
                "{} changed while copying",
                src.display()
            )));
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        fs::rename(&part, dst)?;
        return Ok((
            written,
            hex::encode(hasher.finalize()),
            after.1.and_then(ns),
        ));
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("copy failed")))
}

/// Runs (or resumes) the copy and the verification. `progress(phase, done, total)`.
pub fn run(job: &CopyJob, progress: &mut dyn FnMut(Phase, u64, u64)) -> AppResult<Manifest> {
    let planned = plan(job.source, job.skip)?;
    let previous: Option<Manifest> = fsutil::read_json(job.manifest_path).ok().flatten();
    let src_s = job.source.to_string_lossy().into_owned();
    let dst_s = job.target.to_string_lossy().into_owned();
    let mut manifest = Manifest {
        source: src_s.clone(),
        target: dst_s.clone(),
        entries: planned,
    };
    if let Some(prev) = previous.filter(|p| p.source == src_s && p.target == dst_s) {
        for e in &mut manifest.entries {
            if let Some(old) = prev.entries.iter().find(|o| o.rel == e.rel) {
                let on_disk = fs::metadata(job.target.join(&e.rel)).map(|m| m.len()).ok();
                let unchanged = old.source_mtime.is_some()
                    && old.source_mtime == mtime_ns(&job.source.join(&e.rel));
                if old.copied && old.size == e.size && on_disk == Some(e.size) && unchanged {
                    e.copied = true;
                    e.sha256 = old.sha256.clone();
                    e.source_mtime = old.source_mtime;
                }
            }
        }
    }
    let total: u64 = manifest.entries.iter().map(|e| e.size).sum();
    let remaining: u64 = manifest
        .entries
        .iter()
        .filter(|e| !e.copied)
        .map(|e| e.size)
        .sum();
    fs::create_dir_all(job.target).map_err(|e| AppError::io("creating the target folder", e))?;
    let free = fsutil::free_space(job.target).unwrap_or(u64::MAX);
    if free < remaining.saturating_add(job.margin) {
        return Err(AppError::new(
            ErrorCode::DiskFull,
            format!(
                "There isn't enough free space. This needs {}, and {} is free.",
                fsutil::human_bytes(remaining + job.margin),
                fsutil::human_bytes(free)
            ),
        ));
    }
    save_manifest(job.manifest_path, &manifest)?;

    let mut done: u64 = total - remaining;
    progress(Phase::Copying, done, total);
    let mut since_save = 0u64;
    for i in 0..manifest.entries.len() {
        if manifest.entries[i].copied {
            continue;
        }
        if job.cancel.load(Ordering::Relaxed) {
            save_manifest(job.manifest_path, &manifest)?;
            return Err(cancelled());
        }
        let rel = manifest.entries[i].rel.clone();
        let (size, hash, source_mtime) = copy_file(&job.source.join(&rel), &job.target.join(&rel))
            .map_err(|e| {
                let _ = save_manifest(job.manifest_path, &manifest);
                if crate::error::is_disk_full(&e) {
                    AppError::from(e)
                } else {
                    AppError::io(&format!("copying {rel}"), e)
                }
            })?;
        let e = &mut manifest.entries[i];
        e.size = size;
        e.sha256 = hash;
        e.copied = true;
        e.source_mtime = source_mtime;
        done += size;
        since_save += size;
        progress(Phase::Copying, done, total);
        if since_save > 64 << 20 {
            save_manifest(job.manifest_path, &manifest)?;
            since_save = 0;
        }
    }
    save_manifest(job.manifest_path, &manifest)?;

    // Verification pass: re-read every copy and compare size and hash.
    let mut verified = 0u64;
    progress(Phase::Verifying, 0, total);
    for i in 0..manifest.entries.len() {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let rel = manifest.entries[i].rel.clone();
        let dst = job.target.join(&rel);
        let ok = fs::metadata(&dst).map(|m| m.len()).ok() == Some(manifest.entries[i].size)
            && fsutil::sha256_file(&dst).ok().as_deref()
                == Some(manifest.entries[i].sha256.as_str());
        if !ok {
            // One more attempt for this file, then give up.
            let (size, hash, source_mtime) = copy_file(&job.source.join(&rel), &dst)
                .map_err(|e| AppError::io(&format!("re-copying {rel}"), e))?;
            let recheck = fsutil::sha256_file(&dst)
                .map_err(|e| AppError::io(&format!("verifying {rel}"), e))?;
            if recheck != hash {
                manifest.entries[i].copied = false;
                save_manifest(job.manifest_path, &manifest)?;
                return Err(AppError::io(
                    "verifying the copy",
                    format!("{rel} does not match the original"),
                ));
            }
            manifest.entries[i].size = size;
            manifest.entries[i].sha256 = hash;
            manifest.entries[i].source_mtime = source_mtime;
        }
        verified += manifest.entries[i].size;
        progress(Phase::Verifying, verified, total);
    }
    save_manifest(job.manifest_path, &manifest)?;
    Ok(manifest)
}

/// Leftover `.bdpart` files from an interrupted copy.
pub fn remove_partials(target: &Path) {
    if let Ok(files) = fsutil::walk_files(target, &|_, _| false) {
        for (rel, _) in files {
            if rel.extension().is_some_and(|e| e == PART) {
                let _ = fs::remove_file(target.join(rel));
            }
        }
    }
}

pub fn manifest_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.manifest.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path) {
        for (rel, body) in [
            ("database.mv.db", vec![7u8; 300_000]),
            (
                "downloads/mangas/Src/Spy/Chapter 1/001.jpg",
                vec![1u8; 50_000],
            ),
            (
                "downloads/mangas/Src/Spy/Chapter 1/ComicInfo.xml",
                b"<ComicInfo/>".to_vec(),
            ),
            ("local/Spy/Chapter 1/001.jpg.png", vec![2u8; 70_000]),
            ("logs/server.log", vec![3u8; 1000]),
        ] {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
    }

    fn hashes(root: &Path) -> Vec<(String, String)> {
        let mut v: Vec<_> = fsutil::walk_files(root, &|_, _| false)
            .unwrap()
            .into_iter()
            .map(|(r, _)| (rel_string(&r), fsutil::sha256_file(&root.join(&r)).unwrap()))
            .collect();
        v.sort();
        v
    }

    fn skip_logs(rel: &Path, is_dir: bool) -> bool {
        is_dir && rel == Path::new("logs")
    }

    #[test]
    fn copies_verifies_and_leaves_source_untouched() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        tree(src.path());
        let before = hashes(src.path());
        let cancel = AtomicBool::new(false);
        let mp = state.path().join("m.json");
        let job = CopyJob {
            source: src.path(),
            target: &dst.path().join("lib"),
            manifest_path: &mp,
            skip: &skip_logs,
            margin: 0,
            cancel: &cancel,
        };
        let mut last = (Phase::Copying, 0, 0);
        let m = run(&job, &mut |p, d, t| last = (p, d, t)).unwrap();
        assert_eq!(m.entries.len(), 4, "logs skipped");
        assert_eq!(last.0, Phase::Verifying);
        assert_eq!(last.1, last.2);
        assert_eq!(hashes(src.path()), before, "source unchanged");
        let copied = hashes(&dst.path().join("lib"));
        let expected: Vec<_> = before
            .into_iter()
            .filter(|(r, _)| !r.starts_with("logs/"))
            .collect();
        assert_eq!(copied, expected);
    }

    #[test]
    fn resumes_after_interruption() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        tree(src.path());
        let target = dst.path().join("lib");
        let mp = dst.path().join("m.json");
        let cancel = AtomicBool::new(false);
        // Interrupt after the first file.
        let mut calls = 0;
        let job = CopyJob {
            source: src.path(),
            target: &target,
            manifest_path: &mp,
            skip: &skip_logs,
            margin: 0,
            cancel: &cancel,
        };
        let r = run(&job, &mut |p, _, _| {
            if p == Phase::Copying {
                calls += 1;
                if calls == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        });
        assert!(r.is_err());
        let m: Manifest = fsutil::read_json(&mp).unwrap().unwrap();
        let done: Vec<_> = m
            .entries
            .iter()
            .filter(|e| e.copied)
            .map(|e| e.rel.clone())
            .collect();
        assert_eq!(done.len(), 1);
        cancel.store(false, Ordering::Relaxed);
        let mut copied_bytes_at_start = None;
        let m = run(&job, &mut |p, d, _| {
            if p == Phase::Copying && copied_bytes_at_start.is_none() {
                copied_bytes_at_start = Some(d);
            }
        })
        .unwrap();
        assert!(
            copied_bytes_at_start.unwrap() > 0,
            "resumed, did not start over"
        );
        assert!(m.entries.iter().all(|e| e.copied));
        assert_eq!(hashes(&target).len(), 4);
    }

    #[test]
    fn verification_catches_a_corrupted_copy_and_repairs_it() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        tree(src.path());
        let target = dst.path().join("lib");
        let mp = dst.path().join("m.json");
        let cancel = AtomicBool::new(false);
        let job = CopyJob {
            source: src.path(),
            target: &target,
            manifest_path: &mp,
            skip: &skip_logs,
            margin: 0,
            cancel: &cancel,
        };
        run(&job, &mut |_, _, _| {}).unwrap();
        // Same size, different bytes: only the hash can tell.
        fs::write(target.join("database.mv.db"), vec![9u8; 300_000]).unwrap();
        run(&job, &mut |_, _, _| {}).unwrap();
        assert_eq!(
            fs::read(target.join("database.mv.db")).unwrap(),
            vec![7u8; 300_000]
        );
    }

    #[test]
    fn a_second_run_copies_files_that_changed_in_the_source() {
        // Import: the first pass copies from a running setup; after `compose down` a second
        // run picks up what the server wrote meanwhile (an H2 file can keep its size).
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        tree(src.path());
        let target = dst.path().join("lib");
        let mp = dst.path().join("m.json");
        let cancel = AtomicBool::new(false);
        let job = CopyJob {
            source: src.path(),
            target: &target,
            manifest_path: &mp,
            skip: &skip_logs,
            margin: 0,
            cancel: &cancel,
        };
        run(&job, &mut |_, _, _| {}).unwrap();
        let db = src.path().join("database.mv.db");
        fs::write(&db, vec![8u8; 300_000]).unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(&db)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let mut recopied = 0;
        run(&job, &mut |p, d, t| {
            if p == Phase::Copying && d < t {
                recopied = t - d;
            }
        })
        .unwrap();
        assert!(
            fs::read(target.join("database.mv.db")).unwrap() == vec![8u8; 300_000],
            "the changed database was copied again"
        );
        assert_eq!(recopied, 300_000, "only the changed file is copied again");
    }

    /// A folder link that needs no privilege: a junction on Windows, a symlink elsewhere.
    fn link_dir(link: &Path, to: &Path) {
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(to)
                .output()
                .unwrap();
            assert!(out.status.success(), "mklink /J failed: {out:?}");
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(to, link).unwrap();
    }

    #[test]
    fn linked_folders_are_left_out_and_reported() {
        let src = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        tree(src.path());
        fs::write(elsewhere.path().join("001.jpg"), vec![4u8; 10]).unwrap();
        // Joined part by part: cmd's mklink reads a forward slash as a switch.
        let linked: PathBuf = ["downloads", "mangas", "Src", "On Another Drive"]
            .iter()
            .collect();
        link_dir(&src.path().join(&linked), elsewhere.path());
        // Inside a skipped folder: not walked, so not reported either.
        link_dir(&src.path().join("logs").join("old"), elsewhere.path());

        assert_eq!(skipped_links(src.path(), &skip_logs), [(linked, true)]);
        // Unchanged behaviour: nothing behind the link is copied.
        let planned = plan(src.path(), &skip_logs).unwrap();
        assert_eq!(planned.len(), 4);
        assert!(planned.iter().all(|e| !e.rel.contains("On Another Drive")));
    }

    #[test]
    fn refuses_when_space_is_short() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        tree(src.path());
        let mp = dst.path().join("m.json");
        let cancel = AtomicBool::new(false);
        let job = CopyJob {
            source: src.path(),
            target: &dst.path().join("lib"),
            manifest_path: &mp,
            skip: &skip_logs,
            margin: u64::MAX / 2,
            cancel: &cancel,
        };
        let e = run(&job, &mut |_, _, _| {}).unwrap_err();
        assert_eq!(e.code, ErrorCode::DiskFull);
    }
}

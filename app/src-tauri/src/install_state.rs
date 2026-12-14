//! `state\install.json`: which app version set up the stack, with which images.
//! It is the source of truth for the stack; the Windows uninstall entry is the one for the app.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::fsutil;

/// Bumped when the generated compose layout changes in a way an upgrade must know about.
pub const STACK_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviousInstall {
    pub app_version: String,
    pub stack_version: u32,
    pub settings_schema: u32,
    pub image_tags: BTreeMap<String, String>,
    pub installed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstallInfo {
    pub app_version: String,
    pub stack_version: u32,
    pub settings_schema: u32,
    /// service -> image reference actually used (`biboo-desktop/translator:0.2.0`, pinned digests).
    pub image_tags: BTreeMap<String, String>,
    pub installed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousInstall>,
}

impl InstallInfo {
    pub fn as_previous(&self) -> PreviousInstall {
        PreviousInstall {
            app_version: self.app_version.clone(),
            stack_version: self.stack_version,
            settings_schema: self.settings_schema,
            image_tags: self.image_tags.clone(),
            installed_at: self.installed_at.clone(),
        }
    }

    /// The record written after a successful upgrade from `self` to `new`.
    pub fn upgraded(&self, new: InstallInfo) -> InstallInfo {
        InstallInfo {
            previous: Some(self.as_previous()),
            ..new
        }
    }
}

pub fn load(path: &Path) -> AppResult<Option<InstallInfo>> {
    fsutil::read_json(path).map_err(|e| AppError::io("reading install.json", e))
}

pub fn save(path: &Path, info: &InstallInfo) -> AppResult<()> {
    fsutil::atomic_write_json(path, info).map_err(|e| AppError::io("writing install.json", e))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupAction {
    /// The installer provisioned a stack: bring it up. Nothing is compared or switched.
    Start,
    /// No provisioned stack: the app reports it and does nothing else.
    NotSetUp,
}

/// install.json as read at start-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Missing,
    Found(InstallInfo),
    /// Unreadable (broken JSON, unknown shape).
    Corrupt(String),
}

pub fn load_record(path: &Path) -> Record {
    match load(path) {
        Ok(Some(i)) => Record::Found(i),
        Ok(None) => Record::Missing,
        Err(e) => Record::Corrupt(e.detail.unwrap_or(e.message)),
    }
}

/// The app's start: a readable install record and the compose file the installer wrote,
/// or "not set up". Which version wrote the record plays no part.
pub fn decide_startup(record: &Record, compose_file_exists: bool) -> StartupAction {
    match record {
        Record::Found(_) if compose_file_exists => StartupAction::Start,
        _ => StartupAction::NotSetUp,
    }
}

/// Services whose image reference changed between two installs (they need a pull/build
/// and a recreate); unchanged ones are left alone.
pub fn changed_services(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<String> {
    new.iter()
        .filter(|(svc, tag)| old.get(*svc) != Some(*tag))
        .map(|(svc, _)| svc.clone())
        .collect()
}

/// Image references that may be deleted after a successful upgrade: everything of ours
/// that belongs to neither the current nor the previous install.
pub fn removable_images(current: &InstallInfo, local_images: &[String]) -> Vec<String> {
    let mut keep: Vec<&String> = current.image_tags.values().collect();
    if let Some(prev) = &current.previous {
        keep.extend(prev.image_tags.values());
    }
    local_images
        .iter()
        .filter(|img| img.starts_with("biboo-desktop/") && !keep.contains(img))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(v: &str) -> InstallInfo {
        let mut tags = BTreeMap::new();
        tags.insert("translator".into(), format!("biboo-desktop/translator:{v}"));
        tags.insert("biboo".into(), format!("biboo-desktop/biboo:{v}"));
        tags.insert(
            "suwayomi".into(),
            "ghcr.io/suwayomi/suwayomi-server:v2.4.2373-stable@sha256:aa".into(),
        );
        InstallInfo {
            app_version: v.into(),
            stack_version: 1,
            settings_schema: 1,
            image_tags: tags,
            installed_at: "2026-12-14T00:00:00Z".into(),
            previous: None,
        }
    }

    #[test]
    fn a_start_never_depends_on_the_recorded_version() {
        // Whatever version wrote the record (older, same or newer than the app, or not
        // a version at all), the app just starts the stack.
        for recorded in ["0.0.1", "0.1.0", "0.10.0", "9.9.9", "not-a-version", ""] {
            let found = Record::Found(info(recorded));
            assert_eq!(
                decide_startup(&found, true),
                StartupAction::Start,
                "{recorded}"
            );
        }
    }

    #[test]
    fn without_a_readable_record_and_compose_file_the_app_is_not_set_up() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("install.json");
        std::fs::write(&p, b"{\"appVersion\": \"0.1.0\", trunc").unwrap();
        let rec = load_record(&p);
        assert!(matches!(rec, Record::Corrupt(_)), "{rec:?}");
        assert_eq!(decide_startup(&rec, true), StartupAction::NotSetUp);
        let missing = load_record(&dir.path().join("none.json"));
        assert_eq!(missing, Record::Missing);
        assert_eq!(decide_startup(&missing, true), StartupAction::NotSetUp);
        let found = Record::Found(info("0.1.0"));
        assert_eq!(decide_startup(&found, false), StartupAction::NotSetUp);
    }

    #[test]
    fn only_changed_services_are_rebuilt() {
        let old = info("0.1.0");
        let mut new = info("0.2.0");
        let changed = changed_services(&old.image_tags, &new.image_tags);
        assert_eq!(changed, vec!["biboo".to_string(), "translator".to_string()]);
        new.image_tags = old.image_tags.clone();
        assert!(changed_services(&old.image_tags, &new.image_tags).is_empty());
    }

    #[test]
    fn previous_images_survive_cleanup() {
        let old = info("0.1.0");
        let current = old.upgraded(info("0.2.0"));
        let local = vec![
            "biboo-desktop/translator:0.0.9".to_string(),
            "biboo-desktop/translator:0.1.0".to_string(),
            "biboo-desktop/translator:0.2.0".to_string(),
            "biboo-desktop/biboo:0.0.9".to_string(),
            "postgres:17".to_string(),
        ];
        assert_eq!(
            removable_images(&current, &local),
            vec![
                "biboo-desktop/translator:0.0.9".to_string(),
                "biboo-desktop/biboo:0.0.9".to_string()
            ]
        );
    }

    #[test]
    fn round_trips_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("install.json");
        assert_eq!(load(&p).unwrap(), None);
        let i = info("0.1.0").upgraded(info("0.2.0"));
        save(&p, &i).unwrap();
        assert_eq!(load(&p).unwrap(), Some(i));
    }
}

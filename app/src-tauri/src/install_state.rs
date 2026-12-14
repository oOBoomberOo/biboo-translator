//! `state\install.json`: which app version set up the stack, with which images.
//! It is the source of truth for the stack; the Windows uninstall entry is the one for the app.

use std::collections::BTreeMap;
use std::path::Path;

use semver::Version;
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
    /// Nothing installed yet: run the first-run assistant.
    Fresh,
    /// Same version: re-check and repair, keep everything.
    Repair,
    /// Older Biboo set this up: upgrade in place.
    Upgrade { from: String },
    /// A newer Biboo set this up: touch nothing.
    Downgrade { installed: String },
}

pub fn decide(installed: Option<&InstallInfo>, running: &str) -> StartupAction {
    let Some(info) = installed else {
        return StartupAction::Fresh;
    };
    let parse = |s: &str| Version::parse(s.trim_start_matches('v')).ok();
    match (parse(&info.app_version), parse(running)) {
        (Some(old), Some(new)) if new > old => StartupAction::Upgrade {
            from: info.app_version.clone(),
        },
        (Some(old), Some(new)) if new < old => StartupAction::Downgrade {
            installed: info.app_version.clone(),
        },
        (Some(_), Some(_)) => StartupAction::Repair,
        // An unreadable version is treated as an older install we can repair forward.
        _ => StartupAction::Upgrade {
            from: info.app_version.clone(),
        },
    }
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

/// Start-up decision with the library in view: without a readable record, an existing
/// library (`has_library`: Suwayomi's database is there) is repaired, never set up again
/// as if new.
pub fn decide_startup(record: &Record, has_library: bool, running: &str) -> StartupAction {
    match record {
        Record::Found(info) => decide(Some(info), running),
        Record::Missing | Record::Corrupt(_) if has_library => StartupAction::Repair,
        _ => StartupAction::Fresh,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthOutcome {
    Healthy,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeResolution {
    /// Keep the new stack and write the new install.json (old one becomes `previous`).
    Commit(InstallInfo),
    /// Restore the snapshot: the old install.json comes back unchanged.
    RollBack {
        restore: InstallInfo,
        reason: String,
    },
}

pub fn resolve_upgrade(
    old: &InstallInfo,
    new: InstallInfo,
    health: HealthOutcome,
) -> UpgradeResolution {
    match health {
        HealthOutcome::Healthy => UpgradeResolution::Commit(old.upgraded(new)),
        HealthOutcome::Failed(reason) => UpgradeResolution::RollBack {
            restore: old.clone(),
            reason,
        },
    }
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
    fn startup_decisions() {
        assert_eq!(decide(None, "0.2.0"), StartupAction::Fresh);
        assert_eq!(decide(Some(&info("0.2.0")), "0.2.0"), StartupAction::Repair);
        assert_eq!(
            decide(Some(&info("0.1.9")), "0.2.0"),
            StartupAction::Upgrade {
                from: "0.1.9".into()
            }
        );
        assert_eq!(
            decide(Some(&info("0.10.0")), "0.9.0"),
            StartupAction::Downgrade {
                installed: "0.10.0".into()
            }
        );
        // Pre-release ordering follows semver.
        assert_eq!(
            decide(Some(&info("0.2.0-beta.1")), "0.2.0"),
            StartupAction::Upgrade {
                from: "0.2.0-beta.1".into()
            }
        );
    }

    #[test]
    fn a_broken_record_with_a_library_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("install.json");
        std::fs::write(&p, b"{\"appVersion\": \"0.1.0\", trunc").unwrap();
        let rec = load_record(&p);
        assert!(matches!(rec, Record::Corrupt(_)), "{rec:?}");
        assert_eq!(decide_startup(&rec, true, "0.1.0"), StartupAction::Repair);
        assert_eq!(decide_startup(&rec, false, "0.1.0"), StartupAction::Fresh);
        let missing = load_record(&dir.path().join("none.json"));
        assert_eq!(missing, Record::Missing);
        assert_eq!(
            decide_startup(&missing, true, "0.1.0"),
            StartupAction::Repair
        );
        assert_eq!(
            decide_startup(&missing, false, "0.1.0"),
            StartupAction::Fresh
        );
        let found = Record::Found(info("0.1.0"));
        assert_eq!(
            decide_startup(&found, false, "0.2.0"),
            StartupAction::Upgrade {
                from: "0.1.0".into()
            }
        );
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
    fn healthy_upgrade_commits_with_previous() {
        let old = info("0.1.0");
        match resolve_upgrade(&old, info("0.2.0"), HealthOutcome::Healthy) {
            UpgradeResolution::Commit(n) => {
                assert_eq!(n.app_version, "0.2.0");
                assert_eq!(n.previous.unwrap().app_version, "0.1.0");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn failed_upgrade_restores_old_record() {
        let mut old = info("0.1.0");
        old.previous = Some(info("0.0.9").as_previous());
        match resolve_upgrade(
            &old,
            info("0.2.0"),
            HealthOutcome::Failed("test page 1x1".into()),
        ) {
            UpgradeResolution::RollBack { restore, reason } => {
                assert_eq!(restore, old);
                assert!(reason.contains("1x1"));
            }
            other => panic!("{other:?}"),
        }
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

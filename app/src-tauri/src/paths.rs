//! Folder layout under `%LOCALAPPDATA%\BibooDesktop\`.
//!
//! The library lives outside Tauri's app-data folder (`%LOCALAPPDATA%\app.biboo.desktop`)
//! on purpose: the uninstaller's "delete app data" box removes that folder, and the
//! library must only go when the user explicitly asks for it.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    pub stack: PathBuf,
    pub state: PathBuf,
    pub logs: PathBuf,
}

pub const APP_DIR_NAME: &str = "BibooDesktop";

impl AppPaths {
    pub fn default_root() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join(APP_DIR_NAME)
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            stack: root.join("stack"),
            state: root.join("state"),
            logs: root.join("logs"),
            root,
        }
    }

    pub fn default_library(&self) -> PathBuf {
        self.root.join("library")
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        for dir in [
            &self.root,
            &self.stack,
            &self.state,
            &self.logs,
            &self.stack_config(),
            &self.watcher_state_dir(),
            &self.backups(),
            &self.translator_result(),
            &self.cover_cache(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn compose_file(&self) -> PathBuf {
        self.stack.join("docker-compose.yaml")
    }
    pub fn stack_config(&self) -> PathBuf {
        self.stack.join("config")
    }
    pub fn translator_config(&self) -> PathBuf {
        self.stack_config().join("translator-config.json")
    }
    /// Translator config brought over by an import; used as the base for the generated one.
    pub fn translator_base_config(&self) -> PathBuf {
        self.stack_config().join("translator-base.json")
    }
    pub fn watcher_settings(&self) -> PathBuf {
        self.stack_config().join("biboo-settings.json")
    }
    pub fn translator_result(&self) -> PathBuf {
        self.stack.join("result")
    }
    pub fn watcher_state_dir(&self) -> PathBuf {
        self.state.join("biboo")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.state.join("settings.json")
    }
    pub fn install_file(&self) -> PathBuf {
        self.state.join("install.json")
    }
    pub fn app_state_file(&self) -> PathBuf {
        self.state.join("app-state.json")
    }
    pub fn backups(&self) -> PathBuf {
        self.state.join("backups")
    }
    pub fn installers_backup(&self) -> PathBuf {
        self.backups().join("installers")
    }
    pub fn import_dir(&self) -> PathBuf {
        self.state.join("import")
    }
    pub fn cover_cache(&self) -> PathBuf {
        self.state.join("covers")
    }
    pub fn app_log(&self) -> PathBuf {
        self.logs.join("app.log")
    }
}

/// `C:\Users\x` -> `/mnt/c/Users/x`, for a Docker Engine that only exists inside WSL.
pub fn to_wsl_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &s[2..];
        format!("/mnt/{drive}{rest}")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let p = AppPaths::new(r"C:\Users\u\AppData\Local\BibooDesktop");
        assert!(p.compose_file().ends_with(r"stack\docker-compose.yaml"));
        assert!(p.install_file().ends_with(r"state\install.json"));
        assert!(p.default_library().ends_with("library"));
    }

    #[test]
    fn wsl_paths() {
        assert_eq!(
            to_wsl_path(Path::new(
                r"C:\Users\you\AppData\Local\BibooDesktop\library"
            )),
            "/mnt/c/Users/you/AppData/Local/BibooDesktop/library"
        );
        assert_eq!(to_wsl_path(Path::new(r"D:\x")), "/mnt/d/x");
    }
}

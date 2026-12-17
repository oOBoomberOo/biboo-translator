//! Generates `stack\docker-compose.yaml` and the translator config. The compose file is
//! never hand-edited; it is rebuilt from settings every time something changes.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::settings::{ReaderChannel, Settings, TextStyle};

pub const PROJECT: &str = "biboo-desktop";

pub const AUTO_TRANSLATE_TAG: &str = "Auto Translate";
pub const SUWAYOMI_DATA: &str = "/home/suwayomi/.local/share/Tachidesk";
pub const WATCHER_INTERNAL_PORT: u16 = 8090;
pub const TRANSLATOR_INTERNAL_PORT: u16 = 8000;
pub const SUWAYOMI_INTERNAL_PORT: u16 = 4567;

pub const SERVICES: [&str; 4] = ["translator", "biboo", "suwayomi", "flaresolverr"];
/// The services Biboo runs when the user has their own Suwayomi.
pub const EXTERNAL_READER_SERVICES: [&str; 2] = ["translator", "biboo"];

/// The services of the stack Biboo runs.
pub fn services(external_reader: bool) -> &'static [&'static str] {
    if external_reader {
        &EXTERNAL_READER_SERVICES
    } else {
        &SERVICES
    }
}

/// Where a folder the watcher uses comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    /// A folder on this PC, in the engine's form.
    Bind(String),
    /// A folder inside a Docker volume that already exists (the user's Suwayomi made it).
    Volume { name: String, subpath: String },
}

/// Whose Suwayomi the stack works with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderStack {
    /// Biboo runs Suwayomi and FlareSolverr itself, on `library_dir`.
    Managed,
    /// The user's own Suwayomi: not in the stack; only its folders are mounted.
    External { downloads: Mount, local: Mount },
}

pub fn translator_tag(app_version: &str) -> String {
    format!("biboo-desktop/translator:{app_version}")
}
pub fn biboo_tag(app_version: &str) -> String {
    format!("biboo-desktop/biboo:{app_version}")
}

/// Images for a new stack. The translator and watcher are built for this Biboo version;
/// the reader and FlareSolverr follow their release channel (`reader_update`). Once the
/// stack runs, install.json records the exact digests in use instead of the channel tags.
pub fn image_tags(app_version: &str, channel: ReaderChannel) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("translator".into(), translator_tag(app_version));
    m.insert("biboo".into(), biboo_tag(app_version));
    for svc in crate::reader_update::UPDATED_SERVICES {
        let image = crate::reader_update::channel_image(svc, channel).expect("channel image");
        m.insert(svc.into(), image);
    }
    m
}

/// Everything the template needs. Paths are already in the engine's form
/// (Windows paths for Docker Desktop, `/mnt/c/...` for an engine inside WSL).
#[derive(Debug, Clone)]
pub struct ComposeInput {
    pub project: String,
    pub images: BTreeMap<String, String>,
    pub gpu: bool,
    pub reader_port: u16,
    pub translator_port: u16,
    pub watcher_port: u16,
    pub library_dir: String,
    pub reader: ReaderStack,
    pub config_dir: String,
    pub watcher_state_dir: String,
    pub translator_result_dir: String,
    pub translator_context: String,
    pub biboo_context: String,
    /// SHA-256 of each build context, stored as an image label so an upgrade whose
    /// context did not change re-tags the old image instead of rebuilding it.
    pub translator_context_hash: String,
    pub biboo_context_hash: String,
    /// IANA zone for the reader and FlareSolverr.
    pub time_zone: String,
    /// Biboo version: the translator image's `BD_VERSION` build arg (its version label).
    pub app_version: String,
}

pub const CONTEXT_HASH_LABEL: &str = "app.biboo.context-hash";

fn q(s: &str) -> String {
    // A JSON string is a valid YAML double-quoted scalar. Compose interpolates `$` in
    // every value (`D:\Manga$Library` would become `D:\Manga`), so it is escaped as `$$`.
    serde_json::to_string(&s.replace('$', "$$")).expect("string serialises")
}

fn join_path(base: &str, child: &str) -> String {
    let sep = if base.contains('\\') { '\\' } else { '/' };
    format!("{}{sep}{child}", base.trim_end_matches(['\\', '/']))
}

struct Yaml(String);

impl Yaml {
    fn line(&mut self, indent: usize, text: &str) {
        self.0.push_str(&" ".repeat(indent));
        self.0.push_str(text);
        self.0.push('\n');
    }
    /// The user's folders are never created: a wrong path must fail, not mount an empty
    /// folder the user's Suwayomi never sees.
    fn mount(&mut self, mount: &Mount, target: &str, read_only: bool, create: bool) {
        match mount {
            Mount::Bind(source) if create => self.bind(source, target, read_only),
            Mount::Bind(source) => {
                self.line(6, "- type: bind");
                self.line(8, &format!("source: {}", q(source)));
                self.line(8, &format!("target: {}", q(target)));
                if read_only {
                    self.line(8, "read_only: true");
                }
                self.line(8, "bind:");
                self.line(10, "create_host_path: false");
            }
            Mount::Volume { name, subpath } => {
                self.line(6, "- type: volume");
                self.line(8, &format!("source: {}", q(name)));
                self.line(8, &format!("target: {}", q(target)));
                if read_only {
                    self.line(8, "read_only: true");
                }
                let sub = subpath.trim_matches('/');
                if !sub.is_empty() {
                    self.line(8, "volume:");
                    self.line(10, &format!("subpath: {}", q(sub)));
                }
            }
        }
    }
    fn bind(&mut self, source: &str, target: &str, read_only: bool) {
        self.line(6, "- type: bind");
        self.line(8, &format!("source: {}", q(source)));
        self.line(8, &format!("target: {}", q(target)));
        if read_only {
            self.line(8, "read_only: true");
        }
        self.line(8, "bind:");
        self.line(10, "create_host_path: true");
    }
    fn env(&mut self, pairs: &[(&str, String)]) {
        self.line(4, "environment:");
        for (k, v) in pairs {
            self.line(6, &format!("{k}: {}", q(v)));
        }
    }
    fn port(&mut self, host: u16, container: u16) {
        self.line(4, "ports:");
        self.line(
            6,
            &format!("- {}", q(&format!("127.0.0.1:{host}:{container}"))),
        );
    }
}

pub fn render(input: &ComposeInput) -> String {
    let img = |svc: &str| input.images.get(svc).cloned().unwrap_or_default();
    let mut y = Yaml(String::new());
    y.line(
        0,
        "# Generated by Biboo Desktop. Do not edit: it is rewritten from your settings.",
    );
    y.line(0, &format!("name: {}", q(&input.project)));
    y.line(0, "services:");

    // translator
    y.line(2, "translator:");
    y.line(4, &format!("image: {}", q(&img("translator"))));
    y.line(4, "build:");
    y.line(6, &format!("context: {}", q(&input.translator_context)));
    y.line(6, "args:");
    y.line(8, &format!("BD_VERSION: {}", q(&input.app_version)));
    y.line(6, "labels:");
    y.line(
        8,
        &format!(
            "{CONTEXT_HASH_LABEL}: {}",
            q(&input.translator_context_hash)
        ),
    );
    y.line(4, "restart: unless-stopped");
    y.env(&[
        ("MIT_USE_GPU", if input.gpu { "1" } else { "0" }.to_string()),
        ("MIT_GPU_MODE", "full".to_string()),
        ("MIT_PORT", TRANSLATOR_INTERNAL_PORT.to_string()),
    ]);
    y.port(input.translator_port, TRANSLATOR_INTERNAL_PORT);
    // No volume over /app/models: the verified model files ship inside the image.
    y.line(4, "volumes:");
    y.bind(&input.translator_result_dir, "/app/result", false);
    if input.gpu {
        y.line(4, "deploy:");
        y.line(6, "resources:");
        y.line(8, "reservations:");
        y.line(10, "devices:");
        y.line(12, "- driver: nvidia");
        y.line(14, "count: all");
        y.line(14, "capabilities: [gpu]");
    }

    // biboo watcher
    y.line(2, "biboo:");
    y.line(4, &format!("image: {}", q(&img("biboo"))));
    y.line(4, "build:");
    y.line(6, &format!("context: {}", q(&input.biboo_context)));
    y.line(6, "labels:");
    y.line(
        8,
        &format!("{CONTEXT_HASH_LABEL}: {}", q(&input.biboo_context_hash)),
    );
    y.line(4, "restart: unless-stopped");
    // On SIGTERM the watcher finishes the page in flight (about 20 s on CPU),
    // saves its state and exits; Docker's default 10 s would cut that short.
    y.line(4, "stop_grace_period: 90s");
    y.line(4, "depends_on:");
    y.line(6, "- translator");
    y.env(&[
        ("LOOKUP_DIR", "/data/downloads/mangas".into()),
        ("LOCAL_DIR", "/data/local".into()),
        ("BIBOO_SETTINGS", "/config/biboo-settings.json".into()),
        ("BIBOO_STATE", "/state/biboo-state.json".into()),
        ("BIBOO_TEMP", "/app/temp".into()),
        ("AUTO_TRANSLATE_TAG", AUTO_TRANSLATE_TAG.into()),
        (
            "TRANSLATOR_API_ENDPOINT",
            format!("http://translator:{TRANSLATOR_INTERNAL_PORT}"),
        ),
        (
            "TRANSLATOR_API_CONFIG",
            "/config/translator-config.json".into(),
        ),
        ("STATUS_PORT", WATCHER_INTERNAL_PORT.to_string()),
    ]);
    y.port(input.watcher_port, WATCHER_INTERNAL_PORT);
    y.line(4, "volumes:");
    let (downloads, local, create) = match &input.reader {
        ReaderStack::Managed => (
            Mount::Bind(join_path(&input.library_dir, "downloads")),
            Mount::Bind(join_path(&input.library_dir, "local")),
            true,
        ),
        ReaderStack::External { downloads, local } => (downloads.clone(), local.clone(), false),
    };
    y.mount(&downloads, "/data/downloads", true, create);
    y.mount(&local, "/data/local", false, create);
    // A folder, not single files: atomic renames on the host replace files inside it.
    y.bind(&input.config_dir, "/config", true);
    y.bind(&input.watcher_state_dir, "/state", false);

    if let ReaderStack::External { downloads, local } = &input.reader {
        // The user's Suwayomi is not ours to run; its volumes already exist.
        let mut names: Vec<&str> = [downloads, local]
            .into_iter()
            .filter_map(|m| match m {
                Mount::Volume { name, .. } => Some(name.as_str()),
                Mount::Bind(_) => None,
            })
            .collect();
        names.dedup();
        if !names.is_empty() {
            y.line(0, "volumes:");
            for n in names {
                y.line(2, &format!("{}:", q(n)));
                y.line(4, "external: true");
            }
        }
        return y.0;
    }

    // suwayomi
    y.line(2, "suwayomi:");
    y.line(4, &format!("image: {}", q(&img("suwayomi"))));
    y.line(4, "restart: unless-stopped");
    y.line(4, "depends_on:");
    y.line(6, "- flaresolverr");
    y.env(&[
        ("TZ", input.time_zone.clone()),
        ("BIND_PORT", SUWAYOMI_INTERNAL_PORT.to_string()),
        ("DATABASE_TYPE", "H2".into()),
        // The watcher reads chapter folders, so downloads must not be CBZ files.
        ("DOWNLOAD_AS_CBZ", "false".into()),
        ("FLARESOLVERR_ENABLED", "true".into()),
        ("FLARESOLVERR_URL", "http://flaresolverr:8191".into()),
        ("WEB_UI_ENABLED", "true".into()),
    ]);
    y.port(input.reader_port, SUWAYOMI_INTERNAL_PORT);
    y.line(4, "volumes:");
    y.bind(&input.library_dir, SUWAYOMI_DATA, false);

    // flaresolverr (not published to the host)
    y.line(2, "flaresolverr:");
    y.line(4, &format!("image: {}", q(&img("flaresolverr"))));
    y.line(4, "restart: unless-stopped");
    y.env(&[
        ("LOG_LEVEL", "info".into()),
        ("TZ", input.time_zone.clone()),
    ]);
    y.0
}

/// Translator request config. Base = imported config (if any) or the defaults that work
/// on the reference machine; the user's settings are layered on top.
pub fn translator_config(settings: &Settings, imported_base: Option<&Value>) -> Value {
    let mut cfg = match imported_base {
        Some(Value::Object(m)) => Value::Object(m.clone()),
        _ => json!({
            "detector": { "detector": "default", "detection_size": 2048 },
            "ocr": { "ocr": "48px" },
            "inpainter": { "inpainter": "lama_large", "inpainting_size": 2048 },
            "translator": { "translator": "sugoi" },
            "render": { "renderer": "manga2eng", "uppercase": true }
        }),
    };
    let obj = cfg.as_object_mut().expect("object");
    let section = |obj: &mut serde_json::Map<String, Value>, k: &str| {
        if !obj.get(k).is_some_and(Value::is_object) {
            obj.insert(k.into(), json!({}));
        }
    };
    for k in ["translator", "detector", "render"] {
        section(obj, k);
    }
    obj["translator"]["translator"] = json!("sugoi");
    obj["translator"]["target_lang"] = json!(settings.target_language);
    obj["detector"]["text_threshold"] = json!(settings.text_threshold());
    match settings.text_style {
        // "comic" keeps whatever the base renders (the proven manga2eng look).
        TextStyle::Comic => {}
        TextStyle::Clean => {
            obj["render"]["renderer"] = json!("default");
            obj["render"]["uppercase"] = json!(false);
        }
        TextStyle::Large => {
            obj["render"]["renderer"] = json!("manga2eng");
            obj["render"]["uppercase"] = json!(true);
            obj["render"]["font_size_offset"] = json!(6);
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(gpu: bool) -> ComposeInput {
        ComposeInput {
            project: PROJECT.into(),
            images: image_tags("0.1.0", ReaderChannel::Stable),
            gpu,
            reader_port: 4569,
            translator_port: 8002,
            watcher_port: 4590,
            library_dir: r"C:\Users\u\AppData\Local\BibooDesktop\library".into(),
            reader: ReaderStack::Managed,
            config_dir: r"C:\Users\u\AppData\Local\BibooDesktop\stack\config".into(),
            watcher_state_dir: r"C:\Users\u\AppData\Local\BibooDesktop\state\biboo".into(),
            translator_result_dir: r"C:\Users\u\AppData\Local\BibooDesktop\stack\result".into(),
            translator_context: r"C:\Program\resources\stack\translator".into(),
            biboo_context: r"C:\Program\resources\stack\biboo".into(),
            translator_context_hash: "aaa".into(),
            biboo_context_hash: "bbb".into(),
            time_zone: "America/New_York".into(),
            app_version: "0.1.0".into(),
        }
    }

    #[test]
    fn gpu_mode_reserves_devices() {
        let y = render(&input(true));
        assert!(y.contains("driver: nvidia"));
        assert!(y.contains("capabilities: [gpu]"));
        assert!(y.contains("MIT_USE_GPU: \"1\""));
    }

    #[test]
    fn cpu_mode_has_no_gpu_reservation() {
        let y = render(&input(false));
        assert!(!y.contains("nvidia"));
        assert!(!y.contains("deploy:"));
        assert!(y.contains("MIT_USE_GPU: \"0\""));
    }

    #[test]
    fn never_mounts_models_and_binds_localhost_only() {
        for gpu in [true, false] {
            let y = render(&input(gpu));
            assert!(
                !y.contains("/app/models"),
                "models must come from the image"
            );
            assert!(!y.contains("postgres"));
            let ports: Vec<&str> = y
                .lines()
                .filter(|l| {
                    l.trim_start().starts_with("- \"")
                        && l.contains(':')
                        && !l.contains("translator")
                })
                .collect();
            assert_eq!(ports.len(), 3, "{ports:?}");
            for p in ports {
                assert!(p.contains("\"127.0.0.1:"), "{p}");
            }
            assert!(y.contains("\"127.0.0.1:4569:4567\""));
            assert!(y.contains("\"127.0.0.1:8002:8000\""));
            assert!(y.contains("\"127.0.0.1:4590:8090\""));
            // flaresolverr is never published
            let fs = y.split("flaresolverr:\n").last().unwrap();
            assert!(!fs.contains("ports:"));
        }
    }

    #[test]
    fn snapshot_of_key_lines() {
        let y = render(&input(false));
        for expected in [
            "name: \"biboo-desktop\"",
            "image: \"biboo-desktop/translator:0.1.0\"",
            "      args:\n        BD_VERSION: \"0.1.0\"",
            "image: \"biboo-desktop/biboo:0.1.0\"",
            "image: \"ghcr.io/suwayomi/suwayomi-server:stable\"",
            "image: \"ghcr.io/flaresolverr/flaresolverr:latest\"",
            "restart: unless-stopped",
            "source: \"C:\\\\Users\\\\u\\\\AppData\\\\Local\\\\BibooDesktop\\\\library\\\\downloads\"",
            "target: \"/data/downloads\"",
            "target: \"/home/suwayomi/.local/share/Tachidesk\"",
            "TRANSLATOR_API_ENDPOINT: \"http://translator:8000\"",
            "DOWNLOAD_AS_CBZ: \"false\"",
        ] {
            assert!(y.contains(expected), "missing {expected}\n{y}");
        }
        assert_eq!(y.matches("restart: unless-stopped").count(), 4);
        assert_eq!(
            y.matches("TZ: \"America/New_York\"").count(),
            2,
            "reader and FlareSolverr use the setting's time zone"
        );
        let preview = image_tags("0.1.0", ReaderChannel::Preview);
        assert_eq!(
            preview["suwayomi"],
            "ghcr.io/suwayomi/suwayomi-server:preview"
        );
    }

    #[test]
    fn dollar_signs_are_not_interpolated() {
        // Compose would read `$Library` / `${X}` as variables and mount another folder.
        let mut i = input(false);
        i.library_dir = r"D:\Manga$Library\${X}".into();
        let y = render(&i);
        assert!(
            y.contains(r#"source: "D:\\Manga$$Library\\$${X}\\downloads""#),
            "{y}"
        );
        assert!(!y.contains(r"Manga$Library"));
    }

    #[test]
    fn an_external_reader_is_not_run_and_its_folders_are_mounted() {
        let mut i = input(false);
        i.reader = ReaderStack::External {
            downloads: Mount::Bind(r"D:\Suwayomi\downloads".into()),
            local: Mount::Bind(r"D:\Suwayomi\local".into()),
        };
        let y = render(&i);
        assert!(!y.contains("suwayomi:"), "{y}");
        assert!(!y.contains("flaresolverr"), "{y}");
        assert!(!y.contains("4569"), "the reader port is not published");
        assert!(!y.contains("DOWNLOAD_AS_CBZ"));
        assert!(y.contains(
            "source: \"D:\\\\Suwayomi\\\\downloads\"\n        target: \"/data/downloads\"\n        read_only: true"
        ), "{y}");
        assert!(
            y.contains("source: \"D:\\\\Suwayomi\\\\local\"\n        target: \"/data/local\"\n"),
            "{y}"
        );
        assert!(
            !y.contains("\nvolumes:"),
            "no top-level volumes for folders"
        );
        assert_eq!(
            y.matches("create_host_path: false").count(),
            2,
            "the user's folders are never created"
        );
        assert_eq!(y.matches("restart: unless-stopped").count(), 2);
    }

    #[test]
    fn an_external_readers_docker_volume_is_mounted_with_its_subfolder() {
        let mut i = input(false);
        i.reader = ReaderStack::External {
            downloads: Mount::Volume {
                name: "suwayomi_data".into(),
                subpath: "/downloads/".into(),
            },
            local: Mount::Volume {
                name: "suwayomi_data".into(),
                subpath: "local".into(),
            },
        };
        let y = render(&i);
        assert!(y.contains(
            "      - type: volume\n        source: \"suwayomi_data\"\n        target: \"/data/downloads\"\n        read_only: true\n        volume:\n          subpath: \"downloads\"\n"
        ), "{y}");
        assert!(y.contains("subpath: \"local\""));
        assert!(
            y.ends_with("volumes:\n  \"suwayomi_data\":\n    external: true\n"),
            "declared once, as an existing volume\n{y}"
        );
    }

    #[test]
    fn wsl_paths_join_with_slashes() {
        let mut i = input(false);
        i.library_dir = "/mnt/c/lib".into();
        let y = render(&i);
        assert!(y.contains("\"/mnt/c/lib/local\""));
    }

    #[test]
    fn translator_config_layers_settings_on_base() {
        let mut s = Settings::default();
        s.advanced.detection_sensitivity = 75;
        let c = translator_config(&s, None);
        assert_eq!(c["translator"]["target_lang"], "ENG");
        assert_eq!(c["detector"]["text_threshold"], 0.3);
        assert_eq!(c["inpainter"]["inpainter"], "lama_large");
        assert_eq!(c["render"]["renderer"], "manga2eng");

        let imported = json!({"render": {"renderer": "manga2eng_pillow", "font_color": "000000"}, "kernel_size": 5});
        let c = translator_config(&s, Some(&imported));
        assert_eq!(
            c["render"]["renderer"], "manga2eng_pillow",
            "comic keeps the imported look"
        );
        assert_eq!(c["kernel_size"], 5);
        s.text_style = TextStyle::Clean;
        let c = translator_config(&s, Some(&imported));
        assert_eq!(c["render"]["renderer"], "default");
        assert_eq!(c["render"]["font_color"], "000000");
    }
}

//! `state\settings.json`: the user's settings, schema-versioned.
//!
//! Loading runs an ordered chain of migrations (v1 -> v2 -> ...) on the raw JSON,
//! keeps keys this version does not know about, and writes atomically.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
pub use crate::reader_update::ReaderChannel;

pub const CURRENT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TextStyle {
    #[default]
    Comic,
    Clean,
    Large,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum GpuSetting {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TranslatorEngine {
    #[default]
    Sugoi,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Advanced {
    pub reader_port: u16,
    pub translator_port: u16,
    pub library_dir: String,
    pub gpu: GpuSetting,
    pub translator: TranslatorEngine,
    pub detection_sensitivity: u8,
    /// Release channel the reader follows. `None` only in files written before the
    /// setting existed; filled in at start-up from what the stack runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reader_channel: Option<ReaderChannel>,
    /// IANA time zone for the reader and FlareSolverr (`TZ`): the imported setup's, else
    /// the Windows time zone. Filled in at start-up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Keys a newer version wrote; kept untouched.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Advanced {
    fn default() -> Self {
        Self {
            reader_port: DEFAULT_READER_PORT,
            translator_port: DEFAULT_TRANSLATOR_PORT,
            library_dir: String::new(),
            gpu: GpuSetting::Auto,
            translator: TranslatorEngine::Sugoi,
            detection_sensitivity: 50,
            reader_channel: None,
            time_zone: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub schema: u32,
    pub target_language: String,
    pub text_style: TextStyle,
    pub translate_new_series_by_default: bool,
    pub start_with_windows: bool,
    pub notify_chapter_translated: bool,
    pub advanced: Advanced,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub const DEFAULT_READER_PORT: u16 = 4567;
pub const DEFAULT_TRANSLATOR_PORT: u16 = 8000;

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: CURRENT_SCHEMA,
            target_language: "ENG".into(),
            text_style: TextStyle::Comic,
            translate_new_series_by_default: true,
            start_with_windows: true,
            notify_chapter_translated: true,
            advanced: Advanced::default(),
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LanguageOption {
    pub code: String,
    pub label: String,
}

/// Target languages the engine can produce. The offline sugoi model is Japanese -> English only.
pub fn available_target_languages(engine: TranslatorEngine) -> Vec<LanguageOption> {
    match engine {
        TranslatorEngine::Sugoi => vec![LanguageOption {
            code: "ENG".into(),
            label: "English".into(),
        }],
    }
}

/// Default target: the Windows display language when the engine supports it, else English.
pub fn default_target_language(engine: TranslatorEngine, windows_locale: Option<&str>) -> String {
    let wanted = windows_locale.and_then(locale_to_mit_code);
    let available = available_target_languages(engine);
    match wanted {
        Some(code) if available.iter().any(|l| l.code == code) => code.to_string(),
        _ => "ENG".into(),
    }
}

/// BCP-47 locale ("de-DE") to manga-image-translator's language code.
pub fn locale_to_mit_code(locale: &str) -> Option<&'static str> {
    let lower = locale.to_ascii_lowercase();
    let lang = lower.split(['-', '_']).next().unwrap_or("");
    Some(match lang {
        "en" => "ENG",
        "zh" if lower.contains("tw") || lower.contains("hk") || lower.contains("hant") => "CHT",
        "zh" => "CHS",
        "cs" => "CSY",
        "nl" => "NLD",
        "fr" => "FRA",
        "de" => "DEU",
        "hu" => "HUN",
        "it" => "ITA",
        "ja" => "JPN",
        "ko" => "KOR",
        "pl" => "POL",
        "pt" => "PTB",
        "ro" => "ROM",
        "ru" => "RUS",
        "es" => "ESP",
        "tr" => "TRK",
        "uk" => "UKR",
        "vi" => "VIN",
        "ar" => "ARA",
        "th" => "THA",
        "id" => "IND",
        _ => return None,
    })
}

/// Read-only facts about the reader shown next to its channel.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReaderInfo {
    /// Suwayomi release the stack runs (`v2.4.2512`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Last time Biboo looked for a newer reader.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
}

/// What the window receives: the settings plus read-only facts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsWire {
    #[serde(flatten)]
    pub settings: Settings,
    pub available_target_languages: Vec<LanguageOption>,
    pub reader: ReaderInfo,
}

impl Settings {
    pub fn reader_channel(&self) -> ReaderChannel {
        self.advanced.reader_channel.unwrap_or_default()
    }

    pub fn to_wire(&self, reader: ReaderInfo) -> SettingsWire {
        let mut settings = self.clone();
        // Unknown keys stay on disk; the window only gets the contract fields.
        settings.extra.clear();
        settings.advanced.extra.clear();
        settings.advanced.reader_channel = Some(self.reader_channel());
        SettingsWire {
            available_target_languages: available_target_languages(self.advanced.translator),
            settings,
            reader,
        }
    }

    /// manga-image-translator `detector.text_threshold`: higher sensitivity finds fainter text.
    pub fn text_threshold(&self) -> f64 {
        let s = f64::from(self.advanced.detection_sensitivity.min(100));
        ((0.9 - 0.8 * s / 100.0) * 100.0).round() / 100.0
    }
}

// ---------------------------------------------------------------- migrations

/// A migration rewrites the raw JSON of schema `from` into schema `from + 1`.
/// It must be idempotent and must keep keys it does not know.
pub type MigrationFn = fn(&mut Map<String, Value>);

pub struct Migration {
    pub from: u32,
    pub run: MigrationFn,
}

/// The real chain. Append `Migration { from: 1, run: v1_to_v2 }` when schema 2 exists,
/// together with a `tests/fixtures/settings-v1.json` style fixture for the old version.
pub const MIGRATIONS: &[Migration] = &[];

#[derive(Debug, PartialEq, Eq)]
pub enum MigrateError {
    /// The file was written by a newer Biboo; we do not understand it.
    FromNewer(u32),
    MissingStep(u32),
}

pub fn migrate(
    raw: &mut Map<String, Value>,
    chain: &[Migration],
    target: u32,
) -> Result<bool, MigrateError> {
    let mut version = raw
        .get("schema")
        .and_then(Value::as_u64)
        .map(|v| v as u32)
        // Files from before the schema field existed are treated as v1.
        .unwrap_or(1);
    if version > target {
        return Err(MigrateError::FromNewer(version));
    }
    let changed = version != target;
    while version < target {
        let step = chain
            .iter()
            .find(|m| m.from == version)
            .ok_or(MigrateError::MissingStep(version))?;
        (step.run)(raw);
        version += 1;
        raw.insert("schema".into(), Value::from(version));
    }
    Ok(changed)
}

pub enum Loaded {
    Fresh(Settings),
    Existing { settings: Settings, migrated: bool },
}

/// Parses a raw settings document with the given chain. Exposed for tests.
pub fn parse_with(
    text: &[u8],
    chain: &[Migration],
    target: u32,
) -> Result<(Settings, bool), String> {
    let value: Value =
        serde_json::from_slice(fsutil::strip_bom(text)).map_err(|e| e.to_string())?;
    let Value::Object(mut map) = value else {
        return Err("settings file is not a JSON object".into());
    };
    let migrated = match migrate(&mut map, chain, target) {
        Ok(m) => m,
        Err(MigrateError::FromNewer(v)) => {
            return Err(format!(
                "settings schema {v} is newer than this version understands"
            ))
        }
        Err(MigrateError::MissingStep(v)) => return Err(format!("no migration from schema {v}")),
    };
    let settings: Settings =
        serde_json::from_value(Value::Object(map)).map_err(|e| e.to_string())?;
    Ok((settings, migrated))
}

/// Loads settings. A missing file gives `Fresh` defaults (not yet written). A broken file
/// is moved aside as `settings.json.broken-<time>` and defaults are used.
pub fn load(path: &Path) -> AppResult<Loaded> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Loaded::Fresh(Settings::default()))
        }
        Err(e) => return Err(AppError::io("reading settings", e)),
    };
    match parse_with(&bytes, MIGRATIONS, CURRENT_SCHEMA) {
        Ok((settings, migrated)) => Ok(Loaded::Existing { settings, migrated }),
        Err(reason) => {
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            let aside = path.with_extension(format!("json.broken-{stamp}"));
            tracing::warn!(%reason, aside = %aside.display(), "settings file unreadable; using defaults");
            let _ = std::fs::rename(path, &aside);
            Ok(Loaded::Fresh(Settings::default()))
        }
    }
}

pub fn save(path: &Path, settings: &Settings) -> AppResult<()> {
    fsutil::atomic_write_json(path, settings).map_err(|e| AppError::io("saving settings", e))
}

// ---------------------------------------------------------------- patching + validation

/// Applies a deep partial patch (window `Partial<Settings>`) and returns the result.
/// Read-only keys in the patch are ignored. Nothing is validated here.
pub fn apply_patch(current: &Settings, patch: &Value) -> AppResult<Settings> {
    let Value::Object(patch) = patch else {
        return Err(AppError::invalid("Those settings couldn't be read.")
            .with_detail("patch is not an object"));
    };
    let mut patch = patch.clone();
    patch.remove("availableTargetLanguages");
    patch.remove("reader");
    patch.remove("schema");
    let base = serde_json::to_value(current)?;
    let mut merged = base.clone();
    let patch = Value::Object(patch);
    deep_merge(&mut merged, &patch);
    serde_json::from_value::<Settings>(merged).map_err(|e| {
        let mut err = AppError::invalid("One of the settings has a value Biboo can't use.")
            .with_detail(e.to_string());
        if let Some(f) = failing_field(&base, &patch) {
            err = err.with_field(f);
        }
        err
    })
}

/// The dotted path of the first patch leaf that alone makes the settings unreadable.
fn failing_field(base: &Value, patch: &Value) -> Option<String> {
    fn leaves(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(m) if !m.is_empty() => {
                for (k, child) in m {
                    let p = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    leaves(&p, child, out);
                }
            }
            _ => out.push((prefix.to_string(), v.clone())),
        }
    }
    let mut all = Vec::new();
    leaves("", patch, &mut all);
    all.into_iter().find_map(|(path, value)| {
        let mut single: Option<Value> = None;
        for key in path.split('.').rev() {
            let mut m = Map::new();
            m.insert(
                key.to_string(),
                single.take().unwrap_or_else(|| value.clone()),
            );
            single = Some(Value::Object(m));
        }
        let mut candidate = base.clone();
        deep_merge(&mut candidate, &single?);
        serde_json::from_value::<Settings>(candidate)
            .is_err()
            .then_some(path)
    })
}

pub fn deep_merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge(existing, v)
                    }
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// Checks a candidate settings value. `port_free` answers whether a port can be used
/// (ports the running stack already holds count as free for their own setting).
pub fn validate(
    s: &Settings,
    current: &Settings,
    port_free: &dyn Fn(u16) -> bool,
) -> AppResult<()> {
    let langs = available_target_languages(s.advanced.translator);
    if !langs.iter().any(|l| l.code == s.target_language) {
        return Err(AppError::invalid(format!(
            "The translator can only translate into {}.",
            langs
                .iter()
                .map(|l| l.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .with_field("targetLanguage"));
    }
    if s.advanced.detection_sensitivity > 100 {
        return Err(
            AppError::invalid("Detection sensitivity must be between 0 and 100.")
                .with_field("advanced.detectionSensitivity"),
        );
    }
    for (field, port, old) in [
        (
            "advanced.readerPort",
            s.advanced.reader_port,
            current.advanced.reader_port,
        ),
        (
            "advanced.translatorPort",
            s.advanced.translator_port,
            current.advanced.translator_port,
        ),
    ] {
        validate_port_number(port).map_err(|e| e.with_field(field))?;
        if port != old && !port_free(port) {
            return Err(AppError::new(
                ErrorCode::PortInUse,
                format!("Another program is already using {port}. Pick a different number."),
            )
            .with_field(field));
        }
    }
    if s.advanced.reader_port == s.advanced.translator_port {
        return Err(
            AppError::invalid("The reader and the translator need different numbers.")
                .with_field("advanced.translatorPort"),
        );
    }
    let lib = Path::new(&s.advanced.library_dir);
    if s.advanced.library_dir.trim().is_empty() || !lib.is_absolute() {
        return Err(
            AppError::invalid("Choose a full folder path for the library.")
                .with_field("advanced.libraryDir"),
        );
    }
    Ok(())
}

pub fn validate_port_number(port: u16) -> AppResult<()> {
    if port < 1024 {
        return Err(AppError::invalid("Use a number between 1024 and 65535."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const V1_FIXTURE: &str = include_str!("../tests/fixtures/settings-v1.json");

    #[test]
    fn v1_fixture_loads_and_keeps_unknown_keys() {
        let (s, migrated) = parse_with(V1_FIXTURE.as_bytes(), MIGRATIONS, CURRENT_SCHEMA).unwrap();
        assert!(!migrated);
        assert_eq!(s.advanced.reader_port, 4570);
        assert_eq!(s.text_style, TextStyle::Large);
        assert_eq!(s.extra.get("futureTopLevel"), Some(&json!({"x": 1})));
        assert_eq!(
            s.advanced.extra.get("futureAdvanced"),
            Some(&json!("keep me"))
        );
        let round = serde_json::to_value(&s).unwrap();
        assert_eq!(round["futureTopLevel"], json!({"x": 1}));
        assert_eq!(round["advanced"]["futureAdvanced"], json!("keep me"));
        // ...but the window never sees them.
        let wire = serde_json::to_value(s.to_wire(ReaderInfo::default())).unwrap();
        assert!(wire.get("futureTopLevel").is_none());
        assert_eq!(
            wire["availableTargetLanguages"],
            json!([{"code":"ENG","label":"English"}])
        );
    }

    fn v1_to_v2(m: &mut Map<String, Value>) {
        // Example future step: rename textStyle "comic" -> "classic", idempotent.
        if m.get("textStyle") == Some(&json!("comic")) {
            m.insert("textStyle".into(), json!("classic"));
        }
        m.entry("newInV2").or_insert(json!(true));
    }
    fn v2_to_v3(m: &mut Map<String, Value>) {
        let v2 = m.get("newInV2").cloned().unwrap_or(json!(false));
        m.insert("renamedInV3".into(), v2);
        m.remove("newInV2");
    }

    #[test]
    fn chain_runs_in_order_and_preserves_unknown_keys() {
        let chain = [
            Migration {
                from: 2,
                run: v2_to_v3,
            },
            Migration {
                from: 1,
                run: v1_to_v2,
            },
        ];
        let mut m: Map<String, Value> = serde_json::from_str(V1_FIXTURE).unwrap();
        m.insert("textStyle".into(), json!("comic"));
        assert_eq!(migrate(&mut m, &chain, 3), Ok(true));
        assert_eq!(m["schema"], json!(3));
        assert_eq!(m["textStyle"], json!("classic"));
        assert_eq!(m["renamedInV3"], json!(true));
        assert!(m.get("newInV2").is_none());
        assert_eq!(m["futureTopLevel"], json!({"x": 1}));
        // Re-running is a no-op.
        let before = m.clone();
        assert_eq!(migrate(&mut m, &chain, 3), Ok(false));
        assert_eq!(m, before);
    }

    #[test]
    fn steps_are_idempotent() {
        let mut m: Map<String, Value> = serde_json::from_str(V1_FIXTURE).unwrap();
        v1_to_v2(&mut m);
        let once = m.clone();
        v1_to_v2(&mut m);
        assert_eq!(m, once);
    }

    #[test]
    fn newer_schema_and_gaps_are_rejected() {
        let mut m: Map<String, Value> = serde_json::from_str(r#"{"schema": 9}"#).unwrap();
        assert_eq!(
            migrate(&mut m, MIGRATIONS, 1),
            Err(MigrateError::FromNewer(9))
        );
        let mut m: Map<String, Value> = serde_json::from_str(r#"{"schema": 1}"#).unwrap();
        assert_eq!(migrate(&mut m, &[], 2), Err(MigrateError::MissingStep(1)));
    }

    #[test]
    fn broken_file_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, "{not json").unwrap();
        assert!(matches!(load(&p).unwrap(), Loaded::Fresh(_)));
        assert!(!p.exists());
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names[0].starts_with("settings.json.broken-"));
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        let mut s = Settings::default();
        s.advanced.library_dir = r"C:\lib".into();
        s.extra.insert("other".into(), json!(5));
        save(&p, &s).unwrap();
        match load(&p).unwrap() {
            Loaded::Existing { settings, migrated } => {
                assert!(!migrated);
                assert_eq!(settings, s);
            }
            Loaded::Fresh(_) => panic!("expected existing"),
        }
    }

    fn base() -> Settings {
        let mut s = Settings::default();
        s.advanced.library_dir = r"C:\Users\u\AppData\Local\BibooDesktop\library".into();
        s
    }

    #[test]
    fn deep_patch_changes_only_given_keys() {
        let s = base();
        let p = apply_patch(
            &s,
            &json!({"advanced": {"detectionSensitivity": 70}, "availableTargetLanguages": []}),
        )
        .unwrap();
        assert_eq!(p.advanced.detection_sensitivity, 70);
        assert_eq!(p.advanced.reader_port, s.advanced.reader_port);
        assert_eq!(p.target_language, "ENG");
    }

    #[test]
    fn bad_type_reports_field() {
        let e = apply_patch(&base(), &json!({"advanced": {"readerPort": "abc"}})).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidSetting);
        assert_eq!(e.field.as_deref(), Some("advanced.readerPort"));
    }

    #[test]
    fn validation_errors_carry_fields() {
        let cur = base();
        let all_free = |_| true;
        let mut s = cur.clone();
        s.target_language = "DEU".into();
        let e = validate(&s, &cur, &all_free).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("targetLanguage"));

        let mut s = cur.clone();
        s.advanced.reader_port = 80;
        let e = validate(&s, &cur, &all_free).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("advanced.readerPort"));

        let mut s = cur.clone();
        s.advanced.translator_port = 4999;
        let e = validate(&s, &cur, &|p| p != 4999).unwrap_err();
        assert_eq!(e.code, ErrorCode::PortInUse);
        assert_eq!(e.field.as_deref(), Some("advanced.translatorPort"));

        // Unchanged ports held by our own stack are fine even though they are busy.
        validate(&cur, &cur, &|_| false).unwrap();

        let mut s = cur.clone();
        s.advanced.translator_port = s.advanced.reader_port;
        assert!(validate(&s, &cur, &|_| true).is_err());

        let mut s = cur.clone();
        s.advanced.library_dir = "relative\\dir".into();
        let e = validate(&s, &cur, &all_free).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("advanced.libraryDir"));
    }

    #[test]
    fn sensitivity_maps_to_threshold() {
        let mut s = base();
        assert_eq!(s.text_threshold(), 0.5);
        s.advanced.detection_sensitivity = 100;
        assert_eq!(s.text_threshold(), 0.1);
        s.advanced.detection_sensitivity = 0;
        assert_eq!(s.text_threshold(), 0.9);
    }

    #[test]
    fn target_language_default_respects_engine() {
        assert_eq!(
            default_target_language(TranslatorEngine::Sugoi, Some("de-DE")),
            "ENG"
        );
        assert_eq!(
            default_target_language(TranslatorEngine::Sugoi, Some("en-GB")),
            "ENG"
        );
        assert_eq!(locale_to_mit_code("zh-Hant-TW"), Some("CHT"));
        assert_eq!(locale_to_mit_code("xx"), None);
    }
}

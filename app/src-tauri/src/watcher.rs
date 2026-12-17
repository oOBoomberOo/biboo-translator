//! The Biboo watcher: its HTTP status/control API and its series-selection file.
//! See `services/biboo/README.md`.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WatcherState {
    Idle,
    Translating,
    Paused,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WCurrent {
    pub id: String,
    pub series: String,
    pub chapter: String,
    pub page: u32,
    pub pages: u32,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WQueueItem {
    pub id: String,
    pub series: String,
    pub chapter: String,
    #[serde(default)]
    pub pages: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WFailure {
    pub id: String,
    pub series: String,
    pub chapter: String,
    pub error: String,
    pub attempts: u32,
    pub last_attempt_at: String,
    pub next_retry_at: Option<String>,
}

impl WFailure {
    /// Automatic retries are used up; it waits for the user.
    pub fn is_problem(&self) -> bool {
        self.next_retry_at.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WRecent {
    pub id: String,
    pub series: String,
    pub chapter: String,
    #[serde(default)]
    pub pages: u32,
    pub finished_at: String,
    #[serde(default)]
    pub seconds_per_page: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WatcherStatus {
    pub state: WatcherState,
    pub current: Option<WCurrent>,
    #[serde(default)]
    pub queue: Vec<WQueueItem>,
    #[serde(default)]
    pub failures: Vec<WFailure>,
    #[serde(default)]
    pub recent: Vec<WRecent>,
    #[serde(default)]
    pub translator_reachable: bool,
}

/// One downloaded chapter of a series (`GET /chapters?series=`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WChapter {
    pub id: String,
    pub chapter: String,
    #[serde(default)]
    pub pages: u32,
    #[serde(default)]
    pub translated: bool,
}

#[derive(Debug, Clone)]
pub struct WatcherClient {
    base: String,
    http: reqwest::Client,
}

impl WatcherClient {
    pub fn new(port: u16) -> Self {
        Self {
            base: format!("http://127.0.0.1:{port}"),
            http: crate::net::client(Duration::from_secs(10)),
        }
    }

    pub async fn status(&self) -> AppResult<WatcherStatus> {
        let r = self
            .http
            .get(format!("{}/status", self.base))
            .send()
            .await
            .map_err(down)?;
        r.json()
            .await
            .map_err(|e| AppError::internal(format!("watcher status: {e}")))
    }

    pub async fn health(&self) -> bool {
        matches!(
            self.http.get(format!("{}/health", self.base)).send().await,
            Ok(r) if r.status().is_success()
        )
    }

    async fn post(&self, path: &str) -> AppResult<()> {
        let r = self
            .http
            .post(format!("{}{path}", self.base))
            .send()
            .await
            .map_err(down)?;
        let status = r.status();
        if status.is_success() {
            return Ok(());
        }
        let body: Value = r.json().await.unwrap_or(Value::Null);
        let text = body["error"].as_str().unwrap_or("").to_string();
        match status.as_u16() {
            404 => Err(AppError::not_found(format!("watcher {path}: {text}"))),
            409 => Err(AppError::new(
                ErrorCode::Busy,
                "That chapter is already waiting to be translated.",
            )
            .with_detail(text)),
            _ => Err(AppError::internal(format!(
                "watcher {path}: {status} {text}"
            ))),
        }
    }

    pub async fn pause(&self) -> AppResult<()> {
        self.post("/pause").await
    }
    pub async fn resume(&self) -> AppResult<()> {
        self.post("/resume").await
    }
    pub async fn retry(&self, id: &str) -> AppResult<()> {
        self.post(&format!("/retry/{}", encode(id))).await
    }
    pub async fn skip(&self, id: &str) -> AppResult<()> {
        self.post(&format!("/skip/{}", encode(id))).await
    }

    /// Downloaded chapters of a series (exact series name). Unknown series: empty.
    /// Translated chapters and pages per series folder of the local source, as the
    /// watcher sees it (for a local source in a Docker volume).
    pub async fn translated(&self) -> AppResult<std::collections::HashMap<String, (u32, u64)>> {
        let r = self
            .http
            .get(format!("{}/translated", self.base))
            .send()
            .await
            .map_err(down)?;
        if !r.status().is_success() {
            return Err(AppError::internal(format!(
                "watcher /translated: {}",
                r.status()
            )));
        }
        r.json()
            .await
            .map_err(|e| AppError::internal(format!("watcher /translated: {e}")))
    }

    pub async fn chapters(&self, series: &str) -> AppResult<Vec<WChapter>> {
        let url =
            url::Url::parse_with_params(&format!("{}/chapters", self.base), &[("series", series)])
                .map_err(|e| AppError::internal(e.to_string()))?;
        let r = self.http.get(url).send().await.map_err(down)?;
        if r.status().as_u16() == 404 {
            return Ok(Vec::new());
        }
        if !r.status().is_success() {
            return Err(AppError::internal(format!(
                "watcher /chapters: {}",
                r.status()
            )));
        }
        r.json()
            .await
            .map_err(|e| AppError::internal(format!("watcher /chapters: {e}")))
    }

    /// Queues chapters regardless of the series rules (explicit user action); clears
    /// skips and failures.
    pub async fn translate(&self, ids: &[String]) -> AppResult<()> {
        let r = self
            .http
            .post(format!("{}/translate", self.base))
            .json(&serde_json::json!({ "ids": ids }))
            .send()
            .await
            .map_err(down)?;
        match r.status().as_u16() {
            200..=299 => Ok(()),
            404 => Err(AppError::not_found(
                "watcher /translate: chapters not found",
            )),
            s => Err(AppError::internal(format!("watcher /translate: {s}"))),
        }
    }

    /// Asks for a scan of the downloads now (instead of the next 60 s tick).
    pub async fn scan(&self) -> AppResult<()> {
        self.post("/scan").await
    }
}

fn encode(id: &str) -> String {
    percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn down(e: reqwest::Error) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        "Translation isn't responding right now.",
    )
    .with_detail(e.to_string())
}

// ----------------------------------------------------------------- selection file

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRules {
    pub translate_new_series_by_default: bool,
    pub included: Vec<String>,
    pub excluded: Vec<String>,
    /// Keys we do not manage, kept as-is.
    pub extra: Map<String, Value>,
}

impl Default for SeriesRules {
    fn default() -> Self {
        Self {
            translate_new_series_by_default: true,
            included: Vec::new(),
            excluded: Vec::new(),
            extra: Map::new(),
        }
    }
}

impl SeriesRules {
    /// The watcher's rule, first match wins: included -> yes; excluded -> no;
    /// Auto Translate category -> yes; otherwise the default.
    pub fn should_translate(&self, series: &str, categories: &[String], tag: &str) -> bool {
        if self.included.iter().any(|s| s == series) {
            return true;
        }
        if self.excluded.iter().any(|s| s == series) {
            return false;
        }
        if categories.iter().any(|c| c == tag) {
            return true;
        }
        self.translate_new_series_by_default
    }

    /// Per-series switch. Returns true when the rules changed.
    pub fn set_enabled(&mut self, series: &str, enabled: bool) -> bool {
        let before = (self.included.clone(), self.excluded.clone());
        let (add, remove) = if enabled {
            (&mut self.included, &mut self.excluded)
        } else {
            (&mut self.excluded, &mut self.included)
        };
        remove.retain(|s| s != series);
        if !add.iter().any(|s| s == series) {
            add.push(series.to_string());
        }
        self.included.sort();
        self.excluded.sort();
        before != (self.included.clone(), self.excluded.clone())
    }

    /// "Translate new series automatically" applies to series that appear later. Series
    /// already in the library keep their current state, so they are pinned explicitly
    /// before the default flips.
    pub fn change_default(
        &mut self,
        new_default: bool,
        library: &[(String, Vec<String>)],
        tag: &str,
    ) {
        if new_default == self.translate_new_series_by_default {
            return;
        }
        let current: Vec<(String, bool)> = library
            .iter()
            .map(|(t, c)| (t.clone(), self.should_translate(t, c, tag)))
            .collect();
        self.translate_new_series_by_default = new_default;
        for (title, enabled) in current {
            let cats = &library
                .iter()
                .find(|(t, _)| *t == title)
                .expect("present")
                .1;
            if self.should_translate(&title, cats, tag) != enabled {
                self.set_enabled(&title, enabled);
            }
        }
    }

    pub fn to_json(&self) -> Value {
        let mut m = self.extra.clone();
        m.insert(
            "translateNewSeriesByDefault".into(),
            Value::Bool(self.translate_new_series_by_default),
        );
        m.insert(
            "includedSeries".into(),
            serde_json::to_value(&self.included).expect("vec"),
        );
        m.insert(
            "excludedSeries".into(),
            serde_json::to_value(&self.excluded).expect("vec"),
        );
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Self {
        let mut r = Self::default();
        let Value::Object(m) = v else {
            return r;
        };
        let strings = |k: &str| -> Option<Vec<String>> {
            m.get(k)?
                .as_array()?
                .iter()
                .map(|s| s.as_str().map(String::from))
                .collect()
        };
        if let Some(b) = m
            .get("translateNewSeriesByDefault")
            .and_then(Value::as_bool)
        {
            r.translate_new_series_by_default = b;
        }
        r.included = strings("includedSeries").unwrap_or_default();
        r.excluded = strings("excludedSeries").unwrap_or_default();
        for (k, v) in m {
            if ![
                "translateNewSeriesByDefault",
                "includedSeries",
                "excludedSeries",
            ]
            .contains(&k.as_str())
            {
                r.extra.insert(k.clone(), v.clone());
            }
        }
        r
    }
}

pub fn load_rules(path: &Path) -> SeriesRules {
    match fsutil::read_json::<Value>(path) {
        Ok(Some(v)) => SeriesRules::from_json(&v),
        _ => SeriesRules::default(),
    }
}

pub fn save_rules(path: &Path, rules: &SeriesRules) -> AppResult<()> {
    fsutil::atomic_write_json(path, &rules.to_json())
        .map_err(|e| AppError::io("writing series selection", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TAG: &str = "Auto Translate";

    #[test]
    fn first_match_wins() {
        let r = SeriesRules {
            translate_new_series_by_default: false,
            included: vec!["Both".into(), "In".into()],
            excluded: vec!["Both".into(), "Out".into()],
            extra: Map::new(),
        };
        let cat = vec![TAG.to_string()];
        assert!(
            r.should_translate("Both", &[], TAG),
            "included beats excluded"
        );
        assert!(
            !r.should_translate("Out", &cat, TAG),
            "excluded beats the category"
        );
        assert!(r.should_translate("Tagged", &cat, TAG));
        assert!(!r.should_translate("Other", &[], TAG));
    }

    #[test]
    fn switch_writes_include_exclude_lists() {
        let mut r = SeriesRules::default();
        assert!(r.set_enabled("86", false));
        assert_eq!(r.excluded, vec!["86"]);
        assert!(r.included.is_empty());
        assert!(!r.set_enabled("86", false), "idempotent");
        assert!(r.set_enabled("86", true));
        assert_eq!(r.included, vec!["86"]);
        assert!(r.excluded.is_empty());
        let cat = vec![TAG.to_string()];
        r.set_enabled("Tagged", false);
        assert!(
            !r.should_translate("Tagged", &cat, TAG),
            "off works even with the category"
        );
    }

    #[test]
    fn changing_default_keeps_existing_series() {
        let lib = vec![
            ("A".to_string(), vec![]),
            ("B".to_string(), vec![]),
            ("C".to_string(), vec![TAG.to_string()]),
        ];
        let mut r = SeriesRules::default();
        r.set_enabled("B", false);
        r.change_default(false, &lib, TAG);
        assert!(!r.translate_new_series_by_default);
        assert!(r.should_translate("A", &[], TAG), "A stays on");
        assert!(!r.should_translate("B", &[], TAG));
        assert!(r.should_translate("C", &lib[2].1, TAG));
        assert!(
            !r.should_translate("New", &[], TAG),
            "new series follow the new default"
        );
        assert_eq!(r.included, vec!["A"]);
    }

    #[test]
    fn json_round_trip_keeps_unknown_keys() {
        let v = json!({"translateNewSeriesByDefault": false, "includedSeries": ["x"], "excludedSeries": [], "note": 1});
        let r = SeriesRules::from_json(&v);
        assert_eq!(r.to_json(), v);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("biboo-settings.json");
        save_rules(&p, &r).unwrap();
        assert_eq!(load_rules(&p), r);
        assert_eq!(
            load_rules(&dir.path().join("missing.json")),
            SeriesRules::default()
        );
    }

    #[test]
    fn parses_readme_status_example() {
        let v = json!({
          "state": "translating",
          "current": { "id": "3f2a9c0d41b7e8a6", "series": "Frieren", "chapter": "Chapter 12",
                       "page": 7, "pages": 18, "startedAt": "2026-12-14T10:02:11.000Z" },
          "queue": [{ "id": "a01c", "series": "Frieren", "chapter": "Chapter 13", "pages": 20 }],
          "failures": [{ "id": "9be4", "series": "86", "chapter": "Chapter 3",
                         "error": "BlankPageError: translator returned a 1x1 image (minimum is 16x16)", "attempts": 3,
                         "lastAttemptAt": "2026-12-14T09:40:00.000Z", "nextRetryAt": null }],
          "recent": [{ "id": "77d0", "series": "Frieren", "chapter": "Chapter 11", "pages": 19,
                       "finishedAt": "2026-12-14T10:01:58.000Z", "secondsPerPage": 3.4 }],
          "translatorReachable": true
        });
        let s: WatcherStatus = serde_json::from_value(v).unwrap();
        assert_eq!(s.state, WatcherState::Translating);
        assert!(s.failures[0].is_problem());
        assert_eq!(s.current.unwrap().page, 7);
    }
}

//! Carrying an old setup's Suwayomi settings over on import.
//!
//! Docker setups often configure Suwayomi through environment variables that the image's
//! `startup_script.sh` writes into `server.conf` on every start. The import copies only
//! the data folder, so those settings would be lost (e.g. `EXTENSION_REPOS`: no extension
//! list, every installed extension "obsolete"). They are written into the imported
//! `server.conf` instead of our compose file, so they stay editable in Suwayomi's UI.

use std::collections::BTreeMap;
use std::path::Path;

pub type Env = BTreeMap<String, String>;

/// How a value is written in `server.conf` (as `startup_script.sh` writes it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `"text"`
    Quoted,
    /// numbers, booleans, enum names, JSON objects
    Raw,
}

/// Env variable -> `server.<key>`, from the v2.4.2512 image's `startup_script.sh`.
/// Not carried: settings our stack sets itself (BIND_IP/BIND_PORT, DOWNLOAD_AS_CBZ,
/// WEB_UI_ENABLED, FLARESOLVERR_ENABLED/URL, DATABASE_*: Biboo runs H2 and its own
/// FlareSolverr), authentication (AUTH_*, BASIC_AUTH_*, JWT_*: Biboo talks to the
/// reader without credentials and would be locked out) and TZ (a compose setting).
const SETTINGS: &[(&str, &str, Kind)] = &[
    ("SOCKS_PROXY_ENABLED", "socksProxyEnabled", Kind::Raw),
    ("SOCKS_PROXY_VERSION", "socksProxyVersion", Kind::Raw),
    ("SOCKS_PROXY_HOST", "socksProxyHost", Kind::Quoted),
    ("SOCKS_PROXY_PORT", "socksProxyPort", Kind::Quoted),
    ("SOCKS_PROXY_USERNAME", "socksProxyUsername", Kind::Quoted),
    ("SOCKS_PROXY_PASSWORD", "socksProxyPassword", Kind::Quoted),
    ("WEB_UI_FLAVOR", "webUIFlavor", Kind::Raw),
    ("WEB_UI_CHANNEL", "webUIChannel", Kind::Raw),
    (
        "WEB_UI_UPDATE_INTERVAL",
        "webUIUpdateCheckInterval",
        Kind::Raw,
    ),
    ("DOWNLOAD_CONVERSIONS", "downloadConversions", Kind::Raw),
    ("MAX_SOURCES_IN_PARALLEL", "maxSourcesInParallel", Kind::Raw),
    ("UPDATE_INTERVAL", "globalUpdateInterval", Kind::Raw),
    ("DEBUG", "debugLogsEnabled", Kind::Raw),
    ("MAX_LOG_FILES", "maxLogFiles", Kind::Raw),
    ("MAX_LOG_FILE_SIZE", "maxLogFileSize", Kind::Quoted),
    ("MAX_LOG_FOLDER_SIZE", "maxLogFolderSize", Kind::Quoted),
    ("BACKUP_TIME", "backupTime", Kind::Quoted),
    ("BACKUP_INTERVAL", "backupInterval", Kind::Raw),
    ("BACKUP_TTL", "backupTTL", Kind::Raw),
    (
        "AUTO_BACKUP_INCLUDE_MANGA",
        "autoBackupIncludeManga",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_CATEGORIES",
        "autoBackupIncludeCategories",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_CHAPTERS",
        "autoBackupIncludeChapters",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_TRACKING",
        "autoBackupIncludeTracking",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_HISTORY",
        "autoBackupIncludeHistory",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_CLIENT_DATA",
        "autoBackupIncludeClientData",
        Kind::Raw,
    ),
    (
        "AUTO_BACKUP_INCLUDE_SERVER_SETTINGS",
        "autoBackupIncludeServerSettings",
        Kind::Raw,
    ),
    ("FLARESOLVERR_TIMEOUT", "flareSolverrTimeout", Kind::Raw),
    (
        "FLARESOLVERR_SESSION_NAME",
        "flareSolverrSessionName",
        Kind::Quoted,
    ),
    (
        "FLARESOLVERR_SESSION_TTL",
        "flareSolverrSessionTtl",
        Kind::Raw,
    ),
    (
        "FLARESOLVERR_RESPONSE_AS_FALLBACK",
        "flareSolverrAsResponseFallback",
        Kind::Raw,
    ),
    ("KCEF_ENABLED", "kcefEnabled", Kind::Raw),
];

/// `["KEY=VALUE", ...]` (docker inspect `Config.Env`).
pub fn env_from_list<S: AsRef<str>>(items: &[S]) -> Env {
    items
        .iter()
        .filter_map(|i| i.as_ref().split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.to_string()))
        .collect()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// `KEY=VALUE` lines of a `.env` file.
pub fn parse_dotenv(text: &str) -> Env {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), unquote(v).to_string()))
        .collect()
}

/// `${VAR}`, `${VAR:-default}` and `$VAR` from `vars` (compose's own interpolation).
fn interpolate(value: &str, vars: &Env) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(body) = after.strip_prefix('{') {
            if let Some(end) = body.find('}') {
                let expr = &body[..end];
                let (name, default) = match expr.split_once(":-") {
                    Some((n, d)) => (n, Some(d)),
                    None => (expr, None),
                };
                match vars.get(name).filter(|v| !v.is_empty()) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(default.unwrap_or("")),
                }
                rest = &body[end + 1..];
                continue;
            }
        } else if let Some(stripped) = after.strip_prefix('$') {
            out.push('$');
            rest = stripped;
            continue;
        } else {
            let n = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if n > 0 {
                out.push_str(vars.get(&after[..n]).map(String::as_str).unwrap_or(""));
                rest = &after[n..];
                continue;
            }
        }
        out.push('$');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Environment of the Suwayomi service in a compose file (the service whose image is
/// `suwayomi-server`, or the one named `suwayomi`), in list or map form, with `.env`
/// interpolation. None when there is no such service.
pub fn compose_service_env(text: &str, dotenv: &Env) -> Option<Env> {
    let lines: Vec<&str> = text.lines().collect();
    let services = lines.iter().position(|l| l.trim_end() == "services:")?;
    let svc_indent = lines[services + 1..]
        .iter()
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .map(|l| indent(l))?;
    // Service blocks: (name, lines).
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    for l in &lines[services + 1..] {
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        let ind = indent(l);
        if ind < svc_indent {
            break;
        }
        if ind == svc_indent {
            blocks.push((l.trim().trim_end_matches(':').to_string(), Vec::new()));
        } else if let Some(b) = blocks.last_mut() {
            b.1.push(l);
        }
    }
    let (_, block) = blocks
        .iter()
        .find(|(_, b)| {
            b.iter()
                .any(|l| l.trim_start().starts_with("image:") && l.contains("suwayomi-server"))
        })
        .or_else(|| blocks.iter().find(|(n, _)| n == "suwayomi"))?;
    let mut env = Env::new();
    let Some(start) = block.iter().position(|l| l.trim() == "environment:") else {
        return Some(env);
    };
    let base = indent(block[start]);
    for l in &block[start + 1..] {
        if indent(l) <= base {
            break;
        }
        let t = l.trim();
        if let Some(item) = t.strip_prefix('-') {
            if let Some((k, v)) = unquote(item.trim()).split_once('=') {
                env.insert(k.trim().to_string(), interpolate(v, dotenv));
            }
        } else if let Some((k, v)) = t.split_once(':') {
            env.insert(unquote(k).to_string(), interpolate(unquote(v), dotenv));
        }
    }
    Some(env)
}

/// The value text after `server.<key> = `: from `start` to the end of the value (a
/// bracketed value may span lines). Returns the byte range in `text`.
fn value_range(text: &str, start: usize) -> std::ops::Range<usize> {
    let bytes = text.as_bytes();
    let open = bytes.get(start).copied();
    if open == Some(b'[') || open == Some(b'{') {
        let mut depth = 0i32;
        let mut in_str = false;
        let mut i = start;
        while i < bytes.len() {
            let c = bytes[i];
            if in_str {
                if c == b'\\' {
                    i += 1;
                } else if c == b'"' {
                    in_str = false;
                }
            } else if c == b'"' {
                in_str = true;
            } else if c == b'[' || c == b'{' {
                depth += 1;
            } else if c == b']' || c == b'}' {
                depth -= 1;
                if depth == 0 {
                    return start..i + 1;
                }
            }
            i += 1;
        }
        return start..bytes.len();
    }
    let line_end = text[start..]
        .find('\n')
        .map(|n| start + n)
        .unwrap_or(text.len());
    let line = &text[start..line_end];
    // The value ends where its comment starts (outside quotes).
    let mut in_str = false;
    let mut end = line.len();
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    start..start + line[..end].trim_end().len()
}

/// Byte offset where the value of `server.<key>` starts (an uncommented line).
fn find_value(text: &str, key: &str) -> Option<usize> {
    let needle = format!("server.{key} =");
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with(&needle) {
            let rel = line.len() - trimmed.len() + needle.len();
            let after = &line[rel..];
            let spaces = after.len() - after.trim_start_matches(' ').len();
            return Some(offset + rel + spaces);
        }
        offset += line.len();
    }
    None
}

fn set_value(text: &mut String, key: &str, value: &str) -> bool {
    match find_value(text, key) {
        Some(start) => {
            let r = value_range(text, start);
            if &text[r.clone()] == value {
                return false;
            }
            text.replace_range(r, value);
            true
        }
        None => {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("server.{key} = {value}\n"));
            true
        }
    }
}

/// URLs in a list value (`["a", "b"]`).
fn list_items(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(i) = rest.find('"') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('"') else { break };
        out.push(after[..j].to_string());
        rest = &after[j + 1..];
    }
    out
}

/// `raw.githubusercontent.com/o/r/b/p` and `github.com/o/r/raw/b/p` are the same file.
fn same_url(a: &str, b: &str) -> bool {
    let norm = |u: &str| {
        let u = u.trim().trim_end_matches('/').to_lowercase();
        if let Some(rest) = u.strip_prefix("https://raw.githubusercontent.com/") {
            let parts: Vec<&str> = rest.splitn(4, '/').collect();
            if parts.len() == 4 {
                return format!("{}/{}/{}/{}", parts[0], parts[1], parts[2], parts[3]);
            }
        }
        if let Some(rest) = u.strip_prefix("https://github.com/") {
            let parts: Vec<&str> = rest.splitn(5, '/').collect();
            if parts.len() == 5 && parts[2] == "raw" {
                return format!("{}/{}/{}/{}", parts[0], parts[1], parts[3], parts[4]);
            }
        }
        u
    };
    norm(a) == norm(b)
}

/// Extension repositories from `EXTENSION_STORES` / `EXTENSION_REPOS` (a JSON array).
fn extension_urls(env: &Env) -> Vec<String> {
    let mut v = Vec::new();
    for k in ["EXTENSION_STORES", "EXTENSION_REPOS"] {
        if let Some(raw) = env.get(k) {
            v.extend(list_items(raw));
        }
    }
    v
}

/// Writes the carried-over settings into `server.conf` text. Only the values of the
/// changed keys change; everything else stays byte-identical, and applying the same
/// settings again changes nothing. Returns the new text and the keys written.
pub fn apply(text: &str, env: &Env) -> (String, Vec<String>) {
    let mut out = text.to_string();
    let mut written = Vec::new();
    for (var, key, kind) in SETTINGS {
        let Some(v) = env.get(*var) else { continue };
        let value = match kind {
            Kind::Quoted => serde_json::to_string(v).expect("string"),
            Kind::Raw => v.trim().to_string(),
        };
        if value.is_empty() {
            continue;
        }
        if set_value(&mut out, key, &value) {
            written.push((*key).to_string());
        }
    }
    // Extension repositories: merged with what the reader already has. v2.4.25xx reads
    // stores (`index.pb`) where older servers read repos (`index.min.json`, now a stub
    // that only says "Outdated App" for keiyoushi).
    let urls = extension_urls(env);
    if !urls.is_empty() {
        let stores =
            out.contains("server.extensionStores =") || !out.contains("server.extensionRepos =");
        let key = if stores {
            "extensionStores"
        } else {
            "extensionRepos"
        };
        let existing = find_value(&out, key)
            .map(|s| list_items(&out[value_range(&out, s)]))
            .unwrap_or_default();
        let mut merged = existing.clone();
        for u in urls {
            let u = if stores {
                u.strip_suffix("index.min.json")
                    .map(|b| format!("{b}index.pb"))
                    .unwrap_or(u)
            } else {
                u
            };
            if !merged.iter().any(|m| same_url(m, &u)) {
                merged.push(u);
            }
        }
        if merged != existing {
            let value = format!(
                "[{}]",
                merged
                    .iter()
                    .map(|u| serde_json::to_string(u).expect("string"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            set_value(&mut out, key, &value);
            written.push(key.to_string());
        }
    }
    (out, written)
}

/// Reads, updates and writes `<library>/server.conf` (created when missing).
pub fn apply_to_file(library: &Path, env: &Env) -> std::io::Result<Vec<String>> {
    let path = library.join("server.conf");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let (new, written) = apply(&text, env);
    if new != text {
        crate::fsutil::atomic_write(&path, new.as_bytes())?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of the server.conf v2.4.2512 wrote on this PC (2026-12-14).
    const CONF: &str = "# Network\n\
server.ip = \"0.0.0.0\" # default: \"0.0.0.0\" #\n\
server.socksProxyHost = \"\" # default: \"\" #\n\
server.webUIFlavor = WebUI # default: WEBUI ; options: WEBUI, VUI, CUSTOM\n\
server.downloadConversions = {}\n\
# server.downloadConversions.\"image/webp\" = {\n\
\n\
# Extension/Source\n\
server.extensionStores = [] # default: [] ; List of extension store index URLs\n\
server.globalUpdateInterval = 12 # default: 12.0 ; range: [6.0, +\u{221e}] ; 0.0 == disabled ; Time in hours\n\
server.authMode = NONE # default: NONE ; options: NONE, BASIC_AUTH, SIMPLE_LOGIN, UI_LOGIN\n\
server.maxLogFileSize = \"10mb\" # default: \"10mb\" #\n\
server.flareSolverrEnabled = true # default: false\n\
server.flareSolverrUrl = \"http://flaresolverr:8191\" #\n\
server.kcefEnabled = true # default: true\n";

    /// The old setup on this PC (C:\Users\you\Desktop\biboo-translator, list form).
    const OLD_COMPOSE: &str = "services:\n    suwayomi:\n        environment:\n            - EXTENSION_REPOS=[\"https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json\"]\n            - FLARESOLVERR_ENABLED=true\n            - FLARESOLVERR_URL=http://flaresolverr:8191\n            - TZ=America/New_York\n        hostname: suwayomi\n        image: ghcr.io/suwayomi/suwayomi-server:preview\n    flaresolverr:\n        environment:\n            TZ: America/New_York\n        image: ghcr.io/flaresolverr/flaresolverr:latest\n";

    #[test]
    fn env_from_compose_list_form() {
        let env = compose_service_env(OLD_COMPOSE, &Env::new()).unwrap();
        assert_eq!(
            env["EXTENSION_REPOS"],
            "[\"https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.min.json\"]"
        );
        assert_eq!(env["TZ"], "America/New_York");
        assert_eq!(env.len(), 4);
    }

    #[test]
    fn env_from_compose_map_form_with_dotenv() {
        let text = "name: x\nservices:\n  reader:\n    image: \"ghcr.io/suwayomi/suwayomi-server:stable\"\n    environment:\n      TZ: \"${MY_TZ:-Etc/UTC}\"\n      MAX_SOURCES_IN_PARALLEL: 3\n      SOCKS_PROXY_HOST: '$PROXY'\n    ports:\n      - 4567:4567\n  other:\n    image: nginx\n    environment:\n      TZ: Asia/Tokyo\n";
        let dotenv = parse_dotenv("# comment\nMY_TZ=Europe/Berlin\nPROXY=\"10.0.0.2\"\n");
        let env = compose_service_env(text, &dotenv).unwrap();
        assert_eq!(env["TZ"], "Europe/Berlin");
        assert_eq!(env["MAX_SOURCES_IN_PARALLEL"], "3");
        assert_eq!(env["SOCKS_PROXY_HOST"], "10.0.0.2");
        let env = compose_service_env(text, &Env::new()).unwrap();
        assert_eq!(env["TZ"], "Etc/UTC", "default when the variable is unset");
        assert!(
            compose_service_env("services:\n  web:\n    image: nginx\n", &Env::new()).is_none()
        );
    }

    #[test]
    fn env_from_inspect_list() {
        let env = env_from_list(&[
            "PATH=/usr/bin",
            "EXTENSION_REPOS=[\"https://x/index.min.json\"]",
            "TZ=America/New_York",
        ]);
        assert_eq!(env["TZ"], "America/New_York");
        assert_eq!(env["EXTENSION_REPOS"], "[\"https://x/index.min.json\"]");
    }

    #[test]
    fn writes_only_the_carried_values_and_is_idempotent() {
        let mut env = compose_service_env(OLD_COMPOSE, &Env::new()).unwrap();
        env.insert("MAX_LOG_FILE_SIZE".into(), "20mb".into());
        env.insert("AUTH_MODE".into(), "basic_auth".into());
        env.insert("DATABASE_TYPE".into(), "POSTGRESQL".into());
        let (out, written) = apply(CONF, &env);
        assert_eq!(written, ["maxLogFileSize", "extensionStores"]);
        let changed: Vec<(&str, &str)> = CONF
            .lines()
            .zip(out.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(
            changed,
            [
                (
                    "server.extensionStores = [] # default: [] ; List of extension store index URLs",
                    "server.extensionStores = [\"https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.pb\"] # default: [] ; List of extension store index URLs"
                ),
                (
                    "server.maxLogFileSize = \"10mb\" # default: \"10mb\" #",
                    "server.maxLogFileSize = \"20mb\" # default: \"10mb\" #"
                ),
            ]
        );
        assert_eq!(CONF.lines().count(), out.lines().count());
        assert!(
            out.contains("server.authMode = NONE"),
            "authentication is never carried"
        );
        assert!(out.contains("server.flareSolverrUrl = \"http://flaresolverr:8191\""));
        // Again: nothing changes.
        let (again, written) = apply(&out, &env);
        assert_eq!(again, out);
        assert!(written.is_empty());
    }

    #[test]
    fn extension_stores_merge_with_what_the_user_added() {
        // The user already added the store by hand (github.com form of the same file).
        let conf = "server.extensionStores = [\n    \"https://github.com/keiyoushi/extensions/raw/repo/index.pb\"\n] # default: []\nserver.kcefEnabled = true\n";
        let env = compose_service_env(OLD_COMPOSE, &Env::new()).unwrap();
        let (out, written) = apply(conf, &env);
        assert_eq!(out, conf, "same store, nothing to add");
        assert!(written.is_empty());
        let env = env_from_list(&["EXTENSION_STORES=[\"https://example.org/index.pb\"]"]);
        let (out, _) = apply(conf, &env);
        assert!(out.starts_with(
            "server.extensionStores = [\"https://github.com/keiyoushi/extensions/raw/repo/index.pb\", \"https://example.org/index.pb\"] # default: []\n"
        ));
        assert!(out.ends_with("server.kcefEnabled = true\n"));
    }
}

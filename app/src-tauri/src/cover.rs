//! `biboo-cover://<seriesId>` (served on Windows as `http://biboo-cover.localhost/<id>`).
//! Covers come from Suwayomi's thumbnail endpoint, or the translated series' `cover.jpg`,
//! and are cached on disk for a week.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use tauri::http::{Response, StatusCode};
use tauri::{Manager, UriSchemeResponder};

use crate::core::CoreRef;

pub const SCHEME: &str = "biboo-cover";
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

pub fn parse_id(path: &str) -> Option<i64> {
    path.trim_matches('/')
        .split(['/', '?'])
        .next()?
        .parse()
        .ok()
}

fn sniff(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else {
        "image/jpeg"
    }
}

fn reply(responder: UriSchemeResponder, status: StatusCode, body: Vec<u8>, ct: &str) {
    let resp = Response::builder()
        .status(status)
        .header("Content-Type", ct)
        .header("Cache-Control", "max-age=86400")
        .header("Access-Control-Allow-Origin", "*")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()));
    responder.respond(resp);
}

fn cache_path(core: &CoreRef, id: i64) -> PathBuf {
    core.paths.cover_cache().join(format!("{id}.img"))
}

async fn load(core: &CoreRef, id: i64) -> Option<Vec<u8>> {
    let cached = cache_path(core, id);
    if let Ok(meta) = std::fs::metadata(&cached) {
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .is_some_and(|age| age < MAX_AGE);
        if fresh {
            if let Ok(b) = std::fs::read(&cached) {
                return Some(b);
            }
        }
    }
    let manga = core
        .library
        .read()
        .await
        .iter()
        .find(|m| m.id == id)
        .cloned();
    let mut bytes = None;
    if let Some(m) = &manga {
        let thumb = m
            .thumbnail_url
            .clone()
            .unwrap_or_else(|| format!("/api/v1/manga/{id}/thumbnail"));
        if let Ok((b, _)) = core.suwayomi().await.thumbnail(&thumb).await {
            if crate::pages::dimensions_of(&b).is_some() {
                bytes = Some(b);
            }
        }
        if bytes.is_none() && crate::ops::safe_component(&m.title) {
            let local = core
                .library_dir()
                .await
                .join("local")
                .join(&m.title)
                .join("cover.jpg");
            bytes = std::fs::read(local).ok();
        }
    }
    match bytes {
        Some(b) => {
            let _ = crate::fsutil::atomic_write(&cached, &b);
            Some(b)
        }
        // A stale cached copy is better than nothing when the reader is down.
        None => std::fs::read(&cached).ok(),
    }
}

pub fn handle<R: tauri::Runtime>(
    ctx: tauri::UriSchemeContext<'_, R>,
    request: tauri::http::Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let Some(core) = ctx
        .app_handle()
        .try_state::<CoreRef>()
        .map(|s| s.inner().clone())
    else {
        return reply(
            responder,
            StatusCode::SERVICE_UNAVAILABLE,
            Vec::new(),
            "text/plain",
        );
    };
    let Some(id) = parse_id(request.uri().path()) else {
        return reply(responder, StatusCode::BAD_REQUEST, Vec::new(), "text/plain");
    };
    tauri::async_runtime::spawn(async move {
        match load(&core, id).await {
            Some(b) => {
                let ct = sniff(&b);
                reply(responder, StatusCode::OK, b, ct)
            }
            None => reply(responder, StatusCode::NOT_FOUND, Vec::new(), "text/plain"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_from_paths() {
        assert_eq!(parse_id("/42"), Some(42));
        assert_eq!(parse_id("42/"), Some(42));
        assert_eq!(parse_id("/42?v=1"), Some(42));
        assert_eq!(parse_id("/../etc"), None);
        assert_eq!(parse_id(""), None);
    }

    #[test]
    fn content_types() {
        assert_eq!(sniff(&crate::pages::test_png::png(1, 1)), "image/png");
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF]), "image/jpeg");
    }
}

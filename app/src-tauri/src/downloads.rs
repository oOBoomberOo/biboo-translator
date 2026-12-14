//! Start translating as soon as Suwayomi finishes downloading a chapter: watch its download
//! queue and ask the watcher for a scan (`POST /scan`) instead of waiting for its 60 s tick.
//! The tick stays as the fallback.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::core::Core;
use crate::types::SetupPhase;

/// Poll while something is downloading, and when idle.
pub const ACTIVE_POLL: Duration = Duration::from_secs(3);
pub const IDLE_POLL: Duration = Duration::from_secs(15);
/// At most one scan per this interval; finishes in between are covered by one scan.
pub const DEBOUNCE: Duration = Duration::from_secs(2);
const READER_DOWN_POLL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlState {
    Queued,
    Downloading,
    Finished,
    Error,
}

/// `downloadStatus { queue { state chapter { id } } }` -> (chapter id, state).
pub fn parse_queue(data: &Value) -> Option<Vec<(i64, DlState)>> {
    let queue = data["downloadStatus"]["queue"].as_array()?;
    Some(
        queue
            .iter()
            .filter_map(|q| {
                let state = match q["state"].as_str()? {
                    "QUEUED" => DlState::Queued,
                    "DOWNLOADING" => DlState::Downloading,
                    "FINISHED" => DlState::Finished,
                    "ERROR" => DlState::Error,
                    _ => return None,
                };
                Some((q["chapter"]["id"].as_i64()?, state))
            })
            .collect(),
    )
}

/// Remembers the queue between polls and decides when to scan.
#[derive(Debug, Default)]
pub struct DownloadWatch {
    seen: HashMap<i64, DlState>,
    last_scan: Option<Instant>,
    pending: bool,
}

impl DownloadWatch {
    /// Feeds one poll; true when a scan should be requested now. A chapter finished when
    /// it shows FINISHED or left the queue without an error.
    pub fn observe(&mut self, queue: &[(i64, DlState)], now: Instant) -> bool {
        let finished_now = queue.iter().any(|(id, s)| {
            *s == DlState::Finished && self.seen.get(id) != Some(&DlState::Finished)
        });
        let left = self.seen.iter().any(|(id, s)| {
            *s != DlState::Error && *s != DlState::Finished && !queue.iter().any(|(q, _)| q == id)
        });
        self.seen = queue.iter().copied().collect();
        if finished_now || left {
            self.pending = true;
        }
        if self.pending
            && self
                .last_scan
                .is_none_or(|t| now.duration_since(t) >= DEBOUNCE)
        {
            self.pending = false;
            self.last_scan = Some(now);
            return true;
        }
        false
    }

    /// How long to wait before the next poll.
    pub fn next_poll(&self) -> Duration {
        let active = self.pending
            || self
                .seen
                .values()
                .any(|s| matches!(s, DlState::Queued | DlState::Downloading));
        if active {
            ACTIVE_POLL
        } else {
            IDLE_POLL
        }
    }
}

const QUERY: &str = "{ downloadStatus { queue { state chapter { id } } } }";

impl Core {
    /// Polls the reader's download queue and asks the watcher to scan when a chapter
    /// finished. Never fails: errors are logged and the loop backs off.
    pub fn spawn_download_watcher(self: &Arc<Self>) {
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut watch = DownloadWatch::default();
            loop {
                let ready = core.started.load(std::sync::atomic::Ordering::Relaxed)
                    && core.setup.read().await.phase == SetupPhase::Ready;
                if !ready {
                    tokio::time::sleep(READER_DOWN_POLL).await;
                    continue;
                }
                let queue = match core.suwayomi().await.graphql(QUERY, json!({})).await {
                    Ok(d) => parse_queue(&d),
                    Err(e) => {
                        tracing::debug!(error = ?e, "download queue unavailable");
                        None
                    }
                };
                let Some(queue) = queue else {
                    tokio::time::sleep(READER_DOWN_POLL).await;
                    continue;
                };
                if watch.observe(&queue, Instant::now()) {
                    match core.watcher().await.scan().await {
                        Ok(()) => tracing::info!("download finished; asked the watcher to scan"),
                        Err(e) => tracing::debug!(error = ?e, "watcher scan request failed"),
                    }
                }
                tokio::time::sleep(watch.next_poll()).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_v2_4_2512_queue() {
        // Seen on this PC, 2026-12-14.
        let d = json!({"downloadStatus":{"state":"STARTED","queue":[
            {"state":"DOWNLOADING","progress":0.91,"tries":0,"chapter":{"id":1156,"name":"Chapter","mangaId":1371}},
            {"state":"QUEUED","progress":0.0,"tries":0,"chapter":{"id":1157}}]}});
        assert_eq!(
            parse_queue(&d),
            Some(vec![(1156, DlState::Downloading), (1157, DlState::Queued)])
        );
        assert_eq!(parse_queue(&json!({})), None);
    }

    #[test]
    fn a_chapter_leaving_the_queue_triggers_one_scan() {
        let t0 = Instant::now();
        let mut w = DownloadWatch::default();
        assert!(!w.observe(&[(1, DlState::Downloading), (2, DlState::Queued)], t0));
        assert_eq!(w.next_poll(), ACTIVE_POLL);
        // Chapter 1 done and gone.
        assert!(w.observe(&[(2, DlState::Downloading)], t0 + Duration::from_secs(3)));
        // Nothing new: no scan.
        assert!(!w.observe(&[(2, DlState::Downloading)], t0 + Duration::from_secs(6)));
        // FINISHED shown before it leaves counts once.
        assert!(w.observe(&[(2, DlState::Finished)], t0 + Duration::from_secs(9)));
        assert!(!w.observe(&[], t0 + Duration::from_secs(12)));
        assert_eq!(w.next_poll(), IDLE_POLL);
    }

    #[test]
    fn errors_do_not_scan() {
        let t0 = Instant::now();
        let mut w = DownloadWatch::default();
        w.observe(&[(1, DlState::Downloading)], t0);
        assert!(!w.observe(&[(1, DlState::Error)], t0 + Duration::from_secs(3)));
        // The user clears the failed download.
        assert!(!w.observe(&[], t0 + Duration::from_secs(6)));
    }

    #[test]
    fn finishes_close_together_share_one_scan() {
        let t0 = Instant::now();
        let mut w = DownloadWatch::default();
        w.observe(
            &[
                (1, DlState::Downloading),
                (2, DlState::Queued),
                (3, DlState::Queued),
            ],
            t0,
        );
        assert!(w.observe(
            &[(2, DlState::Downloading), (3, DlState::Queued)],
            t0 + Duration::from_millis(500)
        ));
        // 2 finishes 1 s after the scan: held back...
        assert!(!w.observe(
            &[(3, DlState::Downloading)],
            t0 + Duration::from_millis(1500)
        ));
        assert_eq!(w.next_poll(), ACTIVE_POLL);
        // ...and covered by one scan once 2 s have passed, together with 3.
        assert!(w.observe(&[], t0 + Duration::from_millis(2600)));
        assert!(!w.observe(&[], t0 + Duration::from_millis(5000)));
    }
}

//! Self-repair: every 3 minutes and on demand.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::compose;
use crate::core::{Core, CoreRef};
use crate::engine::Engine;
use crate::error::AppResult;
use crate::fsutil;
use crate::gpu;
use crate::notify;
use crate::pages;
use crate::ports;
use crate::settings;
use crate::types::*;

const INTERVAL: Duration = Duration::from_secs(180);
const LOW_DISK: u64 = 2 * 1024 * 1024 * 1024;
const DISK_OK_AGAIN: u64 = 4 * 1024 * 1024 * 1024;
const MAX_RESTARTS: u32 = 3;

pub fn spawn(core: &CoreRef) {
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = core.watchdog_kick.notified() => {}
            }
            core.watchdog_pass().await;
        }
    });
}

/// Which service owns which host port.
/// The user's own Suwayomi is not Biboo's: its port is never moved.
async fn published(engine: &Engine) -> Vec<(&'static str, u16)> {
    let s = engine.settings.read().await;
    let mut v = vec![
        ("translator", s.advanced.translator_port),
        ("biboo", engine.persisted.lock().await.watcher_port),
    ];
    if !s.uses_external_reader() {
        v.insert(0, ("suwayomi", s.advanced.reader_port));
    }
    v
}

impl Engine {
    pub async fn published_port(&self, svc: &str) -> Option<u16> {
        published(self)
            .await
            .into_iter()
            .find(|(s, _)| *s == svc)
            .map(|(_, p)| p)
    }

    /// Moves a service to the next free port, regenerates the stack file and recreates
    /// only that service.
    pub async fn move_port(&self, svc: &str, old: u16) -> AppResult<()> {
        let taken: HashSet<u16> = published(self).await.into_iter().map(|(_, p)| p).collect();
        let Some(new) = ports::pick_free_port(old.saturating_add(1), &taken, &ports::is_port_free)
        else {
            return Ok(());
        };
        tracing::warn!(
            service = svc,
            old,
            new,
            "port taken by another program; moving"
        );
        match svc {
            "suwayomi" | "translator" => {
                let mut s = self.settings.write().await;
                if svc == "suwayomi" {
                    s.advanced.reader_port = new;
                } else {
                    s.advanced.translator_port = new;
                }
                settings::save(&self.paths.settings_file(), &s)?;
            }
            _ => self.update_persisted(|p| p.watcher_port = new).await,
        }
        let images = self.active_images().await;
        self.write_stack_files(&images).await?;
        self.stack().await?.up(&[svc], false).await?;
        self.mark_dirty();
        Ok(())
    }
}

impl Core {
    pub async fn watchdog_pass(self: &Arc<Self>) {
        // 1. Runtime.
        let runtime_ok = self.ensure_runtime(true).await.is_ok();
        if !runtime_ok {
            let ready = self.setup.read().await.phase == SetupPhase::Ready;
            if ready {
                self.notify_once(
                    "runtime",
                    "Docker isn't running, so translation is paused",
                    "Open Biboo and click Start Docker.",
                    notify::home(),
                )
                .await;
            }
            self.mark_dirty();
            return;
        }
        // Not set up, or a Repair that failed: shown to the user, never retried here.
        if self.setup.read().await.phase != SetupPhase::Ready {
            return;
        }
        let Ok(_guard) = self.long_op.try_lock() else {
            return;
        };
        if let Err(e) = self.repair_services().await {
            tracing::warn!(error = ?e, "service repair failed");
        }
        self.repair_gpu().await;
        self.check_external_reader().await;
        self.repair_blank_pages().await;
        self.check_disk().await;
        self.mark_dirty();
        self.refresh_kick.notify_one();
    }

    async fn repair_services(self: &Arc<Self>) -> AppResult<()> {
        let stack = self.stack().await?;
        let ps = stack.ps().await?;
        let mut problems = Vec::new();
        let services = compose::services(self.external_reader().await);
        for &svc in services {
            let state = ps.iter().find(|s| s.service == svc);
            let healthy = state.is_some_and(|s| s.healthy());
            if healthy {
                self.service_failures.lock().await.remove(svc);
                continue;
            }
            let failures = {
                let mut f = self.service_failures.lock().await;
                let n = f.entry(svc.to_string()).or_insert(0);
                *n += 1;
                *n
            };
            tracing::warn!(
                service = svc,
                ?state,
                failures,
                "service not healthy; repairing"
            );
            // Port taken by another program while our container is down: move it.
            if !state.is_some_and(|s| s.running()) {
                if let Some((_, port)) = published(self).await.into_iter().find(|(s, _)| *s == svc)
                {
                    if !ports::is_port_free(port) {
                        self.move_port(svc, port).await?;
                    }
                }
            }
            let result = if state.is_some_and(|s| s.running()) {
                // Running but unhealthy: restart; from the second time, recreate from the
                // image (restores damaged model files baked into it).
                if failures >= 2 {
                    stack.up(&[svc], true).await
                } else {
                    stack.restart(svc).await
                }
            } else {
                stack.up(&[svc], false).await
            };
            if let Err(e) = result {
                tracing::warn!(service = svc, error = ?e, "repair attempt failed");
            }
            if failures >= MAX_RESTARTS {
                problems.push(Problem {
                    id: format!("service:{svc}"),
                    series_id: 0,
                    series: String::new(),
                    chapter: String::new(),
                    message: "Part of Biboo keeps stopping".into(),
                    detail: format!("Biboo restarted it {failures} times. Click Repair setup, or restart the PC."),
                    attempts: failures,
                    last_attempt_at: fsutil::now_iso(),
                    cover_url: None,
                    fix_in_settings: false,
                });
                self.notify_once(
                    &format!("service:{svc}"),
                    "Translation keeps stopping",
                    "Open Biboo and click Repair setup.",
                    notify::home(),
                )
                .await;
            }
        }
        if problems.is_empty() {
            for svc in compose::SERVICES {
                self.clear_notified(&format!("service:{svc}")).await;
            }
        }
        *self.service_problems.write().await = problems;
        Ok(())
    }

    async fn repair_gpu(self: &Arc<Self>) {
        if self.gpu.read().await.mode != GpuMode::Gpu {
            return;
        }
        if let gpu::SmiResult::NoNvidia(reason) = gpu::query_smi().await {
            tracing::warn!(%reason, "GPU no longer visible; switching to CPU");
            {
                let mut g = self.gpu.write().await;
                g.mode = GpuMode::Cpu;
                g.reason_cpu = Some(gpu::REASON_NOT_VISIBLE.into());
            }
            let images = self.active_images().await;
            if self.write_stack_files(&images).await.is_ok() {
                if let Ok(stack) = self.stack().await {
                    let _ = stack.up(&["translator"], false).await;
                }
            }
            if !self.persisted.lock().await.gpu_fallback_notified {
                self.update_persisted(|p| p.gpu_fallback_notified = true)
                    .await;
                notify::show(
                    &self.app,
                    "Translation is slower for now",
                    "Your graphics card isn't available, so Biboo switched to the processor.",
                    notify::home(),
                );
            }
        }
    }

    /// Translated chapters with 1x1 / tiny pages: delete the output so the watcher
    /// translates them again.
    pub async fn repair_blank_pages(&self) -> Vec<BlankChapter> {
        // A local source in a Docker volume can't be checked from here.
        let (Some(local), Some(downloads)) =
            (self.local_folder().await, self.downloads_mangas().await)
        else {
            return Vec::new();
        };
        let checked = self.checked_chapters.lock().await.clone();
        let (found, seen) = tokio::task::spawn_blocking(move || {
            let mtime = |p: &std::path::Path| {
                std::fs::metadata(p.join("completed"))
                    .and_then(|m| m.modified())
                    .ok()
            };
            let skip = |p: &std::path::Path| checked.get(p).is_some_and(|t| Some(*t) == mtime(p));
            let found = pages::repair_blank_chapters(&local, &downloads, &skip);
            let mut seen = Vec::new();
            for series in fsutil::subdirs(&local) {
                for chapter in fsutil::subdirs(&local.join(&series)) {
                    let p = local.join(&series).join(&chapter);
                    if let Some(t) = mtime(&p) {
                        seen.push((p, t));
                    }
                }
            }
            (found, seen)
        })
        .await
        .unwrap_or_default();
        {
            let mut c = self.checked_chapters.lock().await;
            for (p, t) in seen {
                c.insert(p, t);
            }
        }
        let mut out = Vec::new();
        for b in found {
            // Already deleted by repair_blank_chapters (only when the original exists).
            self.checked_chapters.lock().await.remove(&b.path);
            out.push(BlankChapter {
                series: b.series,
                chapter: b.chapter,
            });
        }
        out
    }

    async fn check_disk(&self) {
        // Translations go to the local source; Biboo's own library otherwise.
        let target = match self.local_folder().await {
            Some(l) => l,
            None => self.library_dir().await,
        };
        let free = fsutil::free_space(&target).unwrap_or(u64::MAX);
        let paused = self.persisted.lock().await.paused_for_disk;
        let client = self.watcher().await;
        if free < LOW_DISK && !paused {
            tracing::warn!(free, "disk nearly full; pausing translation");
            let _ = client.pause().await;
            self.update_persisted(|p| p.paused_for_disk = true).await;
            self.notify_once(
                "disk",
                "Your disk is almost full",
                "Translation is paused. Free up some space and it continues by itself.",
                notify::home(),
            )
            .await;
        } else if free > DISK_OK_AGAIN && paused {
            self.update_persisted(|p| p.paused_for_disk = false).await;
            self.clear_notified("disk").await;
            if !self.persisted.lock().await.user_paused {
                let _ = client.resume().await;
            }
        }
    }
}

//! The installer's own progress bar and status text, driven by the provisioning process.
//!
//! The installer passes the window handles of its install page's controls
//! (`--ui-progress`, `--ui-status`, `--ui-cancel`; ids 1004, 1006 and the main window's
//! Cancel, see installer.nsi). Standard controls take `PBM_*`, `WM_SETTEXT` and
//! `EnableWindow` from another process; every call checks the handle and uses a short
//! timeout, so a closed or hung installer never blocks or fails provisioning.
//!
//! The bar: NSIS keeps its own position (0..30000 by instructions run, `exec.c`) and sets
//! it again after the next instruction. Provisioning takes the bar from where it is to
//! `END_SHARE` of the range, and when it succeeds it moves the range's low end so that
//! NSIS's next positions continue from there to the end instead of jumping back.

use std::time::{Duration, Instant};

/// Share of the bar provisioning ends at; the rest is the installer copying its files.
pub const END_SHARE: f64 = 0.95;
const PACE: Duration = Duration::from_millis(250);

/// Where provisioning puts the bar, in the control's units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarMap {
    pub low: i32,
    pub high: i32,
    /// The position when provisioning started.
    pub start: i32,
}

impl BarMap {
    /// Position for provisioning's own progress `f` (0..=1).
    pub fn position(&self, f: f64) -> i32 {
        let end = self.low as f64 + END_SHARE * (self.high - self.low) as f64;
        let start = self.start as f64;
        let end = end.max(start);
        (start + f.clamp(0.0, 1.0) * (end - start)).round() as i32
    }

    /// The range's new low end after provisioning ended at `pos`: NSIS's next position
    /// (`nsis_next`, at least where it was when provisioning started) shows at the same
    /// place on the bar, and its later positions carry on towards the end.
    pub fn hand_back(&self, pos: i32, nsis_next: i32) -> i32 {
        let span = (self.high - self.low) as f64;
        let shown = (pos - self.low) as f64 / span;
        if shown >= 1.0 {
            return self.low;
        }
        // (nsis_next - low') / (high - low') = shown
        ((nsis_next as f64 - shown * self.high as f64) / (1.0 - shown)).floor() as i32
    }
}

/// Handles from the command line; any of them may be missing or no longer valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Handles {
    pub progress: Option<i64>,
    pub status: Option<i64>,
    pub cancel: Option<i64>,
}

pub struct InstallerUi {
    handles: Handles,
    map: Option<BarMap>,
    shown: i32,
    last_at: Option<Instant>,
    pending: Option<(String, f64)>,
    last_text: String,
}

impl InstallerUi {
    pub fn new(handles: Handles) -> Option<InstallerUi> {
        let live = |h: Option<i64>| h.filter(|h| win::is_window(*h));
        let handles = Handles {
            progress: live(handles.progress),
            status: live(handles.status),
            cancel: live(handles.cancel),
        };
        if handles == Handles::default() {
            return None;
        }
        let map = handles.progress.and_then(|p| {
            let (low, high) = win::range(p)?;
            (high > low).then(|| BarMap {
                low,
                high,
                start: win::position(p).unwrap_or(low).clamp(low, high),
            })
        });
        Some(InstallerUi {
            handles,
            shown: map.map(|m| m.start).unwrap_or(0),
            map,
            last_at: None,
            pending: None,
            last_text: String::new(),
        })
    }

    /// Status text and provisioning's progress `f`; written at most four times a second
    /// (the newest is kept for `tick`).
    pub fn update(&mut self, text: &str, f: f64, now: Instant) {
        if self.last_at.is_some_and(|t| now.duration_since(t) < PACE) {
            self.pending = Some((text.to_string(), f));
            return;
        }
        self.write(text, f, now);
    }

    pub fn tick(&mut self, now: Instant) {
        if self.last_at.is_some_and(|t| now.duration_since(t) < PACE) {
            return;
        }
        if let Some((t, f)) = self.pending.take() {
            self.write(&t, f, now);
        }
    }

    fn write(&mut self, text: &str, f: f64, now: Instant) {
        self.pending = None;
        self.last_at = Some(now);
        if let (Some(h), Some(m)) = (self.handles.progress, self.map) {
            let pos = m.position(f).max(self.shown);
            if pos != self.shown {
                self.shown = pos;
                win::set_position(h, pos);
            }
        }
        if let Some(h) = self.handles.status {
            if text != self.last_text {
                self.last_text = text.to_string();
                win::set_text(h, text);
            }
        }
    }

    /// Writes a status text at once (e.g. "Stopping…").
    pub fn say_now(&mut self, text: &str) {
        self.pending = None;
        self.last_at = Some(Instant::now());
        if let Some(h) = self.handles.status {
            self.last_text = text.to_string();
            win::set_text(h, text);
        }
    }

    pub fn allow_cancel(&self, allowed: bool) {
        if let Some(h) = self.handles.cancel {
            win::enable(h, allowed);
        }
    }

    /// Provisioning succeeded: the installer's own positions carry on from here.
    pub fn hand_back(&self) {
        if let (Some(h), Some(m)) = (self.handles.progress, self.map) {
            let low = m.hand_back(self.shown, m.start);
            win::set_range(h, low, m.high);
            win::set_position(h, self.shown.max(m.start));
        }
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsWindow, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_SETTEXT,
    };

    const PBM_SETPOS: u32 = 0x0400 + 2;
    const PBM_SETRANGE32: u32 = 0x0400 + 6;
    const PBM_GETRANGE: u32 = 0x0400 + 7;
    const PBM_GETPOS: u32 = 0x0400 + 8;
    const TIMEOUT_MS: u32 = 200;

    fn hwnd(h: i64) -> HWND {
        h as isize as HWND
    }

    pub fn is_window(h: i64) -> bool {
        // SAFETY: IsWindow accepts any value.
        h != 0 && unsafe { IsWindow(hwnd(h)) } != 0
    }

    fn send(h: i64, msg: u32, w: WPARAM, l: LPARAM) -> Option<usize> {
        if !is_window(h) {
            return None;
        }
        let mut result: usize = 0;
        // SAFETY: a live window, a message the control handles, a bounded wait.
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd(h),
                msg,
                w,
                l,
                SMTO_ABORTIFHUNG,
                TIMEOUT_MS,
                &mut result,
            )
        };
        (ok != 0).then_some(result)
    }

    pub fn range(h: i64) -> Option<(i32, i32)> {
        let low = send(h, PBM_GETRANGE, 1, 0)? as i32;
        let high = send(h, PBM_GETRANGE, 0, 0)? as i32;
        Some((low, high))
    }

    pub fn position(h: i64) -> Option<i32> {
        send(h, PBM_GETPOS, 0, 0).map(|p| p as i32)
    }

    pub fn set_position(h: i64, pos: i32) {
        let _ = send(h, PBM_SETPOS, pos as usize, 0);
    }

    pub fn set_range(h: i64, low: i32, high: i32) {
        let _ = send(h, PBM_SETRANGE32, low as isize as usize, high as isize);
    }

    pub fn set_text(h: i64, text: &str) {
        // WM_SETTEXT's string is copied into the other process by Windows.
        let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = send(h, WM_SETTEXT, 0, w.as_ptr() as LPARAM);
    }

    pub fn enable(h: i64, on: bool) {
        if is_window(h) {
            // SAFETY: a live window; EnableWindow only posts WM_ENABLE to it.
            unsafe {
                EnableWindow(hwnd(h), on as i32);
            }
        }
    }
}

#[cfg(not(windows))]
mod win {
    pub fn is_window(_h: i64) -> bool {
        false
    }
    pub fn range(_h: i64) -> Option<(i32, i32)> {
        None
    }
    pub fn position(_h: i64) -> Option<i32> {
        None
    }
    pub fn set_position(_h: i64, _pos: i32) {}
    pub fn set_range(_h: i64, _low: i32, _high: i32) {}
    pub fn set_text(_h: i64, _text: &str) {}
    pub fn enable(_h: i64, _on: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NSIS's range (`Ui.c`: PBM_SETRANGE 0..30000) with provisioning starting at 2%.
    const MAP: BarMap = BarMap {
        low: 0,
        high: 30_000,
        start: 600,
    };

    #[test]
    fn provisioning_fills_the_bar_up_to_its_share() {
        assert_eq!(MAP.position(0.0), 600);
        assert_eq!(MAP.position(1.0), 28_500);
        assert_eq!(MAP.position(2.0), 28_500, "never past its share");
        let mut last = 0;
        for i in 0..=100 {
            let p = MAP.position(i as f64 / 100.0);
            assert!(p >= last);
            last = p;
        }
    }

    #[test]
    fn the_installer_continues_from_there_without_jumping_back() {
        let end = MAP.position(1.0);
        let low = MAP.hand_back(end, MAP.start);
        let shown = |v: i32| (v - low) as f64 / (MAP.high - low) as f64;
        let at_end = (end - MAP.low) as f64 / (MAP.high - MAP.low) as f64;
        // NSIS's next position (just after where it was) shows where provisioning ended,
        // and its later ones move on to the end.
        assert!(
            shown(MAP.start) >= at_end - 1e-4,
            "{} < {at_end}",
            shown(MAP.start)
        );
        assert!(shown(MAP.start + 1) >= shown(MAP.start));
        assert!((shown(MAP.high) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn missing_or_invalid_handles_are_ignored() {
        assert!(InstallerUi::new(Handles::default()).is_none());
        let none = Handles {
            progress: Some(0),
            status: Some(-1),
            cancel: Some(123_456_789),
        };
        assert!(
            InstallerUi::new(none).is_none(),
            "no live window: no UI, no error"
        );
    }
}

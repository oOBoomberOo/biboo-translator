//! Errors of the window (uncaught exceptions, rejected promises, render errors), written
//! to the app log at error level with target `window`. Long fields are cut, and an
//! identical error is written at most once a minute, so a render loop can't flood the log;
//! how many were left out is written with the next one.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const MAX_MESSAGE: usize = 2_000;
pub const MAX_STACK: usize = 16_000;
pub const MAX_SOURCE: usize = 500;
/// An identical error (same message and source) is written once per this period.
pub const REPEAT_WINDOW: Duration = Duration::from_secs(60);
/// Distinct errors remembered for the rate limit; the oldest are forgotten first.
const MAX_REMEMBERED: usize = 256;

/// Cuts `s` to `max` characters, saying how much was left out.
pub fn truncate(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max).collect();
    format!("{kept}... ({} more characters)", count - max)
}

#[derive(Debug, Default)]
pub struct Limiter {
    /// key -> (when it was last written, how many were left out since)
    seen: HashMap<String, (Instant, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowError {
    pub message: String,
    pub stack: Option<String>,
    pub source: Option<String>,
    /// Identical errors left out since this one was last written.
    pub repeated: u32,
}

impl Limiter {
    /// The error to write, or `None` when an identical one was written less than
    /// `REPEAT_WINDOW` ago.
    pub fn admit(
        &mut self,
        now: Instant,
        message: &str,
        stack: Option<&str>,
        source: Option<&str>,
    ) -> Option<WindowError> {
        let message = truncate(message.trim(), MAX_MESSAGE);
        let source = source
            .map(|s| truncate(s.trim(), MAX_SOURCE))
            .filter(|s| !s.is_empty());
        let key = format!("{}\u{0}{}", source.as_deref().unwrap_or(""), message);
        let repeated = match self.seen.get_mut(&key) {
            Some((last, left_out)) if now.duration_since(*last) < REPEAT_WINDOW => {
                *left_out += 1;
                return None;
            }
            Some((last, left_out)) => {
                *last = now;
                std::mem::take(left_out)
            }
            None => {
                if self.seen.len() >= MAX_REMEMBERED {
                    if let Some(oldest) = self
                        .seen
                        .iter()
                        .min_by_key(|(_, (t, _))| *t)
                        .map(|(k, _)| k.clone())
                    {
                        self.seen.remove(&oldest);
                    }
                }
                self.seen.insert(key, (now, 0));
                0
            }
        };
        Some(WindowError {
            message,
            stack: stack
                .map(|s| truncate(s.trim_end(), MAX_STACK))
                .filter(|s| !s.is_empty()),
            source,
            repeated,
        })
    }
}

/// Writes a window error to the app log (target `window`, level error).
pub fn record(
    limiter: &std::sync::Mutex<Limiter>,
    message: &str,
    stack: Option<&str>,
    source: Option<&str>,
) {
    let admitted = {
        let mut l = limiter.lock().unwrap_or_else(|p| p.into_inner());
        l.admit(Instant::now(), message, stack, source)
    };
    let Some(e) = admitted else {
        return;
    };
    tracing::error!(
        target: "window",
        source = e.source.as_deref().unwrap_or("-"),
        repeated = e.repeated,
        "{}{}",
        e.message,
        e.stack.as_deref().map(|s| format!("\n{s}")).unwrap_or_default()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_fields_are_cut() {
        let mut l = Limiter::default();
        let long = "x".repeat(MAX_MESSAGE + 50);
        let stack = "s".repeat(MAX_STACK * 2);
        let e = l
            .admit(
                Instant::now(),
                &long,
                Some(&stack),
                Some(&"f".repeat(9_000)),
            )
            .unwrap();
        assert!(e.message.starts_with(&"x".repeat(MAX_MESSAGE)));
        assert!(
            e.message.ends_with("... (50 more characters)"),
            "{}",
            &e.message[MAX_MESSAGE..]
        );
        assert!(e.stack.unwrap().chars().count() < MAX_STACK + 40);
        assert!(e.source.unwrap().chars().count() < MAX_SOURCE + 40);
        // Characters, not bytes: no panic in the middle of a multi-byte character.
        assert_eq!(truncate("ééé", 2), "éé... (1 more characters)");
    }

    #[test]
    fn identical_errors_are_written_once_a_minute() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        assert!(l.admit(t0, "boom", None, Some("App.tsx")).is_some());
        for i in 1..=500 {
            let t = t0 + Duration::from_millis(i);
            assert_eq!(l.admit(t, "boom", None, Some("App.tsx")), None);
        }
        // Another message or source is not held back.
        assert!(l.admit(t0, "other", None, Some("App.tsx")).is_some());
        assert!(l.admit(t0, "boom", None, Some("Home.tsx")).is_some());
        // After the window, it is written again with the count of those left out.
        let e = l
            .admit(t0 + REPEAT_WINDOW, "boom", None, Some("App.tsx"))
            .unwrap();
        assert_eq!(e.repeated, 500);
    }

    #[test]
    fn the_limit_remembers_a_bounded_number_of_errors() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        for i in 0..(MAX_REMEMBERED * 4) {
            let t = t0 + Duration::from_millis(i as u64);
            assert!(l.admit(t, &format!("e{i}"), None, None).is_some());
        }
        assert!(l.seen.len() <= MAX_REMEMBERED);
    }
}

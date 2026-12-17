//! Tray icon: idle / translating / needs attention, and its menu.

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use crate::core::CoreRef;
use crate::types::{NowState, Overview, RuntimeState, SetupPhase};

const ICON_IDLE: &[u8] = include_bytes!("../icons/tray/idle@2x.png");
const ICON_TRANSLATING: &[u8] = include_bytes!("../icons/tray/translating@2x.png");
const ICON_ATTENTION: &[u8] = include_bytes!("../icons/tray/attention@2x.png");

pub const TRAY_ID: &str = "main";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    Idle,
    Translating,
    Attention,
}

pub fn state_for(o: &Overview) -> TrayState {
    let runtime_problem = o.setup.phase == SetupPhase::Failed
        || (o.setup.phase == SetupPhase::Ready && o.runtime.state != RuntimeState::Running);
    if runtime_problem || !o.problems.is_empty() || o.now.state == NowState::Error {
        TrayState::Attention
    } else if o.now.state == NowState::Translating {
        TrayState::Translating
    } else {
        TrayState::Idle
    }
}

fn icon(state: TrayState) -> Option<Image<'static>> {
    let bytes = match state {
        TrayState::Idle => ICON_IDLE,
        TrayState::Translating => ICON_TRANSLATING,
        TrayState::Attention => ICON_ATTENTION,
    };
    Image::from_bytes(bytes).ok()
}

fn tooltip(o: &Overview, state: TrayState) -> String {
    match (state, &o.now.current) {
        (TrayState::Translating, Some(c)) => {
            format!("Biboo: translating {} — {}", c.series, c.chapter)
        }
        (TrayState::Attention, _) => "Biboo needs your attention".into(),
        _ => "Biboo".into(),
    }
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Biboo", true, None::<&str>)?;
    let reader = MenuItem::with_id(app, "reader", "Open reader", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause translation", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &reader, &pause, &sep, &quit])?;
    app.manage(PauseItem(pause));

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Biboo")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let core = app.state::<CoreRef>().inner().clone();
            match event.id().as_ref() {
                "open" => {
                    crate::show_main_window(app);
                    let _ = app.emit("navigate", crate::notify::home());
                }
                "reader" => {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let url = core.reader_url().await;
                        crate::open_url(&app, &url);
                    });
                }
                "pause" => {
                    tauri::async_runtime::spawn(async move {
                        let paused = core.persisted.lock().await.user_paused;
                        if let Err(e) = core.set_paused(!paused).await {
                            tracing::warn!(error = ?e, "pause from tray failed");
                        }
                    });
                }
                "quit" => app.exit(0),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::show_main_window(tray.app_handle());
            }
        });
    if let Some(i) = icon(TrayState::Idle) {
        builder = builder.icon(i);
    }
    builder.build(app)?;
    Ok(())
}

struct PauseItem(MenuItem<tauri::Wry>);

pub fn update(app: &AppHandle, o: &Overview, user_paused: bool) {
    let state = state_for(o);
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(icon(state));
        let _ = tray.set_tooltip(Some(tooltip(o, state)));
    }
    if let Some(item) = app.try_state::<PauseItem>() {
        let _ = item.0.set_text(if user_paused {
            "Resume translation"
        } else {
            "Pause translation"
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;

    fn overview() -> Overview {
        Overview {
            setup: SetupState::ready(),
            runtime: RuntimeStatus {
                kind: RuntimeKind::DockerDesktop,
                state: RuntimeState::Running,
                checks: vec![],
                log_path: String::new(),
            },
            gpu: GpuStatus::cpu(),
            now: NowStatus {
                state: NowState::Idle,
                message: None,
                current: None,
                fix_in_settings: false,
            },
            up_next: QueueSummary::default(),
            problems: vec![],
            recent: vec![],
            reader_url: String::new(),
            app_version: "0.1.0".into(),
        }
    }

    #[test]
    fn icon_states() {
        let mut o = overview();
        assert_eq!(state_for(&o), TrayState::Idle);
        o.now.state = NowState::Translating;
        assert_eq!(state_for(&o), TrayState::Translating);
        o.runtime.state = RuntimeState::Stopped;
        assert_eq!(state_for(&o), TrayState::Attention);
        let mut o = overview();
        o.problems.push(Problem {
            id: "x".into(),
            series_id: 1,
            series: "s".into(),
            chapter: "c".into(),
            message: String::new(),
            detail: String::new(),
            attempts: 3,
            last_attempt_at: String::new(),
            cover_url: None,
            fix_in_settings: false,
        });
        assert_eq!(state_for(&o), TrayState::Attention);
        for i in [ICON_IDLE, ICON_TRANSLATING, ICON_ATTENTION] {
            assert_eq!(crate::pages::dimensions_of(i), Some((64, 64)));
        }
    }
}

//! TaskManager — a Windows Task Manager-inspired interface built with GPUI.
//!
//! Built on gpui (the UI framework from Zed) and gpui-kit components.

pub mod theme;
pub mod taskmanager;

use gpui::prelude::*;
use gpui::{
    actions, px, size, App, Bounds, KeyBinding, QuitMode, SharedString, TitlebarOptions,
    WindowBounds, WindowOptions,
};
use gpui_platform::application;
use taskmanager::TaskManager;

actions!(
    taskmanager,
    [
        Quit,
        ToggleTheme,
    ]
);

/// Owns the wiring between app-level actions and the root view.
#[derive(Default)]
pub struct TaskManagerApp;

impl TaskManagerApp {
    /// Register action handlers and key bindings on `cx`.
    pub fn register(&self, cx: &mut App) {
        cx.on_action(|_: &Quit, cx: &mut App| {
            cx.quit();
        });

        cx.bind_keys([
            KeyBinding::new("ctrl-q", Quit, None),
        ]);
    }

    /// Open the main window.
    pub fn open_window(&self, cx: &mut App) {
        let bounds = Bounds::centered(None, size(px(1200.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Task Manager")),
                    ..Default::default()
                }),
                app_id: Some("taskmanager".to_string()),
                focus: true,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|cx| TaskManager::new(cx)),
        )
        .detach_and_log_err(cx);
    }
}

/// Start the application.
pub fn run() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            // gpui-kit components need their global state initialized at entry.
            gpui_kit::component::init(cx);
            cx.activate(true);
            let app = TaskManagerApp;
            app.register(cx);
            app.open_window(cx);
        });
}

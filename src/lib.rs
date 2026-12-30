//! Rustyview — a pure-Rust image viewer inspired by KDE's Gwenview.
//!
//! Built on gpui (the UI framework from Zed). All image decoding, rotation
//! and metadata handling is done with pure-Rust crates (`image`,
//! `kamadak-exif`).

pub mod decode;
pub mod exif;
pub mod library;
pub mod viewer;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, Bounds, Entity, KeyBinding, Menu, MenuItem, QuitMode, SharedString, TitlebarOptions,
    WindowBounds, WindowOptions, actions, px, size,
};
use gpui::prelude::*;
use gpui_platform::application;
use viewer::Viewer;

actions!(
    rustyview,
    [
        Quit,
        OpenFolder,
        Next,
        Previous,
        ZoomIn,
        ZoomOut,
        ZoomActualSize,
        ZoomFit,
        RotateClockwise,
        RotateCounterClockwise,
        ToggleSlideshow,
        ToggleInfo,
    ]
);

/// Forward an action to the root `Viewer` view, if there is one.
macro_rules! forward_action {
    ($root_view:expr, $cx:expr, $Action:ty, $method:ident) => {{
        let root_view = Rc::clone($root_view);
        $cx.on_action(move |_: &$Action, cx: &mut App| {
            if let Some(viewer) = root_view.borrow().clone() {
                let _ = viewer.update(cx, |viewer, cx| viewer.$method(cx));
            }
        });
    }};
}

/// Owns the wiring between app-level actions and the root viewer view.
#[derive(Default)]
pub struct RustyviewApp {
    root_view: Rc<RefCell<Option<Entity<Viewer>>>>,
}

impl RustyviewApp {
    /// Point the action handlers at the root viewer view.
    pub fn set_root_view(&self, viewer: Entity<Viewer>) {
        *self.root_view.borrow_mut() = Some(viewer);
    }

    /// Register action handlers, key bindings and menus on `cx`.
    pub fn register(&self, cx: &mut App) {
        cx.on_action(|_: &Quit, cx: &mut App| {
            cx.quit();
        });

        {
            let root_view = Rc::clone(&self.root_view);
            cx.on_action(move |_: &OpenFolder, cx: &mut App| {
                let root_view = Rc::clone(&root_view);
                cx.spawn(async move |cx| {
                    let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await else {
                        return;
                    };
                    let path = folder.path().to_path_buf();
                    if let Some(viewer) = root_view.borrow().clone() {
                        viewer.update(cx, |viewer, cx| viewer.open_folder(path, cx));
                    }
                })
                .detach();
            });
        }

        forward_action!(&self.root_view, cx, Next, go_next);
        forward_action!(&self.root_view, cx, Previous, go_previous);
        forward_action!(&self.root_view, cx, ZoomIn, zoom_in);
        forward_action!(&self.root_view, cx, ZoomOut, zoom_out);
        forward_action!(&self.root_view, cx, ZoomActualSize, zoom_actual);
        forward_action!(&self.root_view, cx, ZoomFit, zoom_fit);
        forward_action!(&self.root_view, cx, RotateClockwise, rotate_clockwise);
        forward_action!(&self.root_view, cx, RotateCounterClockwise, rotate_counter_clockwise);
        forward_action!(&self.root_view, cx, ToggleSlideshow, toggle_slideshow);
        forward_action!(&self.root_view, cx, ToggleInfo, toggle_info);

        cx.bind_keys([
            // Navigation (Gwenview-style).
            KeyBinding::new("right", Next, None),
            KeyBinding::new("down", Next, None),
            KeyBinding::new("space", Next, None),
            KeyBinding::new("pagedown", Next, None),
            KeyBinding::new("left", Previous, None),
            KeyBinding::new("up", Previous, None),
            KeyBinding::new("pageup", Previous, None),
            // Zoom and rotation.
            KeyBinding::new("=", ZoomIn, None),
            KeyBinding::new("+", ZoomIn, None),
            KeyBinding::new("-", ZoomOut, None),
            KeyBinding::new("0", ZoomActualSize, None),
            KeyBinding::new("f", ZoomFit, None),
            KeyBinding::new("r", RotateClockwise, None),
            KeyBinding::new("shift-r", RotateCounterClockwise, None),
            // View options.
            KeyBinding::new("s", ToggleSlideshow, None),
            KeyBinding::new("i", ToggleInfo, None),
            // App.
            KeyBinding::new("ctrl-o", OpenFolder, None),
            KeyBinding::new("ctrl-q", Quit, None),
        ]);

        cx.set_menus([
            Menu::new("File").items([
                MenuItem::action("Open Folder…", OpenFolder),
                MenuItem::separator(),
                MenuItem::action("Quit", Quit),
            ]),
            Menu::new("View").items([
                MenuItem::action("Next Image", Next),
                MenuItem::action("Previous Image", Previous),
                MenuItem::separator(),
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Actual Size", ZoomActualSize),
                MenuItem::action("Fit to Window", ZoomFit),
                MenuItem::separator(),
                MenuItem::action("Rotate Clockwise", RotateClockwise),
                MenuItem::action("Rotate Counter-Clockwise", RotateCounterClockwise),
                MenuItem::separator(),
                MenuItem::action("Toggle Slideshow", ToggleSlideshow),
                MenuItem::action("Toggle Info Panel", ToggleInfo),
            ]),
        ]);
    }

    /// Open the main window with an optional initial folder or image path.
    pub fn open_window(&self, cx: &mut App, initial: Option<PathBuf>) {
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let root_view = Rc::clone(&self.root_view);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("Rustyview")),
                    ..Default::default()
                }),
                focus: true,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| {
                let viewer = cx.new(|cx| Viewer::new(initial.clone(), cx));
                *root_view.borrow_mut() = Some(viewer.clone());
                viewer
            },
        )
        .detach_and_log_err(cx);
    }
}

/// Start the application.
pub fn run(initial_path: Option<PathBuf>) {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            cx.activate(true);
            let app = RustyviewApp::default();
            app.register(cx);
            app.open_window(cx, initial_path);
        });
}
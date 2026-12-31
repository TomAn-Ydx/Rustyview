//! Rustyview — a pure-Rust image viewer inspired by the GNOME Image Viewer.
//!
//! Built on gpui (the UI framework from Zed). All image decoding, rotation
//! and metadata handling is done with pure-Rust crates (`image`,
//! `kamadak-exif`).

pub mod cache;
pub mod crop;
pub mod decode;
pub mod exif;
pub mod icons;
pub mod library;
pub mod open_with;
pub mod settings;
pub mod theme;
pub mod trash;
pub mod update;
pub mod viewer;
pub mod wallpaper;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    actions, px, size, App, Bounds, Entity, KeyBinding, QuitMode, SharedString, TitlebarOptions,
    WindowBounds, WindowOptions,
};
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
        FlipHorizontal,
        CopyImage,
        SetWallpaper,
        MoveToTrash,
        Fullscreen,
        ToggleSlideshow,
        ToggleInfo,
        CancelCrop,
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

    /// Register action handlers and key bindings on `cx`.
    pub fn register(&self, cx: &mut App) {
        cx.on_action(|_: &Quit, cx: &mut App| {
            cx.quit();
        });

        forward_action!(&self.root_view, cx, OpenFolder, open_folder_dialog);
        forward_action!(&self.root_view, cx, Next, go_next);
        forward_action!(&self.root_view, cx, Previous, go_previous);
        forward_action!(&self.root_view, cx, ZoomIn, zoom_in);
        forward_action!(&self.root_view, cx, ZoomOut, zoom_out);
        forward_action!(&self.root_view, cx, ZoomActualSize, zoom_actual);
        forward_action!(&self.root_view, cx, ZoomFit, zoom_fit);
        forward_action!(&self.root_view, cx, RotateClockwise, rotate_clockwise);
        forward_action!(
            &self.root_view,
            cx,
            RotateCounterClockwise,
            rotate_counter_clockwise
        );
        forward_action!(&self.root_view, cx, FlipHorizontal, toggle_flip);
        forward_action!(&self.root_view, cx, CopyImage, copy_image);
        forward_action!(&self.root_view, cx, SetWallpaper, set_as_wallpaper);
        forward_action!(&self.root_view, cx, MoveToTrash, move_to_trash);
        forward_action!(&self.root_view, cx, Fullscreen, toggle_fullscreen);
        forward_action!(&self.root_view, cx, ToggleSlideshow, toggle_slideshow);
        forward_action!(&self.root_view, cx, ToggleInfo, toggle_info);
        forward_action!(&self.root_view, cx, CancelCrop, request_exit_crop);

        cx.bind_keys([
            // Navigation.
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
            // File operations.
            KeyBinding::new("ctrl-c", CopyImage, None),
            KeyBinding::new("delete", MoveToTrash, None),
            // View options.
            KeyBinding::new("s", ToggleSlideshow, None),
            KeyBinding::new("i", ToggleInfo, None),
            KeyBinding::new("f11", Fullscreen, None),
            // Crop editing.
            KeyBinding::new("escape", CancelCrop, None),
            // App.
            KeyBinding::new("ctrl-o", OpenFolder, None),
            KeyBinding::new("ctrl-q", Quit, None),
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
                // X11 window icon; Wayland compositors pick the icon up via
                // the app_id below and the installed rustyview.desktop entry.
                app_id: Some("rustyview".to_string()),
                icon: Some(std::sync::Arc::new(load_window_icon())),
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

/// The app icon as pixels, for the `WindowOptions.icon` slot (X11).
/// On Wayland compositors the icon is resolved from the app_id and the
/// installed .desktop entry instead — see assets/rustyview.desktop.
pub(crate) fn load_window_icon() -> image::RgbaImage {
    image::load_from_memory_with_format(
        include_bytes!("../assets/icon-256.png"),
        image::ImageFormat::Png,
    )
    .expect("assets/icon-256.png must decode as PNG")
    .into_rgba8()
}

/// Start the application.
pub fn run(initial_path: Option<PathBuf>) {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            // Teach the `image` crate about JPEG XL before anything scans a
            // folder, so `.jxl` files get dimensions and previews like any
            // other format. Idempotent; decoding re-checks it anyway.
            crate::decode::register_jxl_decoder();
            // gpui-kit components (zoom slider) need their global state,
            // including the component theme, initialized at entry.
            gpui_kit::component::init(cx);
            cx.activate(true);
            let app = RustyviewApp::default();
            app.register(cx);
            app.open_window(cx, initial_path);
        });
}

//! The viewer window: toolbar, image canvas with floating pills, card-style
//! info panel, hamburger menu and toast — the layout from the GUI mockup.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnimationExt, AnyElement, AnyWindowHandle, App, Bounds, ClickEvent, ClipboardItem, Context,
    Entity, KeyDownEvent, TitlebarOptions, WindowBounds, WindowOptions,
    FocusHandle, Image, ImageFormat, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    PinchEvent, ScrollDelta, ScrollEvent, SharedString, Size, Subscription, Task, TouchPhase,
    Window, div, img,
    prelude::*, px, rgb, size, svg,
};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, ValueMapping};

use crate::decode::{self, DecodeRequest};
use crate::exif::{self, ImageInfo};
use crate::icons;
use crate::library::{self, ImageEntry, Library};
use crate::settings::Settings;
use crate::theme::Theme;
use crate::trash::{self, TrashRecord};

const TOOLBAR_HEIGHT: f32 = 44.0;
const INFO_PANEL_WIDTH: f32 = 300.0;
const PILL_BUTTON: f32 = 36.0;
const TOOLBAR_ICON: f32 = 18.0;
const PILL_ICON: f32 = 16.0;
const MENU_ICON: f32 = 16.0;
const TITLE_MAX_CHARS: usize = 48;
const SLIDESHOW_INTERVAL: Duration = Duration::from_secs(5);
const TOAST_LINGER: Duration = Duration::from_secs(5);
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 30.0;
/// Zoom is exponential in the scroll distance, per logical pixel. Making the
/// step proportional to distance (instead of per event) is what keeps
/// touchpad and mouse-wheel zoom stable: the total zoom depends on how far
/// the gesture travelled, not on how many events the device emitted.
const ZOOM_PER_PIXEL: f32 = 0.0022;
/// Pixel equivalent of one scroll "line" (a wheel notch), so `Lines` and
/// `Pixels` deltas produce the same zoom.
const LINE_AS_PIXELS: f32 = 120.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    /// Scale the image so it fits the canvas.
    Fit,
    /// One image pixel per screen pixel.
    Actual,
    /// Explicit zoom level, in "image pixels per logical pixel".
    Level(f32),
}

/// Entries of the hamburger menu.
#[derive(Clone, Copy, PartialEq)]
pub enum MenuAction {
    Open,
    OpenWith,
    RotateLeft,
    RotateRight,
    Flip,
    Copy,
    Trash,
    Fullscreen,
    Shortcuts,
    About,
}

/// Entries of the zoom pill's dropdown.
#[derive(Clone, Copy, PartialEq)]
enum ZoomMenuItem {
    In,
    Out,
    Actual,
    Fit,
}

/// Dialogs opened from the hamburger menu, each in its own opaque window.
#[derive(Clone, Copy, PartialEq)]
pub enum Overlay {
    Shortcuts,
    About,
}

struct DragState {
    mouse_start: gpui::Point<gpui::Pixels>,
    pan_start: gpui::Point<gpui::Pixels>,
}

/// A transient message at the bottom of the window, optionally with Undo.
struct Toast {
    message: SharedString,
    undo: Option<Undo>,
}

#[derive(Clone)]
enum Undo {
    RestoreTrash(TrashRecord),
}

pub struct Viewer {
    library: Option<Library>,
    index: usize,
    rotation: u16,
    flip: bool,
    zoom: Zoom,
    pan: gpui::Point<gpui::Pixels>,
    drag: Option<DragState>,
    /// Canvas area in logical pixels, updated every render.
    canvas_size: Size<gpui::Pixels>,
    /// Logical size of the decoded image, refreshed every render. Anchor-
    /// preserving zoom needs it to know where the image sits on screen.
    decoded_logical_size: Option<(f32, f32)>,
    scale_factor: f32,
    show_info: bool,
    info: Option<Arc<ImageInfo>>,
    info_task: Option<Task<()>>,
    slideshow_task: Option<Task<()>>,
    focus_handle: FocusHandle,
    /// Needed to drive window-level things (fullscreen) from app actions.
    window_handle: Option<AnyWindowHandle>,

    /// Folder currently being scanned in the background. While this is set
    /// the canvas shows a scan indicator instead of waiting for the window
    /// to block on header parsing.
    scanning: Option<PathBuf>,
    /// Selection to apply once the background scan finishes.
    pending_selection: Option<PathBuf>,

    dark: bool,
    menu_open: bool,
    zoom_menu_open: bool,
    /// gpui-kit slider state driving the zoom pill expansion.
    zoom_slider: Entity<SliderState>,
    /// Keeps the slider subscription alive for the entity's lifetime.
    #[allow(dead_code)] // held for the side effect of staying subscribed
    zoom_slider_sub: Subscription,
    zoom_slider_open: bool,
    /// 0..1 expansion progress of the zoom slider pill (animated on toggle).
    zoom_slider_anim: f32,
    zoom_slider_anim_task: Option<Task<()>>,
    toast: Option<Toast>,
    /// Bumped on every toast so the auto-dismiss task can detect staleness.
    toast_seq: u64,
    /// Tracks the info panel scroll; drives the custom auto-hiding scrollbar.
    info_scroll: gpui::ScrollHandle,
    /// Whether the pointer is over the info panel (shows its scrollbar).
    info_bar_hover: bool,
}

impl Viewer {
    pub fn new(initial: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        // Zoom slider: logarithmic over the whole zoom range so small
        // values get as much drag travel as big ones.
        let zoom_slider = cx.new(|_| {
            SliderState::new()
                .min(MIN_ZOOM)
                .max(MAX_ZOOM)
                .step(0.01)
                .mapping(ValueMapping::Logarithmic)
                .default_value(1.0)
        });
        let zoom_slider_sub = cx.subscribe(&zoom_slider, |this, _entity, event: &SliderEvent, cx| {
            if let SliderEvent::Change(value) = event {
                this.zoom = Zoom::Level(value.start().clamp(MIN_ZOOM, MAX_ZOOM));
                cx.notify();
            }
        });
        let mut this = Self {
            library: None,
            index: 0,
            rotation: 0,
            flip: false,
            zoom: Zoom::Fit,
            pan: gpui::Point::default(),
            drag: None,
            canvas_size: size(px(0.0), px(0.0)),
            decoded_logical_size: None,
            scale_factor: 1.0,
            show_info: settings.show_info,
            info: None,
            info_task: None,
            slideshow_task: None,
            focus_handle: cx.focus_handle(),
            window_handle: None,
            scanning: None,
            pending_selection: None,
            dark: settings.dark,
            menu_open: false,
            zoom_menu_open: false,
            zoom_slider,
            zoom_slider_sub,
            zoom_slider_open: false,
            zoom_slider_anim: 0.0,
            zoom_slider_anim_task: None,
            toast: None,
            toast_seq: 0,
            info_scroll: gpui::ScrollHandle::new(),
            info_bar_hover: false,
        };
        if let Some(path) = initial {
            this.open_path(path, cx);
        }
        this
    }

    // --- library / navigation ------------------------------------------------

    /// Open a folder, or the folder containing `path` if it is a file.
    fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let (folder, selected) = if path.is_dir() {
            (path, None)
        } else {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            (parent, Some(path))
        };
        self.open_folder_in(folder, selected, cx);
    }

    pub fn open_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.open_folder_in(folder, None, cx);
    }

    fn open_folder_in(
        &mut self,
        folder: PathBuf,
        selected: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        // Paint right away: the scan parses the header of every file in the
        // folder, which on large folders takes seconds. Doing it in the
        // background keeps the first frame (scan indicator) instant.
        self.scanning = Some(folder.clone());
        self.pending_selection = selected;
        cx.notify();

        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let scanned = cx
                .background_executor()
                .spawn(async move { Library::scan(folder) })
                .await;
            let _ = this.update(cx, |viewer, cx| match scanned {
                Ok(library) => viewer.finish_scan(library, cx),
                Err(err) => {
                    log::error!("failed to scan folder: {err}");
                    viewer.scanning = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Apply a finished background folder scan.
    fn finish_scan(&mut self, library: Library, cx: &mut Context<Self>) {
        // A newer open_folder_in may have superseded this scan.
        if self.scanning.as_ref() != Some(&library.folder) {
            return;
        }
        self.scanning = None;
        self.index = self
            .pending_selection
            .as_ref()
            .and_then(|path| library.index_of(path))
            .unwrap_or(0);
        self.pending_selection = None;
        self.rotation = 0;
        self.flip = false;
        self.pan = gpui::Point::default();
        self.library = Some(library);
        // After the library swap so default_zoom() sees the new entries.
        self.zoom = self.default_zoom();
        self.load_info(cx);
        cx.notify();
    }

    pub fn current(&self) -> Option<&ImageEntry> {
        self.library
            .as_ref()
            .and_then(|library| library.entries.get(self.index))
    }

    /// Currently selected index (test/debug helper).
    pub fn selected_index(&self) -> usize {
        self.index
    }

    /// Whether an image before the current one exists (nav pill arrows).
    fn has_previous(&self) -> bool {
        self.index > 0
    }

    /// Whether an image after the current one exists (nav pill arrows).
    fn has_next(&self) -> bool {
        self.library
            .as_ref()
            .is_some_and(|library| self.index + 1 < library.entries.len())
    }

    /// Whether the info panel is visible (test/debug helper).
    pub fn info_visible(&self) -> bool {
        self.show_info
    }

    /// Current zoom mode (test/debug helper).
    pub fn zoom_mode(&self) -> Zoom {
        self.zoom
    }

    /// Current rotation in degrees (test/debug helper).
    pub fn rotation(&self) -> u16 {
        self.rotation
    }

    /// Whether the image is mirrored horizontally (test/debug helper).
    pub fn is_flipped(&self) -> bool {
        self.flip
    }

    /// The folder currently browsed (test/debug helper).
    pub fn library_folder(&self) -> Option<&std::path::Path> {
        self.library.as_ref().map(|library| library.folder.as_path())
    }

    /// Whether the dark theme is active (test/debug helper).
    pub fn dark_theme(&self) -> bool {
        self.dark
    }

    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.index == index {
            return;
        }
        self.index = index;
        self.rotation = 0;
        self.flip = false;
        self.zoom = self.default_zoom();
        self.pan = gpui::Point::default();
        self.load_info(cx);
        cx.notify();
    }

    pub fn go_next(&mut self, cx: &mut Context<Self>) -> bool {
        self.go(1, cx)
    }

    pub fn go_previous(&mut self, cx: &mut Context<Self>) -> bool {
        self.go(-1, cx)
    }

    fn go(&mut self, delta: i64, cx: &mut Context<Self>) -> bool {
        let Some(library) = &self.library else {
            return false;
        };
        let next = self.index as i64 + delta;
        if next < 0 || next >= library.entries.len() as i64 {
            return false;
        }
        self.select(next as usize, cx);
        true
    }

    // --- view state ----------------------------------------------------------

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.zoom_by(1.25, cx);
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.zoom_by(1.0 / 1.25, cx);
    }

    fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let level = (self.current_zoom_level() * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = Zoom::Level(level);
        cx.notify();
    }

    pub fn zoom_actual(&mut self, cx: &mut Context<Self>) {
        self.zoom = Zoom::Actual;
        cx.notify();
    }

    pub fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        self.zoom = Zoom::Fit;
        self.pan = gpui::Point::default();
        cx.notify();
    }

    /// Follow zoom changes made elsewhere (wheel, keys, menus) so the
    /// slider thumb tracks the real zoom. Skips identical values so this
    /// does not notify on every frame.
    fn sync_zoom_slider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let level = self.current_zoom_level();
        self.zoom_slider.update(cx, |state, cx| {
            if (state.value().start() - level).abs() > 1e-4 {
                state.set_value(level, window, cx);
            }
        });
    }

    pub fn rotate_clockwise(&mut self, cx: &mut Context<Self>) {
        self.rotation = (self.rotation + 90) % 360;
        cx.notify();
    }

    pub fn rotate_counter_clockwise(&mut self, cx: &mut Context<Self>) {
        self.rotation = (self.rotation + 270) % 360;
        cx.notify();
    }

    /// Toggle horizontal mirroring of the displayed image.
    pub fn toggle_flip(&mut self, cx: &mut Context<Self>) {
        self.flip = !self.flip;
        cx.notify();
    }

    pub fn toggle_info(&mut self, cx: &mut Context<Self>) {
        self.show_info = !self.show_info;
        self.persist_settings();
        cx.notify();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        self.persist_settings();
        cx.notify();
    }

    /// Remember the current preferences for the next launch.
    fn persist_settings(&self) {
        Settings {
            dark: self.dark,
            show_info: self.show_info,
        }
        .save();
    }

    pub fn toggle_slideshow(&mut self, cx: &mut Context<Self>) {
        if self.slideshow_task.is_some() {
            // Dropping the task cancels the slideshow.
            self.slideshow_task = None;
            return;
        }
        self.slideshow_task = Some(cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            loop {
                cx.background_executor()
                    .timer(SLIDESHOW_INTERVAL)
                    .await;
                let continued = this
                    .update(cx, |this, cx| this.go_next(cx))
                    .unwrap_or(false);
                if !continued {
                    break;
                }
            }
        }));
    }

    /// Open a dialog (keyboard shortcuts, about) as its own opaque window,
    /// so it reads as a modal instead of a translucent sheet over the canvas.
    fn open_dialog(&mut self, kind: Overlay, cx: &mut Context<Self>) {
        let dark = self.dark;
        let (title, width, height) = match kind {
            Overlay::Shortcuts => ("Rustyview — Keyboard Shortcuts", 470.0, 570.0),
            Overlay::About => ("Rustyview — About", 420.0, 480.0),
        };
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from(title)),
                    ..Default::default()
                }),
                app_id: Some("rustyview".to_string()),
                icon: Some(std::sync::Arc::new(crate::load_window_icon())),
                focus: true,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| cx.new(|_| DialogView { kind, dark }),
        )
        .detach_and_log_err(cx);
    }

    fn toggle_menu(&mut self, cx: &mut Context<Self>) {
        self.menu_open = !self.menu_open;
        self.zoom_menu_open = false;
        self.zoom_slider_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    fn toggle_zoom_menu(&mut self, cx: &mut Context<Self>) {
        self.zoom_menu_open = !self.zoom_menu_open;
        self.menu_open = false;
        self.zoom_slider_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    /// The magnifier pill expands into a zoom slider instead of stepping.
    fn toggle_zoom_slider(&mut self, cx: &mut Context<Self>) {
        self.zoom_slider_open = !self.zoom_slider_open;
        self.menu_open = false;
        self.zoom_menu_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    fn close_popovers(&mut self, cx: &mut Context<Self>) {
        if self.menu_open || self.zoom_menu_open || self.zoom_slider_open {
            self.menu_open = false;
            self.zoom_menu_open = false;
            self.zoom_slider_open = false;
            self.animate_zoom_slider(cx);
            cx.notify();
        }
    }

    /// Step the pill expansion progress toward its target (open or closed);
    /// ~110 ms per direction, restarted fresh on every toggle so mid-flight
    /// reversals just steer toward the new target.
    fn animate_zoom_slider(&mut self, cx: &mut Context<Self>) {
        if self.zoom_slider_anim_task.is_some() {
            return;
        }
        self.zoom_slider_anim_task =
            Some(cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
                loop {
                    // update() errs once the entity is gone: stop then.
                    let settled = this
                        .update(cx, |viewer, cx| {
                            const STEP: f32 = 0.14;
                            let target = if viewer.zoom_slider_open { 1.0 } else { 0.0 };
                            if (viewer.zoom_slider_anim - target).abs() <= STEP {
                                viewer.zoom_slider_anim = target;
                                viewer.zoom_slider_anim_task = None;
                                cx.notify();
                                true
                            } else {
                                viewer.zoom_slider_anim +=
                                    (target - viewer.zoom_slider_anim).signum() * STEP;
                                cx.notify();
                                false
                            }
                        })
                        .unwrap_or(true);
                    if settled {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                }
            }));
    }

    /// Window-level action (F11): fullscreen on our own window.
    pub fn toggle_fullscreen(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.window_handle else {
            return;
        };
        let _ = handle.update(cx, |_, window, _| {
            window.toggle_fullscreen();
        });
    }

    /// Zoom by `factor` while keeping the image point under `anchor` (window
    /// coordinates, e.g. the cursor or the pinch centre) fixed on screen.
    /// Without a known anchor the zoom stays centred.
    fn apply_zoom(&mut self, factor: f32, anchor: Option<gpui::Point<gpui::Pixels>>) {
        let Some((image_width, image_height)) = self.decoded_logical_size else {
            // Nothing decoded yet: nothing sensible to anchor against.
            return;
        };
        let old_level = self.current_zoom_level();
        let new_level = (old_level * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_level - old_level).abs() < f32::EPSILON {
            return;
        }
        self.zoom = Zoom::Level(new_level);

        let Some(anchor) = anchor else {
            return;
        };
        // The canvas starts below the toolbar; event positions are window-
        // relative, so shift the anchor into canvas-local coordinates.
        self.pan = pan_for_anchor(&AnchorGeometry {
            canvas_w: self.canvas_size.width.as_f32(),
            canvas_h: self.canvas_size.height.as_f32(),
            pan_x: self.pan.x.as_f32(),
            pan_y: self.pan.y.as_f32(),
            image_w: image_width,
            image_h: image_height,
            old_level,
            new_level,
            anchor_x: anchor.x.as_f32(),
            anchor_y: anchor.y.as_f32() - TOOLBAR_HEIGHT,
        });
    }

    /// Current zoom level in "logical pixels per image pixel".
    fn current_zoom_level(&self) -> f32 {
        match self.zoom {
            Zoom::Fit => self.fit_scale(),
            Zoom::Actual => 1.0,
            Zoom::Level(level) => level,
        }
    }

    /// Displayed image size in logical pixels, honoring rotation.
    fn displayed_image_size(&self) -> Option<(f32, f32)> {
        let (width, height) = self.current()?.dimensions?;
        let scale = self.scale_factor.max(0.01);
        let (width, height) = (width as f32 / scale, height as f32 / scale);
        Some(if self.rotation % 180 == 90 {
            (height, width)
        } else {
            (width, height)
        })
    }

    fn fit_scale(&self) -> f32 {
        let Some((image_width, image_height)) = self.displayed_image_size() else {
            return 1.0;
        };
        let canvas_width = self.canvas_size.width.as_f32().max(1.0);
        let canvas_height = self.canvas_size.height.as_f32().max(1.0);
        (canvas_width / image_width)
            .min(canvas_height / image_height)
            .max(MIN_ZOOM)
    }

    /// Zoom for a freshly loaded image: actual size (100%) when the image
    /// already fits the canvas, fit-to-canvas when it is larger.
    fn default_zoom(&self) -> Zoom {
        let Some((image_width, image_height)) = self.displayed_image_size() else {
            return Zoom::Fit;
        };
        let canvas_width = self.canvas_size.width.as_f32();
        let canvas_height = self.canvas_size.height.as_f32();
        if image_width <= canvas_width && image_height <= canvas_height {
            Zoom::Actual
        } else {
            Zoom::Fit
        }
    }

    // --- file operations -----------------------------------------------------

    /// Native "open folder" dialog, then browse the picked folder.
    pub fn open_folder_dialog(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await else {
                return;
            };
            let path = folder.path().to_path_buf();
            let _ = this.update(cx, |this, cx| this.open_folder(path, cx));
        })
        .detach();
    }

    /// Copy the current image (with rotation/flip applied) as PNG.
    pub fn copy_image(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let request = DecodeRequest {
            path: entry.path,
            rotation: self.rotation,
            flip_horizontal: self.flip,
            max_dimension: None,
        };
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let image = decode::decode_flat(&request)?;
                    decode::to_png_bytes(&image)
                })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(bytes) => {
                    cx.write_to_clipboard(ClipboardItem::from(Image::from_bytes(
                        ImageFormat::Png,
                        bytes,
                    )));
                    this.show_toast("Copied to clipboard".into(), None, cx);
                }
                Err(err) => {
                    log::error!("copy failed: {err}");
                    this.show_toast("Copy failed".into(), None, cx);
                }
            });
        })
        .detach();
    }

    /// Move the current image to the trash and advance to the next one.
    pub fn move_to_trash(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let record = match trash::move_to_trash(&entry.path) {
            Ok(record) => record,
            Err(err) => {
                log::error!("trash failed: {err}");
                self.show_toast(format!("Could not move to trash: {err}").into(), None, cx);
                return;
            }
        };

        if let Some(library) = &mut self.library {
            if self.index < library.entries.len() {
                library.entries.remove(self.index);
            }
            self.index = self.index.min(library.entries.len().saturating_sub(1));
        }
        self.rotation = 0;
        self.flip = false;
        self.zoom = self.default_zoom();
        self.pan = gpui::Point::default();
        self.load_info(cx);
        self.show_toast("Moved to Trash".into(), Some(Undo::RestoreTrash(record)), cx);
        cx.notify();
    }

    /// Undo action from the toast: put a trashed file back in place.
    fn undo_trash(&mut self, record: TrashRecord, cx: &mut Context<Self>) {
        match trash::restore(&record) {
            Ok(()) => {
                if let Some(folder) = self.library_folder().map(PathBuf::from) {
                    self.open_folder_in(folder, Some(record.original), cx);
                }
                self.show_toast("Restored".into(), None, cx);
            }
            Err(err) => {
                log::error!("restore failed: {err}");
                self.show_toast(format!("Could not restore: {err}").into(), None, cx);
            }
        }
    }

    /// Dispatch a hamburger-menu entry.
    fn menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        match action {
            MenuAction::Open => self.open_folder_dialog(cx),
            MenuAction::OpenWith => {
                self.show_toast("Open With… is not implemented yet".into(), None, cx);
            }
            MenuAction::RotateLeft => self.rotate_counter_clockwise(cx),
            MenuAction::RotateRight => self.rotate_clockwise(cx),
            MenuAction::Flip => self.toggle_flip(cx),
            MenuAction::Copy => self.copy_image(cx),
            MenuAction::Trash => self.move_to_trash(cx),
            MenuAction::Shortcuts => self.open_dialog(Overlay::Shortcuts, cx),
            MenuAction::About => self.open_dialog(Overlay::About, cx),
            MenuAction::Fullscreen => {}
        }
        cx.notify();
    }

    fn show_toast(&mut self, message: SharedString, undo: Option<Undo>, cx: &mut Context<Self>) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        self.toast = Some(Toast { message, undo });
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            cx.background_executor().timer(TOAST_LINGER).await;
            let _ = this.update(cx, |this, cx| {
                if this.toast_seq == seq {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // --- async work ----------------------------------------------------------

    fn load_info(&mut self, cx: &mut Context<Self>) {
        self.info = None;
        let Some(path) = self.current().map(|entry| entry.path.clone()) else {
            self.info_task = None;
            return;
        };
        self.info_task = Some(cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let info = cx
                .background_executor()
                .spawn(async move { exif::load_info(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.info = Some(Arc::new(info));
                cx.notify();
            });
        }));
    }

    // --- rendering -----------------------------------------------------------

    fn render_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale_factor = window.scale_factor();
        self.window_handle = Some(window.window_handle());
        let theme = Theme::current(self.dark);
        let root = cx.entity();

        let info_width = if self.show_info { INFO_PANEL_WIDTH } else { 0.0 };
        let window_size = window.bounds().size;
        self.canvas_size = size(
            px((window_size.width.as_f32() - info_width).max(50.0)),
            px((window_size.height.as_f32() - TOOLBAR_HEIGHT).max(50.0)),
        );
        self.sync_zoom_slider(window, cx);

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(theme.window_bg))
            .text_color(rgb(theme.text))
            .child(self.render_toolbar(&root, theme))
            .child(
                div()
                    .flex_1()
                    .relative()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_canvas(window, cx, theme))
                    .child(if self.show_info {
                        self.render_info_panel(&root, theme).into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .when(self.menu_open || self.zoom_menu_open || self.zoom_slider_open, |this| {
                        // Click-away scrim behind the open popover.
                        let root = root.clone();
                        this.child(
                            div()
                                .id("rustyview-scrim")
                                .absolute()
                                .inset_0()
                                .on_click(move |_: &ClickEvent, _window, cx| {
                                    root.update(cx, |viewer, cx| viewer.close_popovers(cx));
                                }),
                        )
                    })
                    // Pills paint (and hit-test) above the scrim so they stay
                    // usable — and toggleable — while a popover is open.
                    .child(self.render_nav_pill(&root, theme))
                    .child(self.render_zoom_pill(&root, theme))
                    .when(self.menu_open, |this| {
                        let root = root.clone();
                        this.child(self.render_menu(&root, theme))
                    }),
            )
            .when_some(self.toast.as_ref(), |this, toast| {
                let root = root.clone();
                this.child(self.render_toast(&root, toast, theme))
            })
    }

    fn render_toolbar(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let name = self
            .current()
            .map(|entry| truncate_middle(&entry.file_name, TITLE_MAX_CHARS))
            .unwrap_or_else(|| "Rustyview".to_string());

        div()
            .h(px(TOOLBAR_HEIGHT))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .px_2()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(icon_button(
                        "open-folder",
                        root,
                        theme,
                        "folder-open",
                        TOOLBAR_ICON,
                        false,
                        false,
                        "Open folder (Ctrl+O)",
                        |root, _window, cx| root.update(cx, |viewer, cx| viewer.open_folder_dialog(cx)),
                    ))
                    .child(icon_button(
                        "fullscreen",
                        root,
                        theme,
                        "scan",
                        TOOLBAR_ICON,
                        false,
                        false,
                        "Fullscreen (F11)",
                        |_root, window, _cx| window.toggle_fullscreen(),
                    ))
                    .child(icon_button(
                        "theme",
                        root,
                        theme,
                        if self.dark { "moon" } else { "sun" },
                        TOOLBAR_ICON,
                        false,
                        false,
                        if self.dark {
                            "Switch to light theme"
                        } else {
                            "Switch to dark theme"
                        },
                        |root, _window, cx| root.update(cx, |viewer, cx| viewer.toggle_theme(cx)),
                    )),
            )
            .child(
                div()
                    .max_w(px(460.0))
                    .overflow_hidden()
                    .text_center()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(icon_button(
                        "rotate-ccw",
                        root,
                        theme,
                        "rotate-ccw",
                        TOOLBAR_ICON,
                        false,
                        false,
                        "Rotate left (Shift+R)",
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| {
                                viewer.rotate_counter_clockwise(cx)
                            });
                        },
                    ))
                    .child(icon_button(
                        "rotate-cw",
                        root,
                        theme,
                        "rotate-cw",
                        TOOLBAR_ICON,
                        false,
                        false,
                        "Rotate right (R)",
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| viewer.rotate_clockwise(cx));
                        },
                    ))
                    .child(icon_button(
                        "crop",
                        root,
                        theme,
                        "crop",
                        TOOLBAR_ICON,
                        false,
                        false,
                        "Crop (not yet implemented)",
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| {
                                viewer.show_toast("Editing is not implemented yet".into(), None, cx);
                            });
                        },
                    ))
                    .child(icon_button(
                        "info",
                        root,
                        theme,
                        "info",
                        TOOLBAR_ICON,
                        self.show_info,
                        false,
                        "Info panel (i)",
                        |root, _window, cx| root.update(cx, |viewer, cx| viewer.toggle_info(cx)),
                    ))
                    .child(icon_button(
                        "menu",
                        root,
                        theme,
                        "menu",
                        TOOLBAR_ICON,
                        self.menu_open,
                        false,
                        "Menu",
                        |root, _window, cx| root.update(cx, |viewer, cx| viewer.toggle_menu(cx)),
                    )),
            )
    }

    fn render_canvas(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .id("rustyview-canvas")
            .flex_1()
            .relative()
            .overflow_hidden()
            .bg(rgb(theme.canvas_bg))
            .track_focus(&self.focus_handle)
            .on_scroll(cx.listener(
                |this: &mut Viewer, event: &ScrollEvent, _window, cx| {
                    // Wheel away from the user (negative delta) zooms in. The
                    // step is exponential in the travelled distance, so the
                    // total zoom depends on how far the gesture moved, not on
                    // how many events the device emitted.
                    let dy = match &event.delta {
                        ScrollDelta::Pixels(delta) => delta.y.as_f32(),
                        ScrollDelta::Lines(delta) => delta.y * LINE_AS_PIXELS,
                    };
                    if dy == 0.0 {
                        return;
                    }
                    this.apply_zoom((-dy * ZOOM_PER_PIXEL).exp(), Some(event.position));
                    cx.notify();
                },
            ))
            .on_pinch(cx.listener(
                |this: &mut Viewer, event: &PinchEvent, _window, cx| {
                    // Fingers spreading (positive delta) zooms in. The scale
                    // delta is already proportional to finger movement, so it
                    // is applied as-is around the pinch centre.
                    if !matches!(event.phase, TouchPhase::Moved) {
                        return;
                    }
                    this.apply_zoom((1.0 + event.delta).clamp(0.25, 4.0), Some(event.position));
                    cx.notify();
                },
            ))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this: &mut Viewer, event: &MouseDownEvent, _window, _cx| {
                    this.drag = Some(DragState {
                        mouse_start: event.position,
                        pan_start: this.pan,
                    });
                }),
            )
            .on_mouse_move(cx.listener(|this: &mut Viewer, event: &MouseMoveEvent, _window, cx| {
                if let Some(drag) = &this.drag {
                    this.pan = drag.pan_start + (event.position - drag.mouse_start);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this: &mut Viewer, _event: &MouseUpEvent, _window, _cx| {
                    this.drag = None;
                }),
            )
            .child(self.render_image_content(window, cx, theme))
    }

    fn render_nav_pill(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        div()
            .absolute()
            .left(px(16.0))
            .bottom(px(16.0))
            .flex()
            .items_center()
            .rounded_lg()
            .bg(rgb(theme.card_bg))
            .border_1()
            .border_color(rgb(theme.card_border))
            .shadow_md()
            .child(icon_button(
                "prev",
                root,
                theme,
                "chevron-left",
                PILL_ICON,
                false,
                !self.has_previous(),
                "Previous image (←)",
                |root, _window, cx| {
                    root.update(cx, |viewer, cx| viewer.go_previous(cx));
                },
            ))
            .child(icon_button(
                "next",
                root,
                theme,
                "chevron-right",
                PILL_ICON,
                false,
                !self.has_next(),
                "Next image (→)",
                |root, _window, cx| {
                    root.update(cx, |viewer, cx| viewer.go_next(cx));
                },
            ))
    }

    fn render_zoom_pill(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        // The pill lives in the row above the click-away scrim (so it stays
        // interactive while a popover is open); with the info panel open the
        // canvas ends at the panel edge, hence the offset.
        let right = if self.show_info {
            INFO_PANEL_WIDTH + 16.0
        } else {
            16.0
        };
        // Expansion progress, smoothstepped for the open/close animation.
        let anim = self.zoom_slider_anim;
        let eased = anim * anim * (3.0 - 2.0 * anim);
        let slider_shown = self.zoom_slider_open || eased > 0.001;
        div()
            .absolute()
            .right(px(right))
            .bottom(px(16.0))
            .flex()
            .items_center()
            .rounded_lg()
            .bg(rgb(theme.card_bg))
            .border_1()
            .border_color(rgb(theme.card_border))
            .shadow_md()
            .child(icon_button(
                "zoom-in",
                root,
                theme,
                "zoom-in",
                PILL_ICON,
                self.zoom_slider_open,
                false,
                "Zoom slider",
                |root, _window, cx| root.update(cx, |viewer, cx| viewer.toggle_zoom_slider(cx)),
            ))
            .when(slider_shown, |this| {
                // Fixed-width inner content inside a clipping wrapper whose
                // width follows the animation: the slider slides open/closed.
                this.child(
                    div()
                        .w(px(209.0 * eased))
                        .opacity(eased)
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .child(div().w(px(1.0)).h(px(20.0)).bg(rgb(theme.divider)))
                        .child(
                            div()
                                .w(px(150.0))
                                .flex()
                                .items_center()
                                .child(
                                    Slider::new(&self.zoom_slider)
                                        .flex_1()
                                        .bg(rgb(theme.accent))
                                        .text_color(rgb(theme.accent_text))
                                        .rounded(px(4.0)),
                                ),
                        )
                        .child(
                            div()
                                .w(px(58.0))
                                .text_sm()
                                .whitespace_nowrap()
                                .text_color(rgb(theme.text_muted))
                                .child(format!(
                                    "{}%",
                                    (self.current_zoom_level() * 100.0).round() as i32
                                )),
                        ),
                )
            })
            .child(div().w(px(1.0)).h(px(20.0)).bg(rgb(theme.divider)))
            .child(icon_button(
                "zoom-menu",
                root,
                theme,
                "chevron-down",
                PILL_ICON,
                self.zoom_menu_open,
                false,
                "Zoom options",
                |root, _window, cx| root.update(cx, |viewer, cx| viewer.toggle_zoom_menu(cx)),
            ))
            .when(self.zoom_menu_open, |this| {
                let root = root.clone();
                this.child(
                    div()
                        .absolute()
                        .right(px(0.0))
                        .bottom(px(PILL_BUTTON + 8.0))
                        .w(px(170.0))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .p_1()
                        .rounded_lg()
                        .bg(rgb(theme.menu_bg))
                        .border_1()
                        .border_color(rgb(theme.card_border))
                        .shadow_lg()
                        .child(zoom_item(&root, theme, "zoom-in", "Zoom In", Some("+"), ZoomMenuItem::In))
                        .child(zoom_item(
                            &root,
                            theme,
                            "zoom-out",
                            "Zoom Out",
                            Some("-"),
                            ZoomMenuItem::Out,
                        ))
                        .child(zoom_item(
                            &root,
                            theme,
                            "scan",
                            "Actual Size",
                            Some("0"),
                            ZoomMenuItem::Actual,
                        ))
                        .child(zoom_item(
                            &root,
                            theme,
                            "maximize",
                            "Fit to Window",
                            Some("f"),
                            ZoomMenuItem::Fit,
                        )),
                )
            })
    }

    fn render_menu(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        div()
            .absolute()
            .top(px(4.0))
            .right(px(8.0))
            .w(px(250.0))
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .rounded_xl()
            .bg(rgb(theme.menu_bg))
            .border_1()
            .border_color(rgb(theme.card_border))
            .shadow_lg()
            .child(menu_item(
                root,
                theme,
                "folder-open",
                "Open…",
                Some("Ctrl+O"),
                MenuAction::Open,
            ))
            .child(menu_item(
                root,
                theme,
                "external-link",
                "Open With…",
                None,
                MenuAction::OpenWith,
            ))
            .child(menu_divider(theme))
            .child(menu_item(
                root,
                theme,
                "rotate-ccw",
                "Rotate Left",
                Some("Shift+R"),
                MenuAction::RotateLeft,
            ))
            .child(menu_item(
                root,
                theme,
                "rotate-cw",
                "Rotate Right",
                Some("R"),
                MenuAction::RotateRight,
            ))
            .child(menu_item(
                root,
                theme,
                "flip-horizontal",
                "Flip Horizontally",
                None,
                MenuAction::Flip,
            ))
            .child(menu_divider(theme))
            .child(menu_item(
                root,
                theme,
                "copy",
                "Copy",
                Some("Ctrl+C"),
                MenuAction::Copy,
            ))
            .child(menu_item(
                root,
                theme,
                "trash",
                "Move to Trash",
                Some("Del"),
                MenuAction::Trash,
            ))
            .child(menu_divider(theme))
            .child(menu_item(
                root,
                theme,
                "maximize",
                "Fullscreen",
                Some("F11"),
                MenuAction::Fullscreen,
            ))
            .child(menu_item(
                root,
                theme,
                "keyboard",
                "Keyboard Shortcuts",
                None,
                MenuAction::Shortcuts,
            ))
            .child(menu_item(
                root,
                theme,
                "info",
                "About Rustyview",
                None,
                MenuAction::About,
            ))
    }

    fn render_toast(
        &self,
        root: &Entity<Viewer>,
        toast: &Toast,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .absolute()
            .bottom(px(16.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(theme.card_bg))
                    .border_1()
                    .border_color(rgb(theme.card_border))
                    .shadow_lg()
                    .child(div().text_sm().child(toast.message.clone()))
                    .when_some(toast.undo.clone(), move |this, undo| {
                        let root = root.clone();
                        this.child(
                            div()
                                .id("rustyview-undo")
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(rgb(theme.menu_hover))
                                .cursor_pointer()
                                .text_sm()
                                .child("Undo")
                                .on_click(move |_: &ClickEvent, _window, cx| {
                                    root.update(cx, |viewer, cx| match undo.clone() {
                                        Undo::RestoreTrash(record) => viewer.undo_trash(record, cx),
                                    });
                                }),
                        )
                    }),
            )
    }

    fn render_image_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        theme: &Theme,
    ) -> AnyElement {
        let Some(entry) = self.current().cloned() else {
            return if self.scanning.is_some() {
                self.render_scan_state(theme).into_any_element()
            } else {
                self.render_empty_state(theme).into_any_element()
            };
        };

        let request = DecodeRequest {
            path: entry.path,
            rotation: self.rotation,
            flip_horizontal: self.flip,
            max_dimension: None,
        };

        match window.use_asset::<decode::ImageAsset>(&request, cx) {
            Some(Ok(render_image)) => {
                let image_size = render_image.size(0);
                let scale = self.scale_factor.max(0.01);
                let image_width = image_size.width.0 as f32 / scale;
                let image_height = image_size.height.0 as f32 / scale;
                self.decoded_logical_size = Some((image_width, image_height));

                let level = match self.zoom {
                    Zoom::Fit => (self.canvas_size.width.as_f32() / image_width)
                        .min(self.canvas_size.height.as_f32() / image_height),
                    Zoom::Actual => 1.0,
                    Zoom::Level(level) => level,
                };

                let display_width = px(image_width * level);
                let display_height = px(image_height * level);
                let left = (self.canvas_size.width.as_f32() - display_width.as_f32()) / 2.0
                    + self.pan.x.as_f32();
                let top = (self.canvas_size.height.as_f32() - display_height.as_f32()) / 2.0
                    + self.pan.y.as_f32();

                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(display_width)
                    .h(display_height)
                    .child(img(render_image).object_fit(ObjectFit::Fill).size_full())
                    .into_any_element()
            }
            Some(Err(error)) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_color(rgb(0xe06c75))
                .child(div().text_sm().child(format!("Failed to load image:\n{error}")))
                .into_any_element(),
            None => self.render_loading().into_any_element(),
        }
    }

    fn render_loading(&self) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(180.0))
                    .h(px(6.0))
                    .rounded_full()
                    .with_animation(
                        "rustyview-loading",
                        gpui::Animation::new(Duration::from_secs(2))
                            .repeat()
                            .with_easing(gpui::pulsating_between(0.1, 0.5)),
                        |this, delta| this.bg(gpui::white().opacity(delta)),
                    ),
            )
    }

    /// Shown while the folder scan runs in the background.
    fn render_scan_state(&self, theme: &Theme) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(rgb(theme.text_muted))
            .child(div().text_lg().child("Scanning folder…"))
            .child(self.render_loading())
    }

    fn render_empty_state(&self, theme: &Theme) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(rgb(theme.text_muted))
            .child(div().text_lg().child("No image selected"))
            .child(
                div()
                    .text_sm()
                    .child("Open a folder with Ctrl+O, or run `rustyview /path/to/photos`"),
            )
    }

    fn render_info_panel(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let folder = self.library.as_ref().map(|library| {
            library
                .folder
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| library.folder.to_string_lossy().to_string())
        });
        let entry = self.current();
        let dimensions = entry
            .and_then(|entry| entry.dimensions)
            .map(|(width, height)| format!("{width} × {height}"))
            .unwrap_or_else(|| "—".to_string());
        let transparent = self
            .info
            .as_ref()
            .map(|info| info.transparent)
            .unwrap_or(false);
        let format = entry
            .map(|entry| library::format_label(&entry.path))
            .unwrap_or_else(|| "—".to_string());
        let format = if transparent {
            format!("{format}, Transparent")
        } else {
            format
        };
        let dpi = self
            .info
            .as_ref()
            .and_then(|info| info.dpi.clone());
        let file_size = self
            .info
            .as_ref()
            .and_then(|info| info.file_size.clone())
            .unwrap_or_else(|| "—".to_string());
        let created = self
            .info
            .as_ref()
            .and_then(|info| info.created.clone())
            .unwrap_or_else(|| "—".to_string());
        let modified = self
            .info
            .as_ref()
            .and_then(|info| info.modified.clone())
            .unwrap_or_else(|| "—".to_string());
        let exif_fields = self
            .info
            .as_ref()
            .map(|info| info.exif_fields.clone())
            .unwrap_or_default();

        // Custom auto-hiding scrollbar: gpui draws no visible scrollbar for
        // overflow areas, so the thumb is drawn from the scroll handle and
        // only shown while the pointer is over the panel.
        let max_offset = self.info_scroll.max_offset().y.as_f32();
        let viewport = self.info_scroll.bounds().size.height.as_f32();
        let thumb = (max_offset > 1.0 && viewport > 0.0 && self.info_bar_hover).then(|| {
            let thumb_h =
                (viewport * viewport / (viewport + max_offset)).clamp(28.0, viewport);
            // Scroll offsets are negative (0 at top, -max at bottom).
            let scrolled = -self.info_scroll.offset().y.as_f32();
            let thumb_top = (scrolled / max_offset) * (viewport - thumb_h);
            (thumb_top, thumb_h)
        });

        let hover_root = root.clone();
        div()
            .id("rustyview-info-panel")
            .w(px(INFO_PANEL_WIDTH))
            .flex_none()
            .relative()
            // overflow_hidden also zeroes the flex item's automatic minimum
            // size, so the panel keeps the row's height and the inner scroll
            // container is what overflows (and thus scrollable).
            .overflow_hidden()
            .bg(rgb(theme.window_bg))
            .border_l_1()
            .border_color(rgb(theme.divider))
            .on_hover(move |hovered, _window, cx| {
                hover_root.update(cx, |viewer, cx| {
                    viewer.info_bar_hover = *hovered;
                    cx.notify();
                });
            })
            .child(
                div()
                    .id("rustyview-info-scroll")
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_3()
                    .overflow_y_scroll()
                    .track_scroll(&self.info_scroll)
                    .when_some(folder, |this, folder| {
                        this.child(
                            info_card(theme)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(info_row(theme, "Folder", folder))
                                .child(icon_svg("folder", theme.text_muted, MENU_ICON)),
                        )
                    })
                    .child(
                        info_card(theme)
                            .flex()
                            .flex_col()
                            .child(info_row(theme, "Image Size", dimensions))
                            .when_some(dpi, |this, dpi| {
                                this.child(info_divider(theme))
                                    .child(info_row(theme, "DPI", dpi))
                            })
                            .child(info_divider(theme))
                            .child(info_row(theme, "Image Format", format))
                            .child(info_divider(theme))
                            .child(info_row(theme, "File Size", file_size)),
                    )
                    .child(
                        info_card(theme)
                            .flex()
                            .flex_col()
                            .child(info_row(theme, "File Created", created))
                            .child(info_divider(theme))
                            .child(info_row(theme, "File Modified", modified)),
                    )
                    .when(!exif_fields.is_empty(), |this| {
                        // NB: rows are appended with child() in a loop. A
                        // children(iterator) call here made gpui drop the
                        // whole card from the laid-out tree.
                        let mut card = info_card(theme).flex().flex_col().gap_2();
                        card = card.child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme.text_muted))
                                .child("Details"),
                        );
                        for (label, value) in &exif_fields {
                            card = card.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(theme.text_muted))
                                            .child(label.clone()),
                                    )
                                    .child(div().text_sm().child(value.clone())),
                            );
                        }
                        this.child(card)
                    })
                    .when(self.library.is_none(), |this| {
                        this.child(info_card(theme).child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme.text_muted))
                                .child("Open a folder with Ctrl+O to browse images."),
                        ))
                    }),
            )
            .when_some(thumb, |this, (top, height)| {
                this.child(
                    div()
                        .absolute()
                        .right(px(3.0))
                        .top(px(top))
                        .w(px(5.0))
                        .h(px(height))
                        .rounded_full()
                        .bg(rgb(theme.text_muted))
                        .opacity(0.55),
                )
            })
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_view(window, cx)
    }
}

// --- small building blocks ---------------------------------------------------

/// Square icon button with hover/active background, used in toolbar and pills.
/// Content of a dialog window ([`Viewer::open_dialog`]): fully opaque,
/// dismissed with Esc, the titlebar close button or the inline Close button.
struct DialogView {
    kind: Overlay,
    dark: bool,
}

impl Render for DialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(self.dark);
        let title = match self.kind {
            Overlay::Shortcuts => "Keyboard Shortcuts",
            Overlay::About => "About Rustyview",
        };
        let focus_handle = cx.focus_handle();
        let close = div()
            .id("rustyview-dialog-close")
            .w(px(28.0))
            .h(px(28.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme.hover)))
            .child(icon_svg("x", theme.text, PILL_ICON))
            .on_click(|_: &ClickEvent, window, _cx| window.remove_window());

        div()
            .id("rustyview-dialog")
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(theme.window_bg))
            .text_color(rgb(theme.text))
            .track_focus(&focus_handle)
            .on_key_down(|event: &KeyDownEvent, window, _cx| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(gpui::FontWeight::MEDIUM).child(title))
                    .child(close),
            )
            .child(match self.kind {
                Overlay::Shortcuts => render_shortcut_table(theme).into_any_element(),
                Overlay::About => render_about(theme).into_any_element(),
            })
    }
}

#[allow(clippy::too_many_arguments)]
fn icon_button(
    id: &'static str,
    root: &Entity<Viewer>,
    theme: &Theme,
    icon: &str,
    icon_size: f32,
    active: bool,
    disabled: bool,
    tooltip: &str,
    on_click: impl Fn(&Entity<Viewer>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let root = root.clone();
    let tooltip_bg = theme.text;
    let tooltip_fg = theme.window_bg;
    let tooltip_text = tooltip.to_string();
    div()
        .id(id)
        .w(px(32.0))
        .h(px(32.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .when(!disabled, |style| style.cursor_pointer())
        .tooltip(move |_window, cx| {
            let label = TooltipLabel {
                text: tooltip_text.clone(),
                bg: tooltip_bg,
                fg: tooltip_fg,
            };
            cx.new(|_| label).into()
        })
        .when(active, |style| style.bg(rgb(theme.active)))
        .when(!disabled, move |style| {
            style.hover(|style| style.bg(rgb(if active { theme.active } else { theme.hover })))
        })
        .child(icon_svg(
            icon,
            if disabled { theme.text_muted } else { theme.text },
            icon_size,
        ))
        .when(!disabled, move |style| {
            style.on_click(move |_: &ClickEvent, window, cx| on_click(&root, window, cx))
        })
}

/// Floating label gpui's native tooltip shows while a button is hovered.
/// Inverted colours keep it readable in both themes.
struct TooltipLabel {
    text: String,
    bg: u32,
    fg: u32,
}

impl Render for TooltipLabel {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.0))
            .bg(rgb(self.bg))
            .text_color(rgb(self.fg))
            .text_sm()
            .child(self.text.clone())
    }
}

/// One inline SVG icon, tinted and sized. gpui paints SVGs using the
/// element's text color and lays it out at its styled size.
fn icon_svg(name: &str, color: u32, size: f32) -> impl IntoElement {
    let data = icons::svg(name, color, size.round() as u32);
    svg()
        .w(px(size))
        .h(px(size))
        .text_color(rgb(color))
        .data(data.as_bytes())
}

fn menu_item(
    root: &Entity<Viewer>,
    theme: &Theme,
    icon: &str,
    label: &str,
    shortcut: Option<&str>,
    action: MenuAction,
) -> impl IntoElement {
    let root = root.clone();
    menu_row(theme, icon, label, shortcut, move |window, cx| match action {
        MenuAction::Fullscreen => window.toggle_fullscreen(),
        _ => root.update(cx, |viewer, cx| viewer.menu_action(action, cx)),
    })
}

fn zoom_item(
    root: &Entity<Viewer>,
    theme: &Theme,
    icon: &str,
    label: &str,
    shortcut: Option<&str>,
    item: ZoomMenuItem,
) -> impl IntoElement {
    let root = root.clone();
    menu_row(theme, icon, label, shortcut, move |_window, cx| {
        root.update(cx, |viewer, cx| match item {
            ZoomMenuItem::In => viewer.zoom_in(cx),
            ZoomMenuItem::Out => viewer.zoom_out(cx),
            ZoomMenuItem::Actual => viewer.zoom_actual(cx),
            ZoomMenuItem::Fit => viewer.zoom_fit(cx),
        });
    })
}

fn menu_row(
    theme: &Theme,
    icon: &str,
    label: &str,
    shortcut: Option<&str>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(format!("rustyview-menu-item-{label}"))
        .px_2()
        .py_1p5()
        .rounded_md()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(theme.menu_hover)))
        .child(icon_svg(icon, theme.text, MENU_ICON))
        .child(div().flex_1().text_sm().child(label.to_string()))
        .when_some(shortcut, |this, shortcut| {
            this.child(div().text_sm().text_color(rgb(theme.text_muted)).child(shortcut.to_string()))
        })
        .on_click(move |_: &ClickEvent, window, cx| on_click(window, cx))
}

fn menu_divider(theme: &Theme) -> impl IntoElement {
    div().h(px(1.0)).bg(rgb(theme.divider)).mx_1().my_0p5()
}

fn info_card(theme: &Theme) -> gpui::Div {
    div()
        .rounded_lg()
        .bg(rgb(theme.card_bg))
        .border_1()
        .border_color(rgb(theme.card_border))
        .p_3()
}

fn info_row(theme: &Theme, label: &str, value: String) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme.text_muted))
                .child(label.to_string()),
        )
        .child(div().text_sm().child(value))
}

fn info_divider(theme: &Theme) -> impl IntoElement {
    div().h(px(1.0)).bg(rgb(theme.divider)).my_2()
}

fn render_shortcut_table(theme: &Theme) -> impl IntoElement {
    const SHORTCUTS: [(&str, &str); 14] = [
        ("→ ↓ space PageDown", "Next image"),
        ("← ↑ PageUp", "Previous image"),
        ("+ =", "Zoom in"),
        ("-", "Zoom out"),
        ("0", "Actual size"),
        ("f", "Fit to window"),
        ("r / Shift+R", "Rotate right / left"),
        ("s", "Slideshow"),
        ("i", "Info panel"),
        ("Ctrl+C", "Copy image"),
        ("Del", "Move to trash"),
        ("F11", "Fullscreen"),
        ("Ctrl+O", "Open folder"),
        ("Ctrl+Q", "Quit"),
    ];
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .children(SHORTCUTS.into_iter().map(|(keys, action)| {
            div()
                .flex()
                .flex_row()
                .justify_between()
                .gap_2()
                .child(div().text_sm().child(keys))
                .child(div().text_sm().text_color(rgb(theme.text_muted)).child(action))
        }))
}

fn render_about(theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().font_weight(gpui::FontWeight::MEDIUM).child("Rustyview 0.1.0"))
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme.text_muted))
                .child("A pure-Rust image viewer inspired by the GNOME Image Viewer."),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme.text_muted))
                .child("Built with gpui, image and kamadak-exif — no C++ involved."),
        )
}

/// Middle ellipsis, like the mockup's "Mountain lake, earl…orning.jpg".
fn truncate_middle(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    let keep = max_chars - 1; // room for the ellipsis
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let prefix: String = name.chars().take(head).collect();
    let suffix: String = name.chars().skip(count - tail).collect();
    format!("{prefix}…{suffix}")
}
/// Everything [`pan_for_anchor`] needs, grouped to keep the signature small.
#[derive(Clone, Copy)]
struct AnchorGeometry {
    canvas_w: f32,
    canvas_h: f32,
    pan_x: f32,
    pan_y: f32,
    image_w: f32,
    image_h: f32,
    old_level: f32,
    new_level: f32,
    anchor_x: f32,
    anchor_y: f32,
}

/// Pan offset that keeps the image point under the anchor (canvas-local
/// coordinates) fixed on screen while the zoom level changes from `old_level`
/// to `new_level`.
fn pan_for_anchor(g: &AnchorGeometry) -> gpui::Point<gpui::Pixels> {
    let left = (g.canvas_w - g.image_w * g.old_level) / 2.0 + g.pan_x;
    let top = (g.canvas_h - g.image_h * g.old_level) / 2.0 + g.pan_y;
    let ux = (g.anchor_x - left) / g.old_level;
    let uy = (g.anchor_y - top) / g.old_level;
    gpui::point(
        px(g.anchor_x - ux * g.new_level - (g.canvas_w - g.image_w * g.new_level) / 2.0),
        px(g.anchor_y - uy * g.new_level - (g.canvas_h - g.image_h * g.new_level) / 2.0),
    )
}

#[cfg(test)]
mod tests {
    use super::{AnchorGeometry, pan_for_anchor};

    #[test]
    fn anchor_stays_fixed_across_zoom() {
        let base = AnchorGeometry {
            canvas_w: 800.0,
            canvas_h: 600.0,
            pan_x: 37.0,
            pan_y: -12.0,
            image_w: 100.0,
            image_h: 100.0,
            old_level: 1.0,
            new_level: 2.0,
            anchor_x: 555.0,
            anchor_y: 213.0,
        };

        for &(old_level, new_level) in
            &[(1.0, 2.0), (0.5, 3.7), (4.0, 4.0 / 3.0), (2.0, 0.3)]
        {
            let g = AnchorGeometry {
                old_level,
                new_level,
                ..base
            };
            let new_pan = pan_for_anchor(&g);

            // Image-space point under the anchor before the zoom ...
            let left = (g.canvas_w - g.image_w * old_level) / 2.0 + g.pan_x;
            let top = (g.canvas_h - g.image_h * old_level) / 2.0 + g.pan_y;
            let (ux, uy) = ((g.anchor_x - left) / old_level, (g.anchor_y - top) / old_level);

            // ... is still under the anchor afterwards.
            let left =
                (g.canvas_w - g.image_w * new_level) / 2.0 + new_pan.x.as_f32();
            let top =
                (g.canvas_h - g.image_h * new_level) / 2.0 + new_pan.y.as_f32();
            assert!(
                ((g.anchor_x - left) / new_level - ux).abs() < 1e-3,
                "anchor x drifted for {old_level} -> {new_level}"
            );
            assert!(
                ((g.anchor_y - top) / new_level - uy).abs() < 1e-3,
                "anchor y drifted for {old_level} -> {new_level}"
            );
        }
    }
}

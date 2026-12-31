//! The viewer window: toolbar, image canvas with floating pills, card-style
//! info panel, hamburger menu and toast — the layout from the GUI mockup.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    canvas, div, img, prelude::*, px, rgb, size, svg, AnimationExt, AnyElement, AnyWindowHandle,
    App, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, Image, ImageFormat,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PinchEvent, ScrollDelta, ScrollEvent,
    SharedString, Size, Subscription, Task, TouchPhase, Window,
};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, ValueMapping};
use image::RgbaImage;

use crate::crop::{self, CropRect, CropState, Handle as CropHandle, Ratio};
use crate::decode::{self, DecodeRequest};
use crate::exif::{self, ImageInfo};
use crate::icons;
use crate::library::{self, ImageEntry, Library};
use crate::open_with;
use crate::settings::Settings;
use crate::theme::Theme;
use crate::trash::{self, TrashRecord};
use crate::update::{self, InstallMethod, LatestRelease};
use crate::wallpaper;

const TOOLBAR_HEIGHT: f32 = 44.0;
const INFO_PANEL_WIDTH: f32 = 300.0;
const PILL_BUTTON: f32 = 36.0;
const TOOLBAR_ICON: f32 = 18.0;
const PILL_ICON: f32 = 16.0;
const MENU_ICON: f32 = 16.0;
/// Size app icons are rasterized to for the Open With menu.
const OPEN_WITH_ICON_PX: u32 = 64;
/// Width of the Open With submenu panel.
const OPEN_WITH_WIDTH: f32 = 240.0;
/// Width of the hamburger menu panel (the submenu sits just left of it).
const MENU_WIDTH: f32 = 250.0;
const TITLE_MAX_CHARS: usize = 48;
const SLIDESHOW_INTERVAL: Duration = Duration::from_secs(5);
const TOAST_LINGER: Duration = Duration::from_secs(5);
/// The update toast carries a button — give it time to be clicked.
const UPDATE_TOAST_LINGER: Duration = Duration::from_secs(12);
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
    SetAsWallpaper,
    Trash,
    Fullscreen,
    Shortcuts,
    CheckForUpdates,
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

/// Dialogs opened from the hamburger menu, shown as in-window modals.
#[derive(Clone, Copy, PartialEq)]
pub enum Overlay {
    Shortcuts,
    About,
}

struct DragState {
    mouse_start: gpui::Point<gpui::Pixels>,
    pan_start: gpui::Point<gpui::Pixels>,
}

/// Pointer gesture in crop mode.
#[derive(Clone, Copy)]
enum CropDrag {
    /// Dragging the whole rectangle; grabbed this far into it (image space).
    Move { grab_x: f32, grab_y: f32 },
    /// Dragging one of the rectangle's handles.
    Resize(CropHandle),
    /// Drawing a new selection from this image-space point.
    New { start: (f32, f32) },
}

/// Screen geometry of the displayed image (canvas-local coordinates plus
/// screen pixels per image pixel); lets crop drags map into image space.
#[derive(Clone, Copy, Default)]
struct CropScreen {
    left: f32,
    top: f32,
    scale: f32,
}

/// A transient message at the bottom of the window, optionally with an
/// action button.
struct Toast {
    message: SharedString,
    action: Option<ToastAction>,
}

/// The button a toast can carry.
#[derive(Clone)]
enum ToastAction {
    RestoreTrash(TrashRecord),
    /// Starts the pending update; the toast lingers longer so the button
    /// is actually clickable.
    Update,
}

/// Everything about an available update the UI needs.
#[derive(Clone)]
struct AvailableUpdate {
    release: LatestRelease,
    method: InstallMethod,
}

/// State of the update check and install, shown in the About dialog and
/// driving the toast.
enum UpdateState {
    /// Nothing checked yet — the check is disabled, or a failed check is
    /// inside its quiet period.
    Idle,
    /// A check is running.
    Checking,
    /// The installed version is the newest known.
    UpToDate,
    /// A newer release exists.
    Available(AvailableUpdate),
    /// The check failed; the message shows in the About dialog.
    Failed(String),
    /// An update is downloading/installing.
    Installing,
    /// The update finished; a restart brings in the new version.
    Installed,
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
    /// The Open With submenu is expanded beside the hamburger menu.
    open_with_open: bool,
    /// Applications shown in the Open With submenu, with rasterized icons.
    open_with_apps: Vec<OpenWithApp>,
    /// MIME type the cached `open_with_apps` list belongs to.
    open_with_mime: Option<String>,
    /// MIME type currently being scanned for applications.
    open_with_loading: Option<String>,
    open_with_task: Option<Task<()>>,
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
    /// State of the GitHub update check / install (About dialog + toast).
    update: UpdateState,
    /// Tracks the info panel scroll; drives the custom auto-hiding scrollbar.
    info_scroll: gpui::ScrollHandle,
    /// Whether the pointer is over the info panel (shows its scrollbar).
    info_bar_hover: bool,
    /// Crop editing mode; `Some` while the crop panel is open.
    crop: Option<CropState>,
    /// Pointer gesture in crop mode.
    crop_drag: Option<CropDrag>,
    /// Screen geometry of the displayed image, for crop hit-testing.
    crop_screen: Option<CropScreen>,
    /// Bumped on every overwrite-save so the decode cache drops old pixels.
    decode_generation: u64,
    /// The Save dropdown in the crop panel is open.
    save_menu_open: bool,
    /// The "save changes?" confirmation is open over the crop editor.
    crop_prompt: bool,
    /// An in-window modal dialog (shortcuts, about) covers the viewer.
    dialog: Option<Overlay>,
    /// In-editor working pixels after an applied crop. The file on disk is
    /// untouched until an explicit save; this only lives for the session.
    applied: Option<AppliedEdit>,
    /// The rotation/flip combination currently transforming in the
    /// background, so repeated frames don't spawn duplicate tasks.
    transform_pending: Option<TransformKey>,
    /// Bounded recent cache of transformed display pixels: rotating or
    /// flipping is an in-memory rearrangement of the once-decoded file,
    /// never another disk decode. Most recent first.
    transforms: Vec<(TransformKey, Arc<gpui::RenderImage>)>,
}

/// Cache key for transformed display pixels: file, decode generation,
/// whether the base is an applied crop's pixels, and the transform.
type TransformKey = (PathBuf, u64, bool, u16, bool, bool);

/// How many transformed display results to keep around.
const MAX_TRANSFORMS: usize = 4;

/// Pixels produced by an applied crop: the gpui render image for display
/// and the RGBA buffer the save pipeline writes from.
struct AppliedEdit {
    render: Arc<gpui::RenderImage>,
    buffer: RgbaImage,
}

/// One row of the Open With submenu: the desktop entry and its rasterized
/// icon, when the icon theme lookup found one.
struct OpenWithApp {
    entry: open_with::AppEntry,
    icon: Option<Arc<gpui::RenderImage>>,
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
        let zoom_slider_sub =
            cx.subscribe(&zoom_slider, |this, _entity, event: &SliderEvent, cx| {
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
            open_with_open: false,
            open_with_apps: Vec::new(),
            open_with_mime: None,
            open_with_loading: None,
            open_with_task: None,
            zoom_menu_open: false,
            zoom_slider,
            zoom_slider_sub,
            zoom_slider_open: false,
            zoom_slider_anim: 0.0,
            zoom_slider_anim_task: None,
            toast: None,
            toast_seq: 0,
            update: UpdateState::Idle,
            info_scroll: gpui::ScrollHandle::new(),
            info_bar_hover: false,
            crop: None,
            crop_drag: None,
            crop_screen: None,
            decode_generation: 0,
            save_menu_open: false,
            crop_prompt: false,
            dialog: None,
            applied: None,
            transform_pending: None,
            transforms: Vec::new(),
        };
        // Update check: silent unless something is wrong or a new version
        // exists. The test suite sets RUSTYVIEW_NO_UPDATE_CHECK so headless
        // runs never reach the network.
        if std::env::var_os("RUSTYVIEW_NO_UPDATE_CHECK").is_none() {
            this.startup_update_check(cx);
        }
        if let Some(path) = initial {
            this.open_path(path, cx);
        }
        this
    }

    /// Launch-time update check: a fresh cached "up to date" needs no
    /// network at all, a fresh failed check stays quiet, and anything else
    /// (missing, stale, or a cached newer version — whose release assets
    /// the Update button needs) triggers a fetch.
    fn startup_update_check(&mut self, cx: &mut Context<Self>) {
        if let Some(cache) = update::load_cache().filter(update::cache_is_fresh) {
            match cache.latest_tag {
                None => {}
                Some(tag) if !update::tag_is_newer(&tag) => self.update = UpdateState::UpToDate,
                Some(_) => self.refresh_update_info(cx, false),
            }
            return;
        }
        self.refresh_update_info(cx, false);
    }

    /// Check GitHub for a newer release on a background thread. `manual`
    /// is true when the user asked via the menu: then the outcome is
    /// announced with a toast even when nothing is wrong; at launch only a
    /// found update speaks up.
    fn refresh_update_info(&mut self, cx: &mut Context<Self>, manual: bool) {
        if matches!(self.update, UpdateState::Checking | UpdateState::Installing) {
            return;
        }
        self.update = UpdateState::Checking;
        cx.notify();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let (result, method) = cx
                .background_executor()
                .spawn(async move { (update::fetch_latest(), update::detect_install_method()) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                match result {
                    Ok(release) => {
                        update::save_cache(Some(&release.tag_name));
                        let tag = release.tag_name.clone();
                        if update::release_is_newer(&release) {
                            viewer.update =
                                UpdateState::Available(AvailableUpdate { release, method });
                            viewer.show_toast(
                                format!("Rustyview {tag} is available").into(),
                                Some(ToastAction::Update),
                                cx,
                            );
                        } else {
                            viewer.update = UpdateState::UpToDate;
                            if manual {
                                viewer.show_toast(
                                    format!("You are up to date ({})", env!("CARGO_PKG_VERSION"))
                                        .into(),
                                    None,
                                    cx,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        update::save_cache(None);
                        viewer.update = UpdateState::Failed(err.clone());
                        log::warn!("update check failed: {err}");
                        if manual {
                            viewer.show_toast(
                                format!("Update check failed: {err}").into(),
                                None,
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Install the available update: flatpak in place, native packages via
    /// download + pkexec, or the release page when nothing fits.
    fn start_update(&mut self, cx: &mut Context<Self>) {
        let info = match &self.update {
            UpdateState::Available(info) => info.clone(),
            _ => return,
        };
        if info.method == InstallMethod::Unknown {
            self.open_release_page(cx);
            return;
        }
        self.update = UpdateState::Installing;
        cx.notify();
        let release = info.release.clone();
        let method = info.method.clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { update::perform_update(&release, &method) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                match result {
                    Ok(message) => {
                        viewer.update = UpdateState::Installed;
                        viewer.show_toast(message.into(), None, cx);
                    }
                    Err(err) => {
                        // Back to clickable, with the failure explained.
                        viewer.update = UpdateState::Available(info);
                        viewer.show_toast(format!("Update failed: {err}").into(), None, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open the GitHub release page in the browser — the fallback when no
    /// package path fits this system.
    fn open_release_page(&mut self, cx: &mut Context<Self>) {
        let url = match &self.update {
            UpdateState::Available(info) => info.release.html_url.clone(),
            _ => "https://github.com/TomAn-Ydx/Rustyview/releases/latest".to_string(),
        };
        if let Err(err) = update::open_url(&url) {
            self.show_toast(format!("Could not open a browser: {err}").into(), None, cx);
        }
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
        self.crop = None;
        self.crop_drag = None;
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
        self.prefetch_neighbours(cx);
        cx.notify();
    }

    /// Start decoding the images on either side of the current one in the
    /// background. gpui caches asset results per [`DecodeRequest`], so when
    /// the user navigates, the neighbour is usually already decoded and
    /// renders at once instead of paying a cold decode behind the spinner.
    /// Non-blocking: [`gpui::App::fetch_asset`] returns `None` while a load
    /// is still in flight and caches the result for whoever asks later.
    /// The requests mirror the ones the render path issues (untransformed,
    /// full size), so a prefetch lands in exactly the cache slot the render
    /// looks up.
    fn prefetch_neighbours(&self, cx: &mut Context<Self>) {
        let Some(library) = &self.library else {
            return;
        };
        let next = (self.index + 1 < library.entries.len()).then(|| self.index + 1);
        for index in [self.index.checked_sub(1), next].into_iter().flatten() {
            let Some(entry) = library.entries.get(index) else {
                continue;
            };
            let request = DecodeRequest {
                path: entry.path.clone(),
                rotation: 0,
                flip_horizontal: false,
                flip_vertical: false,
                max_dimension: None,
                generation: self.decode_generation,
            };
            cx.fetch_asset::<decode::ImageAsset>(&request);
        }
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
        self.library
            .as_ref()
            .map(|library| library.folder.as_path())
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
        self.prefetch_neighbours(cx);
        // Keep an open Open With submenu in sync with the new file's type.
        if self.open_with_open {
            match self.open_with_target() {
                Some((path, mime)) => self.ensure_open_with(path, mime, cx),
                None => self.open_with_open = false,
            }
        }
        cx.notify();
    }

    /// True while a modal dialog covers the window: keyboard actions must
    /// not reach the viewer behind it (the scrim already blocks the mouse).
    fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn go_next(&mut self, cx: &mut Context<Self>) -> bool {
        self.go(1, cx)
    }

    pub fn go_previous(&mut self, cx: &mut Context<Self>) -> bool {
        self.go(-1, cx)
    }

    fn go(&mut self, delta: i64, cx: &mut Context<Self>) -> bool {
        if self.dialog_open() {
            return false;
        }
        // Crop edits are per-image; navigating would discard them silently.
        if self.crop.is_some() {
            return false;
        }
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
        if self.dialog_open() {
            return;
        }
        let level = (self.current_zoom_level() * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = Zoom::Level(level);
        cx.notify();
    }

    pub fn zoom_actual(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.zoom = Zoom::Actual;
        cx.notify();
    }

    pub fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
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
        if self.dialog_open() {
            return;
        }
        self.rotation = (self.rotation + 90) % 360;
        cx.notify();
    }

    pub fn rotate_counter_clockwise(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.rotation = (self.rotation + 270) % 360;
        cx.notify();
    }

    /// Toggle horizontal mirroring of the displayed image.
    pub fn toggle_flip(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.flip = !self.flip;
        cx.notify();
    }

    // --- crop editing ---------------------------------------------------------

    /// The decode request for the current view state: crop mode edits its
    /// own rotation/flips, the plain viewer uses the toolbar ones.
    fn decode_request(&self, path: PathBuf) -> DecodeRequest {
        let (rotation, flip_h, flip_v) = match &self.crop {
            Some(crop) => (crop.rotation, crop.flip_h, crop.flip_v),
            None => (self.rotation, self.flip, false),
        };
        DecodeRequest {
            path,
            rotation,
            flip_horizontal: flip_h,
            flip_vertical: flip_v,
            max_dimension: None,
            generation: self.decode_generation,
        }
    }

    /// Original (untransformed) image size of the current entry.
    fn current_dimensions(&self) -> (u32, u32) {
        self.current()
            .and_then(|entry| entry.dimensions)
            .unwrap_or((1, 1))
    }

    /// Window-space mouse position to image-space coordinates; the canvas
    /// starts below the toolbar and event positions are window-relative.
    fn crop_image_point(&self, window_pos: gpui::Point<gpui::Pixels>) -> Option<(f32, f32)> {
        let screen = self.crop_screen?;
        if screen.scale <= 0.0 {
            return None;
        }
        let x = (window_pos.x.as_f32() - screen.left) / screen.scale;
        let y = (window_pos.y.as_f32() - TOOLBAR_HEIGHT - screen.top) / screen.scale;
        Some((x, y))
    }

    /// Open or close the crop editor for the current image.
    pub fn toggle_crop(&mut self, cx: &mut Context<Self>) {
        if self.crop.is_some() {
            self.request_exit_crop(cx);
            return;
        }
        let Some(entry) = self.current().cloned() else {
            return;
        };
        if !crop::is_encodable(&entry.path) {
            self.show_toast("Cropping this format is not supported yet".into(), None, cx);
            return;
        }
        let (w, h) = self.current_dimensions();
        self.crop = Some(CropState::new((w as f32, h as f32), 0, false, false));
        self.crop_drag = None;
        self.save_menu_open = false;
        self.crop_prompt = false;
        self.applied = None;
        // Keep the current zoom/pan: entering the editor should not move
        // the view under the user's hands.
        cx.notify();
    }

    /// Leave crop mode, discarding unsaved edits.
    pub fn cancel_crop(&mut self, cx: &mut Context<Self>) {
        if self.crop.take().is_some() {
            self.crop_drag = None;
            self.save_menu_open = false;
            self.crop_prompt = false;
            self.applied = None;
            cx.notify();
        }
    }

    /// Bake the current crop (and rotation/flips) into the in-editor
    /// working image. Nothing touches the disk — only Save writes files —
    /// and the view keeps its zoom/pan.
    pub fn apply_crop(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let Some(crop) = self.crop else {
            return;
        };
        let base = self.applied.as_ref().map(|applied| applied.buffer.clone());
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let buffer = match base {
                        Some(buffer) => buffer,
                        None => {
                            // Decode upright: a camera JPEG's EXIF orientation
                            // must be baked in here too, or applying a crop
                            // would snap the picture back to sensor orientation.
                            let reader = image::ImageReader::open(&entry.path)?;
                            let format = reader.format();
                            let image = reader.decode()?.to_rgba8();
                            decode::orient_buffer(&entry.path, format, image)
                        }
                    };
                    Ok::<RgbaImage, anyhow::Error>(crop::edited_from(buffer, &crop))
                })
                .await;
            let _ = this.update(cx, |viewer, cx| match result {
                Ok(buffer) => {
                    let (w, h) = buffer.dimensions();
                    viewer.applied = Some(AppliedEdit {
                        render: decode::render_image_from(buffer.clone()),
                        buffer,
                    });
                    if let Some(crop) = &mut viewer.crop {
                        crop.rotation = 0;
                        crop.flip_h = false;
                        crop.flip_v = false;
                        crop.ratio = Ratio::Free;
                        crop.base = (w as f32, h as f32);
                        crop.rect = CropRect::full(crop.base);
                    }
                    viewer.save_menu_open = false;
                    viewer.show_toast("Crop applied".into(), None, cx);
                }
                Err(err) => {
                    log::error!("crop apply failed: {err}");
                    viewer.show_toast(format!("Could not apply: {err}").into(), None, cx);
                }
            });
        })
        .detach();
    }

    /// True when the working image differs from the file on disk.
    fn crop_is_dirty(&self) -> bool {
        if self.applied.is_some() {
            return true;
        }
        match &self.crop {
            Some(crop) => {
                crop.rect != CropRect::full(crop.base)
                    || crop.rotation != 0
                    || crop.flip_h
                    || crop.flip_v
            }
            None => false,
        }
    }

    /// Dimensions of the working image: the applied crop's pixels when
    /// there are any, otherwise the file's.
    fn working_dimensions(&self) -> (u32, u32) {
        match &self.applied {
            Some(applied) => applied.buffer.dimensions(),
            None => self.current_dimensions(),
        }
    }

    /// Cancel gesture (Esc, the panel's Cancel, the toolbar button): confirm
    /// with the "save changes?" modal when there are unsaved edits, leave
    /// silently otherwise. With the modal already open, it just closes.
    pub fn request_exit_crop(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            self.close_dialog(cx);
            return;
        }
        if self.crop_prompt {
            self.crop_prompt = false;
            cx.notify();
            return;
        }
        if self.crop.is_some() && self.crop_is_dirty() {
            self.crop_prompt = true;
            cx.notify();
            return;
        }
        self.cancel_crop(cx);
    }

    pub fn crop_rotate(&mut self, cx: &mut Context<Self>, clockwise: bool) {
        if let Some(crop) = &mut self.crop {
            if clockwise {
                crop.rotate_cw();
            } else {
                crop.rotate_ccw();
            }
        }
        cx.notify();
    }

    pub fn crop_flip(&mut self, cx: &mut Context<Self>, horizontal: bool) {
        if let Some(crop) = &mut self.crop {
            crop.flip(horizontal);
        }
        cx.notify();
    }

    pub fn crop_set_ratio(&mut self, cx: &mut Context<Self>, ratio: Ratio) {
        let dims = self.working_dimensions();
        if let Some(crop) = &mut self.crop {
            crop.ratio = ratio;
            crop.refit(dims);
        }
        cx.notify();
    }

    /// Back to the untouched image: no rotation, flips or crop.
    pub fn crop_reset(&mut self, cx: &mut Context<Self>) {
        let (w, h) = self.current_dimensions();
        self.crop = Some(CropState::new((w as f32, h as f32), 0, false, false));
        self.save_menu_open = false;
        self.applied = None;
        cx.notify();
    }

    /// Write the cropped, rotated, flipped image back over the original.
    pub fn save_crop(&mut self, cx: &mut Context<Self>) {
        self.save_menu_open = false;
        self.crop_prompt = false;
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let Some(crop) = self.crop else {
            return;
        };
        let base = self.applied.as_ref().map(|applied| applied.buffer.clone());
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crop::save_edited(&entry.path, base, &crop) })
                .await;
            let _ = this.update(cx, |viewer, cx| match result {
                Ok((w, h)) => {
                    // New pixels on disk: bust the decode cache and refresh
                    // the library metadata, then drop the edit state.
                    viewer.decode_generation += 1;
                    if let Some(entry) = viewer
                        .library
                        .as_mut()
                        .and_then(|library| library.entries.get_mut(viewer.index))
                    {
                        entry.file_size = std::fs::metadata(&entry.path)
                            .map(|meta| meta.len())
                            .unwrap_or(entry.file_size);
                        entry.dimensions = Some((w, h));
                    }
                    viewer.crop = None;
                    viewer.crop_drag = None;
                    viewer.applied = None;
                    viewer.rotation = 0;
                    viewer.flip = false;
                    viewer.zoom = Zoom::Fit;
                    viewer.pan = gpui::Point::default();
                    viewer.load_info(cx);
                    viewer.show_toast("Image saved".into(), None, cx);
                }
                Err(err) => {
                    log::error!("crop save failed: {err}");
                    viewer.show_toast(format!("Could not save: {err}").into(), None, cx);
                }
            });
        })
        .detach();
    }

    /// Write the edit to a new file chosen with a save dialog.
    pub fn save_crop_as(&mut self, cx: &mut Context<Self>) {
        self.save_menu_open = false;
        self.crop_prompt = false;
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let Some(crop) = self.crop else {
            return;
        };
        let base = self.applied.as_ref().map(|applied| applied.buffer.clone());
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let stem = entry
                .path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_else(|| "image".to_string());
            let ext = entry
                .path
                .extension()
                .map(|ext| ext.to_string_lossy().to_string())
                .unwrap_or_else(|| "png".to_string());
            let Some(handle) = rfd::AsyncFileDialog::new()
                .set_file_name(format!("{stem}_edited.{ext}"))
                .save_file()
                .await
            else {
                return;
            };
            let path = handle.path().to_path_buf();
            let save_path = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { crop::save_edited(&save_path, base, &crop).map(|_| ()) })
                .await;
            let _ = this.update(cx, |viewer, cx| match result {
                Ok(()) => viewer.show_toast(format!("Saved {}", path.display()).into(), None, cx),
                Err(err) => {
                    viewer.show_toast(format!("Could not save: {err}").into(), None, cx);
                }
            });
        })
        .detach();
    }

    pub fn toggle_info(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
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
        if self.dialog_open() {
            return;
        }
        if self.slideshow_task.is_some() {
            // Dropping the task cancels the slideshow.
            self.slideshow_task = None;
            return;
        }
        self.slideshow_task = Some(
            cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
                cx.background_executor().timer(SLIDESHOW_INTERVAL).await;
                let continued = this
                    .update(cx, |this, cx| this.go_next(cx))
                    .unwrap_or(false);
                if !continued {
                    break;
                }
            }),
        );
    }

    /// Open a dialog (keyboard shortcuts, about) as an in-window modal: a
    /// scrim covers the whole viewer, blocking it until the dialog closes.
    fn open_dialog(&mut self, kind: Overlay, cx: &mut Context<Self>) {
        self.dialog = Some(kind);
        cx.notify();
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialog.take().is_some() {
            cx.notify();
        }
    }

    fn toggle_menu(&mut self, cx: &mut Context<Self>) {
        self.menu_open = !self.menu_open;
        self.open_with_open = false;
        self.zoom_menu_open = false;
        self.zoom_slider_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    fn toggle_zoom_menu(&mut self, cx: &mut Context<Self>) {
        self.zoom_menu_open = !self.zoom_menu_open;
        self.menu_open = false;
        self.open_with_open = false;
        self.zoom_slider_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    /// The magnifier pill expands into a zoom slider instead of stepping.
    fn toggle_zoom_slider(&mut self, cx: &mut Context<Self>) {
        self.zoom_slider_open = !self.zoom_slider_open;
        self.menu_open = false;
        self.open_with_open = false;
        self.zoom_menu_open = false;
        self.animate_zoom_slider(cx);
        cx.notify();
    }

    fn close_popovers(&mut self, cx: &mut Context<Self>) {
        if self.menu_open || self.zoom_menu_open || self.zoom_slider_open {
            self.menu_open = false;
            self.open_with_open = false;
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
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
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
        if self.dialog_open() {
            return;
        }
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
        if self.dialog_open() {
            return;
        }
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
        if self.dialog_open() {
            return;
        }
        let Some(entry) = self.current().cloned() else {
            return;
        };
        let request = self.decode_request(entry.path);
        // In crop mode the clipboard gets what is on screen: the working
        // pixels (applied crop included), then the current edit on top.
        let crop = self.crop;
        let base = self.applied.as_ref().map(|applied| applied.buffer.clone());
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let image = match base {
                        Some(buffer) => buffer,
                        None => decode::decode_flat(&request)?,
                    };
                    let image = match crop {
                        Some(crop) => crop::edited_from(image, &crop),
                        None => image,
                    };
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

    /// Set the current image file as the KDE Plasma wallpaper.
    ///
    /// The original file on disk is what gets set — display rotation and
    /// an unfinished crop are viewer-side only. On other desktops the
    /// menu entry stays visible but explains via toast that KDE Plasma
    /// is required.
    pub fn set_as_wallpaper(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() || self.crop.is_some() {
            return;
        }
        let Some(entry) = self.current().cloned() else {
            return;
        };
        if !wallpaper::is_kde_plasma() {
            self.show_toast("Setting the wallpaper needs KDE Plasma".into(), None, cx);
            return;
        }
        let path = entry.path;
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { wallpaper::set_image(&path, 0) })
                .await;
            let _ = this.update(cx, |viewer, cx| match result {
                Ok(()) => viewer.show_toast("Wallpaper set".into(), None, cx),
                Err(err) => {
                    log::error!("wallpaper failed: {err}");
                    viewer.show_toast(format!("Could not set wallpaper: {err}").into(), None, cx);
                }
            });
        })
        .detach();
    }

    /// Move the current image to the trash and advance to the next one.
    pub fn move_to_trash(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() || self.crop.is_some() {
            return;
        }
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
        self.show_toast(
            "Moved to Trash".into(),
            Some(ToastAction::RestoreTrash(record)),
            cx,
        );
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
        if !matches!(action, MenuAction::OpenWith) {
            self.menu_open = false;
            self.open_with_open = false;
        }
        match action {
            MenuAction::Open => self.open_folder_dialog(cx),
            MenuAction::OpenWith => self.open_with_submenu(cx),
            MenuAction::RotateLeft => self.rotate_counter_clockwise(cx),
            MenuAction::RotateRight => self.rotate_clockwise(cx),
            MenuAction::Flip => self.toggle_flip(cx),
            MenuAction::Copy => self.copy_image(cx),
            MenuAction::SetAsWallpaper => self.set_as_wallpaper(cx),
            MenuAction::Trash => self.move_to_trash(cx),
            MenuAction::Shortcuts => self.open_dialog(Overlay::Shortcuts, cx),
            MenuAction::CheckForUpdates => self.refresh_update_info(cx, true),
            MenuAction::About => self.open_dialog(Overlay::About, cx),
            MenuAction::Fullscreen => {}
        }
        cx.notify();
    }

    /// Path and MIME type of the current image, when its type is known.
    fn open_with_target(&self) -> Option<(PathBuf, &'static str)> {
        let path = self.current()?.path.clone();
        let mime = open_with::mime_type_for(&path)?;
        Some((path, mime))
    }

    /// MIME type of the image currently on screen.
    fn open_with_current_mime(&self) -> Option<&'static str> {
        let path = &self.current()?.path;
        open_with::mime_type_for(path)
    }

    /// Clicking "Open With…" expands the submenu and starts loading the
    /// applications for the current image's type.
    fn open_with_submenu(&mut self, cx: &mut Context<Self>) {
        let Some((path, mime)) = self.open_with_target() else {
            self.open_with_open = false;
            self.show_toast("No applications found for this file type".into(), None, cx);
            return;
        };
        self.open_with_open = true;
        self.ensure_open_with(path, mime, cx);
    }

    /// Load the applications and icons for `mime` in the background unless
    /// that list is already cached or being scanned.
    fn ensure_open_with(&mut self, path: PathBuf, mime: &'static str, cx: &mut Context<Self>) {
        if self.open_with_mime.as_deref() == Some(mime)
            || self.open_with_loading.as_deref() == Some(mime)
        {
            return;
        }
        self.open_with_loading = Some(mime.to_string());
        self.open_with_task = Some(cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move {
                    open_with::apps_for_path(&path)
                        .into_iter()
                        .map(|entry| {
                            let icon = entry.icon_file.as_deref().and_then(|icon_path| {
                                decode::render_app_icon(icon_path, OPEN_WITH_ICON_PX)
                            });
                            OpenWithApp { entry, icon }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.open_with_loading.as_deref() != Some(mime) {
                    return;
                }
                viewer.open_with_loading = None;
                viewer.open_with_task = None;
                if viewer.open_with_current_mime() == Some(mime) {
                    viewer.open_with_mime = Some(mime.to_string());
                    viewer.open_with_apps = apps;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Open the current image with the application at `index` in the
    /// Open With list.
    fn launch_with(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.current().map(|entry| entry.path.clone()) else {
            return;
        };
        let current_mime = open_with::mime_type_for(&path);
        if self.open_with_mime.as_deref() != current_mime {
            return;
        }
        let Some(entry) = self.open_with_apps.get(index).map(|app| app.entry.clone()) else {
            return;
        };
        self.menu_open = false;
        self.open_with_open = false;
        match open_with::launch(&entry, &path) {
            Ok(()) => cx.notify(),
            Err(err) => {
                log::error!("open with {} failed: {err}", entry.id);
                self.show_toast(
                    format!("Could not open {}: {err}", entry.name).into(),
                    None,
                    cx,
                );
            }
        }
    }

    fn show_toast(
        &mut self,
        message: SharedString,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        let linger = match action {
            Some(ToastAction::Update) => UPDATE_TOAST_LINGER,
            _ => TOAST_LINGER,
        };
        self.toast = Some(Toast { message, action });
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            cx.background_executor().timer(linger).await;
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
                .spawn({
                    let path = path.clone();
                    async move { exif::load_info(&path) }
                })
                .await;
            // RAW, AVIF and PSD containers are invisible to the image-crate
            // scanner, so grab their dimensions from the format's own header.
            let dims = if library::is_raw(&path) {
                cx.background_executor()
                    .spawn(async move { decode::raw_dimensions(&path).ok() })
                    .await
            } else if library::is_avif(&path) {
                cx.background_executor()
                    .spawn(async move { decode::avif_dimensions(&path).ok() })
                    .await
            } else if library::is_psd(&path) {
                cx.background_executor()
                    .spawn(async move { decode::psd_dimensions(&path).ok() })
                    .await
            } else if library::is_heic(&path) {
                cx.background_executor()
                    .spawn(async move { decode::heic_dimensions(&path).ok() })
                    .await
            } else if library::is_jpeg2000(&path) {
                cx.background_executor()
                    .spawn(async move { decode::jpeg2000_dimensions(&path).ok() })
                    .await
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                if let Some((w, h)) = dims {
                    if let Some(entry) = this
                        .library
                        .as_mut()
                        .and_then(|library| library.entries.get_mut(this.index))
                    {
                        entry.dimensions.get_or_insert((w, h));
                    }
                }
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

        let info_width = if self.show_info {
            INFO_PANEL_WIDTH
        } else {
            0.0
        };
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
                    .child(self.render_canvas(&root, window, cx, theme))
                    .child(if self.crop.is_some() {
                        self.render_crop_panel(&root, theme).into_any_element()
                    } else if self.show_info {
                        self.render_info_panel(&root, theme).into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .when(
                        self.menu_open || self.zoom_menu_open || self.zoom_slider_open,
                        |this| {
                            // Click-away scrim behind the open popover.
                            let root = root.clone();
                            this.child(div().id("rustyview-scrim").absolute().inset_0().on_click(
                                move |_: &ClickEvent, _window, cx| {
                                    root.update(cx, |viewer, cx| viewer.close_popovers(cx));
                                },
                            ))
                        },
                    )
                    // Pills paint (and hit-test) above the scrim so they stay
                    // usable — and toggleable — while a popover is open.
                    // The navigation arrows are hidden while cropping: there
                    // is nothing to navigate to in the editor.
                    .when(self.crop.is_none(), |this| {
                        this.child(self.render_nav_pill(&root, theme))
                    })
                    .child(self.render_zoom_pill(&root, theme))
                    .when(self.menu_open, |this| {
                        let root = root.clone();
                        this.child(self.render_menu(&root, theme))
                    })
                    .when(self.menu_open && self.open_with_open, |this| {
                        let root = root.clone();
                        this.child(self.render_open_with_menu(&root, theme))
                    })
                    .when(self.save_menu_open, |this| {
                        this.child(self.render_save_menu(&root, theme))
                    }),
            )
            .when_some(self.toast.as_ref(), |this, toast| {
                let root = root.clone();
                this.child(self.render_toast(&root, toast, theme))
            })
            // The "save changes?" confirmation paints over everything while
            // the user is about to leave crop mode with unsaved edits.
            .when(self.crop_prompt, |this| {
                this.child(self.render_crop_prompt(&root, theme))
            })
            // The shortcuts/about modal blocks the whole viewer until closed.
            .when(self.dialog.is_some(), |this| {
                this.child(self.render_dialog(
                    &root,
                    theme,
                    (window_size.height.as_f32() - 40.0).max(200.0),
                ))
            })
    }

    /// The "save changes?" confirmation: save / discard / cancel.
    fn render_crop_prompt(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let root = root.clone();
        let dismiss = {
            let root = root.clone();
            move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                root.update(cx, |viewer, _cx| viewer.crop_prompt = false);
            }
        };
        div()
            .id("rustyview-crop-prompt")
            .absolute()
            .inset_0()
            // Occlude like the dialog scrim: keep presses on the prompt from
            // also hitting the crop canvas underneath.
            .occlude()
            .bg(rgb(theme.scrim).opacity(theme.scrim_opacity()))
            .flex()
            .items_center()
            .justify_center()
            .on_click(dismiss)
            .child(
                div()
                    .id("rustyview-crop-prompt-card")
                    .w(px(360.0))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    .rounded(px(14.0))
                    .bg(rgb(theme.card_bg))
                    .shadow_lg()
                    .child(
                        div()
                            .text_center()
                            .text_xl()
                            .font_weight(gpui::FontWeight::EXTRA_BOLD)
                            .text_color(rgb(theme.text))
                            .child("Save Changes?"),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_sm()
                            .text_color(rgb(theme.text_muted))
                            .child(
                                "There are unsaved image editing changes. Closing without \
                                 saving will permanently lose these modifications.",
                            ),
                    )
                    .child(prompt_button("Save", theme.hover, theme.text, {
                        let root = root.clone();
                        move |_: &ClickEvent, _window, cx| {
                            root.update(cx, |viewer, cx| viewer.save_crop(cx));
                        }
                    }))
                    .child(prompt_button(
                        "Discard",
                        theme.danger_bg,
                        theme.danger_text,
                        {
                            let root = root.clone();
                            move |_: &ClickEvent, _window, cx| {
                                root.update(cx, |viewer, cx| viewer.cancel_crop(cx));
                            }
                        },
                    ))
                    .child(prompt_button("Cancel", theme.hover, theme.text, {
                        let root = root.clone();
                        move |_: &ClickEvent, _window, cx| {
                            root.update(cx, |viewer, _cx| viewer.crop_prompt = false);
                        }
                    })),
            )
    }

    /// The shortcuts/about modal: a scrim over the whole viewer blocks the
    /// mouse, keyboard actions are guarded while a dialog is open, and the
    /// card itself sits centred above it all.
    fn render_dialog(
        &self,
        root: &Entity<Viewer>,
        theme: &Theme,
        max_height: f32,
    ) -> impl IntoElement {
        let kind = self.dialog.unwrap_or(Overlay::About);
        let (title, width) = match kind {
            Overlay::Shortcuts => ("Keyboard Shortcuts", 470.0),
            Overlay::About => ("About Rustyview", 420.0),
        };
        let dismiss = {
            let root = root.clone();
            move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                root.update(cx, |viewer, cx| viewer.close_dialog(cx));
            }
        };
        let close = {
            let root = root.clone();
            div()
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
                .on_click(move |_: &ClickEvent, _window, cx| {
                    root.update(cx, |viewer, cx| viewer.close_dialog(cx));
                })
        };
        div()
            .id("rustyview-dialog")
            .absolute()
            .inset_0()
            // Occlude: without it gpui's hit test still lists the hitboxes
            // behind the scrim (the canvas), so a press on the dialog's close
            // button would also start a canvas drag underneath.
            .occlude()
            .bg(rgb(theme.scrim).opacity(theme.scrim_opacity()))
            .flex()
            .items_center()
            .justify_center()
            .on_click(dismiss)
            .child(
                div()
                    .id("rustyview-dialog-card")
                    .w(px(width))
                    .max_h(px(max_height))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .rounded(px(14.0))
                    .bg(rgb(theme.card_bg))
                    .text_color(rgb(theme.text))
                    .shadow_lg()
                    // Clicks on the card or its content must not fall
                    // through to the scrim's click-away dismissal.
                    .on_click(|_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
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
                    .child(
                        div()
                            .id("rustyview-dialog-scroll")
                            .overflow_y_scroll()
                            .child(match kind {
                                Overlay::Shortcuts => {
                                    render_shortcut_table(theme).into_any_element()
                                }
                                Overlay::About => self.render_about(root, theme).into_any_element(),
                            }),
                    ),
            )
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
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| viewer.open_folder_dialog(cx))
                        },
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
                        self.crop.is_some(),
                        "Rotate left (Shift+R)",
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| viewer.rotate_counter_clockwise(cx));
                        },
                    ))
                    .child(icon_button(
                        "rotate-cw",
                        root,
                        theme,
                        "rotate-cw",
                        TOOLBAR_ICON,
                        false,
                        self.crop.is_some(),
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
                        self.crop.is_some(),
                        false,
                        "Crop editor",
                        |root, _window, cx| {
                            root.update(cx, |viewer, cx| viewer.toggle_crop(cx));
                        },
                    ))
                    .child(icon_button(
                        "info",
                        root,
                        theme,
                        "info",
                        TOOLBAR_ICON,
                        self.show_info,
                        self.crop.is_some(),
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
        root: &Entity<Viewer>,
        window: &mut Window,
        cx: &mut Context<Self>,
        theme: &Theme,
    ) -> impl IntoElement {
        // While cropping, the whole canvas carries the active cursor hint
        // (resize / grab / arrow) so it persists when a drag leaves the
        // element it started on.
        let cropping = self.crop.is_some();
        let crop_cursor = match self.crop_drag {
            Some(CropDrag::Resize(handle)) => handle_cursor(handle),
            Some(CropDrag::Move { .. }) => gpui::CursorStyle::ClosedHand,
            Some(CropDrag::New { .. }) | None => gpui::CursorStyle::Arrow,
        };
        div()
            .id("rustyview-canvas")
            .flex_1()
            .relative()
            .overflow_hidden()
            .bg(rgb(theme.canvas_bg))
            .track_focus(&self.focus_handle)
            .on_scroll(
                cx.listener(|this: &mut Viewer, event: &ScrollEvent, _window, cx| {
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
                }),
            )
            .on_pinch(
                cx.listener(|this: &mut Viewer, event: &PinchEvent, _window, cx| {
                    // Fingers spreading (positive delta) zooms in. The scale
                    // delta is already proportional to finger movement, so it
                    // is applied as-is around the pinch centre.
                    if !matches!(event.phase, TouchPhase::Moved) {
                        return;
                    }
                    this.apply_zoom((1.0 + event.delta).clamp(0.25, 4.0), Some(event.position));
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this: &mut Viewer, event: &MouseDownEvent, _window, _cx| {
                    if this.crop.is_some() {
                        if let (Some((ix, iy)), Some(crop)) =
                            (this.crop_image_point(event.position), this.crop)
                        {
                            let scale = this.crop_screen.map_or(1.0, |screen| screen.scale);
                            this.crop_drag = Some(match hit_handle(crop.rect, (ix, iy), scale) {
                                Some(handle) => CropDrag::Resize(handle),
                                None if crop.rect.contains(ix, iy) => CropDrag::Move {
                                    grab_x: ix - crop.rect.x0,
                                    grab_y: iy - crop.rect.y0,
                                },
                                None => CropDrag::New { start: (ix, iy) },
                            });
                        }
                        return;
                    }
                    this.drag = Some(DragState {
                        mouse_start: event.position,
                        pan_start: this.pan,
                    });
                }),
            )
            .on_mouse_move(
                cx.listener(|this: &mut Viewer, event: &MouseMoveEvent, _window, cx| {
                    if this.crop.is_some() {
                        let Some((ix, iy)) = this.crop_image_point(event.position) else {
                            return;
                        };
                        let Some(drag) = this.crop_drag else {
                            return;
                        };
                        let dims = this.current_dimensions();
                        let Some(crop) = this.crop.as_mut() else {
                            return;
                        };
                        let ratio = crop.ratio_wh(dims);
                        let base = crop.base;
                        crop.rect = match drag {
                            CropDrag::Move { grab_x, grab_y } => crop::move_rect(
                                crop.rect,
                                ix - grab_x - crop.rect.x0,
                                iy - grab_y - crop.rect.y0,
                                base,
                            ),
                            CropDrag::Resize(handle) => {
                                crop::resize_rect(crop.rect, handle, (ix, iy), ratio, base)
                            }
                            CropDrag::New { start } => crop::new_rect(start, (ix, iy), ratio, base),
                        };
                        cx.notify();
                        return;
                    }
                    if let Some(drag) = &this.drag {
                        this.pan = drag.pan_start + (event.position - drag.mouse_start);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this: &mut Viewer, _event: &MouseUpEvent, _window, _cx| {
                    this.drag = None;
                    this.crop_drag = None;
                }),
            )
            .child(self.render_image_content(window, cx, theme))
            .when(cropping, |this| {
                this.cursor(crop_cursor)
                    .child(self.render_crop_overlay(root, theme))
            })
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
                !self.has_previous() || self.crop.is_some(),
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
                !self.has_next() || self.crop.is_some(),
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
                            div().w(px(150.0)).flex().items_center().child(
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
                        .child(zoom_item(
                            &root,
                            theme,
                            "zoom-in",
                            "Zoom In",
                            Some("+"),
                            ZoomMenuItem::In,
                        ))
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
            .w(px(MENU_WIDTH))
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .rounded_xl()
            .bg(rgb(theme.menu_bg))
            .border_1()
            .border_color(rgb(theme.card_border))
            .shadow_lg()
            // Keep clicks on the panel from falling through to the
            // click-away scrim underneath, which would close the menu
            // again before the submenu can appear.
            .occlude()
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
                "image-landscape",
                "Set as Wallpaper",
                None,
                MenuAction::SetAsWallpaper,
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
                "refresh-cw",
                "Check for updates",
                None,
                MenuAction::CheckForUpdates,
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

    /// The Open With submenu: a panel left of the hamburger menu listing
    /// the associated applications (icon + name), scrollable when long.
    fn render_open_with_menu(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let target = self.open_with_target();
        let mime = target.as_ref().map(|(_, mime)| *mime);
        let ready = mime.is_some() && self.open_with_mime.as_deref() == mime;
        let loading = mime.is_some() && self.open_with_loading.as_deref() == mime;
        let max_height = (self.canvas_size.height.as_f32() - 12.0).clamp(100.0, 420.0);

        let status = |text: &'static str, theme: &Theme| {
            div()
                .px_2()
                .py_2()
                .text_sm()
                .text_color(rgb(theme.text_muted))
                .child(text)
        };

        div()
            .id("rustyview-open-with-menu")
            .absolute()
            .top(px(4.0))
            .right(px(8.0 + MENU_WIDTH + 6.0))
            .w(px(OPEN_WITH_WIDTH))
            .max_h(px(max_height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .p_1()
            .gap_0p5()
            .rounded_xl()
            .bg(rgb(theme.menu_bg))
            .border_1()
            .border_color(rgb(theme.card_border))
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(theme.text_muted))
                    .child("OPEN WITH"),
            )
            .child(
                div()
                    .id("rustyview-open-with-scroll")
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .when(loading, |this| {
                        this.child(status("Looking for applications…", theme))
                    })
                    .when(ready && !loading, |this| {
                        if self.open_with_apps.is_empty() {
                            this.child(status("No applications found", theme))
                        } else {
                            this.children(
                                self.open_with_apps
                                    .iter()
                                    .enumerate()
                                    .map(|(index, app)| open_with_row(root, theme, index, app)),
                            )
                        }
                    }),
            )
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
                    .when_some(toast.action.clone(), move |this, action| {
                        let root = root.clone();
                        let label = match action {
                            ToastAction::RestoreTrash(_) => "Undo",
                            ToastAction::Update => "Update",
                        };
                        this.child(
                            div()
                                .id("rustyview-toast-action")
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(rgb(theme.menu_hover))
                                .cursor_pointer()
                                .text_sm()
                                .child(label)
                                .on_click(move |_: &ClickEvent, _window, cx| {
                                    root.update(cx, |viewer, cx| match action.clone() {
                                        ToastAction::RestoreTrash(record) => {
                                            viewer.undo_trash(record, cx)
                                        }
                                        ToastAction::Update => viewer.start_update(cx),
                                    });
                                }),
                        )
                    }),
            )
    }

    /// About dialog content: version, taglines and the update section.
    fn render_about(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(format!("Rustyview {}", env!("CARGO_PKG_VERSION"))),
            )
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
            .children(self.render_update_section(root, theme))
    }

    /// The update status line — and buttons when an update exists — at the
    /// bottom of the About dialog. Nothing shows while the check is idle.
    fn render_update_section(&self, root: &Entity<Viewer>, theme: &Theme) -> Option<AnyElement> {
        let note = |text: String| {
            Some(
                div()
                    .text_sm()
                    .text_color(rgb(theme.text_muted))
                    .mt_1()
                    .child(text)
                    .into_any_element(),
            )
        };
        match &self.update {
            UpdateState::Idle => None,
            UpdateState::Checking => note("Checking for updates…".into()),
            UpdateState::UpToDate => note("You are up to date.".into()),
            UpdateState::Installing => note("Updating…".into()),
            UpdateState::Installed => note("Update installed — restart Rustyview.".into()),
            UpdateState::Failed(err) => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme.text_muted))
                            .child(format!("Update check failed: {err}")),
                    )
                    .child(div().flex().flex_row().gap_2().child(dialog_button(
                        root.clone(),
                        "Release notes",
                        theme,
                        |viewer, cx| viewer.open_release_page(cx),
                    )))
                    .into_any_element(),
            ),
            UpdateState::Available(info) => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_1()
                    .child(
                        div()
                            .text_sm()
                            .child(format!("Rustyview {} is available.", info.release.tag_name)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(dialog_button(
                                root.clone(),
                                "Update",
                                theme,
                                |viewer, cx| viewer.start_update(cx),
                            ))
                            .child(dialog_button(
                                root.clone(),
                                "Release notes",
                                theme,
                                |viewer, cx| viewer.open_release_page(cx),
                            )),
                    )
                    .into_any_element(),
            ),
        }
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

        let transforms = match &self.crop {
            Some(crop) => (crop.rotation, crop.flip_h, crop.flip_v),
            None => (self.rotation, self.flip, false),
        };
        // The file is decoded exactly once, untransformed; rotation and
        // flips are applied to those pixels in memory afterwards, so
        // rotate/flip edits never re-read the file from disk. RAW files
        // take their embedded JPEG when the camera stored one, otherwise
        // the full sensor decode (both handled inside `decode`).
        let request = DecodeRequest {
            path: entry.path.clone(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: self.decode_generation,
        };
        // An applied crop replaces the decoded file pixels for the session.
        let base: Option<Result<Arc<gpui::RenderImage>, String>> = self
            .applied
            .as_ref()
            .map(|applied| Ok(applied.render.clone()))
            .or_else(|| window.use_asset::<decode::ImageAsset>(&request, cx));
        let asset = match base {
            Some(Ok(base)) if transforms == (0, false, false) => Some(Ok(base)),
            Some(Ok(base)) => {
                let key = (
                    entry.path.clone(),
                    self.decode_generation,
                    self.applied.is_some(),
                    transforms.0,
                    transforms.1,
                    transforms.2,
                );
                if let Some((_, render)) = self.transforms.iter().find(|(k, _)| *k == key) {
                    Some(Ok(render.clone()))
                } else {
                    if self.transform_pending.as_ref() != Some(&key) {
                        self.transform_pending = Some(key.clone());
                        let pending = key.clone();
                        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
                            let render = cx
                                .background_executor()
                                .spawn(async move {
                                    decode::transform(
                                        &base,
                                        transforms.0,
                                        transforms.1,
                                        transforms.2,
                                    )
                                })
                                .await;
                            let _ = this.update(cx, |viewer, cx| {
                                if viewer.transform_pending.as_ref() == Some(&pending) {
                                    viewer.transform_pending = None;
                                }
                                viewer.transforms.retain(|(k, _)| *k != pending);
                                viewer.transforms.insert(0, (pending, render));
                                viewer.transforms.truncate(MAX_TRANSFORMS);
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    None
                }
            }
            other => other,
        };
        match asset {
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
                // Remember where the image sits on screen so crop drags can
                // map mouse coordinates into image space.
                let scale = self
                    .crop
                    .as_ref()
                    .map(|crop| display_width.as_f32() / crop.base.0);
                self.crop_screen = scale.map(|scale| CropScreen { left, top, scale });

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
                .child(
                    div()
                        .text_sm()
                        .child(format!("Failed to load image:\n{error}")),
                )
                .into_any_element(),
            None => self.render_loading().into_any_element(),
        }
    }

    /// Dimming mask, rectangle border and drag handles over the crop.
    fn render_crop_overlay(&self, root: &Entity<Viewer>, theme: &Theme) -> AnyElement {
        let Some(crop) = self.crop else {
            return div().into_any_element();
        };
        let Some(screen) = self.crop_screen else {
            return div().into_any_element();
        };
        let s = screen.scale;
        // The rectangle grabs with a hand; while it is being moved the
        // hand closes, and a resize drag keeps its resize cursor even
        // when the pointer strays back over the rectangle.
        let border_cursor = match self.crop_drag {
            Some(CropDrag::Resize(handle)) => handle_cursor(handle),
            Some(CropDrag::Move { .. }) => gpui::CursorStyle::ClosedHand,
            Some(CropDrag::New { .. }) => gpui::CursorStyle::Arrow,
            None => gpui::CursorStyle::OpenHand,
        };
        let rx = (screen.left + crop.rect.x0 * s).max(0.0);
        let ry = (screen.top + crop.rect.y0 * s).max(0.0);
        let rw = crop.rect.width() * s;
        let rh = crop.rect.height() * s;
        let dim = gpui::black().opacity(0.55);
        // One dim layer for everything outside the rectangle, painted as a
        // single canvas fill of the four bands around it. Drawing it as one
        // path (instead of four stacked divs) means the bands share exact
        // coordinates — no sub-pixel seams, no double dimming — and the
        // rectangle's interior stays completely clear.
        let mut overlay = div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| bounds,
                    move |bounds, _, window, _| {
                        let cw = bounds.size.width.as_f32();
                        let ch = bounds.size.height.as_f32();
                        let (ox, oy) = (bounds.origin.x.as_f32(), bounds.origin.y.as_f32());
                        let l = rx.max(0.0);
                        let t = ry.max(0.0);
                        let r = (rx + rw).min(cw).max(l);
                        let b = (ry + rh).min(ch).max(t);
                        let mut path = gpui::PathBuilder::fill();
                        let mut band = |x0: f32, y0: f32, x1: f32, y1: f32| {
                            let (x0, y0, x1, y1) = (
                                x0.max(0.0).min(cw),
                                y0.max(0.0).min(ch),
                                x1.max(0.0).min(cw),
                                y1.max(0.0).min(ch),
                            );
                            if x1 <= x0 || y1 <= y0 {
                                return;
                            }
                            path.move_to(gpui::point(px(x0 + ox), px(y0 + oy)));
                            path.line_to(gpui::point(px(x1 + ox), px(y0 + oy)));
                            path.line_to(gpui::point(px(x1 + ox), px(y1 + oy)));
                            path.line_to(gpui::point(px(x0 + ox), px(y1 + oy)));
                            path.close();
                        };
                        band(0.0, 0.0, cw, t);
                        band(0.0, b, cw, ch);
                        band(0.0, t, l, b);
                        band(r, t, cw, b);
                        if let Ok(path) = path.build() {
                            window.paint_path(path, dim);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(px(rx))
                    .top(px(ry))
                    .w(px(rw))
                    .h(px(rh))
                    .border_1()
                    .border_color(gpui::white().opacity(0.9))
                    .cursor(border_cursor),
            );
        // Drag handles on the corners and edge midpoints.
        for handle in [
            CropHandle::NW,
            CropHandle::NE,
            CropHandle::SW,
            CropHandle::SE,
            CropHandle::N,
            CropHandle::S,
            CropHandle::E,
            CropHandle::W,
        ] {
            let (hx, hy) = crop.rect.point_of(handle);
            overlay = overlay.child(
                div()
                    .absolute()
                    .left(px(screen.left + hx * s - 4.0))
                    .top(px(screen.top + hy * s - 4.0))
                    .w(px(8.0))
                    .h(px(8.0))
                    .rounded(px(2.0))
                    .bg(gpui::white())
                    .border_1()
                    .border_color(rgb(theme.card_border))
                    .cursor(handle_cursor(handle)),
            );
        }
        // Once the selection is smaller than the picture, a floating check
        // button offers to apply it: the cropped area becomes the new
        // picture (baked into the file, like Save).
        if crop.rect != CropRect::full(crop.base) {
            let size = 44.0;
            let inset = 10.0;
            let (lo_x, hi_x) = (rx + inset, rx + rw - size - inset);
            let (lo_y, hi_y) = (ry + inset, ry + rh - size - inset);
            let bx = if hi_x >= lo_x {
                rx + rw - size - inset
            } else {
                rx + (rw - size) / 2.0
            };
            let by = if hi_y >= lo_y {
                ry + inset
            } else {
                ry + (rh - size) / 2.0
            };
            let (circle, ink) = if theme.dark {
                (theme.text, 0x202124)
            } else {
                (0x202124, 0xffffff)
            };
            let root = root.clone();
            overlay = overlay.child(
                div()
                    .id("crop-apply")
                    .absolute()
                    .left(px(bx))
                    .top(px(by))
                    .w(px(size))
                    .h(px(size))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(size / 2.0))
                    .bg(rgb(circle))
                    .shadow_md()
                    .cursor_pointer()
                    .child(icon_svg("check", ink, 22.0))
                    .on_click(move |_: &ClickEvent, _window, cx| {
                        root.update(cx, |viewer, cx| viewer.apply_crop(cx));
                    }),
            );
        }
        overlay.into_any_element()
    }

    /// The crop editor's right-hand panel: save/cancel header, aspect-ratio
    /// grid, rotate, flip and reset.
    fn render_crop_panel(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let ratio = self.crop.map(|crop| crop.ratio).unwrap_or(Ratio::Free);
        let flip_h = self.crop.map(|crop| crop.flip_h).unwrap_or(false);
        let flip_v = self.crop.map(|crop| crop.flip_v).unwrap_or(false);
        let (ow, oh) = self.working_dimensions();
        let original_aspect = ow as f32 / oh as f32;

        div()
            .w(px(INFO_PANEL_WIDTH))
            .flex_none()
            .relative()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .bg(rgb(theme.window_bg))
            // Header: cancel + save (with dropdown).
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("crop-cancel")
                            .h(px(36.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(theme.card_border))
                            .text_color(rgb(theme.text))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme.hover)))
                            .child(icon_svg("x", theme.text, 14.0))
                            .child(div().text_sm().child("Cancel"))
                            .on_click({
                                let root = root.clone();
                                move |_: &ClickEvent, _window, cx| {
                                    root.update(cx, |viewer, cx| viewer.request_exit_crop(cx));
                                }
                            }),
                    )
                    .child(self.render_save_button(root, theme)),
            )
            // Aspect ratio.
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .child("Aspect Ratio"),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_2()
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-free",
                        Ratio::Free,
                        None,
                        original_aspect,
                        ratio == Ratio::Free,
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-original",
                        Ratio::Original,
                        None,
                        original_aspect,
                        ratio == Ratio::Original,
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-square",
                        Ratio::Fixed(1.0, 1.0),
                        Some("Square"),
                        original_aspect,
                        ratio == Ratio::Fixed(1.0, 1.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-5-4",
                        Ratio::Fixed(5.0, 4.0),
                        Some("5:4"),
                        original_aspect,
                        ratio == Ratio::Fixed(5.0, 4.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-4-3",
                        Ratio::Fixed(4.0, 3.0),
                        Some("4:3"),
                        original_aspect,
                        ratio == Ratio::Fixed(4.0, 3.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-3-2",
                        Ratio::Fixed(3.0, 2.0),
                        Some("3:2"),
                        original_aspect,
                        ratio == Ratio::Fixed(3.0, 2.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-16-9",
                        Ratio::Fixed(16.0, 9.0),
                        Some("16:9"),
                        original_aspect,
                        ratio == Ratio::Fixed(16.0, 9.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-9-16",
                        Ratio::Fixed(9.0, 16.0),
                        Some("9:16"),
                        original_aspect,
                        ratio == Ratio::Fixed(9.0, 16.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-4-5",
                        Ratio::Fixed(4.0, 5.0),
                        Some("4:5"),
                        original_aspect,
                        ratio == Ratio::Fixed(4.0, 5.0),
                    ))
                    .child(ratio_pick(
                        root,
                        theme,
                        "ratio-2-3",
                        Ratio::Fixed(2.0, 3.0),
                        Some("2:3"),
                        original_aspect,
                        ratio == Ratio::Fixed(2.0, 3.0),
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .child("Rotate"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .flex_1()
                    .child(panel_button(
                        root,
                        theme,
                        "crop-rotate-ccw",
                        false,
                        |root, cx| root.update(cx, |viewer, cx| viewer.crop_rotate(cx, false)),
                        icon_svg("rotate-ccw", theme.text, 16.0),
                    ))
                    .child(panel_button(
                        root,
                        theme,
                        "crop-rotate-cw",
                        false,
                        |root, cx| root.update(cx, |viewer, cx| viewer.crop_rotate(cx, true)),
                        icon_svg("rotate-cw", theme.text, 16.0),
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.text))
                    .child("Flip"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(panel_button(
                        root,
                        theme,
                        "crop-flip-h",
                        flip_h,
                        |root, cx| root.update(cx, |viewer, cx| viewer.crop_flip(cx, true)),
                        icon_svg("flip-horizontal", theme.text, 16.0),
                    ))
                    .child(panel_button(
                        root,
                        theme,
                        "crop-flip-v",
                        flip_v,
                        |root, cx| root.update(cx, |viewer, cx| viewer.crop_flip(cx, false)),
                        icon_svg("flip-vertical", theme.text, 16.0),
                    )),
            )
            .child(div().flex_1())
            .child(
                div().flex().flex_row().justify_end().child(
                    div()
                        .id("crop-reset")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_sm()
                        .text_color(rgb(theme.text_muted))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgb(theme.text)))
                        .child("Reset")
                        .on_click({
                            let root = root.clone();
                            move |_: &ClickEvent, _window, cx| {
                                root.update(cx, |viewer, cx| viewer.crop_reset(cx));
                            }
                        }),
                ),
            )
    }

    /// The blue Save button with its dropdown (overwrite / save as).
    fn render_save_button(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        // Owned handle so the menu closures do not borrow the parameter.
        let root = root.clone();
        div().child(
            div()
                .id("save-button")
                .h(px(36.0))
                .flex()
                .items_center()
                .rounded_md()
                .bg(rgb(theme.accent))
                .text_color(rgb(theme.accent_text))
                .overflow_hidden()
                .child(
                    div()
                        .id("save-main")
                        .px_3()
                        .h(px(36.0))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_sm()
                        .child("Save")
                        .on_click({
                            let root = root.clone();
                            move |_: &ClickEvent, _window, cx| {
                                root.update(cx, |viewer, cx| viewer.save_crop(cx));
                            }
                        }),
                )
                .child(
                    div()
                        .id("save-caret")
                        .w(px(24.0))
                        .h(px(36.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .child(icon_svg("chevron-down", theme.accent_text, 12.0))
                        .on_click({
                            let root = root.clone();
                            move |_: &ClickEvent, _window, cx| {
                                root.update(cx, |viewer, cx| {
                                    viewer.save_menu_open = !viewer.save_menu_open;
                                    cx.notify();
                                });
                            }
                        }),
                ),
        )
    }

    /// The Save dropdown. Painted at the content-row level (after the crop
    /// panel and its ratio grid) so it sits on top instead of behind them.
    fn render_save_menu(&self, root: &Entity<Viewer>, theme: &Theme) -> impl IntoElement {
        let root = root.clone();
        div()
            .absolute()
            // Below the Save button: panel padding (12) + button (36) + gap.
            .top(px(52.0))
            .right(px(12.0))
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
            .child(menu_row(theme, "save", "Overwrite original", None, {
                let root = root.clone();
                move |_window, cx| {
                    root.update(cx, |viewer, cx| viewer.save_crop(cx));
                }
            }))
            .child(menu_row(theme, "copy", "Save as…", None, {
                let root = root.clone();
                move |_window, cx| {
                    root.update(cx, |viewer, cx| viewer.save_crop_as(cx));
                }
            }))
    }

    fn render_loading(&self) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div().w(px(180.0)).h(px(6.0)).rounded_full().with_animation(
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
        let dpi = self.info.as_ref().and_then(|info| info.dpi.clone());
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
            let thumb_h = (viewport * viewport / (viewport + max_offset)).clamp(28.0, viewport);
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
                        this.child(
                            info_card(theme).child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme.text_muted))
                                    .child("Open a folder with Ctrl+O to browse images."),
                            ),
                        )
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
            if disabled {
                theme.text_faint
            } else {
                theme.text
            },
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
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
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

/// A rounded frame icon with the given aspect, as used by the ratio buttons.
fn frame_icon(aspect: f32, color: u32, size: f32, dashed: bool) -> impl IntoElement {
    let data = icons::frame_svg(aspect, color, size.round() as u32, dashed);
    svg()
        .w(px(size))
        .h(px(size))
        .text_color(rgb(color))
        .data(data.as_bytes())
}

/// Aspect-ratio button of the crop panel: frame icon plus optional label.
fn ratio_pick(
    root: &Entity<Viewer>,
    theme: &Theme,
    id: &'static str,
    ratio: Ratio,
    label: Option<&'static str>,
    original_aspect: f32,
    selected: bool,
) -> impl IntoElement {
    let aspect = match ratio {
        Ratio::Free => 1.0,
        Ratio::Original => original_aspect,
        Ratio::Fixed(w, h) => w / h,
    };
    let dashed = ratio == Ratio::Free;
    let label = label.map(ToString::to_string);
    panel_button(
        root,
        theme,
        id,
        selected,
        move |root, cx| {
            root.update(cx, |viewer, cx| viewer.crop_set_ratio(cx, ratio));
        },
        {
            let mut row = div().flex().items_center().gap_2();
            row = row.child(frame_icon(aspect, theme.text, 18.0, dashed));
            if let Some(label) = label {
                row = row.child(div().text_sm().child(label));
            }
            row
        },
    )
}

/// Wide button of the crop panel; `content` is centred inside.
fn panel_button(
    root: &Entity<Viewer>,
    theme: &Theme,
    id: &'static str,
    selected: bool,
    on_click: impl Fn(&Entity<Viewer>, &mut App) + 'static,
    content: impl IntoElement,
) -> impl IntoElement {
    let root = root.clone();
    div()
        .id(id)
        .h(px(40.0))
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .px_2()
        .rounded_md()
        .bg(rgb(if selected {
            theme.active
        } else {
            theme.card_bg
        }))
        .border_1()
        .border_color(rgb(theme.card_border))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(theme.hover)))
        .child(content)
        .on_click(move |_: &ClickEvent, _window, cx| on_click(&root, cx))
}

/// Full-width labelled button of the crop confirmation modal.
fn prompt_button(
    label: &'static str,
    bg: u32,
    text: u32,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("crop-prompt-{label}")))
        .h(px(44.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(10.0))
        .bg(rgb(bg))
        .text_color(rgb(text))
        .font_weight(gpui::FontWeight::BOLD)
        .cursor_pointer()
        .child(div().text_base().child(label))
        .on_click(on_click)
}

/// Cursor shown while hovering or dragging a crop handle.
fn handle_cursor(handle: CropHandle) -> gpui::CursorStyle {
    match handle {
        CropHandle::N | CropHandle::S => gpui::CursorStyle::ResizeUpDown,
        CropHandle::E | CropHandle::W => gpui::CursorStyle::ResizeLeftRight,
        CropHandle::NW | CropHandle::SE => gpui::CursorStyle::ResizeUpLeftDownRight,
        CropHandle::NE | CropHandle::SW => gpui::CursorStyle::ResizeUpRightDownLeft,
    }
}

/// Which handle is under the pointer (image-space point), corners
/// first, within `reach` screen pixels.
fn hit_handle(rect: CropRect, point: (f32, f32), scale: f32) -> Option<CropHandle> {
    const REACH: f32 = 10.0;
    [
        CropHandle::NW,
        CropHandle::NE,
        CropHandle::SW,
        CropHandle::SE,
        CropHandle::N,
        CropHandle::S,
        CropHandle::E,
        CropHandle::W,
    ]
    .into_iter()
    .find(|handle| {
        let (hx, hy) = rect.point_of(*handle);
        ((hx - point.0) * scale).abs() <= REACH && ((hy - point.1) * scale).abs() <= REACH
    })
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
    menu_row(
        theme,
        icon,
        label,
        shortcut,
        move |window, cx| match action {
            MenuAction::Fullscreen => window.toggle_fullscreen(),
            _ => root.update(cx, |viewer, cx| viewer.menu_action(action, cx)),
        },
    )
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
            this.child(
                div()
                    .text_sm()
                    .text_color(rgb(theme.text_muted))
                    .child(shortcut.to_string()),
            )
        })
        .on_click(move |_: &ClickEvent, window, cx| on_click(window, cx))
}

fn menu_divider(theme: &Theme) -> impl IntoElement {
    div().h(px(1.0)).bg(rgb(theme.divider)).mx_1().my_0p5()
}

/// One application row in the Open With submenu: icon (or a generic
/// fallback) plus the application name, launching it on click.
fn open_with_row(
    root: &Entity<Viewer>,
    theme: &Theme,
    index: usize,
    app: &OpenWithApp,
) -> impl IntoElement {
    let root = root.clone();
    div()
        .id(SharedString::from(format!(
            "rustyview-open-with-{index}-{}",
            app.entry.id
        )))
        .px_2()
        .py_1p5()
        .rounded_md()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(theme.menu_hover)))
        .child(
            div()
                .w(px(24.0))
                .h(px(24.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when_some(app.icon.as_ref(), |this, icon| {
                    this.child(
                        img(icon.clone())
                            .object_fit(ObjectFit::Contain)
                            .w(px(24.0))
                            .h(px(24.0)),
                    )
                })
                .when(app.icon.is_none(), |this| {
                    this.child(icon_svg("app-window", theme.text_muted, 20.0))
                }),
        )
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .truncate()
                .text_sm()
                .child(app.entry.name.clone()),
        )
        .on_click(move |_: &ClickEvent, _window, cx| {
            root.update(cx, |viewer, cx| viewer.launch_with(index, cx));
        })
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
    const SHORTCUTS: [(&str, &str); 15] = [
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
        ("Esc", "Cancel crop editing"),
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
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme.text_muted))
                        .child(action),
                )
        }))
}

/// A small pill button inside a dialog card, dispatching `f` on the viewer.
fn dialog_button(
    root: Entity<Viewer>,
    label: &'static str,
    theme: &Theme,
    f: impl Fn(&mut Viewer, &mut Context<Viewer>) + 'static,
) -> impl IntoElement {
    div()
        .id(label)
        .px_2()
        .py_0p5()
        .rounded_md()
        .bg(rgb(theme.menu_hover))
        .cursor_pointer()
        .text_sm()
        .child(label)
        .on_click(move |_: &ClickEvent, _window, cx| {
            root.update(cx, |viewer, cx| f(viewer, cx));
        })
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
    use super::{pan_for_anchor, AnchorGeometry};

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

        for &(old_level, new_level) in &[(1.0, 2.0), (0.5, 3.7), (4.0, 4.0 / 3.0), (2.0, 0.3)] {
            let g = AnchorGeometry {
                old_level,
                new_level,
                ..base
            };
            let new_pan = pan_for_anchor(&g);

            // Image-space point under the anchor before the zoom ...
            let left = (g.canvas_w - g.image_w * old_level) / 2.0 + g.pan_x;
            let top = (g.canvas_h - g.image_h * old_level) / 2.0 + g.pan_y;
            let (ux, uy) = (
                (g.anchor_x - left) / old_level,
                (g.anchor_y - top) / old_level,
            );

            // ... is still under the anchor afterwards.
            let left = (g.canvas_w - g.image_w * new_level) / 2.0 + new_pan.x.as_f32();
            let top = (g.canvas_h - g.image_h * new_level) / 2.0 + new_pan.y.as_f32();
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

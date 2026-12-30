//! The viewer window: thumbnail sidebar, image canvas, info panel, status bar.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, ClickEvent, Context, Entity, FocusHandle, ListAlignment,
    ListState, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ScrollDelta, ScrollEvent,
    Size, Task, Window, div, img, list, prelude::*, px, rgb, size,
};

use crate::decode::{self, DecodeRequest};
use crate::exif::{self, ImageInfo};
use crate::library::{ImageEntry, Library};

const SIDEBAR_WIDTH: f32 = 260.0;
const INFO_PANEL_WIDTH: f32 = 320.0;
const STATUS_BAR_HEIGHT: f32 = 28.0;
const ROW_HEIGHT: f32 = 56.0;
const THUMBNAIL_SIZE: f32 = 40.0;
/// Decode thumbnails at 2x the displayed size for HiDPI screens.
const THUMBNAIL_DECODE_SIZE: u32 = 128;
const SLIDESHOW_INTERVAL: Duration = Duration::from_secs(5);
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 30.0;

// Colors (dark theme, Gwenview-ish neutrals).
const BACKGROUND: u32 = 0x1e1f29;
const SURFACE: u32 = 0x262733;
const SURFACE_HOVER: u32 = 0x2e2f3b;
const SELECTION: u32 = 0x33507a;
const CANVAS_BACKGROUND: u32 = 0x14151c;
const BORDER: u32 = 0x363744;
const TEXT: u32 = 0xdfe1ea;
const TEXT_MUTED: u32 = 0x8a8c9a;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    /// Scale the image so it fits the canvas.
    Fit,
    /// One image pixel per screen pixel.
    Actual,
    /// Explicit zoom level, in "image pixels per logical pixel".
    Level(f32),
}

struct DragState {
    mouse_start: gpui::Point<gpui::Pixels>,
    pan_start: gpui::Point<gpui::Pixels>,
}

pub struct Viewer {
    library: Option<Library>,
    index: usize,
    rotation: u16,
    zoom: Zoom,
    pan: gpui::Point<gpui::Pixels>,
    drag: Option<DragState>,
    /// Canvas area in logical pixels, updated every render.
    canvas_size: Size<gpui::Pixels>,
    scale_factor: f32,
    list_state: ListState,
    show_info: bool,
    info: Option<Arc<ImageInfo>>,
    info_task: Option<Task<()>>,
    slideshow_task: Option<Task<()>>,
    focus_handle: FocusHandle,
}

impl Viewer {
    pub fn new(initial: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            library: None,
            index: 0,
            rotation: 0,
            zoom: Zoom::Fit,
            pan: gpui::Point::default(),
            drag: None,
            canvas_size: size(px(0.0), px(0.0)),
            scale_factor: 1.0,
            list_state: ListState::new(0, ListAlignment::Top, px(ROW_HEIGHT)),
            show_info: false,
            info: None,
            info_task: None,
            slideshow_task: None,
            focus_handle: cx.focus_handle(),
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
        let library = match Library::scan(folder) {
            Ok(library) => library,
            Err(err) => {
                log::error!("failed to scan folder: {err}");
                return;
            }
        };

        self.index = selected
            .as_ref()
            .and_then(|path| library.index_of(path))
            .unwrap_or(0);
        self.rotation = 0;
        self.zoom = Zoom::Fit;
        self.pan = gpui::Point::default();
        self.list_state
            .reset_with_uniform_height(library.entries.len(), px(ROW_HEIGHT));
        self.library = Some(library);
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

    /// The folder currently browsed (test/debug helper).
    pub fn library_folder(&self) -> Option<&std::path::Path> {
        self.library.as_ref().map(|library| library.folder.as_path())
    }

    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.index == index {
            return;
        }
        self.index = index;
        self.rotation = 0;
        self.zoom = Zoom::Fit;
        self.pan = gpui::Point::default();
        self.list_state.scroll_to_reveal_item(index);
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

    pub fn rotate_clockwise(&mut self, cx: &mut Context<Self>) {
        self.rotation = (self.rotation + 90) % 360;
        cx.notify();
    }

    pub fn rotate_counter_clockwise(&mut self, cx: &mut Context<Self>) {
        self.rotation = (self.rotation + 270) % 360;
        cx.notify();
    }

    pub fn toggle_info(&mut self, cx: &mut Context<Self>) {
        self.show_info = !self.show_info;
        cx.notify();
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

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let folder_label = self
            .library
            .as_ref()
            .map(|library| {
                library
                    .folder
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| library.folder.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| "No folder".to_string());
        let count_label = self
            .library
            .as_ref()
            .map_or_else(String::new, |library| {
                format!("{} images", library.entries.len())
            });

        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_sm().truncate().child(folder_label))
                    .child(div().text_sm().text_color(rgb(TEXT_MUTED)).child(count_label)),
            )
            .child(
                list(self.list_state.clone(), move |index, window, cx| {
                    render_row(index, window, cx, this.clone())
                })
                .flex_1(),
            )
    }

    fn render_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("rustyview-canvas")
            .flex_1()
            .relative()
            .overflow_hidden()
            .bg(rgb(CANVAS_BACKGROUND))
            .track_focus(&self.focus_handle)
            .on_scroll(cx.listener(
                |this: &mut Viewer, event: &ScrollEvent, _window, cx| {
                    // Wheel away from the user (negative delta) zooms in.
                    let direction = match &event.delta {
                        ScrollDelta::Pixels(delta) => delta.y.as_f32(),
                        ScrollDelta::Lines(delta) => delta.y,
                    };
                    let factor = if direction < 0.0 { 1.2 } else { 1.0 / 1.2 };
                    let level = (this.current_zoom_level() * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                    this.zoom = Zoom::Level(level);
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
            .child(self.render_image_content(window, cx))
    }

    fn render_image_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.current().cloned() else {
            return self.render_empty_state().into_any_element();
        };

        let request = DecodeRequest {
            path: entry.path,
            rotation: self.rotation,
            max_dimension: None,
        };

        match window.use_asset::<decode::ImageAsset>(&request, cx) {
            Some(Ok(render_image)) => {
                let image_size = render_image.size(0);
                let scale = self.scale_factor.max(0.01);
                let image_width = image_size.width.0 as f32 / scale;
                let image_height = image_size.height.0 as f32 / scale;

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
                        Animation::new(Duration::from_secs(2))
                            .repeat()
                            .with_easing(gpui::pulsating_between(0.1, 0.5)),
                        |this, delta| this.bg(gpui::white().opacity(delta)),
                    ),
            )
    }

    fn render_empty_state(&self) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(rgb(TEXT_MUTED))
            .child(div().text_lg().child("No image selected"))
            .child(
                div()
                    .text_sm()
                    .child("Open a folder with Ctrl+O, or run `rustyview /path/to/photos`"),
            )
    }

    fn render_status_bar(&self) -> impl IntoElement {
        let entry = self.current();
        let total = self
            .library
            .as_ref()
            .map_or(0, |library| library.entries.len());
        let zoom_label = match self.zoom {
            Zoom::Fit => "Fit".to_string(),
            Zoom::Actual => "100%".to_string(),
            Zoom::Level(level) => format!("{:.0}%", level * 100.0),
        };
        let dimensions = entry
            .and_then(|entry| entry.dimensions)
            .map(|(width, height)| format!("{width} × {height}"))
            .unwrap_or_default();
        let rotation = if self.rotation != 0 {
            format!("{}°", self.rotation)
        } else {
            String::new()
        };

        div()
            .h(px(STATUS_BAR_HEIGHT))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_3()
            .text_sm()
            .text_color(rgb(TEXT_MUTED))
            .bg(rgb(SURFACE))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_color(rgb(TEXT))
                    .child(
                        entry
                            .map(|entry| entry.file_name.to_string())
                            .unwrap_or_default(),
                    ),
            )
            .child(if total > 0 {
                format!("{} / {}", self.index + 1, total)
            } else {
                String::new()
            })
            .child(dimensions)
            .child(zoom_label)
            .child(rotation)
    }

    fn render_info_panel(&self) -> impl IntoElement {
        let rows = self
            .info
            .as_ref()
            .map(|info| info.fields.clone())
            .unwrap_or_default();
        let rows_empty = rows.is_empty();

        div()
            .w(px(INFO_PANEL_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child("Details"),
            )
            .child(
                div()
                    .id("rustyview-info")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(label),
                            )
                            .child(div().text_sm().child(value))
                    }))
                    .when(rows_empty, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT_MUTED))
                                .child("No metadata available"),
                        )
                    }),
            )
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale_factor = window.scale_factor();
        let window_size = window.bounds().size;

        let show_sidebar = self.library.is_some();
        let sidebar_width = if show_sidebar { SIDEBAR_WIDTH } else { 0.0 };
        let info_width = if self.show_info { INFO_PANEL_WIDTH } else { 0.0 };
        self.canvas_size = size(
            px((window_size.width.as_f32() - sidebar_width - info_width).max(50.0)),
            px((window_size.height.as_f32() - STATUS_BAR_HEIGHT).max(50.0)),
        );

        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.render_canvas(window, cx))
                    .child(self.render_status_bar()),
            )
            .child(if self.show_info {
                self.render_info_panel().into_any_element()
            } else {
                div().into_any_element()
            })
    }
}

/// Render one sidebar row. Runs inside the virtualized list, so it must not
/// borrow the `Viewer`; it reads everything through the entity instead.
fn render_row(
    index: usize,
    window: &mut Window,
    cx: &mut gpui::App,
    this: Entity<Viewer>,
) -> AnyElement {
    let (selected, entry) = {
        let viewer = this.read(cx);
        let Some(entry) = viewer
            .library
            .as_ref()
            .and_then(|library| library.entries.get(index))
            .cloned()
        else {
            return div().into_any_element();
        };
        (viewer.index == index, entry)
    };

    let request = DecodeRequest {
        path: entry.path,
        rotation: 0,
        max_dimension: Some(THUMBNAIL_DECODE_SIZE),
    };

    let thumbnail: AnyElement = match window.use_asset::<decode::ImageAsset>(&request, cx) {
        Some(Ok(render_image)) => img(render_image)
            .object_fit(ObjectFit::Fill)
            .w(px(THUMBNAIL_SIZE))
            .h(px(THUMBNAIL_SIZE))
            .rounded_sm()
            .flex_none()
            .into_any_element(),
        Some(Err(_)) => div()
            .w(px(THUMBNAIL_SIZE))
            .h(px(THUMBNAIL_SIZE))
            .flex_none()
            .rounded_sm()
            .bg(rgb(CANVAS_BACKGROUND))
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(rgb(TEXT_MUTED))
            .child("?")
            .into_any_element(),
        None => div()
            .w(px(THUMBNAIL_SIZE))
            .h(px(THUMBNAIL_SIZE))
            .flex_none()
            .rounded_sm()
            .bg(rgb(SURFACE_HOVER))
            .into_any_element(),
    };

    let name = entry.file_name.to_string();
    div()
        .id(("rustyview-row", index))
        .h(px(ROW_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .cursor_pointer()
        .bg(if selected {
            rgb(SELECTION)
        } else {
            rgb(SURFACE)
        })
        .hover(move |style| {
            if selected {
                style
            } else {
                style.bg(rgb(SURFACE_HOVER))
            }
        })
        .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut gpui::App| {
            this.update(cx, |viewer, cx| viewer.select(index, cx));
        })
        .child(thumbnail)
        .child(div().flex_1().overflow_hidden().truncate().child(name))
        .into_any_element()
}
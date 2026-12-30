//! Crop editing mode: the working crop rectangle, aspect-ratio constraints,
//! in-mode rotation/flip, and the pipeline that bakes all of that into a
//! saved file.
//!
//! Rectangle coordinates are plain f32 pairs in the *transformed* image's
//! pixel space (i.e. the decoded image after rotation and flips), origin at
//! the top-left — the same space [`crate::decode`] renders in, so the
//! viewer can map screen coordinates straight into it.

use std::path::Path;

use anyhow::Context;
use image::{ImageFormat, RgbaImage, imageops};

/// Smallest allowed crop rectangle side, in image pixels.
pub const MIN_SIDE: f32 = 8.0;

/// Aspect-ratio constraint of the crop rectangle.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ratio {
    /// Any shape.
    Free,
    /// The source image's own aspect (resolved at use time).
    Original,
    /// A fixed `width:height` pair.
    Fixed(f32, f32),
}

/// Which part of the crop rectangle the pointer is dragging.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Handle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

/// Axis-aligned crop rectangle, corners normalised.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct CropRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl CropRect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        }
    }

    pub fn full(base: (f32, f32)) -> Self {
        Self::new(0.0, 0.0, base.0, base.1)
    }

    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    pub fn center_x(&self) -> f32 {
        (self.x0 + self.x1) / 2.0
    }

    pub fn center_y(&self) -> f32 {
        (self.y0 + self.y1) / 2.0
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    /// The rectangle's grab point for a handle, used for hit-testing.
    pub fn point_of(&self, handle: Handle) -> (f32, f32) {
        let cx = self.center_x();
        let cy = self.center_y();
        match handle {
            Handle::N => (cx, self.y0),
            Handle::S => (cx, self.y1),
            Handle::W => (self.x0, cy),
            Handle::E => (self.x1, cy),
            Handle::NW => (self.x0, self.y0),
            Handle::NE => (self.x1, self.y0),
            Handle::SW => (self.x0, self.y1),
            Handle::SE => (self.x1, self.y1),
        }
    }
}

/// The crop mode's working state. `base` is the transformed image size in
/// pixels; `rect` lives in that space.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CropState {
    pub rect: CropRect,
    pub ratio: Ratio,
    /// Clockwise rotation in degrees (0/90/180/270), same unit as the
    /// viewer's display rotation.
    pub rotation: u16,
    pub flip_h: bool,
    pub flip_v: bool,
    pub base: (f32, f32),
}

impl CropState {
    pub fn new(base: (f32, f32), rotation: u16, flip_h: bool, flip_v: bool) -> Self {
        Self {
            rect: CropRect::full(base),
            ratio: Ratio::Free,
            rotation,
            flip_h,
            flip_v,
            base,
        }
    }

    /// The active ratio as `width / height`, or `None` when free. `original`
    /// is the untransformed image size, needed for [`Ratio::Original`].
    pub fn ratio_wh(&self, original: (u32, u32)) -> Option<f32> {
        match self.ratio {
            Ratio::Free => None,
            Ratio::Original => {
                let (w, h) = (original.0 as f32, original.1 as f32);
                Some(if self.rotation.is_multiple_of(180) {
                    w / h
                } else {
                    h / w
                })
            }
            Ratio::Fixed(w, h) => Some(w / h),
        }
    }

    /// Rotate the working image 90° clockwise: the base swaps and the
    /// rectangle is rotated with it.
    pub fn rotate_cw(&mut self) {
        let (w, h) = self.base;
        let r = self.rect;
        self.rect = CropRect::new(h - r.y1, r.x0, h - r.y0, r.x1);
        self.base = (h, w);
        self.rotation = (self.rotation + 90) % 360;
    }

    /// Rotate the working image 90° counter-clockwise.
    pub fn rotate_ccw(&mut self) {
        let (w, h) = self.base;
        let r = self.rect;
        self.rect = CropRect::new(r.y0, w - r.x1, r.y1, w - r.x0);
        self.base = (h, w);
        self.rotation = (self.rotation + 270) % 360;
    }

    /// Mirror the working image, flipping the rectangle accordingly.
    pub fn flip(&mut self, horizontal: bool) {
        let (w, h) = self.base;
        if horizontal {
            let r = self.rect;
            self.rect = CropRect::new(w - r.x1, r.y0, w - r.x0, r.y1);
            self.flip_h = !self.flip_h;
        } else {
            let r = self.rect;
            self.rect = CropRect::new(r.x0, h - r.y1, r.x1, h - r.y0);
            self.flip_v = !self.flip_v;
        }
    }

    /// Re-fit the rectangle to the active ratio, keeping its centre.
    pub fn refit(&mut self, original: (u32, u32)) {
        if let Some(ratio) = self.ratio_wh(original) {
            self.rect = fit_ratio(self.rect, ratio, self.base);
        }
    }
}

/// Keep a rectangle inside `base` with at least [`MIN_SIDE`] per axis, by
/// clamping its size and then shifting its centre as far in as possible.
pub fn constrain(r: CropRect, base: (f32, f32)) -> CropRect {
    let (bw, bh) = base;
    let w = r.width().max(MIN_SIDE.min(bw)).min(bw);
    let h = r.height().max(MIN_SIDE.min(bh)).min(bh);
    let cx = r.center_x().clamp(w / 2.0, bw - w / 2.0);
    let cy = r.center_y().clamp(h / 2.0, bh - h / 2.0);
    CropRect::new(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0)
}

/// Translate by `(dx, dy)`, sliding along the edges when it would leave
/// `base`.
pub fn move_rect(r: CropRect, dx: f32, dy: f32, base: (f32, f32)) -> CropRect {
    let (bw, bh) = base;
    let x = (r.x0 + dx).clamp(0.0, bw - r.width());
    let y = (r.y0 + dy).clamp(0.0, bh - r.height());
    CropRect::new(x, y, x + r.width(), y + r.height())
}

/// A rectangle of size `(w, h)` growing from `anchor` in the direction of
/// `signs`, scaled down (anchor stays put) until it fits `base`.
fn anchored_rect(
    anchor: (f32, f32),
    signs: (f32, f32),
    mut w: f32,
    mut h: f32,
    base: (f32, f32),
) -> CropRect {
    let (bw, bh) = base;
    let avail_w = if signs.0 > 0.0 { bw - anchor.0 } else { anchor.0 };
    let avail_h = if signs.1 > 0.0 { bh - anchor.1 } else { anchor.1 };
    let scale = (avail_w / w).min(avail_h / h).min(1.0);
    w = (w * scale).max(MIN_SIDE.min(avail_w));
    h = (h * scale).max(MIN_SIDE.min(avail_h));
    let x = anchor.0 + signs.0 * w;
    let y = anchor.1 + signs.1 * h;
    CropRect::new(anchor.0.min(x), anchor.1.min(y), anchor.0.max(x), anchor.1.max(y))
}

/// A rectangle drawn from `start` to `current`, optionally locked to `ratio`.
/// Both points are clamped into `base` first, so the selection can never
/// leave the picture — even when the drag starts on the dimmed area.
pub fn new_rect(
    start: (f32, f32),
    current: (f32, f32),
    ratio: Option<f32>,
    base: (f32, f32),
) -> CropRect {
    let (bw, bh) = base;
    let start = (start.0.clamp(0.0, bw), start.1.clamp(0.0, bh));
    let current = (current.0.clamp(0.0, bw), current.1.clamp(0.0, bh));
    let mut w = (current.0 - start.0).abs();
    let mut h = (current.1 - start.1).abs();
    if let Some(ratio) = ratio {
        apply_ratio(&mut w, &mut h, ratio);
    }
    let signs = (
        if current.0 < start.0 { -1.0 } else { 1.0 },
        if current.1 < start.1 { -1.0 } else { 1.0 },
    );
    anchored_rect(start, signs, w.max(MIN_SIDE), h.max(MIN_SIDE), base)
}

/// Drag `handle` towards `target` (image space), optionally locked to
/// `ratio`; the opposite corner/edge stays put.
pub fn resize_rect(
    r: CropRect,
    handle: Handle,
    target: (f32, f32),
    ratio: Option<f32>,
    base: (f32, f32),
) -> CropRect {
    let raw = match handle {
        Handle::N => CropRect::new(r.x0, target.1, r.x1, r.y1),
        Handle::S => CropRect::new(r.x0, r.y0, r.x1, target.1),
        Handle::W => CropRect::new(target.0, r.y0, r.x1, r.y1),
        Handle::E => CropRect::new(r.x0, r.y0, target.0, r.y1),
        Handle::NW => CropRect::new(target.0, target.1, r.x1, r.y1),
        Handle::NE => CropRect::new(r.x0, target.1, target.0, r.y1),
        Handle::SW => CropRect::new(target.0, r.y0, r.x1, target.1),
        Handle::SE => CropRect::new(r.x0, r.y0, target.0, target.1),
    };
    let Some(ratio) = ratio else {
        return constrain(raw, base);
    };
    let mut w = raw.width();
    let mut h = raw.height();
    apply_ratio(&mut w, &mut h, ratio);
    w = w.max(MIN_SIDE);
    h = h.max(MIN_SIDE);
    match handle {
        // Corners grow from the opposite corner.
        Handle::NW => anchored_rect((r.x1, r.y1), (-1.0, -1.0), w, h, base),
        Handle::NE => anchored_rect((r.x0, r.y1), (1.0, -1.0), w, h, base),
        Handle::SW => anchored_rect((r.x1, r.y0), (-1.0, 1.0), w, h, base),
        Handle::SE => anchored_rect((r.x0, r.y0), (1.0, 1.0), w, h, base),
        // Edges keep the opposite edge and the centre of the other axis.
        Handle::N => {
            let (bw, _) = base;
            let mut h = h.min(r.y1);
            let mut w = h * ratio;
            if w > bw {
                w = bw;
                h = w / ratio;
            }
            let cx = r.center_x().clamp(w / 2.0, bw - w / 2.0);
            CropRect::new(cx - w / 2.0, r.y1 - h, cx + w / 2.0, r.y1)
        }
        Handle::S => {
            let (bw, bh) = base;
            let mut h = h.min(bh - r.y0);
            let mut w = h * ratio;
            if w > bw {
                w = bw;
                h = w / ratio;
            }
            let cx = r.center_x().clamp(w / 2.0, bw - w / 2.0);
            CropRect::new(cx - w / 2.0, r.y0, cx + w / 2.0, r.y0 + h)
        }
        Handle::W => {
            let (bw, bh) = base;
            let mut w = w.min(r.x1);
            let mut h = w / ratio;
            if h > bh {
                h = bh;
                w = h * ratio;
            }
            let cy = r.center_y().clamp(h / 2.0, bh - h / 2.0);
            CropRect::new(r.x1 - w, cy - h / 2.0, r.x1, cy + h / 2.0).clamp_x(bw)
        }
        Handle::E => {
            let (bw, bh) = base;
            let mut w = w.min(bw - r.x0);
            let mut h = w / ratio;
            if h > bh {
                h = bh;
                w = h * ratio;
            }
            let cy = r.center_y().clamp(h / 2.0, bh - h / 2.0);
            CropRect::new(r.x0, cy - h / 2.0, r.x0 + w, cy + h / 2.0).clamp_x(bw)
        }
    }
}

/// Largest rectangle with `ratio` (w/h) centred on `r`'s centre, inside
/// `base` and not larger than `r`.
pub fn fit_ratio(r: CropRect, ratio: f32, base: (f32, f32)) -> CropRect {
    let (bw, bh) = base;
    let w = r.width().min(r.height() * ratio).min(bw);
    let h = w / ratio;
    let cx = r.center_x().clamp(w / 2.0, bw - w / 2.0);
    let cy = r.center_y().clamp(h / 2.0, bh - h / 2.0);
    CropRect::new(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0)
}

/// Scale `h` from `w` (or vice versa) so `w/h == ratio`, keeping the larger
/// deviation — the axis the user pulled further wins.
fn apply_ratio(w: &mut f32, h: &mut f32, ratio: f32) {
    if *h <= 0.0 || *w <= 0.0 {
        return;
    }
    if *w / *h > ratio {
        *h = *w / ratio;
    } else {
        *w = *h * ratio;
    }
}

impl CropRect {
    fn clamp_x(self, bw: f32) -> Self {
        let w = self.width().min(bw);
        let x0 = self.center_x().clamp(w / 2.0, bw - w / 2.0) - w / 2.0;
        CropRect::new(x0, self.y0, x0 + w, self.y1)
    }
}

// --- save pipeline ------------------------------------------------------------

/// Formats we can both decode and encode, i.e. what crop mode accepts.
const ENCODABLE: &[&str] = &["png", "jpg", "jpeg", "jfif", "webp", "bmp", "tif", "tiff"];

pub fn is_encodable(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ENCODABLE.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Cut `rect` (in the buffer's own pixel space) out of `buffer`.
pub fn crop_buffer(buffer: RgbaImage, rect: CropRect) -> RgbaImage {
    let x = rect.x0.round().max(0.0) as u32;
    let y = rect.y0.round().max(0.0) as u32;
    let w = rect.width().round().max(1.0) as u32;
    let h = rect.height().round().max(1.0) as u32;
    // crop_imm silently clips, but rects are constrained to the base anyway.
    imageops::crop_imm(&buffer, x, y, w, h).to_image()
}

/// Apply the working rotation/flips/crop to an already decoded buffer.
pub fn edited_from(buffer: RgbaImage, state: &CropState) -> RgbaImage {
    let mut buffer = match state.rotation {
        90 => imageops::rotate90(&buffer),
        180 => imageops::rotate180(&buffer),
        270 => imageops::rotate270(&buffer),
        _ => buffer,
    };
    if state.flip_h {
        buffer = imageops::flip_horizontal(&buffer);
    }
    if state.flip_v {
        buffer = imageops::flip_vertical(&buffer);
    }
    crop_buffer(buffer, state.rect)
}

/// Decode `path`, apply the working rotation/flips and crop, returning the
/// exact pixel buffer the save will write.
pub fn edited_image(path: &Path, state: &CropState) -> anyhow::Result<RgbaImage> {
    let buffer = image::ImageReader::open(path)?.decode()?.to_rgba8();
    Ok(edited_from(buffer, state))
}

/// Write `image` to `path`, picking the encoder from the extension. JPEG
/// gets quality 90; the other formats use their sane defaults.
pub fn save_image(path: &Path, image: &RgbaImage) -> anyhow::Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let file = std::fs::File::create(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    if matches!(ext.as_str(), "jpg" | "jpeg" | "jfif") {
        use image::ImageEncoder;
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 90);
        encoder.write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ColorType::Rgba8.into(),
        )?;
    } else {
        let format = match ext.as_str() {
            "webp" => ImageFormat::WebP,
            "bmp" => ImageFormat::Bmp,
            "tif" | "tiff" => ImageFormat::Tiff,
            _ => ImageFormat::Png,
        };
        image::DynamicImage::ImageRgba8(image.clone()).write_to(&mut writer, format)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: (f32, f32) = (100.0, 50.0);

    #[test]
    fn move_rect_slides_along_edges() {
        let r = CropRect::new(10.0, 10.0, 40.0, 40.0);
        let moved = move_rect(r, -50.0, -50.0, BASE);
        assert_eq!(moved, CropRect::new(0.0, 0.0, 30.0, 30.0));
        let moved = move_rect(r, 500.0, 500.0, BASE);
        assert_eq!(moved, CropRect::new(70.0, 20.0, 100.0, 50.0));
    }

    #[test]
    fn new_rect_respects_ratio_and_bounds() {
        let r = new_rect((0.0, 0.0), (200.0, 40.0), Some(1.0), BASE);
        assert_eq!(r, CropRect::new(0.0, 0.0, 50.0, 50.0));
        let r = new_rect((100.0, 50.0), (20.0, 10.0), None, BASE);
        assert_eq!(r, CropRect::new(20.0, 10.0, 100.0, 50.0));
    }

    #[test]
    fn new_rect_clamps_to_base() {
        // A drag that starts and ends outside the picture still yields the
        // full rectangle, never something beyond the edges.
        let r = new_rect((-50.0, -50.0), (200.0, 200.0), None, BASE);
        assert_eq!(r, CropRect::full(BASE));
        let r = new_rect((-50.0, 10.0), (30.0, 10.0), None, BASE);
        assert_eq!(r, CropRect::new(0.0, 10.0, 30.0, 18.0));
    }

    #[test]
    fn resize_corner_keeps_ratio() {
        let r = CropRect::new(0.0, 0.0, 40.0, 20.0);
        let r = resize_rect(r, Handle::SE, (64.0, 64.0), Some(1.0), BASE);
        assert_eq!(r, CropRect::new(0.0, 0.0, 50.0, 50.0));
    }

    #[test]
    fn resize_edge_with_ratio_keeps_cross_centre() {
        let r = CropRect::new(20.0, 20.0, 60.0, 40.0);
        let r = resize_rect(r, Handle::E, (80.0, 30.0), Some(2.0), BASE);
        assert_eq!(r.width(), 60.0);
        assert_eq!(r.height(), 30.0);
        assert!((r.center_y() - 30.0).abs() < 1e-3);
    }

    #[test]
    fn rotate_maps_rect_and_base() {
        let mut state = CropState::new(BASE, 0, false, false);
        state.rect = CropRect::new(10.0, 5.0, 30.0, 25.0);
        state.rotate_cw();
        assert_eq!(state.base, (50.0, 100.0));
        assert_eq!(state.rect, CropRect::new(25.0, 10.0, 45.0, 30.0));
        state.rotate_cw();
        assert_eq!(state.base, (100.0, 50.0));
        assert_eq!(state.rect, CropRect::new(70.0, 25.0, 90.0, 45.0));
    }

    #[test]
    fn rotate_ccw_maps_rect_and_base() {
        let mut state = CropState::new(BASE, 0, false, false);
        state.rect = CropRect::new(10.0, 5.0, 30.0, 25.0);
        state.rotate_ccw();
        assert_eq!(state.base, (50.0, 100.0));
        assert_eq!(state.rect, CropRect::new(5.0, 70.0, 25.0, 90.0));
    }

    #[test]
    fn flip_mirrors_rect() {
        let mut state = CropState::new(BASE, 0, false, false);
        state.rect = CropRect::new(10.0, 5.0, 30.0, 25.0);
        state.flip(true);
        assert_eq!(state.rect, CropRect::new(70.0, 5.0, 90.0, 25.0));
        state.flip(false);
        assert_eq!(state.rect, CropRect::new(70.0, 25.0, 90.0, 45.0));
    }

    #[test]
    fn fit_ratio_keeps_centre_and_fits() {
        let r = fit_ratio(CropRect::new(0.0, 0.0, 100.0, 50.0), 2.0, BASE);
        assert_eq!(r, CropRect::new(0.0, 0.0, 100.0, 50.0));
        let r = fit_ratio(CropRect::new(10.0, 10.0, 90.0, 40.0), 1.0, BASE);
        assert_eq!(r, CropRect::new(35.0, 10.0, 65.0, 40.0));
    }

    #[test]
    fn edited_image_crops_and_rotates() {
        let dir = std::env::temp_dir().join(format!("rustyview-crop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("grad.png");
        // 4x2 gradient: red increases left-to-right.
        let mut img = image::RgbaImage::new(4, 2);
        for y in 0..2 {
            for x in 0..4 {
                img.put_pixel(x, y, image::Rgba([x as u8 * 40, 0, 0, 255]));
            }
        }
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                ImageFormat::Png,
            )
            .unwrap();

        let mut state = CropState::new((4.0, 2.0), 0, false, false);
        state.rect = CropRect::new(1.0, 0.0, 3.0, 2.0);
        let out = edited_image(&file, &state).unwrap();
        assert_eq!(out.dimensions(), (2, 2));
        // Left column of the crop is source column 1 (red 40).
        assert_eq!(out.get_pixel(0, 0).0[0], 40);

        // 90° clockwise: the 4x2 source becomes 2x4.
        let mut state = CropState::new((4.0, 2.0), 90, false, false);
        state.rect = CropRect::full((2.0, 4.0));
        let out = edited_image(&file, &state).unwrap();
        assert_eq!(out.dimensions(), (2, 4));

        std::fs::remove_dir_all(&dir).ok();
    }
}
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
use image::{
    codecs::{
        gif::{GifDecoder, GifEncoder, Repeat},
        ico::{IcoEncoder, IcoFrame},
    },
    imageops, AnimationDecoder, Frame, ImageFormat, RgbaImage,
};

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
    let avail_w = if signs.0 > 0.0 {
        bw - anchor.0
    } else {
        anchor.0
    };
    let avail_h = if signs.1 > 0.0 {
        bh - anchor.1
    } else {
        anchor.1
    };
    let scale = (avail_w / w).min(avail_h / h).min(1.0);
    w = (w * scale).max(MIN_SIDE.min(avail_w));
    h = (h * scale).max(MIN_SIDE.min(avail_h));
    let x = anchor.0 + signs.0 * w;
    let y = anchor.1 + signs.1 * h;
    CropRect::new(
        anchor.0.min(x),
        anchor.1.min(y),
        anchor.0.max(x),
        anchor.1.max(y),
    )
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
const ENCODABLE: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "webp", "bmp", "tif", "tiff", "gif", "ico", "heic", "heif",
    "jp2", "j2k", "j2c",
];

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
/// exact pixel buffer the save will write. EXIF orientation is baked in first,
/// so the saved pixels match the upright image the editor showed.
pub fn edited_image(path: &Path, state: &CropState) -> anyhow::Result<RgbaImage> {
    let reader = image::ImageReader::open(path)?;
    let format = reader.format();
    let buffer = reader.decode()?.to_rgba8();
    let buffer = crate::decode::orient_buffer(path, format, buffer);
    Ok(edited_from(buffer, state))
}

/// Cap on animation frames written back out, mirroring the decode cap.
const MAX_GIF_FRAMES: usize = 500;

/// Decode every frame of `path` and apply the working rotation/flips/crop to
/// each, so saving a GIF keeps its animation. The crop rect lives in image
/// space, so the same rect fits every frame; frames whose dimensions differ
/// from the first (odd partial-frame GIFs) pass through untouched. Non-GIF
/// sources yield a single edited frame.
pub fn edited_gif_frames(path: &Path, state: &CropState) -> anyhow::Result<Vec<Frame>> {
    let reader = image::ImageReader::open(path)?;
    let format = reader.format();
    let frames: Vec<Frame> = if format == Some(ImageFormat::Gif) {
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        GifDecoder::new(file)?
            .into_frames()
            .take(MAX_GIF_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()?
    } else {
        // Non-animated source: bake in EXIF orientation like the still path.
        let image = reader.decode()?.to_rgba8();
        vec![Frame::new(crate::decode::orient_buffer(
            path, format, image,
        ))]
    };
    if frames.is_empty() {
        anyhow::bail!("{} has no image frames", path.display());
    }
    let base_dims = frames[0].buffer().dimensions();
    let mut edited = Vec::with_capacity(frames.len());
    for frame in frames {
        let delay = frame.delay();
        let (left, top) = (frame.left(), frame.top());
        let buffer = if frame.buffer().dimensions() == base_dims {
            edited_from(frame.into_buffer(), state)
        } else {
            frame.into_buffer()
        };
        edited.push(Frame::from_parts(buffer, left, top, delay));
    }
    Ok(edited)
}

/// Write `frames` as a GIF. More than one frame loops forever; every frame
/// keeps its own delay.
pub fn save_gif_frames(path: &Path, frames: &[Frame]) -> anyhow::Result<()> {
    let file =
        std::fs::File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    let mut encoder = GifEncoder::new(&mut writer);
    if frames.len() > 1 {
        encoder.set_repeat(Repeat::Infinite)?;
    }
    for frame in frames {
        let buffer = frame.buffer().clone();
        encoder.encode_frame(Frame::from_parts(
            buffer,
            frame.left(),
            frame.top(),
            frame.delay(),
        ))?;
    }
    Ok(())
}

/// Apply `state` and write the result to `path`, returning the new pixel
/// dimensions. GIF targets keep the source animation when the file itself is
/// animated and no crop was applied in the editor yet — applied crops flatten
/// to a single frame by design, since the working image is one buffer.
pub fn save_edited(
    path: &Path,
    base: Option<RgbaImage>,
    state: &CropState,
) -> anyhow::Result<(u32, u32)> {
    let target_is_gif = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
    if base.is_none() && target_is_gif {
        let frames = edited_gif_frames(path, state)?;
        let (w, h) = frames[0].buffer().dimensions();
        save_gif_frames(path, &frames)?;
        return Ok((w, h));
    }
    let edited = match base {
        Some(buffer) => edited_from(buffer, state),
        None => edited_image(path, state)?,
    };
    let dims = edited.dimensions();
    save_image(path, &edited)?;
    Ok(dims)
}

/// Write `image` to `path`, picking the encoder from the extension. JPEG
/// and HEIC get quality 90; JPEG 2000 is written **losslessly** (the 5-3
/// reversible kernel — a crop-save should not silently degrade, and on
/// test images lossless 5-3 came out smaller than every 9-7 lossy
/// variant); ICO is capped at its 256×256 entry limit; GIF writes a
/// single still frame; anything else is rejected rather than silently
/// encoded as PNG under the wrong name.
pub fn save_image(path: &Path, image: &RgbaImage) -> anyhow::Result<()> {
    use std::io::Write;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !ENCODABLE.contains(&ext.as_str()) {
        anyhow::bail!("cannot write .{ext} files");
    }
    let file =
        std::fs::File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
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
    } else if matches!(ext.as_str(), "heic" | "heif") {
        // The pure-Rust encoder codes alpha as an auxiliary item when any
        // pixel is not fully opaque.
        let heic = heic_rs::Image {
            data: image.as_raw().clone(),
            width: image.width(),
            height: image.height(),
            layout: heic_rs::PixelLayout::Rgba8,
        };
        let bytes = heic_rs::encode(&heic, &heic_rs::EncodeOptions::lossy(90))
            .map_err(|err| anyhow::anyhow!("HEIC encode failed: {err}"))?;
        writer.write_all(&bytes)?;
    } else if matches!(ext.as_str(), "jp2" | "j2k" | "j2c") {
        let mut opts = oxideav_jpeg2000::EncodeOptions::new();
        if matches!(ext.as_str(), "j2k" | "j2c") {
            // Bare codestream instead of the JP2 file wrapper.
            opts = opts.with_container(oxideav_jpeg2000::Container::J2k);
        }
        let bytes =
            oxideav_jpeg2000::encode_rgba8(image.width(), image.height(), image.as_raw(), &opts)
                .map_err(|err| anyhow::anyhow!("JPEG 2000 encode failed: {err}"))?;
        writer.write_all(&bytes)?;
    } else if ext == "gif" {
        save_gif_frames(path, &[Frame::new(image.clone())])?;
    } else if ext == "ico" {
        // ICO entries are at most 256×256; shrink bigger images like the
        // thumbnails do.
        let (w, h) = (image.width(), image.height());
        let image = if w.max(h) > 256 {
            let scale = 256.0 / w.max(h) as f64;
            let nw = ((w as f64) * scale).round().max(1.0) as u32;
            let nh = ((h as f64) * scale).round().max(1.0) as u32;
            imageops::resize(image, nw, nh, imageops::FilterType::Triangle)
        } else {
            image.clone()
        };
        let frame = IcoFrame::as_png(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )?;
        IcoEncoder::new(&mut writer).encode_images(&[frame])?;
    } else {
        let format = match ext.as_str() {
            "png" => ImageFormat::Png,
            "webp" => ImageFormat::WebP,
            "bmp" => ImageFormat::Bmp,
            _ => ImageFormat::Tiff, // "tif" | "tiff"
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

    /// Two-frame GIF helper: solid red and blue 4x3 frames, 70 ms each.
    fn write_two_frame_gif(path: &std::path::Path) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        let mut encoder = GifEncoder::new(&mut writer);
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for color in [image::Rgba([255, 0, 0, 255]), image::Rgba([0, 0, 255, 255])] {
            let buffer = image::ImageBuffer::from_pixel(4, 3, color);
            encoder
                .encode_frame(Frame::from_parts(
                    buffer,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(70, 1),
                ))
                .unwrap();
        }
    }

    fn gif_frames(path: &std::path::Path) -> Vec<Frame> {
        let file = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        GifDecoder::new(file)
            .unwrap()
            .into_frames()
            .collect::<image::ImageResult<Vec<_>>>()
            .unwrap()
    }

    #[test]
    fn gif_save_preserves_animation_and_crop() {
        let dir = std::env::temp_dir().join(format!("rustyview-gif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("anim.gif");
        write_two_frame_gif(&source);

        // Crop the left half of every frame through the unified save path.
        let mut state = CropState::new((4.0, 3.0), 0, false, false);
        state.rect = CropRect::new(0.0, 0.0, 2.0, 3.0);
        let (w, h) = save_edited(&source, None, &state).unwrap();
        assert_eq!((w, h), (2, 3));

        let frames = gif_frames(&source);
        assert_eq!(frames.len(), 2, "animation must survive the save");
        for frame in &frames {
            assert_eq!(frame.buffer().dimensions(), (2, 3));
            assert_eq!(frame.delay(), image::Delay::from_numer_denom_ms(70, 1));
        }
        // Frame colours survive the crop: red first, blue second.
        assert_eq!(frames[0].buffer().get_pixel(0, 0).0[0], 255);
        assert_eq!(frames[1].buffer().get_pixel(0, 0).0[2], 255);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gif_still_single_frame_and_non_gif_fallback() {
        let dir = std::env::temp_dir().join(format!("rustyview-gif2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // A still GIF writes exactly one frame.
        let still = dir.join("still.gif");
        let img = image::ImageBuffer::from_pixel(3, 3, image::Rgba([0, 255, 0, 255]));
        save_image(&still, &img).unwrap();
        assert_eq!(gif_frames(&still).len(), 1);

        // Non-GIF sources fall back to a single edited frame.
        let png = dir.join("flat.png");
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&png).unwrap()),
                ImageFormat::Png,
            )
            .unwrap();
        let state = CropState::new((3.0, 3.0), 0, false, false);
        let frames = edited_gif_frames(&png, &state).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].buffer().dimensions(), (3, 3));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ico_save_caps_at_256_and_unknown_ext_rejected() {
        let dir = std::env::temp_dir().join(format!("rustyview-ico-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 300x200 shrinks to the 256-wide ICO limit, keeping the aspect.
        let img = image::ImageBuffer::from_pixel(300, 200, image::Rgba([9, 9, 9, 255]));
        let ico = dir.join("icon.ico");
        save_image(&ico, &img).unwrap();
        let reader = image::ImageReader::open(&ico).unwrap();
        assert_eq!(reader.format(), Some(ImageFormat::Ico));
        let decoded = reader.decode().unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (256, 171),
            "ICO should keep the aspect within the 256 cap"
        );

        // Unknown extensions are rejected instead of writing PNG bytes.
        let bogus = dir.join("photo.xyz");
        assert!(save_image(&bogus, &img).is_err());
        assert!(!bogus.exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Crop-save roundtrips through the new encoders and back through
    /// rustyview's own decode path: HEIC is lossy (quality 90, quadrant
    /// centres tolerate codec drift), JPEG 2000 is lossless (exact).
    #[test]
    fn save_image_roundtrips_heic_and_jpeg2000() {
        use crate::decode::{decode_flat, DecodeRequest};
        let dir = std::env::temp_dir().join(format!("rustyview-codec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 32x32 with four opaque colour quadrants.
        let mut img = RgbaImage::new(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                let px = match (x < 16, y < 16) {
                    (true, true) => image::Rgba([255, 0, 0, 255]),
                    (false, true) => image::Rgba([0, 255, 0, 255]),
                    (true, false) => image::Rgba([0, 0, 255, 255]),
                    (false, false) => image::Rgba([255, 255, 0, 255]),
                };
                img.put_pixel(x, y, px);
            }
        }
        let request = |path: &std::path::Path| DecodeRequest {
            path: path.to_path_buf(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        };

        // HEIC: lossy — sample quadrant centres, allow codec drift.
        let heic = dir.join("out.heic");
        save_image(&heic, &img).unwrap();
        let back = decode_flat(&request(&heic)).unwrap();
        assert_eq!(back.dimensions(), (32, 32));
        for (x, y, want) in [
            (8, 8, image::Rgba([255, 0, 0, 255])),
            (24, 8, image::Rgba([0, 255, 0, 255])),
            (8, 24, image::Rgba([0, 0, 255, 255])),
            (24, 24, image::Rgba([255, 255, 0, 255])),
        ] {
            let got = back.get_pixel(x, y).0;
            for (g, w) in got.iter().zip(want.0.iter()) {
                assert!(
                    g.abs_diff(*w) <= 8,
                    "HEIC quadrant ({x},{y}): got {got:?}, want {want:?}"
                );
            }
        }

        // JPEG 2000: lossless 5-3 — exact, in both container shapes.
        for name in ["jp2", "j2k"] {
            let path = dir.join(format!("out.{name}"));
            save_image(&path, &img).unwrap();
            let back = decode_flat(&request(&path)).unwrap();
            assert_eq!(back, img, "JPEG 2000 .{name} roundtrip must be exact");
        }

        std::fs::remove_dir_all(&dir).ok();
    }
}

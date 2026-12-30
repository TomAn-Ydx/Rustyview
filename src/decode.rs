//! Image decoding: file on disk -> gpui [`RenderImage`].
//!
//! Decoding runs off the main thread through gpui's asset system
//! ([`ImageAsset`]), which caches results per [`DecodeRequest`]. Animated GIFs
//! keep all their frames; rotation and thumbnail downscaling are applied here
//! because gpui has no transform support.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use gpui::{App, Asset, RenderImage};
use image::{AnimationDecoder, Frame, ImageFormat as EncodedFormat, ImageReader, RgbaImage};
use image::codecs::gif::GifDecoder;
use image::imageops;

/// Cap on animated frames we decode, so a pathological GIF can't eat all RAM.
const MAX_ANIMATION_FRAMES: usize = 500;

/// Longest-side bounds for rasterized SVGs. Vector art is exact at any
/// resolution, so tiny icons are scaled *up* to stay visible (the viewer
/// opens small images at 100%), and huge viewBoxes are scaled *down* to
/// keep the pixel buffer sane.
const MIN_SVG_DIMENSION: f32 = 512.0;
const MAX_SVG_DIMENSION: f32 = 4096.0;

/// System fonts for SVG text, scanned once per process and shared.
///
/// fontdb's generic-family defaults are Windows fonts (Arial, Times New
/// Roman, ...), which Linux systems usually lack — with those, any SVG using
/// `font-family: sans-serif` would render no text at all. So the generic
/// families are pointed at the first installed font of each kind instead.
static SVG_FONTS: std::sync::LazyLock<resvg::usvg::FontdbResolver> =
    std::sync::LazyLock::new(|| {
        resvg::usvg::FontdbResolver::new(|| {
            let mut db = resvg::usvg::fontdb::Database::new();
            db.load_system_fonts();
            fn pick(db: &resvg::usvg::fontdb::Database, candidates: &[&str]) -> Option<String> {
                candidates
                    .iter()
                    .copied()
                    .find(|name| {
                        db.faces().any(|face| {
                            face.families
                                .iter()
                                .any(|(family, _)| family.eq_ignore_ascii_case(name))
                        })
                    })
                    .map(str::to_string)
            }
            if let Some(family) =
                pick(&db, &["Noto Sans", "DejaVu Sans", "Liberation Sans", "Arial", "Verdana"])
            {
                db.set_sans_serif_family(family);
            }
            if let Some(family) = pick(
                &db,
                &[
                    "Noto Serif",
                    "DejaVu Serif",
                    "Liberation Serif",
                    "Times New Roman",
                    "Times",
                ],
            ) {
                db.set_serif_family(family);
            }
            if let Some(family) = pick(
                &db,
                &[
                    "DejaVu Sans Mono",
                    "Noto Sans Mono",
                    "Liberation Mono",
                    "Courier New",
                ],
            ) {
                db.set_monospace_family(family);
            }
            db
        })
    });

/// What to decode, used as the cache key of [`ImageAsset`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DecodeRequest {
    pub path: PathBuf,
    /// Clockwise rotation in degrees: one of 0, 90, 180, 270.
    pub rotation: u16,
    /// Mirror the image horizontally.
    pub flip_horizontal: bool,
    /// Mirror the image vertically.
    pub flip_vertical: bool,
    /// If set, the longest side is downscaled to at most this many pixels.
    /// Used for thumbnails and the info panel preview.
    pub max_dimension: Option<u32>,
    /// Bumped when a file is overwritten, so the asset cache does not keep
    /// serving the pre-edit pixels.
    pub generation: u64,
}

/// Decode an image from disk. Blocking; call from a background thread.
pub fn decode(request: &DecodeRequest) -> anyhow::Result<Arc<RenderImage>> {
    let frames = base_frames(&request.path)?;

    let frames: Vec<Frame> = frames
        .into_iter()
        .map(|frame| {
            let delay = frame.delay();
            let mut buffer = frame.into_buffer();
            buffer = rotate(&buffer, request.rotation);
            if request.flip_horizontal {
                buffer = imageops::flip_horizontal(&buffer);
            }
            if request.flip_vertical {
                buffer = imageops::flip_vertical(&buffer);
            }
            if let Some(max_dimension) = request.max_dimension {
                buffer = downscale(buffer, max_dimension);
            }
            // gpui stores `RenderImage` buffers as BGRA, so hand it BGRA too
            // (its own decoders do the same swap).
            for pixel in buffer.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            Frame::from_parts(buffer, 0, 0, delay)
        })
        .collect();

    Ok(Arc::new(RenderImage::new(frames)))
}

/// The decoded frames as stored on disk, before any request transforms.
fn base_frames(path: &Path) -> anyhow::Result<Vec<Frame>> {
    if crate::library::is_svg(path) {
        return Ok(vec![Frame::new(render_svg(path)?)]);
    }
    let reader = ImageReader::open(path)?;
    if reader.format() == Some(EncodedFormat::Gif) {
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        let decoder = GifDecoder::new(file)?;
        decoder
            .into_frames()
            .take(MAX_ANIMATION_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()
            .map_err(Into::into)
    } else {
        Ok(vec![Frame::new(reader.decode()?.to_rgba8())])
    }
}

/// Rasterize an SVG file with resvg onto a white background. The rendered
/// size follows the SVG's intrinsic size, clamped to the [`MIN_SVG_DIMENSION`]
/// / [`MAX_SVG_DIMENSION`] band (uniform scale, so the aspect never changes).
fn render_svg(path: &Path) -> anyhow::Result<RgbaImage> {
    let data = std::fs::read(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    // Relative <image href="..."> references resolve against the SVG's folder.
    let options = resvg::usvg::Options {
        resources_dir: path.parent().map(|parent| parent.to_path_buf()),
        ..Default::default()
    };
    let resolvers = resvg::usvg::Resolvers {
        image_href: Default::default(),
        font: &*SVG_FONTS,
    };
    let tree = resvg::usvg::Tree::from_data(&data, &options, &resolvers)?;

    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    let longest = width.max(height);
    anyhow::ensure!(longest.is_finite() && longest > 0.0, "SVG has no size");
    let scale = longest.clamp(MIN_SVG_DIMENSION, MAX_SVG_DIMENSION) / longest;
    let width = (width * scale).round().max(1.0) as u32;
    let height = (height * scale).round().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .context("SVG rendered to an invalid size")?;
    // White background: transparent SVGs would otherwise vanish on the
    // viewer's dark canvas.
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    RgbaImage::from_raw(width, height, pixmap.take())
        .context("SVG rasterization failed")
}

fn rotate(image: &RgbaImage, degrees: u16) -> RgbaImage {
    match degrees {
        90 => imageops::rotate90(image),
        180 => imageops::rotate180(image),
        270 => imageops::rotate270(image),
        _ => image.clone(),
    }
}

fn downscale(image: RgbaImage, max_dimension: u32) -> RgbaImage {
    let (width, height) = image.dimensions();
    let longest = width.max(height);
    if longest <= max_dimension {
        return image;
    }
    let scale = max_dimension as f64 / longest as f64;
    let width = ((width as f64) * scale).round().max(1.0) as u32;
    let height = ((height as f64) * scale).round().max(1.0) as u32;
    imageops::resize(&image, width, height, imageops::FilterType::Triangle)
}

/// Decode the first frame with rotation/flip applied, at full resolution.
/// Used for clipboard export, where thumbnails and caching do not matter.
pub fn decode_flat(request: &DecodeRequest) -> anyhow::Result<RgbaImage> {
    let mut buffer = if crate::library::is_svg(&request.path) {
        render_svg(&request.path)?
    } else {
        ImageReader::open(&request.path)?.decode()?.to_rgba8()
    };
    buffer = rotate(&buffer, request.rotation);
    if request.flip_horizontal {
        buffer = imageops::flip_horizontal(&buffer);
    }
    if request.flip_vertical {
        buffer = imageops::flip_vertical(&buffer);
    }
    Ok(buffer)
}

/// Apply rotation/flips to an already decoded image, purely in memory —
/// no disk access. The frames stay in gpui's BGRA layout; rotate and flip
/// merely rearrange pixels and do not care about channel order, so no
/// channel swapping is involved. This keeps rotate/flip edits fast: the
/// file is decoded from disk exactly once, untransformed.
pub fn transform(
    render: &Arc<RenderImage>,
    rotation: u16,
    flip_horizontal: bool,
    flip_vertical: bool,
) -> Arc<RenderImage> {
    let frames: Vec<Frame> = (0..render.frame_count())
        .filter_map(|index| {
            let size = render.size(index);
            let bytes = render.as_bytes(index)?.to_vec();
            // The channels are BGRA, but the buffer is treated as opaque.
            let mut buffer = RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes)?;
            buffer = rotate(&buffer, rotation);
            if flip_horizontal {
                buffer = imageops::flip_horizontal(&buffer);
            }
            if flip_vertical {
                buffer = imageops::flip_vertical(&buffer);
            }
            Some(Frame::from_parts(buffer, 0, 0, render.delay(index)))
        })
        .collect();
    Arc::new(RenderImage::new(frames))
}

/// Encode an RGBA image as PNG bytes.
pub fn to_png_bytes(image: &RgbaImage) -> anyhow::Result<Vec<u8>> {
    use image::ImageEncoder;
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut cursor).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        image::ColorType::Rgba8.into(),
    )?;
    Ok(cursor.into_inner())
}

/// Wrap an in-memory RGBA buffer (e.g. an applied crop) as a gpui
/// `RenderImage`, swapping to the BGRA layout gpui expects.
pub fn render_image_from(buffer: RgbaImage) -> Arc<RenderImage> {
    let mut buffer = buffer;
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::from_parts(
        buffer,
        0,
        0,
        image::Delay::from_saturating_duration(std::time::Duration::ZERO),
    )]))
}

/// gpui asset wrapper around [`decode`].
///
/// gpui runs `Asset::load` on its background executor and caches the result
/// per [`DecodeRequest`], re-rendering any view that called `use_asset` once
/// the image is ready. Full-size views and thumbnails share this asset type;
/// they differ only in `max_dimension`.
pub struct ImageAsset;

impl Asset for ImageAsset {
    type Source = DecodeRequest;
    type Output = Result<Arc<RenderImage>, String>;

    // Not `async fn`: the future must stay `Send`, and an async fn would
    // capture the non-Send `&mut App` parameter.
    #[allow(clippy::manual_async_fn)]
    fn load(
        source: Self::Source,
        _cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move { decode(&source).map_err(|err| format!("{}: {err}", source.path.display())) }
    }
}
#[cfg(test)]
mod tests {
    use super::{DecodeRequest, decode};

    /// gpui renders `RenderImage` buffers as BGRA; a red pixel must come out
    /// as bytes [B, G, R, A] = [0, 0, 255, 255].
    #[test]
    fn frames_are_bgra() {
        let dir = std::env::temp_dir().join(format!("rustyview-bgra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("red.png");
        let image = image::ImageBuffer::from_pixel(
            1,
            1,
            image::Rgba([255, 0, 0, 255]),
        );
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()), image::ImageFormat::Png)
            .unwrap();

        let request = DecodeRequest {
            path: file,
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        };
        let render_image = decode(&request).unwrap();
        assert_eq!(
            render_image.as_bytes(0).unwrap(),
            &[0, 0, 255, 255],
            "red pixel should be stored BGRA"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The in-memory transform used for rotate/flip edits must produce
    /// exactly the pixels the old disk-decode-per-edit path produced.
    #[test]
    fn transform_matches_disk_decode() {
        let dir = std::env::temp_dir().join(format!("rustyview-transform-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("grid.png");
        // 3x2 grid with a distinct colour per pixel.
        let mut image = image::RgbaImage::new(3, 2);
        for y in 0..2 {
            for x in 0..3 {
                image.put_pixel(x, y, image::Rgba([(x * 80) as u8, (y * 120) as u8, 200, 255]));
            }
        }
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()), image::ImageFormat::Png)
            .unwrap();

        let request = |rotation: u16, flip_h: bool, flip_v: bool| DecodeRequest {
            path: file.clone(),
            rotation,
            flip_horizontal: flip_h,
            flip_vertical: flip_v,
            max_dimension: None,
            generation: 0,
        };
        let base = decode(&request(0, false, false)).unwrap();
        for (rotation, flip_h, flip_v) in [(90, false, false), (180, true, false), (270, false, true)] {
            let direct = decode(&request(rotation, flip_h, flip_v)).unwrap();
            let fast = super::transform(&base, rotation, flip_h, flip_v);
            assert_eq!(fast.frame_count(), direct.frame_count());
            assert_eq!(fast.size(0), direct.size(0));
            assert_eq!(fast.as_bytes(0), direct.as_bytes(0), "rotation {rotation}");
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    /// On-demand comparison of the two rotate/flip strategies (not run in
    /// CI): decoding the file per edit versus transforming decoded pixels.
    #[test]
    #[ignore]
    fn bench_transform_vs_disk_decode() {
        let dir = std::env::temp_dir().join(format!("rustyview-bench-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.png");
        // 6000x4000: roughly a 24 MP phone photo.
        let image = image::RgbaImage::from_fn(6000, 4000, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
        });
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()), image::ImageFormat::Png)
            .unwrap();

        let base = decode(&DecodeRequest {
            path: file.clone(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        })
        .unwrap();

        let start = std::time::Instant::now();
        let direct = decode(&DecodeRequest {
            path: file.clone(),
            rotation: 90,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        })
        .unwrap();
        println!("disk decode + rotate: {:?}", start.elapsed());

        let start = std::time::Instant::now();
        let fast = super::transform(&base, 90, false, false);
        println!("in-memory transform:  {:?}", start.elapsed());
        let start = std::time::Instant::now();
        let fast2 = super::transform(&base, 90, false, false);
        println!("in-memory transform 2:{:?}", start.elapsed());
        assert_eq!(fast.as_bytes(0), direct.as_bytes(0));
        assert_eq!(fast2.as_bytes(0), direct.as_bytes(0));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// An SVG with a tiny intrinsic size renders upscaled to the minimum
    /// band, solid red on white, in gpui's BGRA layout.
    #[test]
    fn svg_renders_scaled_and_bgra() {
        let dir = std::env::temp_dir().join(format!("rustyview-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("red.svg");
        std::fs::write(
            &file,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"6\">\
             <rect width=\"10\" height=\"6\" fill=\"#ff0000\"/></svg>",
        )
        .unwrap();

        let request = DecodeRequest {
            path: file,
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        };
        let render = decode(&request).unwrap();
        // 10x6 -> longest side clamped up to 512: 512 x 307 (307.2 -> 307).
        let size = render.size(0);
        assert_eq!((size.width.0, size.height.0), (512, 307));
        assert_eq!(
            render.as_bytes(0).unwrap()[..4],
            [0, 0, 255, 255],
            "red pixel should be stored BGRA"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Huge viewBoxes are scaled down to the maximum band, keeping the aspect.
    #[test]
    fn svg_caps_at_max_dimension() {
        let dir = std::env::temp_dir().join(format!("rustyview-svgcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("huge.svg");
        std::fs::write(
            &file,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10000 5000\">\
             <rect width=\"10000\" height=\"5000\" fill=\"blue\"/></svg>",
        )
        .unwrap();

        let buffer = super::decode_flat(&DecodeRequest {
            path: file,
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        })
        .unwrap();
        assert_eq!(buffer.dimensions(), (4096, 2048));

        std::fs::remove_dir_all(&dir).ok();
    }
}

//! Image decoding: file on disk -> gpui [`RenderImage`].
//!
//! Decoding runs off the main thread through gpui's asset system
//! ([`ImageAsset`]), which caches results per [`DecodeRequest`]. Animated GIFs
//! keep all their frames; rotation and thumbnail downscaling are applied here
//! because gpui has no transform support.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{App, Asset, RenderImage};
use image::{AnimationDecoder, Frame, ImageFormat as EncodedFormat, ImageReader, RgbaImage};
use image::codecs::gif::GifDecoder;
use image::imageops;

/// Cap on animated frames we decode, so a pathological GIF can't eat all RAM.
const MAX_ANIMATION_FRAMES: usize = 500;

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
    let reader = ImageReader::open(&request.path)?;
    let frames = if reader.format() == Some(EncodedFormat::Gif) {
        let file = std::io::BufReader::new(std::fs::File::open(&request.path)?);
        let decoder = GifDecoder::new(file)?;
        decoder
            .into_frames()
            .take(MAX_ANIMATION_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()?
    } else {
        vec![Frame::new(reader.decode()?.to_rgba8())]
    };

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
    let mut buffer = ImageReader::open(&request.path)?.decode()?.to_rgba8();
    buffer = rotate(&buffer, request.rotation);
    if request.flip_horizontal {
        buffer = imageops::flip_horizontal(&buffer);
    }
    if request.flip_vertical {
        buffer = imageops::flip_vertical(&buffer);
    }
    Ok(buffer)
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
}

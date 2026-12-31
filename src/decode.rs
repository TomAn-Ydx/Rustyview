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
use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops;
use image::{AnimationDecoder, Frame, ImageFormat as EncodedFormat, ImageReader, RgbaImage};

use gamut_avif::{AvifContainer, AvifDecoder};
use gamut_core::DecodeImage;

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
            if let Some(family) = pick(
                &db,
                &[
                    "Noto Sans",
                    "DejaVu Sans",
                    "Liberation Sans",
                    "Arial",
                    "Verdana",
                ],
            ) {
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
    let frames = base_frames_cached(&request.path)?;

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
    register_jxl_decoder();
    if crate::library::is_raw(path) {
        let image = raw_display(path)?;
        return Ok(vec![Frame::new(image.to_rgba8())]);
    }
    if crate::library::is_svg(path) {
        return Ok(vec![Frame::new(render_svg(path)?)]);
    }
    if crate::library::is_avif(path) {
        return Ok(vec![Frame::new(decode_avif(path)?)]);
    }
    if crate::library::is_psd(path) {
        return Ok(vec![Frame::new(decode_psd(path)?)]);
    }
    if crate::library::is_heic(path) {
        return decode_heic_frames(path);
    }
    if crate::library::is_jpeg2000(path) {
        return Ok(vec![Frame::new(decode_jpeg2000(path)?)]);
    }
    if crate::library::is_jpeg_xl(path) {
        // Animated JPEG XL is decoded frame by frame here; still files
        // return None and fall through to the image-crate hook below.
        if let Some(frames) = jxl_animation_frames(path)? {
            return Ok(frames);
        }
    }
    let reader = ImageReader::open(path)?;
    let format = reader.format();
    if format == Some(EncodedFormat::Gif) {
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        let decoder = GifDecoder::new(file)?;
        decoder
            .into_frames()
            .take(MAX_ANIMATION_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()
            .map_err(Into::into)
    } else if format == Some(EncodedFormat::WebP) && webp_is_animated(path) {
        // Animated WebP: every frame is a full, already-composited canvas.
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        let decoder = WebPDecoder::new(file)?;
        decoder
            .into_frames()
            .take(MAX_ANIMATION_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()
            .map_err(Into::into)
    } else if format == Some(EncodedFormat::Png) && png_is_animated(path) {
        // Animated PNG (APNG): frames carry their own delays, like GIF.
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        let decoder = PngDecoder::new(file)?;
        decoder
            .apng()?
            .into_frames()
            .take(MAX_ANIMATION_FRAMES)
            .collect::<image::ImageResult<Vec<_>>>()
            .map_err(Into::into)
    } else if format == Some(EncodedFormat::OpenExr) {
        // OpenEXR hands over untouched linear-light floats; the display
        // transform (clamp + sRGB encode) happens here, not in the crate.
        let image = reader.decode().map_err(|err| {
            anyhow::anyhow!(
                "EXR decode failed: {err} — only RGB/RGBA OpenEXR files \
                 are supported (grayscale, deep and multi-part files are not)"
            )
        })?;
        Ok(vec![Frame::new(exr_to_srgba8(image)?)])
    } else {
        let image = reader.decode()?.to_rgba8();
        // Cameras store JPEGs in sensor orientation and record the correct
        // one in an EXIF tag; honour it so the picture displays upright.
        Ok(vec![Frame::new(orient_buffer(path, format, image))])
    }
}

/// Register the pure-Rust JPEG XL decoder with the `image` crate once per
/// process, so `ImageReader`, `image::open` and `image::image_dimensions`
/// recognise `.jxl` files (bare codestreams and containers alike) like any
/// other format. Idempotent; safe to call from any thread.
pub fn register_jxl_decoder() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        jxl_image_rs_integration::register_image_decoding_hook();
    });
}

/// Decode an AVIF still image with the pure-Rust `gamut-avif` decoder. The
/// decoder applies the file's `irot`/`imir` display transforms and alpha
/// compositing itself, so the pixels come out upright and ready to show.
fn decode_avif(path: &Path) -> anyhow::Result<RgbaImage> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let buf: gamut_core::ImageBuf<gamut_core::Rgba8> = AvifDecoder::new()
        .decode_image(&bytes)
        .map_err(|err| anyhow::anyhow!("AVIF decode failed: {err}"))?;
    RgbaImage::from_raw(buf.width(), buf.height(), buf.into_samples())
        .context("AVIF decoded to an inconsistent buffer")
}

/// AVIF dimensions from the container header alone — no AV1 decode. The
/// `image` crate cannot read AVIF headers, so the info panel would otherwise
/// show no resolution; this mirrors [`raw_dimensions`] for RAW files. Reports
/// the coded frame size (AVIF `irot`/`imir` display transforms are rare and
/// left as-is, matching how RAW sensor dimensions are reported).
pub fn avif_dimensions(path: &Path) -> anyhow::Result<(u32, u32)> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let container = AvifContainer::parse(&bytes)
        .map_err(|err| anyhow::anyhow!("AVIF header parse failed: {err}"))?;
    let item_id = container.image().primary_item().id();
    let header = container
        .av1_sequence_header(item_id)
        .map_err(|err| anyhow::anyhow!("AVIF sequence header parse failed: {err}"))?;
    Ok((header.max_frame_width, header.max_frame_height))
}

/// True when a WebP file carries an animation (more than one frame).
fn webp_is_animated(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    match WebPDecoder::new(std::io::BufReader::new(file)) {
        Ok(decoder) => decoder.has_animation(),
        Err(_) => false,
    }
}

/// True when a PNG file carries an APNG animation. Detection is by chunk,
/// not by extension, so an animated PNG named `.png` plays as well as one
/// named `.apng`.
fn png_is_animated(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    match PngDecoder::new(std::io::BufReader::new(file)) {
        Ok(decoder) => decoder.is_apng().unwrap_or(false),
        Err(_) => false,
    }
}

/// OpenEXR stores linear-light floats; the image-crate decoder hands them
/// over untouched (`Rgb32F`/`Rgba32F`) and leaves the display transform to
/// the caller. This applies it: samples are clamped to the display range
/// [0, 1] and the colour channels pass through the sRGB transfer function
/// (EXR is linear — showing it unencoded looks dark and washed out). Alpha
/// is coverage, not colour, so it is clamped without the encode. Values
/// beyond the display range clip; a tone mapper would keep more highlight
/// detail but would also darken ordinary LDR EXR, which most files are.
fn exr_to_srgba8(image: image::DynamicImage) -> anyhow::Result<RgbaImage> {
    let rgba = image.into_rgba32f();
    let lut = srgb_lut();
    let bytes: Vec<u8> = rgba
        .pixels()
        .flat_map(|px| {
            let [r, g, b, a] = px.0;
            [
                lut[(r.clamp(0.0, 1.0) * 65535.0).round() as usize],
                lut[(g.clamp(0.0, 1.0) * 65535.0).round() as usize],
                lut[(b.clamp(0.0, 1.0) * 65535.0).round() as usize],
                (a.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        })
        .collect();
    RgbaImage::from_raw(rgba.width(), rgba.height(), bytes)
        .context("EXR decoded to an inconsistent buffer")
}

/// sRGB display transfer as a 64 K-entry LUT over the linear range, built
/// once per process. `powf` per channel would be needlessly slow on large
/// renders; quantising the *input* to 16 bits is far finer than the 8-bit
/// output and changes nothing visible.
fn srgb_lut() -> &'static [u8; 65536] {
    static LUT: std::sync::OnceLock<[u8; 65536]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = [0u8; 65536];
        for (i, entry) in lut.iter_mut().enumerate() {
            let c = i as f32 / 65535.0;
            let s = if c <= 0.0031308 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            *entry = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        lut
    })
}

/// Decode a Photoshop document with the pure-Rust `psd` crate. Shows the
/// flattened composite — the merged picture Photoshop stores alongside the
/// layers — rather than re-composing the layers themselves.
///
/// The crate panics (`unimplemented!`) on ZIP-compressed layers and
/// composites — a real option in Photoshop's save dialog — and may panic on
/// other input it does not handle, so every parse step is wrapped: a bad or
/// unusual file becomes a clean error instead of taking the viewer down.
fn decode_psd(path: &Path) -> anyhow::Result<RgbaImage> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    // PSB (Photoshop Large Document, version 2) is rejected by the psd
    // crate with a cryptic header complaint; say what it actually is.
    if bytes.len() >= 6 && bytes[4] == 0 && bytes[5] == 2 {
        anyhow::bail!("PSB (large Photoshop document) files are not supported — only PSD");
    }
    let psd = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        psd::Psd::from_bytes(&bytes)
    }))
    .map_err(|_| anyhow::anyhow!("PSD has unsupported or corrupt sections"))?
    .map_err(|err| anyhow::anyhow!("PSD parse failed: {err}"))?;
    let (width, height) = (psd.width(), psd.height());
    let rgba = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || psd.rgba()))
        .map_err(|_| anyhow::anyhow!("PSD pixel generation failed"))?;
    RgbaImage::from_raw(width, height, rgba).context("PSD decoded to an inconsistent buffer")
}

/// PSD dimensions from the 26-byte file header — no decoding, mirroring
/// [`avif_dimensions`] for the info panel's lazy probe. The header layout
/// is fixed: signature, version, reserved, channels, height, width, depth,
/// colour mode — height and width are big-endian u32 at offsets 14/18.
pub fn psd_dimensions(path: &Path) -> anyhow::Result<(u32, u32)> {
    use std::io::Read;
    let mut buf = [0u8; 26];
    std::fs::File::open(path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .read_exact(&mut buf)
        .context("PSD file too short for a header")?;
    anyhow::ensure!(&buf[0..4] == b"8BPS", "not a PSD file");
    let height = u32::from_be_bytes([buf[14], buf[15], buf[16], buf[17]]);
    let width = u32::from_be_bytes([buf[18], buf[19], buf[20], buf[21]]);
    Ok((width, height))
}

/// Decode a HEIC/HEIF file into frames with the pure-Rust `heic-rs`
/// decoder. It applies the file's `clap`/`irot`/`imir` display transforms,
/// composites grid tiles (how phones store large photos) and converts
/// 10-bit YCbCr itself, so the pixels come out upright and ready to show.
/// The decoder's own pixel ceiling (256 MP by default) guards against tiny
/// files asking for enormous allocations.
///
/// A file with a single displayable image — the normal case, and what
/// Apple's gain-map HDR photos reduce to, since the gain map is an
/// auxiliary item — is one frame. A file with more is a **sequence**: every
/// displayable image in `iinf` order becomes a frame (thumbnails, aux
/// images and grid tiles are filtered out by `heic_rs::images`). HEIF
/// carries no per-frame timing, so sequence frames get a 100 ms default —
/// the same one duration-less JPEG XL frames use.
fn decode_heic_frames(path: &Path) -> anyhow::Result<Vec<Frame>> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let options = heic_rs::DecodeOptions {
        layout: heic_rs::PixelLayout::Rgba8,
        ..Default::default()
    };
    let ids = heic_rs::images(&bytes).map_err(|err| anyhow::anyhow!("HEIC probe failed: {err}"))?;
    if ids.len() <= 1 {
        // The primary image, resolved internally — exactly the old path.
        let image = heic_rs::decode(&bytes, &options)
            .map_err(|err| anyhow::anyhow!("HEIC decode failed: {err}"))?;
        return Ok(vec![Frame::new(heic_image_to_rgba(image)?)]);
    }
    let mut frames = Vec::new();
    for id in ids.iter().take(MAX_ANIMATION_FRAMES) {
        let image = heic_rs::decode_image(&bytes, *id, &options)
            .map_err(|err| anyhow::anyhow!("HEIC decode failed (item {id}): {err}"))?;
        frames.push(Frame::from_parts(
            heic_image_to_rgba(image)?,
            0,
            0,
            image::Delay::from_numer_denom_ms(100, 1),
        ));
    }
    Ok(frames)
}

fn heic_image_to_rgba(image: heic_rs::Image) -> anyhow::Result<RgbaImage> {
    RgbaImage::from_raw(image.width, image.height, image.data)
        .context("HEIC decoded to an inconsistent buffer")
}

/// HEIC dimensions without decoding pixels — for the info panel's lazy
/// probe, mirroring [`avif_dimensions`]. The image crate cannot read HEIC,
/// so folder scans leave the dimensions `None` until the image is viewed.
pub fn heic_dimensions(path: &Path) -> anyhow::Result<(u32, u32)> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let info = heic_rs::probe(&bytes).map_err(|err| anyhow::anyhow!("HEIC probe failed: {err}"))?;
    Ok((info.width, info.height))
}

/// Decode a JPEG 2000 codestream or JP2/JPH file with the pure-Rust
/// `oxideav-jpeg2000` decoder — a clean-room T.800 (Part 1) plus HTJ2K
/// implementation. Both container shapes the decoder accepts (bare
/// codestream and JP2 file) flow through the same call; it sniffs the
/// framing itself.
fn decode_jpeg2000(path: &Path) -> anyhow::Result<RgbaImage> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let image = oxideav_jpeg2000::decode_rgba8(&bytes)
        .map_err(|err| anyhow::anyhow!("JPEG 2000 decode failed: {err}"))?;
    RgbaImage::from_raw(image.width, image.height, image.data)
        .context("JPEG 2000 decoded to an inconsistent buffer")
}

/// JPEG 2000 dimensions from the SIZ header alone — for the info panel's
/// lazy probe. The image crate cannot read JPEG 2000, so folder scans leave
/// the dimensions `None` until the image is viewed.
pub fn jpeg2000_dimensions(path: &Path) -> anyhow::Result<(u32, u32)> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let info = oxideav_jpeg2000::info(&bytes)
        .map_err(|err| anyhow::anyhow!("JPEG 2000 probe failed: {err}"))?;
    Ok((info.width, info.height))
}

/// Decode an animated JPEG XL frame by frame through the `jxl` decoder's
/// frame API. The image-crate hook (registered by `jxl-image-rs-integration`)
/// only ever yields the first frame of an animation, so animated files take
/// this path; **still files return `None`** and go through the hook like any
/// other image-crate format.
///
/// Every frame comes out composited at the canvas size. Durations are the
/// codestream's own (frame ticks converted with the animation header's
/// timescale); a frame without a usable duration gets a 100 ms default so the
/// playback does not flicker past it. Deeper-than-8-bit sources decode to
/// their native depth and are cast to 8-bit afterwards — the same
/// `to_rgba8` clamp the still-image path applies.
fn jxl_animation_frames(path: &Path) -> anyhow::Result<Option<Vec<Frame>>> {
    use std::io::BufReader;

    use image::{ColorType, Delay, ImageBuffer, Luma, LumaA, Rgb, Rgba};
    use jxl::api::{
        Endianness, Event, ExtraChannel, JxlBitDepth, JxlColorType, JxlDataFormat,
        JxlDecoder as ApiJxlDecoder, JxlDecoderOptions, JxlOutputBuffer, JxlPixelFormat,
    };

    let jxl_err = |err: jxl::error::Error| anyhow::anyhow!("JPEG XL decode failed: {err}");
    let input = &mut BufReader::new(
        std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?,
    );
    let mut decoder = ApiJxlDecoder::new(JxlDecoderOptions::default());
    let info = match decoder.process(input, None, None) {
        Ok(Event::BasicInfo) => decoder
            .basic_info()
            .context("decoder reported BasicInfo without any info")?
            .clone(),
        Ok(other) => anyhow::bail!("not a JPEG XL file (decoder said {other:?})"),
        Err(err) => return Err(jxl_err(err)),
    };
    let Some(anim) = info.animation else {
        return Ok(None);
    };

    let (width, height) = (info.size.0 as u32, info.size.1 as u32);
    let grayscale = decoder
        .current_pixel_format()
        .context("no pixel format after BasicInfo")?
        .color_type
        .is_grayscale();
    let has_alpha = info
        .extra_channels
        .iter()
        .any(|channel| channel.ec_type == ExtraChannel::Alpha);

    // Output format mirrors the image-crate adapter's choice: 8-bit sources
    // stay 8-bit, deeper ones decode natively and are cast down afterwards.
    let (color_type, pixel_color_type, data_format) = match info.bit_depth {
        JxlBitDepth::Float { .. } => (
            if has_alpha {
                ColorType::Rgba32F
            } else {
                ColorType::Rgb32F
            },
            if has_alpha {
                JxlColorType::Rgba
            } else {
                JxlColorType::Rgb
            },
            JxlDataFormat::F32 {
                endianness: Endianness::native(),
            },
        ),
        JxlBitDepth::Int { bits_per_sample } if bits_per_sample <= 8 => (
            match (grayscale, has_alpha) {
                (true, false) => ColorType::L8,
                (true, true) => ColorType::La8,
                (false, false) => ColorType::Rgb8,
                (false, true) => ColorType::Rgba8,
            },
            jxl_pixel_color_type(grayscale, has_alpha),
            JxlDataFormat::U8 { bit_depth: 8 },
        ),
        JxlBitDepth::Int { .. } => (
            match (grayscale, has_alpha) {
                (true, false) => ColorType::L16,
                (true, true) => ColorType::La16,
                (false, false) => ColorType::Rgb16,
                (false, true) => ColorType::Rgba16,
            },
            jxl_pixel_color_type(grayscale, has_alpha),
            JxlDataFormat::U16 {
                endianness: Endianness::native(),
                bit_depth: 16,
            },
        ),
    };
    decoder
        .set_pixel_format(JxlPixelFormat {
            color_type: pixel_color_type,
            color_data_format: Some(data_format),
            extra_channel_format: vec![None; info.extra_channels.len()],
        })
        .map_err(jxl_err)
        .context("setting the JPEG XL output format")?;

    // Only allocate the buffer this format needs; 16/32-bit samples want
    // row-aligned storage, which a Vec of the sample type provides (the
    // image-crate adapter does the same).
    let samples = match data_format {
        JxlDataFormat::U8 { .. } => 1,
        JxlDataFormat::U16 { .. } => 2,
        JxlDataFormat::F32 { .. } => 4,
        _ => unreachable!("only U8/U16/F32 output formats are requested above"),
    };
    let bytes_per_row = width as usize * color_type.channel_count() as usize * samples;
    let total = bytes_per_row * height as usize;
    let mut buffer_u8: Vec<u8> = Vec::new();
    let mut buffer_u16: Vec<u16> = Vec::new();
    let mut buffer_f32: Vec<f32> = Vec::new();
    match samples {
        1 => buffer_u8 = vec![0; total],
        2 => buffer_u16 = vec![0; total / 2],
        _ => buffer_f32 = vec![0f32; total / 4],
    }

    let mut frames = Vec::new();
    let mut has_more = true;
    while has_more && frames.len() < MAX_ANIMATION_FRAMES {
        let mut output = match samples {
            1 => JxlOutputBuffer::new(buffer_u8.as_mut_slice(), height as usize, bytes_per_row),
            2 => JxlOutputBuffer::new(
                bytemuck::cast_slice_mut(buffer_u16.as_mut_slice()),
                height as usize,
                bytes_per_row,
            ),
            _ => JxlOutputBuffer::new(
                bytemuck::cast_slice_mut(buffer_f32.as_mut_slice()),
                height as usize,
                bytes_per_row,
            ),
        };
        // Decode exactly one frame. The duration rides on the FrameHeader
        // event — by FrameComplete the decoder has already dropped the
        // header — so capture it there, while the pixels are still on their
        // way into the buffer.
        let mut duration_ticks = None;
        loop {
            match decoder.process(input, Some(std::slice::from_mut(&mut output)), None) {
                Ok(Event::FrameHeader) => {
                    duration_ticks = decoder.frame_header().and_then(|header| header.duration);
                }
                Ok(Event::FrameComplete {
                    has_more_frames: more,
                }) => {
                    has_more = more;
                    break;
                }
                Ok(other) => anyhow::bail!("unexpected JPEG XL decoder event: {other:?}"),
                Err(err) => return Err(jxl_err(err)),
            }
        }

        // Frame ticks -> milliseconds via the animation header's timescale.
        let duration_ms = duration_ticks
            .map(|ticks| {
                if anim.tps_numerator > 0 {
                    ticks * 1000.0 * anim.tps_denominator as f64 / anim.tps_numerator as f64
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        // Whole milliseconds are plenty for playback timing; a frame
        // without a usable duration gets 100 ms so the animation does not
        // flicker past it.
        let delay_ms = if duration_ms >= 1.0 {
            duration_ms.round() as u32
        } else {
            100
        };
        let delay = Delay::from_numer_denom_ms(delay_ms, 1);

        // from_raw on the right sample type, then the same to_rgba8 cast the
        // still-image path applies (16/32-bit clamps into 8-bit).
        let dynamic = match color_type {
            ColorType::L8 => image::DynamicImage::ImageLuma8(
                ImageBuffer::<Luma<u8>, _>::from_raw(width, height, std::mem::take(&mut buffer_u8))
                    .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::La8 => image::DynamicImage::ImageLumaA8(
                ImageBuffer::<LumaA<u8>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_u8),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgb8 => image::DynamicImage::ImageRgb8(
                ImageBuffer::<Rgb<u8>, _>::from_raw(width, height, std::mem::take(&mut buffer_u8))
                    .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgba8 => image::DynamicImage::ImageRgba8(
                ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, std::mem::take(&mut buffer_u8))
                    .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::L16 => image::DynamicImage::ImageLuma16(
                ImageBuffer::<Luma<u16>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_u16),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::La16 => image::DynamicImage::ImageLumaA16(
                ImageBuffer::<LumaA<u16>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_u16),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgb16 => image::DynamicImage::ImageRgb16(
                ImageBuffer::<Rgb<u16>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_u16),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgba16 => image::DynamicImage::ImageRgba16(
                ImageBuffer::<Rgba<u16>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_u16),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgb32F => image::DynamicImage::ImageRgb32F(
                ImageBuffer::<Rgb<f32>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_f32),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            ColorType::Rgba32F => image::DynamicImage::ImageRgba32F(
                ImageBuffer::<Rgba<f32>, _>::from_raw(
                    width,
                    height,
                    std::mem::take(&mut buffer_f32),
                )
                .context("JPEG XL frame buffer had the wrong size")?,
            ),
            other => anyhow::bail!("unexpected JPEG XL output color type {other:?}"),
        };
        frames.push(Frame::from_parts(dynamic.to_rgba8(), 0, 0, delay));

        if !has_more {
            break;
        }
        // Re-arm the buffers for the next frame (take() emptied them).
        match samples {
            1 => buffer_u8 = vec![0; total],
            2 => buffer_u16 = vec![0; total / 2],
            _ => buffer_f32 = vec![0f32; total / 4],
        }
    }
    Ok(Some(frames))
}

/// The `jxl` decoder's color-type name for a grayscale/alpha combination,
/// mirroring the image-crate adapter's helper.
fn jxl_pixel_color_type(grayscale: bool, alpha: bool) -> jxl::api::JxlColorType {
    use jxl::api::JxlColorType;
    match (grayscale, alpha) {
        (true, false) => JxlColorType::Grayscale,
        (true, true) => JxlColorType::GrayscaleAlpha,
        (false, false) => JxlColorType::Rgb,
        (false, true) => JxlColorType::Rgba,
    }
}

/// [`base_frames`], backed by the on-disk cache in [`crate::cache`]. A second
/// visit to the same file (or a reopen in a later session) loads the decoded
/// pixels straight off disk instead of decoding again — the saving is largest
/// for slow sources such as camera RAW. SVGs are deliberately not cached: their
/// raster depends on the system font database, which can change underneath a
/// persistent cache, and rendering one is cheap anyway. Any cache hiccup falls
/// through to a plain decode.
fn base_frames_cached(path: &Path) -> anyhow::Result<Vec<Frame>> {
    if crate::library::is_svg(path) {
        return base_frames(path);
    }
    let meta = std::fs::metadata(path).ok();
    let (mtime, size) = match &meta {
        Some(meta) => (meta.modified().ok(), meta.len()),
        None => (None, 0),
    };
    if let Some(frames) = crate::cache::load(path, mtime, size) {
        return Ok(frames);
    }
    let frames = base_frames(path)?;
    crate::cache::store(path, mtime, size, &frames);
    Ok(frames)
}

fn default_raw_params() -> rawler::decoders::RawDecodeParams {
    rawler::decoders::RawDecodeParams::default()
}

/// The embedded JPEG of a RAW file — the camera's own rendering, without
/// touching the sensor data. `Ok(None)` when the format stores none;
/// `Err` when the camera stored one but it could not be extracted.
/// Cheap: only JPEG extraction, no demosaicing.
fn raw_preview(path: &Path) -> anyhow::Result<Option<image::DynamicImage>> {
    let rawfile = rawler::rawsource::RawSource::new(path)?;
    let decoder = rawler::get_decoder(&rawfile)?;
    decoder
        .preview_image(&rawfile, &default_raw_params())
        .map_err(Into::into)
}

/// The image to display for a RAW file: the embedded JPEG when the camera
/// stored an intact one, otherwise the full sensor decode. A broken
/// embedded JPEG is not fatal — the sensor data is tried first, and only
/// when that fails too is an error reported (naming both failures).
fn raw_display(path: &Path) -> anyhow::Result<image::DynamicImage> {
    match raw_preview(path) {
        Ok(Some(preview)) => Ok(preview),
        Ok(None) => {
            rawler::analyze::extract_full_pixels(path, &default_raw_params()).map_err(Into::into)
        }
        Err(preview_err) => rawler::analyze::extract_full_pixels(path, &default_raw_params())
            .map_err(|full_err| {
                preview_err.context(format!(
                    "the embedded JPEG is damaged and the full decode failed as well: {full_err}"
                ))
            }),
    }
}

/// Sensor dimensions of a RAW file from its container header alone (no
/// decompression) — the `image` crate cannot read RAW headers, so the
/// sidebar would otherwise show no size until the image is decoded.
pub fn raw_dimensions(path: &Path) -> anyhow::Result<(u32, u32)> {
    let rawfile = rawler::rawsource::RawSource::new(path)?;
    let decoder = rawler::get_decoder(&rawfile)?;
    let image = decoder.raw_image(&rawfile, &default_raw_params(), true)?;
    Ok((image.width as u32, image.height as u32))
}

/// Rasterize an SVG file with resvg onto a white background. The rendered
/// size follows the SVG's intrinsic size, clamped to the [`MIN_SVG_DIMENSION`]
/// / [`MAX_SVG_DIMENSION`] band (uniform scale, so the aspect never changes).
fn render_svg(path: &Path) -> anyhow::Result<RgbaImage> {
    let data = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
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

    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).context("SVG rendered to an invalid size")?;
    // White background: transparent SVGs would otherwise vanish on the
    // viewer's dark canvas.
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    RgbaImage::from_raw(width, height, pixmap.take()).context("SVG rasterization failed")
}

/// Decode an application icon file (SVG or raster) for the Open With menu.
/// SVG icons are rasterized onto a transparent canvas `size` px on the
/// longest side; raster icons keep their own size. Unlike [`render_svg`],
/// transparency is preserved: tiny_skia writes premultiplied RGBA, which is
/// un-premultiplied and byte-swapped to the straight-alpha BGRA layout
/// gpui's own static-image decoder produces.
pub fn render_app_icon(path: &Path, size: u32) -> Option<Arc<RenderImage>> {
    let data = std::fs::read(path).ok()?;
    let is_svg = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    let mut buffer: RgbaImage = if is_svg {
        rasterize_icon_svg(&data, size)?
    } else {
        let icon = image::load_from_memory(&data).ok()?;
        // Keep big bitmap icons from eating GPU memory for a 24 px row.
        let icon = if icon.width().max(icon.height()) > size {
            icon.thumbnail(size, size)
        } else {
            icon
        };
        icon.to_rgba8()
    };
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

/// Rasterize an SVG icon onto a transparent canvas whose longest side is
/// `size`. tiny_skia produces premultiplied RGBA; un-premultiply it to
/// straight alpha before handing it to gpui.
fn rasterize_icon_svg(data: &[u8], size: u32) -> Option<RgbaImage> {
    let options = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers {
        image_href: Default::default(),
        font: &*SVG_FONTS,
    };
    let tree = resvg::usvg::Tree::from_data(data, &options, &resolvers).ok()?;
    let svg_size = tree.size();
    let longest = svg_size.width().max(svg_size.height());
    if !longest.is_finite() || longest <= 0.0 {
        return None;
    }
    let scale = size as f32 / longest;
    let width = (svg_size.width() * scale).round().max(1.0) as u32;
    let height = (svg_size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut bytes = pixmap.take();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(width, height, bytes)
}

fn rotate(image: &RgbaImage, degrees: u16) -> RgbaImage {
    match degrees {
        90 => imageops::rotate90(image),
        180 => imageops::rotate180(image),
        270 => imageops::rotate270(image),
        _ => image.clone(),
    }
}

/// The EXIF orientation tag (1..=8) a JPEG records, or `None` when the file
/// is not a JPEG or carries no usable tag.
///
/// Only JPEG is handled. It is the format EXIF orientation is used with in
/// practice, and [`jpeg_exif_payload`] reads it with a bounded header walk, so
/// this stays cheap enough to call once per file while scanning a folder. (The
/// `exif` crate's own container reader would instead scan a JPEG's compressed
/// data looking for EXIF, and read a TIFF whole.)
pub fn exif_orientation(path: &Path) -> Option<u8> {
    let payload = jpeg_exif_payload(path)?;
    let exif = exif::Reader::new().read_raw(payload).ok()?;
    orientation_from_exif(&exif)
}

/// Pull the orientation tag out of parsed EXIF data.
fn orientation_from_exif(exif: &exif::Exif) -> Option<u8> {
    for field in exif.fields() {
        if field.tag == exif::Tag::Orientation {
            let number = match &field.value {
                exif::Value::Short(items) => u32::from(items.first().copied()?),
                exif::Value::Long(items) => items.first().copied()?,
                _ => return None,
            };
            return (1..=8).contains(&number).then_some(number as u8);
        }
    }
    None
}

/// Bounded extraction of a JPEG's EXIF (APP1) payload — the TIFF-structured
/// bytes that follow the `Exif\0\0` identifier. Walks the marker segments,
/// reading only each segment's declared length plus the APP1 segment's bytes;
/// it stops at SOS/EOI and never enters the compressed scan data, so a JPEG
/// without EXIF costs only its small header.
fn jpeg_exif_payload(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);

    // Start of image: FF D8.
    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }

    loop {
        // Find the next marker code, skipping any 0xFF fill bytes.
        let code = loop {
            let b = read_u8(&mut reader).ok()?;
            if b != 0xFF {
                continue;
            }
            let c = read_u8(&mut reader).ok()?;
            if c != 0xFF {
                break c;
            }
        };

        // Standalone markers carry no length; SOI (D8), EOI (D9) and SOS (DA)
        // all end the header without an EXIF segment.
        match code {
            0x00 | 0x01 | 0xD0..=0xD7 => continue,
            0xD8..=0xDA => return None,
            _ => {}
        }

        // Segment marker: a 2-byte length that counts the length bytes too.
        let mut len_buf = [0u8; 2];
        reader.read_exact(&mut len_buf).ok()?;
        let len = u16::from_be_bytes(len_buf);
        let payload = usize::from(len).checked_sub(2)?;

        if code == 0xE1 && payload >= 6 {
            // APP1: EXIF when it begins with the "Exif\0\0" identifier.
            let mut id = [0u8; 6];
            reader.read_exact(&mut id).ok()?;
            if id == *b"Exif\0\0" {
                let mut exif = vec![0u8; payload - 6];
                reader.read_exact(&mut exif).ok()?;
                return Some(exif);
            }
            skip(&mut reader, payload - 6).ok()?; // XMP or other APP1
        } else {
            skip(&mut reader, payload).ok()?;
        }
    }
}

fn read_u8(reader: &mut impl std::io::Read) -> std::io::Result<u8> {
    let mut buf = [0u8; 1];
    reader.read_exact(&mut buf)?;
    Ok(buf[0])
}

/// Discard the next `n` bytes without buffering them.
fn skip(reader: &mut impl std::io::Read, n: usize) -> std::io::Result<()> {
    let mut scratch = [0u8; 8192];
    let mut remaining = n;
    while remaining > 0 {
        let len = std::cmp::min(remaining, scratch.len());
        let chunk = &mut scratch[..len];
        let read = reader.read(chunk)?;
        if read == 0 {
            break; // truncated file; the next read_exact will report it
        }
        remaining -= read;
    }
    Ok(())
}

/// Transform a stored image according to its EXIF orientation tag so it
/// displays upright. Orientation 1 (normal) and any unexpected value are a
/// no-op. The eight tags reduce to a rotation plus at most one mirror; the
/// exact pixel layout each produces is pinned down by `tests`.
fn apply_exif_orientation(image: RgbaImage, orientation: u8) -> RgbaImage {
    // (clockwise rotation, flip horizontal, flip vertical), applied in order.
    let (rotation, flip_horizontal, flip_vertical) = match orientation {
        2 => (0u16, true, false),
        3 => (180, false, false),
        4 => (0, false, true),
        5 => (90, true, false),
        6 => (90, false, false),
        7 => (270, true, false),
        8 => (270, false, false),
        _ => return image,
    };
    let mut image = rotate(&image, rotation);
    if flip_horizontal {
        image = imageops::flip_horizontal(&image);
    }
    if flip_vertical {
        image = imageops::flip_vertical(&image);
    }
    image
}

/// Apply EXIF orientation to a freshly decoded buffer, but only for JPEG —
/// the format that records it the EXIF way. Everything else is returned
/// untouched: those decoders already produce upright pixels, and re-rotating
/// RAW previews (which rawler orients itself) would double-turn.
pub fn orient_buffer(path: &Path, format: Option<EncodedFormat>, buffer: RgbaImage) -> RgbaImage {
    if format == Some(EncodedFormat::Jpeg) {
        if let Some(orientation) = exif_orientation(path) {
            return apply_exif_orientation(buffer, orientation);
        }
    }
    buffer
}

/// Whether an EXIF orientation tag swaps the image's width and height (the
/// diagonal cases, 5..=8). Lets the library report oriented dimensions from
/// the header alone, without decoding the file.
pub fn orientation_swaps_axes(orientation: u8) -> bool {
    matches!(orientation, 5..=8)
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
    // Route through base_frames so every supported format works here
    // exactly as in the viewer — RAW, SVG, AVIF, PSD, HEIC, JPEG 2000 and
    // EXR included. An animation contributes its first frame, which is
    // what a clipboard image should be.
    let frames = base_frames(&request.path)?;
    let mut buffer = frames
        .first()
        .context("image has no frames")?
        .buffer()
        .clone();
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
    use super::{decode, DecodeRequest};

    /// Path to a small sample file shipped under `testdata/`.
    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join(name)
    }

    /// Writes a minimal, valid PSD by hand: RGB + alpha, empty layer and
    /// resource sections, and the composite given as planar channel data.
    /// ImageMagick's PSD writer produces files not even it can read back,
    /// so fixtures are built here instead of shelling out.
    fn write_minimal_psd(
        path: &std::path::Path,
        width: u32,
        height: u32,
        rgba: &[u8],
        compression: u16,
    ) {
        let mut bytes = Vec::new();
        // File header (26 bytes).
        bytes.extend_from_slice(b"8BPS");
        bytes.extend_from_slice(&1u16.to_be_bytes()); // version: PSD
        bytes.extend_from_slice(&[0u8; 6]); // reserved
        bytes.extend_from_slice(&4u16.to_be_bytes()); // channels: RGB + alpha
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&8u16.to_be_bytes()); // depth: bits per channel
        bytes.extend_from_slice(&3u16.to_be_bytes()); // colour mode: RGB
                                                      // Colour mode data, image resources and layer/mask sections: empty.
                                                      // A zero-length layer section is the crate's fast path for "no layers".
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        // Image data: compression marker, then planar R, G, B, A planes.
        bytes.extend_from_slice(&compression.to_be_bytes());
        let count = (width * height) as usize;
        for channel in 0..4 {
            for pixel in 0..count {
                bytes.push(rgba[pixel * 4 + channel]);
            }
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn temp_psd(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("rustyview-psd-{}-{name}.psd", std::process::id()))
    }

    #[test]
    fn decodes_psd_fixture() {
        // 16x16: transparent corner, red left half, blue right half.
        let mut pixels = vec![[255u8, 0, 0, 255]; 16 * 16];
        for row in pixels.chunks_mut(16) {
            for px in &mut row[8..] {
                *px = [0, 0, 255, 255];
            }
        }
        pixels[0] = [0, 0, 0, 0];
        let flat: Vec<u8> = pixels.iter().flatten().copied().collect();
        let path = temp_psd("sample");
        write_minimal_psd(&path, 16, 16, &flat, 0);

        let image = super::decode_psd(&path).unwrap();
        assert_eq!((image.width(), image.height()), (16, 16));
        assert_eq!(image.get_pixel(0, 0), &image::Rgba([0, 0, 0, 0]));
        assert_eq!(image.get_pixel(7, 8), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(image.get_pixel(8, 8), &image::Rgba([0, 0, 255, 255]));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn psd_with_zip_compression_fails_cleanly() {
        // The psd crate panics on ZIP compression (marker 2) instead of
        // reporting an error; decode_psd must contain that panic.
        let flat = vec![0u8; 16 * 16 * 4];
        let path = temp_psd("zip");
        write_minimal_psd(&path, 16, 16, &flat, 2);
        assert!(super::decode_psd(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn psb_gets_a_plain_error() {
        // PSB (large documents) is version 2 in the file header; the psd
        // crate rejects it with a cryptic complaint, decode_psd translates.
        let path = temp_psd("psb");
        std::fs::write(&path, b"8BPS\x00\x02junk junk junk junk").unwrap();
        let err = super::decode_psd(&path).unwrap_err().to_string();
        assert!(err.contains("PSB"), "error should name PSB, got: {err}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn psd_dimensions_come_from_the_header() {
        let flat = vec![0u8; 4 * 7 * 4];
        let path = temp_psd("dims");
        write_minimal_psd(&path, 4, 7, &flat, 0);
        assert_eq!(super::psd_dimensions(&path).unwrap(), (4, 7));

        std::fs::write(&path, b"not a psd file at all, really").unwrap();
        assert!(super::psd_dimensions(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    /// gpui renders `RenderImage` buffers as BGRA; a red pixel must come out
    /// as bytes [B, G, R, A] = [0, 0, 255, 255].
    #[test]
    fn frames_are_bgra() {
        let dir = std::env::temp_dir().join(format!("rustyview-bgra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("red.png");
        let image = image::ImageBuffer::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                image::ImageFormat::Png,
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
        let render_image = decode(&request).unwrap();
        assert_eq!(
            render_image.as_bytes(0).unwrap(),
            &[0, 0, 255, 255],
            "red pixel should be stored BGRA"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The decode path stores decoded frames in the on-disk cache under the
    /// file's identity, so a later visit (or a reopen in a new session) can
    /// skip decoding entirely.
    #[test]
    fn decode_populates_disk_cache() {
        let dir =
            std::env::temp_dir().join(format!("rustyview-decode-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cached.png");
        let image = image::ImageBuffer::from_pixel(1, 1, image::Rgba([0, 128, 255, 255]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                image::ImageFormat::Png,
            )
            .unwrap();

        let request = DecodeRequest {
            path: file.clone(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        };
        assert!(decode(&request).is_ok());

        // The decode was stored under the file's identity...
        let meta = std::fs::metadata(&file).unwrap();
        let cached = crate::cache::load(&file, meta.modified().ok(), meta.len())
            .expect("decode should populate the disk cache");
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].buffer().dimensions(), (1, 1));

        // ...and a second decode (served from the cache) yields the same
        // pixels, BGRA as usual.
        let again = decode(&request).unwrap();
        assert_eq!(again.as_bytes(0).unwrap(), &[255, 128, 0, 255]);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A 16×16 AVIF (left half red, right half blue) decodes through the
    /// pure-Rust gamut-avif decoder to the right size and colours.
    #[test]
    fn decodes_avif_fixture() {
        let frames = super::base_frames(&fixture("sample.avif")).unwrap();
        assert_eq!(frames.len(), 1, "AVIF still is a single frame");
        let img = frames[0].buffer();
        assert_eq!(img.dimensions(), (16, 16));
        let left = img.get_pixel(0, 0).0;
        let right = img.get_pixel(15, 0).0;
        assert!(
            left[0] > 200 && left[1] < 60 && left[2] < 60,
            "left half should be red, got {left:?}"
        );
        assert!(
            right[2] > 200 && right[0] < 60 && right[1] < 60,
            "right half should be blue, got {right:?}"
        );
    }

    /// AVIF dimensions come from the container header without decoding.
    #[test]
    fn avif_dimensions_from_header() {
        assert_eq!(
            super::avif_dimensions(&fixture("sample.avif")).unwrap(),
            (16, 16)
        );
    }

    /// A lossless 16×16 JPEG XL decodes through the registered image-crate
    /// hook to the right size and colours.
    #[test]
    fn decodes_jxl_fixture() {
        let frames = super::base_frames(&fixture("sample.jxl")).unwrap();
        assert_eq!(frames.len(), 1, "JPEG XL still is a single frame");
        let img = frames[0].buffer();
        assert_eq!(img.dimensions(), (16, 16));
        let left = img.get_pixel(0, 0).0;
        let right = img.get_pixel(15, 0).0;
        assert!(
            left[0] > 200 && left[1] < 60 && left[2] < 60,
            "left half should be red, got {left:?}"
        );
        assert!(
            right[2] > 200 && right[0] < 60 && right[1] < 60,
            "right half should be blue, got {right:?}"
        );
    }

    /// An animated WebP yields one frame per animation frame, each a full
    /// composited canvas, with a positive display delay.
    #[test]
    fn decodes_animated_webp_fixture() {
        let path = fixture("sample-animated.webp");
        assert!(super::webp_is_animated(&path), "fixture should be animated");
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 2, "two animation frames");
        for frame in &frames {
            assert_eq!(frame.buffer().dimensions(), (16, 16));
            assert!(
                frame.delay().numer_denom_ms().0 > 0,
                "frame should have a delay"
            );
        }
        // Frame 0 is solid red, frame 1 solid blue.
        let first = frames[0].buffer().get_pixel(0, 0).0;
        let second = frames[1].buffer().get_pixel(0, 0).0;
        assert!(
            first[0] > 200 && first[1] < 60 && first[2] < 60,
            "frame 0 should be red, got {first:?}"
        );
        assert!(
            second[2] > 200 && second[0] < 60 && second[1] < 60,
            "frame 1 should be blue, got {second:?}"
        );
    }

    #[test]
    fn decodes_animated_apng_fixture() {
        let path = fixture("sample-animated.apng");
        assert!(super::png_is_animated(&path), "fixture should be animated");
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 2, "two animation frames");
        for frame in &frames {
            assert_eq!(frame.buffer().dimensions(), (16, 16));
            assert!(
                frame.delay().numer_denom_ms().0 > 0,
                "frame should have a delay"
            );
        }
        // Frame 0 is solid red, frame 1 solid blue.
        let first = frames[0].buffer().get_pixel(0, 0).0;
        let second = frames[1].buffer().get_pixel(0, 0).0;
        assert!(
            first[0] > 200 && first[1] < 60 && first[2] < 60,
            "frame 0 should be red, got {first:?}"
        );
        assert!(
            second[2] > 200 && second[0] < 60 && second[1] < 60,
            "frame 1 should be blue, got {second:?}"
        );
    }

    /// Animated JPEG XL: `cjxl` converted the two-frame APNG fixture into a
    /// JXL animation, and the frame-API path decodes both frames — full
    /// composited canvases, each with a positive delay from the codestream.
    #[test]
    fn decodes_animated_jxl_fixture() {
        let path = fixture("sample-animated.jxl");
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 2, "two animation frames");
        for frame in &frames {
            assert_eq!(frame.buffer().dimensions(), (16, 16));
            assert!(
                frame.delay().numer_denom_ms().0 > 0,
                "frame should have a delay"
            );
        }
        // Frame 0 is solid red, frame 1 solid blue (same as the APNG fixture).
        let first = frames[0].buffer().get_pixel(0, 0).0;
        let second = frames[1].buffer().get_pixel(0, 0).0;
        assert!(
            first[0] > 200 && first[1] < 60 && first[2] < 60,
            "frame 0 should be red, got {first:?}"
        );
        assert!(
            second[2] > 200 && second[0] < 60 && second[1] < 60,
            "frame 1 should be blue, got {second:?}"
        );
    }

    /// A multi-image HEIF is a sequence: every displayable image plays as a
    /// frame, with the 100 ms default delay HEIF's lack of timing forces.
    #[test]
    fn decodes_heic_sequence_fixture() {
        let path = fixture("sample-sequence.heic");
        // sanity: heic-rs sees two displayable images in this file
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(heic_rs::images(&bytes).unwrap().len(), 2);
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 2, "two sequence frames");
        for frame in &frames {
            assert_eq!(frame.buffer().dimensions(), (16, 16));
            assert_eq!(frame.delay().numer_denom_ms(), (100, 1));
        }
        // Frame 0 is red, frame 1 blue (the encoder's input order).
        let first = frames[0].buffer().get_pixel(0, 0).0;
        let second = frames[1].buffer().get_pixel(0, 0).0;
        assert!(
            first[0] > 200 && first[1] < 60 && first[2] < 60,
            "frame 0 should be red, got {first:?}"
        );
        assert!(
            second[2] > 200 && second[0] < 60 && second[1] < 60,
            "frame 1 should be blue, got {second:?}"
        );
    }

    /// A plain single-image HEIC stays one frame — the sequence path must
    /// not fire for the normal case (this is also what Apple's gain-map
    /// HDR photos reduce to, the gain map being an auxiliary item).
    #[test]
    fn heic_still_is_a_single_frame() {
        let bytes = std::fs::read(fixture("sample.heic")).unwrap();
        assert_eq!(heic_rs::images(&bytes).unwrap().len(), 1);
        let frames = super::base_frames(&fixture("sample.heic")).unwrap();
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn decodes_dds_fixture() {
        use image::GenericImageView;
        // 16x16: red left half, blue right half (see testdata/sample.dds).
        let image = image::open(fixture("sample.dds")).unwrap();
        assert_eq!(image.dimensions(), (16, 16));
        let left = image.get_pixel(2, 8).0;
        let right = image.get_pixel(13, 8).0;
        assert!(
            left[0] > 200 && left[1] < 60 && left[2] < 60,
            "left should be red, got {left:?}"
        );
        assert!(
            right[2] > 200 && right[0] < 60 && right[1] < 60,
            "right should be blue, got {right:?}"
        );
    }

    #[test]
    fn decodes_heic_fixture() {
        // 16x16: red left half, blue right half (see testdata/sample.heic).
        let path = fixture("sample.heic");
        assert_eq!(super::heic_dimensions(&path).unwrap(), (16, 16));
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 1, "a HEIC still has one frame");
        let image = frames[0].buffer();
        assert_eq!(image.dimensions(), (16, 16));
        let left = image.get_pixel(2, 8).0;
        let right = image.get_pixel(13, 8).0;
        assert!(
            left[0] > 200 && left[1] < 60 && left[2] < 60,
            "left should be red, got {left:?}"
        );
        assert!(
            right[2] > 200 && right[0] < 60 && right[1] < 60,
            "right should be blue, got {right:?}"
        );
    }

    #[test]
    fn decodes_jpeg2000_fixtures() {
        // 16x16: red left half, blue right half — both the JP2 container
        // and the bare codestream.
        for name in ["sample.jp2", "sample.j2k"] {
            let image = super::decode_jpeg2000(&fixture(name)).unwrap();
            assert_eq!((image.width(), image.height()), (16, 16), "{name}");
            let left = image.get_pixel(2, 8).0;
            let right = image.get_pixel(13, 8).0;
            assert!(
                left[0] > 200 && left[1] < 60 && left[2] < 60,
                "{name} left should be red, got {left:?}"
            );
            assert!(
                right[2] > 200 && right[0] < 60 && right[1] < 60,
                "{name} right should be blue, got {right:?}"
            );
        }
        assert_eq!(
            super::jpeg2000_dimensions(&fixture("sample.jp2")).unwrap(),
            (16, 16)
        );
    }

    /// Differential validation against OpenJPEG: `sample-gradient.jp2` is
    /// a lossless (5-3 reversible) encoding of `sample-gradient-src.png`
    /// made with `opj_compress`, and `opj_decompress` reproduces the source
    /// bit-exactly. The pure-Rust decoder must reconstruct the same pixels
    /// — a young codec earns its trust by matching the reference.
    #[test]
    fn jpeg2000_decode_matches_openjpeg_lossless_roundtrip() {
        let decoded = super::decode_jpeg2000(&fixture("sample-gradient.jp2")).unwrap();
        let source = image::open(fixture("sample-gradient-src.png"))
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), source.dimensions());
        for (i, (dp, sp)) in decoded.pixels().zip(source.pixels()).enumerate() {
            assert_eq!(dp, sp, "pixel {i} mismatch");
        }
    }

    #[test]
    fn decodes_exr_fixture() {
        // 16x16 ZIP-compressed RGBA float EXR (written with the OpenEXR
        // reference library): left half linear (0.5, 0.1, 0.1), right half
        // (0.0, 0.1, 0.5), alpha 1. Through the sRGB display transform
        // those become (188, 89, 89) and (0, 89, 188).
        let path = fixture("sample.exr");
        assert_eq!(image::image_dimensions(&path).unwrap(), (16, 16));
        let frames = super::base_frames(&path).unwrap();
        assert_eq!(frames.len(), 1, "an EXR still has one frame");
        let image = frames[0].buffer();
        assert_eq!(image.dimensions(), (16, 16));
        let left = image.get_pixel(2, 8).0;
        let right = image.get_pixel(13, 8).0;
        assert!(
            left[0] > 186 && left[0] < 190 && left[1] > 87 && left[1] < 91,
            "left should be ~(188, 89, 89), got {left:?}"
        );
        assert!(
            right[0] < 2 && right[1] > 87 && right[1] < 91 && right[2] > 186 && right[2] < 190,
            "right should be ~(0, 89, 188), got {right:?}"
        );
        assert_eq!(left[3], 255, "alpha should be opaque");
    }

    /// The display transform itself, pinned to exact values: EXR floats
    /// are linear light, clamped to [0, 1] and sRGB-encoded for display.
    /// The EXR is written by rustyview's own dependency (the image-crate
    /// encoder), so the test exercises encoder → decoder → transform.
    #[test]
    fn exr_display_transform_clamps_and_encodes_srgb() {
        let path = std::env::temp_dir().join(format!("rustyview-exr-{}.exr", std::process::id()));
        // black, linear mid, white, and a clamp/negative/half-alpha pixel.
        let values: Vec<f32> = vec![
            0.0, 0.0, 0.0, 1.0, // → (0, 0, 0, 255)
            0.5, 0.5, 0.5, 1.0, // → (188, 188, 188, 255): sRGB(0.5) ≈ 0.735
            1.0, 1.0, 1.0, 1.0, // → (255, 255, 255, 255)
            2.0, -0.5, 0.25, 0.5, // → (255, 0, 137, 128): clamp, clamp, sRGB(0.25), alpha/2
        ];
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        image::save_buffer_with_format(
            &path,
            &bytes,
            4,
            1,
            image::ExtendedColorType::Rgba32F,
            image::ImageFormat::OpenExr,
        )
        .unwrap();

        let frames = super::base_frames(&path).unwrap();
        let image = frames[0].buffer();
        let expected = [
            image::Rgba([0, 0, 0, 255]),
            image::Rgba([188, 188, 188, 255]),
            image::Rgba([255, 255, 255, 255]),
            image::Rgba([255, 0, 137, 128]),
        ];
        for (x, want) in expected.iter().enumerate() {
            assert_eq!(image.get_pixel(x as u32, 0), want, "pixel {x}");
        }
        let _ = std::fs::remove_file(&path);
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
                image.put_pixel(
                    x,
                    y,
                    image::Rgba([(x * 80) as u8, (y * 120) as u8, 200, 255]),
                );
            }
        }
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                image::ImageFormat::Png,
            )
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
        for (rotation, flip_h, flip_v) in
            [(90, false, false), (180, true, false), (270, false, true)]
        {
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
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                image::ImageFormat::Png,
            )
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

    /// RAW extensions route to rawler; garbage input must fail cleanly
    /// instead of panicking or misdecoding.
    #[test]
    fn raw_routing_rejects_garbage() {
        let dir = std::env::temp_dir().join(format!("rustyview-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cr2 = dir.join("fake.cr2");
        std::fs::write(&cr2, b"not a real camera raw").unwrap();
        let result = decode(&DecodeRequest {
            path: cr2.clone(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        });
        assert!(result.is_err(), "a fake RAW should fail");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// End-to-end check against a real camera RAW file. Point
    /// `RUSTYVIEW_RAW_SAMPLE` at one (e.g. a sample from rawdb.dnglab.org);
    /// ignored by default like the benchmark above. Run with
    /// `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn raw_sample_end_to_end() {
        let Some(path) = std::env::var_os("RUSTYVIEW_RAW_SAMPLE") else {
            eprintln!("set RUSTYVIEW_RAW_SAMPLE to a RAW file to run this");
            return;
        };
        let path = std::path::PathBuf::from(path);

        // Header-only dimensions (what the sidebar backfill uses).
        let (w, h) = super::raw_dimensions(&path).unwrap();
        assert!(w > 100 && h > 100, "implausible sensor size {w}x{h}");
        println!("sensor: {w}x{h}");

        // The display path (embedded JPEG when present, else full decode)
        // must keep the sensor's aspect ratio (orientation may swap them).
        let request = DecodeRequest {
            path: path.clone(),
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        };
        let start = std::time::Instant::now();
        let decoded = decode(&request).unwrap();
        println!("decode in {:?}", start.elapsed());
        let size = decoded.size(0);
        let (dw, dh) = (size.width.0, size.height.0);
        println!("decoded: {dw}x{dh}");
        // Compare aspect ratios orientation-agnostically (both ≥ 1).
        let ratio = (dw as f64 / dh as f64).max(dh as f64 / dw as f64);
        let sensor = (w as f64 / h as f64).max(h as f64 / w as f64);
        assert!(
            (ratio - sensor).abs() < 0.05,
            "decoded aspect {ratio} vs sensor {sensor}"
        );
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

    /// App icons keep transparency and land in BGRA: an SVG covering the
    /// left half at size 16 leaves the right half fully transparent.
    #[test]
    fn app_icon_keeps_alpha_in_bgra() {
        let dir = std::env::temp_dir().join(format!("rustyview-appicon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("half.svg");
        std::fs::write(
            &file,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\">\
             <rect width=\"8\" height=\"16\" fill=\"#ff0000\"/></svg>",
        )
        .unwrap();
        let icon = super::render_app_icon(&file, 16).unwrap();
        let size = icon.size(0);
        assert_eq!((size.width.0, size.height.0), (16, 16));
        let bytes = icon.as_bytes(0).unwrap();
        assert_eq!(
            &bytes[..4],
            &[0, 0, 255, 255],
            "left pixel is opaque red BGRA"
        );
        let right = 15 * 4;
        assert_eq!(
            &bytes[right..right + 4],
            &[0, 0, 0, 0],
            "right half is transparent"
        );

        // A raster icon keeps its pixels (straight alpha, swapped to BGRA).
        let png_path = dir.join("part.png");
        let png = image::ImageBuffer::from_pixel(4, 4, image::Rgba([255u8, 128, 0, 128]));
        image::DynamicImage::ImageRgba8(png)
            .write_to(
                &mut std::fs::File::create(&png_path).unwrap(),
                image::ImageFormat::Png,
            )
            .unwrap();
        let icon = super::render_app_icon(&png_path, 64).unwrap();
        let bytes = icon.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[0, 128, 255, 128]);

        std::fs::remove_dir_all(&dir).ok();
    }

    // --- EXIF orientation ----------------------------------------------------

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    /// A 2x2 image with a distinct colour in each corner, so the transform's
    /// effect on every stored corner is observable.
    fn corner_grid() -> image::RgbaImage {
        let mut image = image::RgbaImage::new(2, 2);
        image.put_pixel(0, 0, image::Rgba(RED)); // top-left
        image.put_pixel(1, 0, image::Rgba(GREEN)); // top-right
        image.put_pixel(0, 1, image::Rgba(BLUE)); // bottom-left
        image.put_pixel(1, 1, image::Rgba(WHITE)); // bottom-right
        image
    }

    /// All eight EXIF orientations land on the expected upright layout. The
    /// table follows the EXIF spec and matches Pillow's `exif_transpose`
    /// (e.g. orientation 6 == 270° CCW == 90° CW, orientation 5 == transpose).
    #[test]
    fn exif_orientation_transforms() {
        // (orientation, expected top-left, top-right, bottom-left, bottom-right)
        let cases = [
            (1u8, RED, GREEN, BLUE, WHITE),
            (2, GREEN, RED, WHITE, BLUE),
            (3, WHITE, BLUE, GREEN, RED),
            (4, BLUE, WHITE, RED, GREEN),
            (5, RED, BLUE, GREEN, WHITE),
            (6, BLUE, RED, WHITE, GREEN),
            (7, WHITE, GREEN, BLUE, RED),
            (8, GREEN, WHITE, RED, BLUE),
        ];
        for (orientation, tl, tr, bl, br) in cases {
            let image = super::apply_exif_orientation(corner_grid(), orientation);
            assert_eq!(image.dimensions(), (2, 2), "orientation {orientation}");
            assert_eq!(
                image.get_pixel(0, 0),
                &image::Rgba(tl),
                "orientation {orientation} top-left"
            );
            assert_eq!(
                image.get_pixel(1, 0),
                &image::Rgba(tr),
                "orientation {orientation} top-right"
            );
            assert_eq!(
                image.get_pixel(0, 1),
                &image::Rgba(bl),
                "orientation {orientation} bottom-left"
            );
            assert_eq!(
                image.get_pixel(1, 1),
                &image::Rgba(br),
                "orientation {orientation} bottom-right"
            );
        }
    }

    /// The diagonal orientations (5..=8) swap width and height; the others do not.
    #[test]
    fn exif_orientation_swaps_axes_on_non_square() {
        let image = image::RgbaImage::new(2, 3); // width 2, height 3
        for orientation in [5u8, 6, 7, 8] {
            let out = super::apply_exif_orientation(image.clone(), orientation);
            assert_eq!(
                out.dimensions(),
                (3, 2),
                "orientation {orientation} swaps axes"
            );
        }
        for orientation in [1u8, 2, 3, 4] {
            let out = super::apply_exif_orientation(image.clone(), orientation);
            assert_eq!(
                out.dimensions(),
                (2, 3),
                "orientation {orientation} keeps axes"
            );
        }
    }

    /// Orientation 1 (normal) and out-of-range values leave the image untouched.
    #[test]
    fn exif_orientation_normal_is_noop() {
        let image = corner_grid();
        assert_eq!(super::apply_exif_orientation(image.clone(), 1), image);
        assert_eq!(super::apply_exif_orientation(image.clone(), 0), image);
        assert_eq!(super::apply_exif_orientation(image.clone(), 9), image);
    }

    #[test]
    fn orientation_swaps_axes_flags() {
        for orientation in 1..=8u8 {
            assert_eq!(
                super::orientation_swaps_axes(orientation),
                orientation >= 5,
                "orientation {orientation}"
            );
        }
    }

    /// A JPEG without an EXIF block reads back as "no orientation" rather than
    /// panicking — the common case for screenshots and exported images. The
    /// `image` crate's encoder writes no EXIF, so this is a real JPEG. The
    /// bounded walker stops at SOS, so this also confirms the scan data is
    /// never read.
    #[test]
    fn exif_orientation_absent_is_none() {
        let dir = std::env::temp_dir().join(format!("rustyview-orient-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("plain.jpg");
        let image = image::RgbaImage::new(4, 4);
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::BufWriter::new(std::fs::File::create(&file).unwrap()),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        assert_eq!(super::exif_orientation(&file), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Build an APP1 EXIF segment — marker, length, `Exif\0\0` and a
    /// little-endian TIFF payload with a single Orientation entry — ready to
    /// splice into a JPEG header.
    fn exif_app1_segment(orientation: u16) -> Vec<u8> {
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II"); // byte order: little-endian
        tiff.extend_from_slice(&42u16.to_le_bytes()); // magic
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 starts right after the header
        tiff.extend_from_slice(&1u16.to_le_bytes()); // one entry
        tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // tag: Orientation
        tiff.extend_from_slice(&3u16.to_le_bytes()); // type: SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count: 1
        tiff.extend_from_slice(&orientation.to_le_bytes()); // value (2 bytes) ...
        tiff.extend_from_slice(&[0u8; 2]); // ... padded to the 4-byte field
        tiff.extend_from_slice(&0u32.to_le_bytes()); // no next IFD

        let mut app1 = Vec::new();
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);

        let mut segment = Vec::new();
        segment.extend_from_slice(&[0xFF, 0xE1]); // APP1 marker
        segment.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes()); // segment length
        segment.extend_from_slice(&app1);
        segment
    }

    /// Build a minimal JPEG — just SOI plus an APP1 EXIF segment carrying one
    /// orientation tag. The orientation reader returns at APP1, so the file
    /// does not need to be a fully encodable image.
    fn write_jpeg_with_orientation(path: &std::path::Path, orientation: u16) {
        let mut file = Vec::new();
        file.extend_from_slice(&[0xFF, 0xD8]); // SOI
        file.extend_from_slice(&exif_app1_segment(orientation));
        std::fs::write(path, file).unwrap();
    }

    /// End-to-end: the orientation tag is read back out of a real (if minimal)
    /// JPEG container, exercising the bounded marker walk and EXIF parse.
    #[test]
    fn exif_orientation_reads_from_jpeg() {
        let dir = std::env::temp_dir().join(format!("rustyview-orient-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for orientation in [1u16, 3, 6, 8] {
            let file = dir.join(format!("o{orientation}.jpg"));
            write_jpeg_with_orientation(&file, orientation);
            assert_eq!(
                super::exif_orientation(&file),
                Some(orientation as u8),
                "orientation {orientation}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// End-to-end through the real display pipeline: a decodable JPEG whose
    /// pixels are stored landscape but tagged orientation 6 (rotate 90° CW)
    /// must come out of `decode` upright — width and height exchanged.
    #[test]
    fn decode_applies_exif_orientation() {
        let dir =
            std::env::temp_dir().join(format!("rustyview-orient-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rotated.jpg");

        // A real 4x2 JPEG (width 4, height 2); JPEG is lossy, so only the
        // dimensions are checked, not exact pixels.
        let mut cursor = std::io::Cursor::new(Vec::new());
        let image =
            image::RgbaImage::from_fn(4, 2, |x, _y| image::Rgba([(x * 60) as u8, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg = cursor.into_inner();

        // Splice an APP1 EXIF segment (orientation 6) in right after the SOI.
        let mut with_exif = Vec::new();
        with_exif.extend_from_slice(&jpeg[..2]); // SOI (FF D8)
        with_exif.extend_from_slice(&exif_app1_segment(6));
        with_exif.extend_from_slice(&jpeg[2..]);
        std::fs::write(&file, with_exif).unwrap();

        let render = decode(&DecodeRequest {
            path: file,
            rotation: 0,
            flip_horizontal: false,
            flip_vertical: false,
            max_dimension: None,
            generation: 0,
        })
        .unwrap();
        // 4x2 stored, orientation 6 → displayed as 2x4.
        let size = render.size(0);
        assert_eq!((size.width.0, size.height.0), (2, 4));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `orient_buffer` only touches JPEG; any other format is passed through
    /// without even reading the file (so a missing path is fine).
    #[test]
    fn orient_buffer_leaves_other_formats_alone() {
        let image = corner_grid();
        let untouched = super::orient_buffer(
            std::path::Path::new("/nonexistent/file.png"),
            Some(image::ImageFormat::Png),
            image.clone(),
        );
        assert_eq!(untouched, image);
    }
}

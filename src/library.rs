//! Folder scanning: the list of images shown in the sidebar.

use std::path::{Path, PathBuf};

use gpui::SharedString;
use rayon::prelude::*;

/// File extensions rustyview can open. Most come from the `image` crate
/// features enabled in Cargo.toml; SVG is rasterized by resvg, AVIF by
/// gamut-avif, JPEG XL by the pure-Rust jxl decoder, PSD by the psd crate,
/// HEIC/HEIF by heic-rs and JPEG 2000 by oxideav-jpeg2000.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "apng", "webp", "gif", "bmp", "tif", "tiff", "ico", "tga", "pnm",
    "pbm", "ppm", "pgm", "hdr", "qoi", "svg", "avif", "jxl", "psd", "dds", "heic", "heif", "jp2",
    "j2k", "j2c", "jph", "jpf", "jpc", "exr",
];

pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    IMAGE_EXTENSIONS.contains(&ext.as_str()) || RAW_EXTENSIONS.contains(&ext.as_str())
}

pub fn is_svg(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// AVIF files are decoded by gamut-avif (the `image` crate cannot read them),
/// so they need an explicit branch in the decode path.
pub fn is_avif(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("avif"))
}

/// PSD files are decoded by the `psd` crate (the `image` crate cannot read
/// them), so they need an explicit branch in the decode path.
pub fn is_psd(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("psd"))
}

/// HEIC/HEIF files are decoded by the `heic-rs` crate (the `image` crate
/// cannot read them), so they need an explicit branch in the decode path.
pub fn is_heic(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif"))
}

/// JPEG XL animations need an explicit branch in the decode path: the
/// image-crate hook registered by `jxl-image-rs-integration` only ever
/// yields the first frame, so animated files are decoded frame by frame
/// through the `jxl` decoder's frame API instead. Still files go through
/// the hook like any other image-crate format.
pub fn is_jpeg_xl(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jxl"))
}

/// JPEG 2000 files are decoded by the `oxideav-jpeg2000` crate (the `image`
/// crate cannot read them), so they need an explicit branch in the decode
/// path. Covers the JP2/JPH file containers and the bare-codestream
/// extensions.
pub fn is_jpeg2000(path: &Path) -> bool {
    const EXTENSIONS: &[&str] = &["jp2", "j2k", "j2c", "jph", "jpf", "jpc"];
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

/// Camera RAW extensions, decoded by rawler (view only — nothing is ever
/// written back to a RAW file).
pub const RAW_EXTENSIONS: &[&str] = &[
    "cr2", "cr3", "crw", "nef", "nrw", "arw", "srw", "iiq", "raf", "rw2", "orf", "pef", "dng",
    "mef", "mos", "mrw", "x3f", "erf", "kdc", "dcr",
];

pub fn is_raw(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Header dimensions of an image, corrected for EXIF orientation. JPEGs may
/// store their pixels in sensor orientation and record the upright one in a
/// tag; when that tag swaps the axes (orientations 5..=8) the reported width
/// and height are exchanged, so the sidebar, info panel and crop editor all
/// agree with the upright picture the viewer shows. Other formats are reported
/// as the decoder sees them.
fn oriented_dimensions(path: &Path) -> Option<(u32, u32)> {
    let dimensions = image::image_dimensions(path)
        .ok()
        .or_else(|| svg_dimensions(path))?;
    let is_jpeg = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "jfif"));
    if is_jpeg {
        if let Some(orientation) = crate::decode::exif_orientation(path) {
            if crate::decode::orientation_swaps_axes(orientation) {
                return Some((dimensions.1, dimensions.0));
            }
        }
    }
    Some(dimensions)
}

#[derive(Clone, Debug)]
pub struct ImageEntry {
    pub path: PathBuf,
    pub file_name: SharedString,
    #[allow(dead_code)] // shown in the sidebar size column (planned)
    pub file_size: u64,
    /// Parsed from the image header during the scan; `None` if unreadable.
    pub dimensions: Option<(u32, u32)>,
}

pub struct Library {
    pub folder: PathBuf,
    pub entries: Vec<ImageEntry>,
}

impl Library {
    /// Read `folder` and collect every image file, sorted by name.
    ///
    /// Header parsing (dimensions, JPEG orientation) runs in parallel via
    /// rayon — already part of the build through `image`'s rayon feature —
    /// so scanning a folder of hundreds of files takes a fraction of the
    /// time it costs on a single thread. A file whose metadata cannot be
    /// read no longer aborts the whole scan; it simply gets a zero size
    /// and no dimensions, like an unreadable header always did.
    pub fn scan(folder: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(folder.is_dir(), "{} is not a directory", folder.display());

        let paths: Vec<PathBuf> = std::fs::read_dir(&folder)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| is_image_path(path))
            .collect();

        let mut entries: Vec<ImageEntry> = paths
            .par_iter()
            .map(|path| {
                let metadata = std::fs::metadata(path).ok();
                ImageEntry {
                    file_name: SharedString::from(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string(),
                    ),
                    file_size: metadata.map_or(0, |m| m.len()),
                    dimensions: oriented_dimensions(path),
                    path: path.clone(),
                }
            })
            .collect();

        entries.sort_by(|a, b| natural_cmp(&a.file_name, &b.file_name));
        Ok(Self { folder, entries })
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.entries.iter().position(|entry| entry.path == path)
    }
}

/// Case-insensitive, numeric-aware ("natural") comparison: runs of ASCII
/// digits are compared by their numeric value, so `img2.jpg` sorts before
/// `img10.jpg` (plain byte order would sort it after, since "1" < "2").
/// Everything else compares case-insensitively, as a flat byte comparison did.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    // Consume both digit runs and compare them by value.
                    let mut run_a = String::new();
                    let mut run_b = String::new();
                    while a.peek().is_some_and(|c| c.is_ascii_digit()) {
                        run_a.push(a.next().unwrap());
                    }
                    while b.peek().is_some_and(|c| c.is_ascii_digit()) {
                        run_b.push(b.next().unwrap());
                    }
                    // Strip leading zeros; the longer run is then the larger
                    // number, and equal-length runs compare lexicographically.
                    let ta = run_a.trim_start_matches('0');
                    let tb = run_b.trim_start_matches('0');
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    // Numerically equal ("007" vs "7"): keep scanning.
                } else {
                    let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    a.next();
                    b.next();
                }
            }
        }
    }
}

/// Intrinsic size of an SVG, in pixels, for the sidebar before anything is
/// decoded. A conservative header scan — only the opening `<svg` tag matters:
/// `width`/`height` attributes first (CSS units converted at 96 dpi), then
/// the `viewBox` as fallback. `None` for relative (`%`) or malformed sizes.
fn svg_dimensions(path: &Path) -> Option<(u32, u32)> {
    const SCAN_BYTES: usize = 64 * 1024;
    let mut data = Vec::new();
    {
        use std::io::Read;
        let mut file = std::fs::File::open(path).ok()?;
        file.by_ref()
            .take(SCAN_BYTES as u64)
            .read_to_end(&mut data)
            .ok()?;
    }
    let head = std::str::from_utf8(&data).ok()?;
    let start = head.to_ascii_lowercase().find("<svg")?;
    let tag = &head[start..];
    let tag = &tag[..tag.find('>').unwrap_or(tag.len())];

    let attr = |name: &str| {
        let pattern = format!("{}=", name).to_ascii_lowercase();
        let at = tag.to_ascii_lowercase().find(&pattern)? + pattern.len();
        let rest = &tag[at..];
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value = &rest[1..];
        let end = value.find(quote)?;
        Some(value[..end].trim().to_string())
    };

    /// A CSS length like "12", "12px" or "2.5cm" in pixels at 96 dpi.
    fn length_px(value: &str) -> Option<f32> {
        let value = value.trim();
        let split = value
            .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+')
            .unwrap_or(value.len());
        let (number, unit) = value.split_at(split);
        let value: f32 = number.parse().ok()?;
        let px = match unit.trim() {
            "" | "px" => value,
            "pt" => value * 96.0 / 72.0,
            "pc" => value * 16.0,
            "mm" => value * 96.0 / 25.4,
            "cm" => value * 96.0 / 2.54,
            "in" => value * 96.0,
            _ => return None,
        };
        (px.is_finite() && px > 0.0).then_some(px)
    }

    let width = attr("width").and_then(|v| length_px(&v));
    let height = attr("height").and_then(|v| length_px(&v));
    let (width, height) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        _ => {
            // viewBox="min-x min-y width height"
            let view_box = attr("viewBox")?;
            let mut parts = view_box.split_whitespace();
            let _: f32 = parts.next()?.parse().ok()?;
            let _: f32 = parts.next()?.parse().ok()?;
            let w: f32 = parts.next()?.parse().ok()?;
            let h: f32 = parts.next()?.parse().ok()?;
            (w, h)
        }
    };
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((
        width.round().max(1.0) as u32,
        height.round().max(1.0) as u32,
    ))
}

/// Human-facing format name for the info panel, e.g. "JPEG" for `.jpg`.
pub fn format_label(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" => "JPEG".to_string(),
        "jxl" => "JPEG XL".to_string(),
        "" => "—".to_string(),
        other => other.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_numbers_numerically() {
        let mut names = vec!["img10.jpg", "img2.jpg", "img1.jpg", "img20.jpg", "img1.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec!["img1.jpg", "img1.jpg", "img2.jpg", "img10.jpg", "img20.jpg"]
        );
    }

    #[test]
    fn natural_sort_is_case_insensitive() {
        let mut names = vec!["Banana.jpg", "apple.jpg", "Cherry.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["apple.jpg", "Banana.jpg", "Cherry.jpg"]);
    }

    #[test]
    fn natural_cmp_ordering_cases() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        assert_eq!(natural_cmp("img2.jpg", "img10.jpg"), Less);
        assert_eq!(natural_cmp("img10.jpg", "img2.jpg"), Greater);
        assert_eq!(natural_cmp("img007.jpg", "img7.jpg"), Equal);
        assert_eq!(natural_cmp("a", "a1"), Less);
        assert_eq!(natural_cmp("a1", "ab"), Less);
        assert_eq!(natural_cmp("", "a"), Less);
        assert_eq!(natural_cmp("a", "a"), Equal);
        assert_eq!(natural_cmp("scan 2", "scan 10"), Less);
        assert_eq!(natural_cmp("x2y10", "x2y9"), Greater);
    }

    fn write_svg(name: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyview-svgdim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\"{body}> \
                 <rect width=\"100%\" height=\"100%\" fill=\"red\"/></svg>"
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn svg_dimensions_from_width_height() {
        let path = write_svg("a.svg", " width=\"120\" height=\"60\"");
        assert_eq!(svg_dimensions(&path), Some((120, 60)));
    }

    #[test]
    fn svg_dimensions_convert_units() {
        let path = write_svg("b.svg", " width=\"1in\" height=\"2cm\"");
        // 1in = 96px, 2cm = 2 * 96/2.54 ≈ 75.59 → 76.
        assert_eq!(svg_dimensions(&path), Some((96, 76)));
    }

    #[test]
    fn svg_dimensions_fall_back_to_viewbox() {
        let path = write_svg("c.svg", " viewBox=\"10 20 300 150\"");
        assert_eq!(svg_dimensions(&path), Some((300, 150)));
        // Relative sizes are useless without a viewport; viewBox wins.
        let path = write_svg(
            "d.svg",
            " width=\"50%\" height=\"50%\" viewBox=\"0 0 80 40\"",
        );
        assert_eq!(svg_dimensions(&path), Some((80, 40)));
    }

    #[test]
    fn svg_dimensions_reject_junk() {
        let path = write_svg("e.svg", " width=\"abc\"");
        assert_eq!(svg_dimensions(&path), None);
        let path = std::env::temp_dir().join("rustyview-notsvg.svg");
        std::fs::write(&path, "not an svg at all").unwrap();
        assert_eq!(svg_dimensions(&path), None);
    }

    #[test]
    fn new_codecs_are_recognized() {
        assert!(is_image_path(Path::new("photo.avif")));
        assert!(is_image_path(Path::new("photo.jxl")));
        assert!(is_image_path(Path::new("photo.psd")));
        assert!(is_image_path(Path::new("photo.apng")));
        assert!(is_image_path(Path::new("photo.dds")));
        assert!(is_image_path(Path::new("photo.heic")));
        assert!(is_image_path(Path::new("photo.heif")));
        assert!(is_image_path(Path::new("photo.jp2")));
        assert!(is_image_path(Path::new("photo.j2k")));
        assert!(is_image_path(Path::new("photo.exr")));
        assert!(is_jpeg2000(Path::new("photo.JP2")));
        assert!(is_heic(Path::new("photo.HEIC")));
        assert!(is_psd(Path::new("photo.PSD")));
        assert_eq!(format_label(Path::new("photo.avif")), "AVIF");
        assert_eq!(format_label(Path::new("photo.jxl")), "JPEG XL");
        assert_eq!(format_label(Path::new("photo.psd")), "PSD");
        assert_eq!(format_label(Path::new("photo.apng")), "APNG");
        assert_eq!(format_label(Path::new("photo.dds")), "DDS");
        assert_eq!(format_label(Path::new("photo.heic")), "HEIC");
        assert_eq!(format_label(Path::new("photo.heif")), "HEIF");
        assert_eq!(format_label(Path::new("photo.jp2")), "JP2");
        assert_eq!(format_label(Path::new("photo.exr")), "EXR");
    }

    /// A folder scan picks up AVIF and JPEG XL. JXL dimensions resolve at
    /// scan time through the registered image-crate hook; AVIF dimensions do
    /// not (the image crate cannot read AVIF), so they stay `None` here and
    /// are fetched lazily when the image is viewed.
    #[test]
    fn scan_finds_avif_and_jxl() {
        crate::decode::register_jxl_decoder();
        let dir = std::env::temp_dir().join(format!("rustyview-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["sample.avif", "sample.jxl"] {
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("testdata")
                    .join(name),
                dir.join(name),
            )
            .unwrap();
        }
        let library = Library::scan(dir.clone()).unwrap();
        assert_eq!(library.entries.len(), 2);
        let dimensions_of = |ext: &str| {
            library
                .entries
                .iter()
                .find(|entry| entry.path.extension().is_some_and(|e| e == ext))
                .and_then(|entry| entry.dimensions)
        };
        assert_eq!(dimensions_of("jxl"), Some((16, 16)));
        assert_eq!(dimensions_of("avif"), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}

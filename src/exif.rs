//! EXIF / file metadata for the info panel.

use std::path::Path;

use exif::{Reader, Tag, Value};

pub struct ImageInfo {
    /// Human-readable file size, e.g. "2.4 MB".
    pub file_size: Option<String>,
    /// Local-time creation stamp, "30.12.2026 14:21".
    pub created: Option<String>,
    /// Local-time modification stamp.
    pub modified: Option<String>,
    /// Curated EXIF rows ("Camera make", "Exposure time", ...).
    pub exif_fields: Vec<(String, String)>,
    /// Image resolution in dots per inch, e.g. "300", if the file records it.
    pub dpi: Option<String>,
    /// True when the image actually contains transparent pixels.
    pub transparent: bool,
}

/// Collect everything we know about a file: basic facts first, then EXIF.
/// Blocking; call from a background thread.
pub fn load_info(path: &Path) -> ImageInfo {
    let mut info = ImageInfo {
        file_size: None,
        created: None,
        modified: None,
        exif_fields: Vec::new(),
        dpi: None,
        transparent: false,
    };

    if let Ok(metadata) = std::fs::metadata(path) {
        info.file_size = Some(human_bytes(metadata.len()));
        info.modified = metadata.modified().ok().map(format_local);
        info.created = metadata.created().ok().map(format_local);
    }

    if let Ok(mut file) = std::fs::File::open(path) {
        let mut reader = std::io::BufReader::new(&mut file);
        if let Ok(exif) = Reader::new().read_from_container(&mut reader) {
            info.dpi = extract_dpi(&exif);
            add_exif_fields(&exif, &mut info.exif_fields);
        }
    }

    info.transparent = has_transparent_pixels(path);

    info
}

/// Resolution as dots per inch, from XResolution/YResolution and the unit
/// tag (1 = none, 2 = inch, 3 = cm).
fn extract_dpi(exif: &exif::Exif) -> Option<String> {
    let mut x = None;
    let mut y = None;
    let mut unit = None;
    for field in exif.fields() {
        match field.tag {
            Tag::XResolution => x = to_f64(&field.value),
            Tag::YResolution => y = to_f64(&field.value),
            Tag::ResolutionUnit => unit = to_f64(&field.value),
            _ => {}
        }
    }
    let (x, y) = match (x, y) {
        (Some(x), Some(y)) => (x, y),
        _ => return None,
    };
    let factor = match unit? {
        2.0 => 1.0,
        3.0 => 2.54,
        _ => return None,
    };
    let (x, y) = (x * factor, y * factor);
    if (x - y).abs() < 0.005 {
        Some(format!("{}", x.round() as i64))
    } else {
        Some(format!("{} × {}", x.round() as i64, y.round() as i64))
    }
}

/// True when any decoded pixel is not fully opaque. JPEGs are skipped
/// (no alpha channel exists); everything else is decoded once and probed
/// on a downscaled copy so huge images stay cheap to scan.
fn has_transparent_pixels(path: &Path) -> bool {
    let Ok(reader) = image::ImageReader::open(path) else {
        return false;
    };
    let Ok(reader) = reader.with_guessed_format() else {
        return false;
    };
    if matches!(reader.format(), Some(image::ImageFormat::Jpeg)) {
        return false;
    }
    let Ok(decoded) = reader.decode() else {
        return false;
    };
    let rgba = decoded.to_rgba8();
    let probe = image::imageops::thumbnail(&rgba, 256, 256);
    probe.pixels().any(|pixel| pixel.0[3] < 255)
}

/// Format a timestamp the way the mockup does: "30.12.2026 14:21".
fn format_local(time: std::time::SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Local> = time.into();
    datetime.format("%d.%m.%Y %H:%M").to_string()
}

fn add_exif_fields(exif: &exif::Exif, fields: &mut Vec<(String, String)>) {
    let mut push = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            fields.push((label.to_string(), value));
        }
    };

    let mut gps_lat: Option<f64> = None;
    let mut gps_lon: Option<f64> = None;
    let mut gps_lat_ref = 'N';
    let mut gps_lon_ref = 'E';
    // Collected separately so the loop can emit one canonical date row.
    let mut date_time: Option<String> = None;
    let mut date_original: Option<String> = None;
    let mut date_digitized: Option<String> = None;

    for field in exif.fields() {
        match field.tag {
            Tag::Make => push("Camera make", text(&field.value)),
            Tag::Model => push("Camera model", text(&field.value)),
            Tag::LensModel => push("Lens", text(&field.value)),
            Tag::Orientation => push("Orientation", orientation(&field.value)),
            Tag::Software => push("Software", text(&field.value)),
            Tag::Artist => push("Artist", text(&field.value)),
            Tag::Copyright => push("Copyright", text(&field.value)),
            Tag::DateTime => date_time = text(&field.value),
            Tag::DateTimeOriginal => date_original = text(&field.value),
            Tag::DateTimeDigitized => date_digitized = text(&field.value),
            Tag::ExposureTime => push("Exposure time", exposure_time(&field.value)),
            Tag::FNumber => push("Aperture", f_number(&field.value)),
            Tag::PhotographicSensitivity | Tag::ISOSpeed => push("ISO", integer(&field.value)),
            Tag::ExposureBiasValue => push("Exposure bias", ev(&field.value)),
            Tag::ExposureProgram => push("Exposure program", exposure_program(&field.value)),
            Tag::Flash => push("Flash", flash(&field.value)),
            Tag::FocalLength => push("Focal length", millimeters(&field.value)),
            Tag::FocalLengthIn35mmFilm => {
                push("35 mm equiv.", millimeters(&field.value))
            }
            Tag::MeteringMode => push("Metering", metering_mode(&field.value)),
            Tag::WhiteBalance => push("White balance", white_balance(&field.value)),
            Tag::SensingMethod => push("Sensor", sensing_method(&field.value)),
            Tag::SceneCaptureType => push("Scene type", scene_capture_type(&field.value)),
            Tag::GPSLatitudeRef => {
                gps_lat_ref = text(&field.value).map_or('N', |s| s.chars().next().unwrap_or('N'))
            }
            Tag::GPSLongitudeRef => {
                gps_lon_ref = text(&field.value).map_or('E', |s| s.chars().next().unwrap_or('E'))
            }
            Tag::GPSLatitude => gps_lat = deg_min_sec(&field.value),
            Tag::GPSLongitude => gps_lon = deg_min_sec(&field.value),
            _ => {}
        }
    }

    // One canonical date row: cameras routinely repeat DateTime as
    // DateTimeOriginal (and sometimes DateTimeDigitized), and printing all
    // three identical stamps reads as duplicates in the info panel.
    let taken = date_original.clone().or(date_time);
    if let Some(value) = &taken {
        let label = if date_original.is_some() {
            "Date taken"
        } else {
            "Date/time"
        };
        push(label, Some(value.clone()));
    }
    if let Some(value) = date_digitized {
        if Some(&value) != taken.as_ref() {
            push("Digitized", Some(value));
        }
    }

    if let (Some(lat), Some(lon)) = (gps_lat, gps_lon) {
        let lat = if gps_lat_ref == 'S' { -lat } else { lat };
        let lon = if gps_lon_ref == 'W' { -lon } else { lon };
        fields.push(("GPS".into(), format!("{lat:.6}, {lon:.6}")));
    }

    dedupe(fields);
}

/// Drop repeated labels: some cameras write both ISO tags (and the date
/// dedupe above covers the rest), and an exact repeat adds noise. First
/// occurrence wins, order is preserved.
fn dedupe(fields: &mut Vec<(String, String)>) {
    let mut seen_labels = std::collections::HashSet::new();
    fields.retain(|(label, _)| seen_labels.insert(label.clone()));
}

// --- value formatters -------------------------------------------------------

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Ascii(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(|item| String::from_utf8_lossy(item).trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        _ => None,
    }
}

fn to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Rational(items) => items.first().map(|rational| rational.to_f64()),
        Value::SRational(items) => items.first().map(|rational| rational.to_f64()),
        Value::Short(items) => items.first().map(|item| *item as f64),
        Value::Long(items) => items.first().map(|item| *item as f64),
        Value::SLong(items) => items.first().map(|item| *item as f64),
        _ => None,
    }
}

fn integer(value: &Value) -> Option<String> {
    to_f64(value).map(|value| format!("{}", value.round() as i64))
}

fn exposure_time(value: &Value) -> Option<String> {
    let seconds = to_f64(value)?;
    if seconds <= 0.0 {
        return None;
    }
    Some(if seconds < 1.0 {
        format!("1/{} s", (1.0 / seconds).round())
    } else {
        format!("{seconds} s")
    })
}

fn f_number(value: &Value) -> Option<String> {
    to_f64(value).map(|value| format!("ƒ/{value:.1}"))
}

fn ev(value: &Value) -> Option<String> {
    let value = to_f64(value)?;
    if value == 0.0 {
        return Some("0".into());
    }
    Some(format!("{value:+.1} EV"))
}

fn millimeters(value: &Value) -> Option<String> {
    to_f64(value).map(|value| format!("{value:.0} mm"))
}

fn orientation(value: &Value) -> Option<String> {
    match to_f64(value)? as u32 {
        1 => Some("Normal".into()),
        2 => Some("Mirrored".into()),
        3 => Some("Rotated 180°".into()),
        4 => Some("Mirrored vertically".into()),
        5 => Some("Mirrored, rotated 90° CCW".into()),
        6 => Some("Rotated 90° CW".into()),
        7 => Some("Mirrored, rotated 90° CW".into()),
        8 => Some("Rotated 90° CCW".into()),
        _ => None,
    }
}

fn exposure_program(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        0 => "Manual".into(),
        1 => "Program AE".into(),
        2 => "Aperture-priority AE".into(),
        3 => "Shutter-priority AE".into(),
        4 => "Creative program".into(),
        5 => "Action program".into(),
        6 => "Portrait mode".into(),
        7 => "Landscape mode".into(),
        8 => "Bulb".into(),
        _ => return None,
    })
}

fn flash(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        0x0 => "No flash".into(),
        0x1 => "Fired".into(),
        0x5 => "Fired, return not detected".into(),
        0x7 => "Fired, return detected".into(),
        0x8 => "Did not fire".into(),
        0x9 => "Did not fire, return detected".into(),
        0x18 => "Did not fire, return not detected".into(),
        0x19 => "Did not fire".into(),
        0x14 => "Fired, return not detected (external?)".into(),
        _ => return None,
    })
}

fn metering_mode(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        0 => "Unknown".into(),
        1 => "Average".into(),
        2 => "Center-weighted average".into(),
        3 => "Spot".into(),
        4 => "Multi-spot".into(),
        5 => "Multi-segment".into(),
        6 => "Partial".into(),
        255 => "Other".into(),
        _ => return None,
    })
}

fn white_balance(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        0 => "Auto".into(),
        1 => "Manual".into(),
        _ => return None,
    })
}

fn sensing_method(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        1 => "Undefined".into(),
        2 => "One-chip color area".into(),
        3 => "Two-chip color area".into(),
        5 => "Three-chip color area".into(),
        6 => "Color sequential area".into(),
        7 => "Trilinear".into(),
        8 => "Color sequential linear".into(),
        _ => return None,
    })
}

fn scene_capture_type(value: &Value) -> Option<String> {
    Some(match to_f64(value)? as u32 {
        0 => "Standard".into(),
        1 => "Landscape".into(),
        2 => "Portrait".into(),
        3 => "Night scene".into(),
        _ => return None,
    })
}

/// GPS degrees/minutes/seconds rational triplet -> decimal degrees.
fn deg_min_sec(value: &Value) -> Option<f64> {
    let Value::Rational(items) = value else {
        return None;
    };
    if items.len() < 3 {
        return None;
    }
    let degrees = items[0].to_f64();
    let minutes = items[1].to_f64();
    let seconds = items[2].to_f64();
    Some(degrees + minutes / 60.0 + seconds / 3600.0)
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

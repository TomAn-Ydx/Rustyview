//! Folder scanning: the list of images shown in the sidebar.

use std::path::{Path, PathBuf};

use gpui::SharedString;

/// File extensions rustyview can open. Keep in sync with the `image` crate
/// features enabled in Cargo.toml.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "ico", "tga", "pnm", "pbm",
    "ppm", "pgm", "hdr", "qoi",
];

pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            IMAGE_EXTENSIONS
                .contains(&ext.to_ascii_lowercase().as_str())
        })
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
    pub fn scan(folder: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            folder.is_dir(),
            "{} is not a directory",
            folder.display()
        );

        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            if !is_image_path(&path) {
                continue;
            }
            let metadata = entry.metadata()?;
            entries.push(ImageEntry {
                file_name: SharedString::from(
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string(),
                ),
                file_size: metadata.len(),
                dimensions: image::image_dimensions(&path).ok(),
                path,
            });
        }

        entries.sort_by(|a, b| cmp_ignore_case(&a.file_name, &b.file_name));
        Ok(Self { folder, entries })
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.entries.iter().position(|entry| entry.path == path)
    }
}

/// Case-insensitive byte comparison, without per-comparison allocations.
fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
}

/// Human-facing format name for the info panel, e.g. "JPEG" for `.jpg`.
pub fn format_label(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" => "JPEG".to_string(),
        "" => "—".to_string(),
        other => other.to_uppercase(),
    }
}
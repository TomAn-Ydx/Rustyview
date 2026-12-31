//! Minimal FreeDesktop.org trash implementation.
//!
//! "Move to trash" relocates the file into `~/.local/share/Trash/files` and
//! writes a `.trashinfo` sidecar with the original path, so [`restore`] can
//! put it back (the Undo button in the toast).

use std::path::{Path, PathBuf};

/// Where the file ended up, enough to undo the move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashRecord {
    /// Original absolute path of the file.
    pub original: PathBuf,
    /// Path inside the trash directory.
    pub trashed: PathBuf,
    /// Path of the `.trashinfo` sidecar.
    pub info_file: PathBuf,
}

/// Trash directories for the current user, honoring `$RUSTYVIEW_TRASH_DIR`
/// (used by tests to avoid touching the real trash).
pub fn trash_dirs() -> (PathBuf, PathBuf) {
    if let Ok(dir) = std::env::var("RUSTYVIEW_TRASH_DIR") {
        return (
            PathBuf::from(&dir).join("files"),
            PathBuf::from(dir).join("info"),
        );
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    (
        home.join(".local/share/Trash/files"),
        home.join(".local/share/Trash/info"),
    )
}

/// Move `path` into the trash. Returns a record for [`restore`].
pub fn move_to_trash(path: &Path) -> anyhow::Result<TrashRecord> {
    let absolute = absolute_path(path)?;
    if !absolute.exists() {
        anyhow::bail!("{} does not exist", absolute.display());
    }
    let (files, info) = trash_dirs();
    std::fs::create_dir_all(&files)?;
    std::fs::create_dir_all(&info)?;

    let stem = absolute
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let trashed = unique_path(&files, &stem);
    let info_file = info.join(
        trashed
            .file_name()
            .map(|name| format!("{}.trashinfo", name.to_string_lossy()))
            .unwrap_or_else(|| "file.trashinfo".to_string()),
    );

    // Rename within a filesystem; fall back to copy+delete across devices.
    if std::fs::rename(&absolute, &trashed).is_err() {
        std::fs::copy(&absolute, &trashed)?;
        std::fs::remove_file(&absolute)?;
    }

    let info = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_decode_escape(&absolute.to_string_lossy()),
        deletion_date(),
    );
    std::fs::write(&info_file, info)?;

    Ok(TrashRecord {
        original: absolute,
        trashed,
        info_file,
    })
}

/// Put a trashed file back where it came from.
pub fn restore(record: &TrashRecord) -> anyhow::Result<()> {
    if let Some(parent) = record.original.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if record.trashed.exists() {
        std::fs::rename(&record.trashed, &record.original).or_else(|err| {
            std::fs::copy(&record.trashed, &record.original)?;
            std::fs::remove_file(&record.trashed).map_err(|_| err)
        })?;
    }
    std::fs::remove_file(&record.info_file).ok();
    Ok(())
}

/// First free name in `dir` based on `stem`, e.g. `photo.jpg`, `photo-1.jpg`.
fn unique_path(dir: &Path, stem: &str) -> PathBuf {
    let candidate = dir.join(stem);
    if !candidate.exists() {
        return candidate;
    }
    let (file_stem, extension) = match stem.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), Some(extension)),
        _ => (stem.to_string(), None),
    };
    for index in 1.. {
        let name = match &extension {
            Some(extension) => format!("{file_stem}-{index}.{extension}"),
            None => format!("{file_stem}-{index}"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("infinite loop in unique_path")
}

fn absolute_path(path: &Path) -> anyhow::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

/// FreeDesktop `.trashinfo` stores the path with ` ` escaped as `%20`.
fn percent_decode_escape(text: &str) -> String {
    text.replace(' ', "%20")
}

fn deletion_date() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

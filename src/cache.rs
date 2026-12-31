//! On-disk cache of decoded images.
//!
//! Decoding a photo is cheap, but decoding a camera RAW or a large AVIF is
//! not — and gpui's in-memory [`crate::decode::ImageAsset`] cache starts empty
//! on every launch, so reopening a folder re-decodes everything. This module
//! persists each decoded image to `$XDG_CACHE_HOME/rustyview/` (override with
//! `RUSTYVIEW_CACHE_DIR`) so a second visit loads the pixels straight off disk
//! instead of decoding again.
//!
//! The cache is keyed by the source file's identity — canonical path plus
//! modification time and length — so editing a file (which changes its mtime)
//! naturally misses and re-decodes. Entries are stored uncompressed (reading
//! raw RGBA beats re-decoding a slow format, and stays lossless), each cache
//! directory is capped at [`DEFAULT_MAX_CACHE_BYTES`] with oldest-first
//! eviction, and every failure degrades to a plain decode: the cache must
//! never break viewing.
//!
//! The `_in` variants take the cache directory explicitly; the plain functions
//! use [`cache_dir`]. Tests drive the `_in` variants with private directories
//! so they never touch the real cache.
//!
//! [`crate::decode::ImageAsset`]: decode

use std::collections::HashMap;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{Delay, Frame, RgbaImage};

/// Default total size a cache directory may grow to; past this the oldest
/// entries are deleted first. 1 GiB holds a good working set of full-resolution
/// decodes without eating the disk.
const DEFAULT_MAX_CACHE_BYTES: u64 = 1 << 30;

/// Live cap, a static so tests can lower it to exercise eviction.
static MAX_CACHE_BYTES: AtomicU64 = AtomicU64::new(DEFAULT_MAX_CACHE_BYTES);

/// Format marker + version at the head of every cache file. Bumping it
/// invalidates everything written by older builds.
const MAGIC: u32 = 0x52535631; // "RSV1"

/// Per-directory eviction bookkeeping. `bytes` tracks the directory's total so
/// the common path never rescans it; `initialized` marks that `bytes` has been
/// seeded from one scan this process. Held under [`STATE`] so concurrent
/// decodes (which store on background threads) cannot race the scan.
#[derive(Default)]
struct DirState {
    initialized: bool,
    bytes: u64,
}

static STATE: LazyLock<Mutex<HashMap<PathBuf, DirState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The cache directory. Under `cfg(test)` this is a private per-process temp
/// dir so the test suite never touches the real cache; the `_in` variants let
/// individual tests use their own.
fn cache_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        Some(std::env::temp_dir().join(format!("rustyview-test-cache-{}", std::process::id())))
    }
    #[cfg(not(test))]
    {
        if let Ok(dir) = std::env::var("RUSTYVIEW_CACHE_DIR") {
            if !dir.is_empty() {
                return Some(PathBuf::from(dir));
            }
        }
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))?;
        Some(base.join("rustyview"))
    }
}

/// Modification time as microseconds since the Unix epoch (0 when unknown).
fn mtime_micros(mtime: Option<SystemTime>) -> u64 {
    mtime
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Stable, collision-resistant-enough filename for a source file's identity.
/// SipHash with fixed keys (`DefaultHasher::new`) is deterministic across runs;
/// the key is re-checked on load, so even a 64-bit collision degrades to a miss
/// rather than serving the wrong image.
fn cache_path_in(dir: &Path, path: &Path, mtime: Option<SystemTime>, size: u64) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(canonical.to_string_lossy().as_bytes());
    hasher.write(&[0xFF]);
    hasher.write(&mtime_micros(mtime).to_le_bytes());
    hasher.write(&size.to_le_bytes());
    Some(dir.join(format!("{:016x}.img", hasher.finish())))
}

/// Fetch the decoded frames cached for `path`, if a valid entry exists.
/// Returns `None` on any miss, corruption or I/O error — callers just decode.
pub fn load(path: &Path, mtime: Option<SystemTime>, size: u64) -> Option<Vec<Frame>> {
    let dir = cache_dir()?;
    load_in(&dir, path, mtime, size)
}

/// [`load`] against an explicit cache directory.
pub fn load_in(
    dir: &Path,
    path: &Path,
    mtime: Option<SystemTime>,
    size: u64,
) -> Option<Vec<Frame>> {
    let file = cache_path_in(dir, path, mtime, size)?;
    let data = std::fs::read(&file).ok()?;
    deserialize(&data, path, mtime, size)
}

/// Persist `frames` for `path` in the default cache directory. Best-effort:
/// failures are ignored, the caller already holds the decoded frames.
pub fn store(path: &Path, mtime: Option<SystemTime>, size: u64, frames: &[Frame]) {
    let Some(dir) = cache_dir() else { return };
    store_in(&dir, path, mtime, size, frames);
}

/// [`store`] against an explicit cache directory.
pub fn store_in(dir: &Path, path: &Path, mtime: Option<SystemTime>, size: u64, frames: &[Frame]) {
    let Some(data) = serialize(frames, path, mtime, size) else {
        return;
    };
    let Some(file) = cache_path_in(dir, path, mtime, size) else {
        return;
    };
    // Write to a unique temporary name, then rename into place. Rename is
    // atomic, so a concurrent reader sees either the old entry or the new
    // one — never a half-written file (two threads storing the same key,
    // or a store racing a load, used to be able to interleave there).
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = file.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if std::fs::create_dir_all(dir).is_err() || std::fs::write(&tmp, &data).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if std::fs::rename(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    evict_if_needed(dir, data.len() as u64);
}

/// Delete every entry in the default cache directory.
pub fn clear() {
    if let Some(dir) = cache_dir() {
        clear_in(&dir);
    }
}

/// [`clear`] against an explicit cache directory.
pub fn clear_in(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    if let Ok(mut states) = STATE.lock() {
        states.remove(dir);
    }
}

/// Sum the sizes of all cache files in `dir` (ignoring subdirectories).
fn directory_bytes(dir: &Path) -> u64 {
    let Ok(listing) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in listing.flatten() {
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Seed this directory's byte counter on first use, add `added`, and delete
/// oldest entries while over the cap.
fn evict_if_needed(dir: &Path, added: u64) {
    let Ok(mut states) = STATE.lock() else {
        return;
    };
    let state = states.entry(dir.to_path_buf()).or_default();
    if !state.initialized {
        // First store to this directory this process: learn the real total so
        // a cache left over from an earlier session counts too.
        state.bytes = directory_bytes(dir);
        state.initialized = true;
    }
    state.bytes = state.bytes.saturating_add(added);
    let cap = MAX_CACHE_BYTES.load(Ordering::Relaxed);
    if state.bytes <= cap {
        return;
    }

    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    if let Ok(listing) = std::fs::read_dir(dir) {
        for entry in listing.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() {
                entries.push((
                    entry.path(),
                    meta.len(),
                    meta.modified().unwrap_or(UNIX_EPOCH),
                ));
            }
        }
    }
    entries.sort_by_key(|(_, _, modified)| *modified);
    let mut total = state.bytes;
    for (path, len, _) in entries {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    state.bytes = total;
}

// --- (de)serialization -------------------------------------------------------
//
// Layout (little-endian): magic, then the key (canonical path, mtime micros,
// size) re-checked on load, then a frame count, then per frame: width, height,
// delay numerator/denominator (ms), left, top and the raw RGBA bytes.

fn serialize(
    frames: &[Frame],
    path: &Path,
    mtime: Option<SystemTime>,
    size: u64,
) -> Option<Vec<u8>> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path_bytes = canonical.to_string_lossy();
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(path_bytes.as_bytes());
    out.extend_from_slice(&mtime_micros(mtime).to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    for frame in frames {
        let buffer = frame.buffer();
        let (width, height) = buffer.dimensions();
        let (numer, denom) = frame.delay().numer_denom_ms();
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&numer.to_le_bytes());
        out.extend_from_slice(&denom.to_le_bytes());
        out.extend_from_slice(&frame.left().to_le_bytes());
        out.extend_from_slice(&frame.top().to_le_bytes());
        out.extend_from_slice(buffer.as_raw());
    }
    Some(out)
}

fn deserialize(
    data: &[u8],
    path: &Path,
    mtime: Option<SystemTime>,
    size: u64,
) -> Option<Vec<Frame>> {
    let mut at = 0usize;
    // Little-endian integer readers that bounds-check and advance `at`.
    macro_rules! read {
        ($ty:ty) => {{
            const N: usize = std::mem::size_of::<$ty>();
            if at + N > data.len() {
                return None;
            }
            let mut buf = [0u8; N];
            buf.copy_from_slice(&data[at..at + N]);
            at += N;
            <$ty>::from_le_bytes(buf)
        }};
    }

    if read!(u32) != MAGIC {
        return None;
    }
    let path_len = read!(u32) as usize;
    if at + path_len > data.len() {
        return None;
    }
    let stored_path = std::str::from_utf8(&data[at..at + path_len]).ok()?;
    at += path_len;
    let stored_mtime = read!(u64);
    let stored_size = read!(u64);

    // Re-check the key: a hash collision (or a hand-edited file) must miss
    // rather than hand back another image's pixels.
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stored_path != canonical.to_string_lossy().as_ref()
        || stored_mtime != mtime_micros(mtime)
        || stored_size != size
    {
        return None;
    }

    let frame_count = read!(u32);
    let mut frames = Vec::new();
    for _ in 0..frame_count {
        let width = read!(u32);
        let height = read!(u32);
        let numer = read!(u32);
        let denom = read!(u32);
        let left = read!(u32);
        let top = read!(u32);
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if at + byte_len > data.len() {
            return None;
        }
        let mut rgba = vec![0u8; byte_len];
        rgba.copy_from_slice(&data[at..at + byte_len]);
        at += byte_len;
        let buffer = RgbaImage::from_raw(width, height, rgba)?;
        let delay = Delay::from_numer_denom_ms(numer, if denom == 0 { 1 } else { denom });
        frames.push(Frame::from_parts(buffer, left, top, delay));
    }
    Some(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// A private cache directory for one test, removed on the way out.
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustyview-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_image() -> RgbaImage {
        let mut image = RgbaImage::new(3, 2);
        image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        image.put_pixel(2, 0, Rgba([0, 255, 0, 255]));
        image.put_pixel(1, 1, Rgba([0, 0, 255, 255]));
        image
    }

    /// Identity (path, mtime, size) of a file that exists.
    fn identity(path: &Path) -> (Option<SystemTime>, u64) {
        let meta = std::fs::metadata(path).unwrap();
        (meta.modified().ok(), meta.len())
    }

    /// A written entry round-trips: same dimensions, pixels and frame metadata.
    #[test]
    fn store_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"identity only, not a real png").unwrap();
        let (mtime, size) = identity(&source);

        let frames = vec![Frame::from_parts(
            test_image(),
            1,
            2,
            Delay::from_numer_denom_ms(120, 1),
        )];
        store_in(&dir, &source, mtime, size, &frames);

        let loaded = load_in(&dir, &source, mtime, size).expect("entry should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].buffer(), &test_image());
        assert_eq!(loaded[0].left(), 1);
        assert_eq!(loaded[0].top(), 2);
        assert_eq!(loaded[0].delay().numer_denom_ms(), (120, 1));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A miss (nothing stored) yields `None`, never an error.
    #[test]
    fn load_missing_is_none() {
        let dir = temp_dir("missing");
        let source = dir.join("absent.png");
        std::fs::write(&source, b"x").unwrap();
        let (mtime, size) = identity(&source);
        assert!(load_in(&dir, &source, mtime, size).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A changed file identity (here a different length) misses the old entry:
    /// the edited file's identity was never stored, so the viewer re-decodes.
    /// The stale entry stays keyed by the old identity until eviction removes
    /// it — harmless, and standard for content-keyed caches.
    #[test]
    fn changed_identity_misses() {
        let dir = temp_dir("identity");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"v1").unwrap();
        let (mtime, size) = identity(&source);
        store_in(&dir, &source, mtime, size, &[Frame::new(test_image())]);
        assert!(load_in(&dir, &source, mtime, size).is_some());

        std::fs::write(&source, b"v2-longer").unwrap();
        let (new_mtime, new_size) = identity(&source);
        // The edited file's identity was never stored: a miss.
        assert!(load_in(&dir, &source, new_mtime, new_size).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Corrupted bytes (bad magic / truncation) are rejected, not panicked on.
    #[test]
    fn corrupt_entry_is_rejected() {
        let dir = temp_dir("corrupt");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"x").unwrap();
        let (mtime, size) = identity(&source);
        store_in(&dir, &source, mtime, size, &[Frame::new(test_image())]);
        let file = cache_path_in(&dir, &source, mtime, size).unwrap();

        // Flip the magic.
        let mut data = std::fs::read(&file).unwrap();
        data[0] ^= 0xFF;
        std::fs::write(&file, &data).unwrap();
        assert!(load_in(&dir, &source, mtime, size).is_none());

        // Truncate a fresh entry mid-payload.
        store_in(&dir, &source, mtime, size, &[Frame::new(test_image())]);
        let data = std::fs::read(&file).unwrap();
        std::fs::write(&file, &data[..data.len() / 2]).unwrap();
        assert!(load_in(&dir, &source, mtime, size).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `clear_in` empties the directory and forgets its bookkeeping.
    #[test]
    fn clear_empties_cache() {
        let dir = temp_dir("clear");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"x").unwrap();
        let (mtime, size) = identity(&source);
        store_in(&dir, &source, mtime, size, &[Frame::new(test_image())]);
        assert!(load_in(&dir, &source, mtime, size).is_some());

        clear_in(&dir);
        assert!(load_in(&dir, &source, mtime, size).is_none());
        assert_eq!(directory_bytes(&dir), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Storing past the cap evicts oldest entries so the directory stays bounded.
    #[test]
    fn evicts_oldest_when_over_cap() {
        let dir = temp_dir("evict");
        let original = MAX_CACHE_BYTES.swap(20_000, Ordering::Relaxed);

        // Each entry is a 50x50 RGBA frame (~10 KB) plus a small header.
        let image = RgbaImage::from_pixel(50, 50, Rgba([10, 20, 30, 255]));
        for i in 0..8 {
            let source = dir.join(format!("img{i}.png"));
            std::fs::write(&source, b"x").unwrap();
            let (mtime, size) = identity(&source);
            store_in(&dir, &source, mtime, size, &[Frame::new(image.clone())]);
            // Give the filesystem distinct mtimes so eviction order is stable.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let total = directory_bytes(&dir);
        assert!(
            total <= 20_000 + 10_500,
            "cache should stay near the 20 KB cap, got {total} bytes"
        );

        MAX_CACHE_BYTES.store(original, Ordering::Relaxed);
        std::fs::remove_dir_all(&dir).ok();
    }
}

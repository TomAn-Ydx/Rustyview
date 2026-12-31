//! "Open With": the desktop applications associated with an image's MIME type.
//!
//! Follows the freedesktop.org Desktop Entry and MIME Applications
//! Associations specs, plus the shared icon-theme directory layout, in pure
//! Rust: `.desktop` files are read from the XDG application directories,
//! associations come from each entry's `MimeType=` key and the
//! `mimeapps.list` overrides, and icons are resolved through the XDG icon
//! theme folders. No desktop-environment helper is involved.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;

/// MIME type of a supported image file, from its extension alone.
pub fn mime_type_for(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "apng" => "image/apng",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/vnd.microsoft.icon",
        "svg" => "image/svg+xml",
        "tga" => "image/x-tga",
        "pnm" => "image/x-portable-anymap",
        "pbm" => "image/x-portable-bitmap",
        "pgm" => "image/x-portable-graymap",
        "ppm" => "image/x-portable-pixmap",
        "hdr" => "image/vnd.radiance",
        "qoi" => "image/qoi",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "psd" => "image/vnd.adobe.photoshop",
        "dds" => "image/vnd.ms-dds",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "jp2" | "j2c" | "jpf" | "jpc" => "image/jp2",
        "j2k" | "jph" => "image/j2k",
        "exr" => "image/x-exr",
        "cr2" => "image/x-canon-cr2",
        "cr3" => "image/x-canon-cr3",
        "crw" => "image/x-canon-crw",
        "nef" => "image/x-nikon-nef",
        "nrw" => "image/x-nikon-nrw",
        "arw" => "image/x-sony-arw",
        "srw" => "image/x-samsung-srw",
        "iiq" => "image/x-phaseone-iiq",
        "raf" => "image/x-fuji-raf",
        "rw2" => "image/x-panasonic-rw2",
        "orf" => "image/x-olympus-orf",
        "pef" => "image/x-pentax-pef",
        "dng" => "image/x-adobe-dng",
        "mef" => "image/x-mamiya-mef",
        "mos" => "image/x-leaf-mos",
        "mrw" => "image/x-minolta-mrw",
        "x3f" => "image/x-sigma-x3f",
        "erf" => "image/x-epson-erf",
        "kdc" => "image/x-kodak-kdc",
        "dcr" => "image/x-kodak-dcr",
        _ => return None,
    })
}

/// The XDG base directories relevant to application discovery.
#[derive(Clone, Debug)]
pub struct XdgDirs {
    pub home: PathBuf,
    pub data_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    pub config_home: PathBuf,
    pub config_dirs: Vec<PathBuf>,
    /// `XDG_CURRENT_DESKTOP`, split on ':' (e.g. `["KDE"]`).
    pub current_desktop: Vec<String>,
}

impl XdgDirs {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let non_empty = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let split = |value: &std::ffi::OsStr| -> Vec<PathBuf> {
            std::env::split_paths(value)
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        };
        let data_home = non_empty("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let data_dirs = non_empty("XDG_DATA_DIRS")
            .map(|v| split(&v))
            .unwrap_or_else(|| {
                vec![
                    PathBuf::from("/usr/local/share"),
                    PathBuf::from("/usr/share"),
                ]
            });
        let config_home = non_empty("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let config_dirs = non_empty("XDG_CONFIG_DIRS")
            .map(|v| split(&v))
            .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")]);
        let current_desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        Self {
            home,
            data_home,
            data_dirs,
            config_home,
            config_dirs,
            current_desktop,
        }
    }
}

/// An application that can open a file of a given MIME type.
#[derive(Clone, Debug, PartialEq)]
pub struct AppEntry {
    /// Desktop file ID, e.g. `org.kde.gwenview.desktop`.
    pub id: String,
    /// The `.desktop` file this entry was read from.
    pub desktop_file: PathBuf,
    /// Human-readable (localized, when available) application name.
    pub name: String,
    /// The raw `Exec=` line, expanded at launch time.
    pub exec: String,
    /// The raw `Icon=` value.
    pub icon: Option<String>,
    /// Path to the resolved icon file, if the theme lookup found one.
    pub icon_file: Option<PathBuf>,
    /// `Terminal=true`: the app has to be launched inside a terminal.
    pub terminal: bool,
}

/// Applications associated with the MIME type of `path`, best first.
/// Empty when the extension has no known MIME type.
pub fn apps_for_path(path: &Path) -> Vec<AppEntry> {
    let Some(mime) = mime_type_for(path) else {
        return Vec::new();
    };
    apps_for_mime(mime, &XdgDirs::from_env())
}

/// Applications associated with `mime`, in menu order: the default handler
/// first, then the user's `Added Associations` order, then every remaining
/// entry whose desktop file declares the type, sorted by name.
pub fn apps_for_mime(mime: &str, dirs: &XdgDirs) -> Vec<AppEntry> {
    let candidates = scan_applications(dirs);
    let index: HashMap<&str, usize> = candidates
        .iter()
        .enumerate()
        .map(|(i, candidate)| (candidate.entry.id.as_str(), i))
        .collect();

    let lists = association_lists(mime, dirs);
    let removed: HashSet<&str> = lists.removed.iter().map(String::as_str).collect();
    let mut ordered: Vec<usize> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();

    let mut push = |i: usize| {
        if seen.insert(i) {
            ordered.push(i);
        }
    };

    // 1. The default handler (first one that resolves and is not removed).
    for id in &lists.defaults {
        if removed.contains(id.as_str()) {
            continue;
        }
        if let Some(&i) = index.get(id.as_str()) {
            push(i);
            break;
        }
    }
    // 2. User-added associations, in their configured order.
    for id in &lists.added {
        if removed.contains(id.as_str()) {
            continue;
        }
        if let Some(&i) = index.get(id.as_str()) {
            push(i);
        }
    }
    // 3. Everything that declares the type in its desktop file.
    let mut rest: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.declares(mime))
        .map(|(i, _)| i)
        .filter(|&i| !removed.contains(candidates[i].entry.id.as_str()))
        .collect();
    rest.sort_by(|&a, &b| {
        let a = &candidates[a].entry;
        let b = &candidates[b].entry;
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    for i in rest {
        push(i);
    }

    let resolver = IconResolver::new(dirs);
    ordered
        .into_iter()
        .map(|i| {
            let mut entry = candidates[i].entry.clone();
            entry.icon_file = entry
                .icon
                .as_deref()
                .and_then(|icon| resolver.resolve(icon));
            entry
        })
        .collect()
}

// --- desktop entries --------------------------------------------------------

/// A displayable application plus the MIME types its desktop file declares.
struct Candidate {
    entry: AppEntry,
    mime_types: Vec<String>,
}

impl Candidate {
    fn declares(&self, mime: &str) -> bool {
        self.mime_types.iter().any(|declared| declared == mime)
    }
}

/// Every displayable application found in the XDG application directories.
/// Earlier directories shadow later ones with the same desktop file ID.
fn scan_applications(dirs: &XdgDirs) -> Vec<Candidate> {
    let locales = locale_candidates();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for applications in applications_dirs(dirs) {
        let mut files = Vec::new();
        collect_desktop_files(&applications, &applications, 0, &mut files);
        for (id, path) in files {
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let fields = parse_desktop(&text);
            if !displayable(&fields, &dirs.current_desktop) {
                continue;
            }
            let entry = AppEntry {
                id,
                desktop_file: path,
                name: localized_name(&fields.names, &locales),
                exec: fields.exec.unwrap_or_default(),
                icon: fields.icon.filter(|icon| !icon.is_empty()),
                icon_file: None,
                terminal: fields.terminal,
            };
            if is_self(&entry) {
                continue;
            }
            out.push(Candidate {
                entry,
                mime_types: fields.mime_types,
            });
        }
    }
    out
}

fn applications_dirs(dirs: &XdgDirs) -> Vec<PathBuf> {
    let mut out = vec![dirs.data_home.join("applications")];
    out.extend(dirs.data_dirs.iter().map(|d| d.join("applications")));
    out
}

/// Recursively list `*.desktop` files under `dir` as (desktop file ID, path),
/// where the ID is the path relative to the applications directory with '/'
/// replaced by '-' (per the Desktop Entry spec).
fn collect_desktop_files(dir: &Path, base: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_files(&path, base, depth + 1, out);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            let relative = path.strip_prefix(base).unwrap_or(&path);
            let id = relative.to_string_lossy().replace('/', "-");
            out.push((id, path));
        }
    }
}

/// The fields of a `.desktop` file's `[Desktop Entry]` group that matter for
/// opening files with it.
#[derive(Default, Debug)]
struct DesktopFields {
    /// `Name` is under `""`; `Name[locale]` entries are keyed by their locale.
    names: HashMap<String, String>,
    exec: Option<String>,
    icon: Option<String>,
    terminal: bool,
    no_display: bool,
    hidden: bool,
    only_show_in: Vec<String>,
    not_show_in: Vec<String>,
    try_exec: Option<String>,
    mime_types: Vec<String>,
    entry_type: Option<String>,
}

fn parse_desktop(text: &str) -> DesktopFields {
    let mut fields = DesktopFields::default();
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = &trimmed[1..trimmed.len() - 1] == "Desktop Entry";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        let (base, locale) = match key.find('[') {
            Some(at) if key.ends_with(']') => (&key[..at], Some(&key[at + 1..key.len() - 1])),
            _ => (key, None),
        };
        match (base, locale) {
            ("Name", None) => {
                fields.names.insert(String::new(), unescape(value));
            }
            ("Name", Some(locale)) => {
                fields.names.insert(locale.to_string(), unescape(value));
            }
            ("Exec", None) => fields.exec = Some(value.to_string()),
            ("Icon", None) => fields.icon = Some(unescape(value)),
            ("Terminal", None) => fields.terminal = value.eq_ignore_ascii_case("true"),
            ("NoDisplay", None) => fields.no_display = value.eq_ignore_ascii_case("true"),
            ("Hidden", None) => fields.hidden = value.eq_ignore_ascii_case("true"),
            ("TryExec", None) => fields.try_exec = Some(unescape(value)),
            ("Type", None) => fields.entry_type = Some(value.to_string()),
            ("MimeType", None) => fields.mime_types = split_list(value),
            ("OnlyShowIn", None) => fields.only_show_in = split_list(value),
            ("NotShowIn", None) => fields.not_show_in = split_list(value),
            _ => {}
        }
    }
    fields
}

/// Semicolon-separated list values, without the empty trailing item.
fn split_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Undo the string escapes the Desktop Entry spec defines (`\s`, `\n`, `\t`,
/// `\r`, `\\`). Unknown escapes lose the backslash.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Glibc-style locale names to try for `Name[xx]` keys, most specific first:
/// e.g. `de_DE.UTF-8` -> `["de_DE", "de"]`.
fn locale_candidates() -> Vec<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(value) = std::env::var(var) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let without_modifier = value.split('@').next().unwrap_or_default();
        let without_encoding = without_modifier.split('.').next().unwrap_or_default();
        let (language, country) = match without_encoding.split_once('_') {
            Some((language, country)) => (language, Some(country)),
            None => (without_encoding, None),
        };
        if language.is_empty() || language == "C" || language == "POSIX" {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        if let Some(country) = country {
            candidates.push(format!("{language}_{country}"));
        }
        candidates.push(language.to_string());
        return candidates;
    }
    Vec::new()
}

fn localized_name(names: &HashMap<String, String>, locales: &[String]) -> String {
    for locale in locales {
        if let Some(name) = names.get(locale) {
            return name.clone();
        }
    }
    names.get("").cloned().unwrap_or_default()
}

/// Whether a desktop entry should show up as an option: an application (not
/// a link), not hidden, installed (`TryExec`), allowed on this desktop, with
/// an `Exec` line that can accept a file argument.
fn displayable(fields: &DesktopFields, current_desktop: &[String]) -> bool {
    if fields.no_display || fields.hidden {
        return false;
    }
    if fields
        .entry_type
        .as_deref()
        .is_some_and(|entry_type| entry_type != "Application")
    {
        return false;
    }
    if fields.names.get("").is_none_or(|name| name.is_empty()) {
        return false;
    }
    let Some(exec) = fields
        .exec
        .as_deref()
        .filter(|exec| !exec.trim().is_empty())
    else {
        return false;
    };
    if !has_file_field_code(exec) {
        return false;
    }
    if let Some(try_exec) = &fields.try_exec {
        if !try_exec.is_empty() && !is_executable_in_path(try_exec) {
            return false;
        }
    }
    let is_desktop = |name: &str| {
        current_desktop
            .iter()
            .any(|desktop| desktop.eq_ignore_ascii_case(name))
    };
    if !fields.only_show_in.is_empty() && !fields.only_show_in.iter().any(|n| is_desktop(n)) {
        return false;
    }
    if fields.not_show_in.iter().any(|n| is_desktop(n)) {
        return false;
    }
    true
}

/// True when the `Exec=` line passes the file to the program (`%f`, `%F`,
/// `%u` or `%U`); entries without one cannot open a given file.
fn has_file_field_code(exec: &str) -> bool {
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if let Some('f' | 'F' | 'u' | 'U') = chars.next() {
                return true;
            }
        }
    }
    false
}

/// The viewer itself is never offered as an "open with" target.
fn is_self(entry: &AppEntry) -> bool {
    if entry.id == "rustyview.desktop" {
        return true;
    }
    let Some(program) = split_exec(&entry.exec).into_iter().next() else {
        return false;
    };
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    let current = std::fs::canonicalize(&current).unwrap_or(current);
    match resolve_program(&program) {
        Some(path) => path == current,
        None => Path::new(&program) == current,
    }
}

fn resolve_program(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return std::fs::canonicalize(program).ok();
    }
    find_in_path(program)
}

fn is_executable_in_path(name: &str) -> bool {
    if name.contains('/') {
        return is_executable(Path::new(name));
    }
    find_in_path(name).is_some()
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// --- mimeapps.list overrides ------------------------------------------------

#[derive(Default, Debug)]
struct AssociationLists {
    defaults: Vec<String>,
    added: Vec<String>,
    removed: Vec<String>,
}

/// `mimeapps.list` files in the order the spec says to consult them.
fn mimeapps_files(dirs: &XdgDirs) -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = vec![dirs.config_home.clone()];
    bases.extend(dirs.config_dirs.iter().cloned());
    bases.push(dirs.data_home.join("applications"));
    bases.extend(dirs.data_dirs.iter().map(|d| d.join("applications")));

    let mut files = Vec::new();
    for base in bases {
        for desktop in &dirs.current_desktop {
            files.push(base.join(format!("{}-mimeapps.list", desktop.to_ascii_lowercase())));
        }
        files.push(base.join("mimeapps.list"));
    }
    files
}

fn association_lists(mime: &str, dirs: &XdgDirs) -> AssociationLists {
    let mut lists = AssociationLists::default();
    for file in mimeapps_files(dirs) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mut section = "";
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = match &line[1..line.len() - 1] {
                    "Default Applications" => "defaults",
                    "Added Associations" => "added",
                    "Removed Associations" => "removed",
                    _ => "",
                };
                continue;
            }
            if section.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() != mime {
                continue;
            }
            let ids = split_list(value);
            match section {
                "defaults" => lists.defaults.extend(ids),
                "added" => lists.added.extend(ids),
                "removed" => lists.removed.extend(ids),
                _ => {}
            }
        }
    }
    lists
}

// --- icon theme lookup ------------------------------------------------------

struct IconResolver {
    /// Icon theme roots, highest priority first.
    bases: Vec<PathBuf>,
    /// Theme names, highest priority first.
    themes: Vec<String>,
    /// Legacy loose icon directories (e.g. `/usr/share/pixmaps`).
    pixmaps: Vec<PathBuf>,
}

impl IconResolver {
    fn new(dirs: &XdgDirs) -> Self {
        let mut bases: Vec<PathBuf> = vec![dirs.data_home.join("icons")];
        bases.extend(dirs.data_dirs.iter().map(|d| d.join("icons")));
        bases.push(dirs.home.join(".icons"));
        bases.retain(|base| base.is_dir());

        let mut pixmaps: Vec<PathBuf> = vec![dirs.data_home.join("pixmaps")];
        pixmaps.extend(dirs.data_dirs.iter().map(|d| d.join("pixmaps")));

        Self {
            themes: theme_order(dirs, &bases),
            bases,
            pixmaps,
        }
    }

    fn resolve(&self, icon: &str) -> Option<PathBuf> {
        if icon.is_empty() {
            return None;
        }
        let path = Path::new(icon);
        if path.is_absolute() {
            return path.is_file().then(|| path.to_path_buf());
        }
        // Theme icon names normally have no extension, but some entries
        // include `.png` / `.svg`.
        let (name, explicit_ext) = match icon.rsplit_once('.') {
            Some((stem, ext))
                if ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("svg") =>
            {
                (stem, Some(ext.to_ascii_lowercase()))
            }
            _ => (icon, None),
        };
        for theme in &self.themes {
            for base in &self.bases {
                let theme_dir = base.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                if let Some(found) = best_icon_in_theme(&theme_dir, name, explicit_ext.as_deref()) {
                    return Some(found);
                }
            }
        }
        for dir in &self.pixmaps {
            if let Some(found) = loose_icon(dir, name, explicit_ext.as_deref()) {
                return Some(found);
            }
        }
        None
    }
}

/// Find the icon file for an `Icon=` value: an absolute path is used as is,
/// a bare name is looked up in the XDG icon themes (and finally in the
/// legacy pixmap directories).
pub fn find_icon(icon: &str, dirs: &XdgDirs) -> Option<PathBuf> {
    IconResolver::new(dirs).resolve(icon)
}

/// Theme lookup order: the desktop's configured theme(s), then the KDE
/// defaults and hicolor, then every theme installed in any icon base.
fn theme_order(dirs: &XdgDirs, bases: &[PathBuf]) -> Vec<String> {
    let mut themes: Vec<String> = Vec::new();
    let mut push = |name: String| {
        if !name.is_empty() && !themes.contains(&name) {
            themes.push(name);
        }
    };
    // KDE: `[Icons] Theme=` in kdeglobals.
    let mut kdeglobals: Vec<PathBuf> = vec![dirs.config_home.join("kdeglobals")];
    kdeglobals.extend(dirs.config_dirs.iter().map(|d| d.join("kdeglobals")));
    for file in kdeglobals {
        if let Some(theme) = ini_value(&file, "Icons", "Theme") {
            push(theme);
        }
    }
    // GTK: `gtk-icon-theme-name=` in its settings files.
    let mut gtk_settings = Vec::new();
    for config in std::iter::once(&dirs.config_home).chain(dirs.config_dirs.iter()) {
        gtk_settings.push(config.join("gtk-3.0/settings.ini"));
        gtk_settings.push(config.join("gtk-4.0/settings.ini"));
    }
    for file in gtk_settings {
        if let Some(theme) = ini_value(&file, "Settings", "gtk-icon-theme-name") {
            push(theme);
        }
    }
    for theme in ["breeze", "breeze-dark", "hicolor"] {
        push(theme.to_string());
    }
    let mut installed: Vec<String> = Vec::new();
    for base in bases {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    installed.push(name.to_string());
                }
            }
        }
    }
    installed.sort();
    for name in installed {
        push(name);
    }
    themes
}

/// Minimal `key=value` reader for an INI-style file section.
fn ini_value(path: &Path, section: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_section = &line[1..line.len() - 1] == section;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == key {
                let value = v.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// Best icon candidate inside one theme directory, across the two layouts
/// themes use: `<theme>/apps/<size>/<name>.<ext>` (Breeze) and
/// `<theme>/<size>x<size>/apps/<name>.<ext>` (hicolor).
fn best_icon_in_theme(theme_dir: &Path, name: &str, explicit_ext: Option<&str>) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    let mut consider = |path: PathBuf, size_label: &str, is_svg: bool| {
        if !path.is_file() {
            return;
        }
        if let Some(ext) = explicit_ext {
            let matches = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if !matches {
                return;
            }
        }
        let rank = size_rank(size_label, is_svg);
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, path));
        }
    };

    let extensions = ["png", "svg"];
    // Layout 1: <theme>/apps/[<size>/]<name>.<ext>
    let apps = theme_dir.join("apps");
    for ext in extensions {
        consider(apps.join(format!("{name}.{ext}")), "", ext == "svg");
    }
    if let Ok(entries) = std::fs::read_dir(&apps) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let size_label = entry.file_name().to_string_lossy().to_string();
            for ext in extensions {
                consider(
                    entry.path().join(format!("{name}.{ext}")),
                    &size_label,
                    ext == "svg",
                );
            }
        }
    }
    // Layout 2: <theme>/<size>x<size>/apps/<name>.<ext>
    if let Ok(entries) = std::fs::read_dir(theme_dir) {
        for entry in entries.flatten() {
            let subdir = entry.path();
            if !subdir.is_dir() {
                continue;
            }
            let apps = subdir.join("apps");
            if !apps.is_dir() {
                continue;
            }
            let size_label = entry.file_name().to_string_lossy().to_string();
            for ext in extensions {
                consider(
                    apps.join(format!("{name}.{ext}")),
                    &size_label,
                    ext == "svg",
                );
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Rank icon candidates for a menu that shows them at ~20–40 px: scalable
/// (or a size near 48–64) beats exact tiny/large bitmaps, symbolic icons
/// come last.
fn size_rank(size_label: &str, is_svg: bool) -> u64 {
    let lower = size_label.to_ascii_lowercase();
    if lower.starts_with("symbolic") {
        return 10_000 + u64::from(!is_svg);
    }
    if lower.starts_with("scalable") {
        return 1;
    }
    let digits: String = lower.chars().take_while(|c| c.is_ascii_digit()).collect();
    let size: i64 = digits.parse().unwrap_or(0);
    let distance = if size == 0 { 100 } else { (size - 64).abs() };
    // Prefer the size closest to 64 px; a PNG wins a tie with an SVG.
    distance as u64 * 4 + u64::from(is_svg)
}

/// Loose icons lying directly in a pixmap directory (`<name>.png`,
/// `<name>.svg`). XPM is not decodable by the viewer and is skipped.
fn loose_icon(dir: &Path, name: &str, explicit_ext: Option<&str>) -> Option<PathBuf> {
    for ext in ["png", "svg"] {
        if let Some(explicit) = explicit_ext {
            if explicit != ext {
                continue;
            }
        }
        let path = dir.join(format!("{name}.{ext}"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

// --- launching --------------------------------------------------------------

/// Start `entry` with `file`, detached from the viewer.
pub fn launch(entry: &AppEntry, file: &Path) -> anyhow::Result<()> {
    let argv = expand_exec(&entry.exec, entry, file);
    let Some((program, args)) = argv.split_first() else {
        anyhow::bail!("the desktop entry has an empty Exec line");
    };
    let mut command = if entry.terminal {
        terminal_command(program, args)?
    } else {
        let mut command = std::process::Command::new(program);
        command.args(args);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group: the app outlives the viewer and is not hit by
        // signals sent to the viewer's group.
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    // Reap the child so a long-lived app does not leave a zombie behind.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Wrap the program in a terminal emulator (`Terminal=true` entries).
fn terminal_command(program: &str, args: &[String]) -> anyhow::Result<std::process::Command> {
    if let Some(terminal) = std::env::var_os("TERMINAL").filter(|t| !t.is_empty()) {
        let mut command = std::process::Command::new(terminal);
        command.arg("-e").arg(program).args(args);
        return Ok(command);
    }
    const TERMINALS: [(&str, &[&str]); 7] = [
        ("xterm", &["-e"]),
        ("konsole", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("xfce4-terminal", &["-x"]),
        ("alacritty", &["-e"]),
        ("kitty", &[]),
        ("foot", &[]),
    ];
    for (terminal, prefix) in TERMINALS {
        if !is_executable_in_path(terminal) {
            continue;
        }
        let mut command = std::process::Command::new(terminal);
        command.args(prefix).arg(program).args(args);
        return Ok(command);
    }
    anyhow::bail!("Terminal=true but no terminal emulator was found")
}

/// Split an `Exec=` value into arguments the way the Desktop Entry spec
/// describes: whitespace separates arguments, double quotes group text and
/// honour `\"`, `` \` ``, `\$` and `\\`, and single quotes group literally
/// (not in the spec, but common in the wild).
fn split_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '"' => {
                in_token = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&next @ ('"' | '`' | '$' | '\\')) => {
                                current.push(next);
                                chars.next();
                            }
                            _ => current.push('\\'),
                        },
                        other => current.push(other),
                    }
                }
            }
            '\'' => {
                in_token = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '\\' => {
                in_token = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            other => {
                in_token = true;
                current.push(other);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

/// Expand the `Exec=` line's field codes for opening `file`: `%f`/`%u`/`%F`/
/// `%U` become the path, `%i` adds `--icon <Icon>`, `%c` the app name, `%k`
/// the desktop file path, `%%` a literal percent; deprecated codes are
/// dropped.
fn expand_exec(exec: &str, entry: &AppEntry, file: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for token in split_exec(exec) {
        if token == "%i" {
            if let Some(icon) = &entry.icon {
                out.push("--icon".to_string());
                out.push(icon.clone());
            }
            continue;
        }
        let mut arg = String::new();
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                arg.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => arg.push('%'),
                Some('f' | 'F' | 'u' | 'U') => arg.push_str(&file.to_string_lossy()),
                Some('c') => arg.push_str(&entry.name),
                Some('k') => arg.push_str(&entry.desktop_file.to_string_lossy()),
                // %i only expands as a whole token; the rest are deprecated
                // (%d %D %n %N %v %m) or unknown and disappear.
                Some(_) | None => {}
            }
        }
        if !arg.is_empty() {
            out.push(arg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rustyview-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn empty_dirs(root: &Path) -> XdgDirs {
        XdgDirs {
            home: root.join("home"),
            data_home: root.join("data"),
            data_dirs: vec![root.join("usr")],
            config_home: root.join("config"),
            config_dirs: vec![root.join("etc")],
            current_desktop: Vec::new(),
        }
    }

    fn write_desktop(dir: &Path, id: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(id), body).unwrap();
    }

    #[test]
    fn mime_types_cover_image_and_raw_extensions() {
        assert_eq!(mime_type_for(Path::new("photo.JPG")), Some("image/jpeg"));
        assert_eq!(mime_type_for(Path::new("icon.svg")), Some("image/svg+xml"));
        assert_eq!(
            mime_type_for(Path::new("a.pbm")),
            Some("image/x-portable-bitmap")
        );
        assert_eq!(mime_type_for(Path::new("a.cr2")), Some("image/x-canon-cr2"));
        assert_eq!(mime_type_for(Path::new("a.arw")), Some("image/x-sony-arw"));
        assert_eq!(mime_type_for(Path::new("a.txt")), None);
        assert_eq!(mime_type_for(Path::new("noext")), None);
    }

    #[test]
    fn exec_expansion_handles_quotes_and_field_codes() {
        let entry = AppEntry {
            id: "app.desktop".into(),
            desktop_file: PathBuf::from("/usr/share/applications/app.desktop"),
            name: "My App".into(),
            exec: String::new(),
            icon: Some("my-app".into()),
            icon_file: None,
            terminal: false,
        };
        let file = Path::new("/tmp/photo 1.jpg");

        let argv = expand_exec(r#"my-app --open %f --title "%c" %i %%"#, &entry, file);
        assert_eq!(
            argv,
            vec![
                "my-app",
                "--open",
                "/tmp/photo 1.jpg",
                "--title",
                "My App",
                "--icon",
                "my-app",
                "%"
            ]
        );

        // Quoted executable path with a space; %F and %U still resolve.
        let argv = expand_exec(r#""/opt/my app/bin" --all %F %d %U"#, &entry, file);
        assert_eq!(
            argv,
            vec![
                "/opt/my app/bin",
                "--all",
                "/tmp/photo 1.jpg",
                "/tmp/photo 1.jpg"
            ]
        );

        // %k expands to the desktop file; no file code means no path appended.
        let argv = expand_exec("my-app %k", &entry, file);
        assert_eq!(argv, vec!["my-app", "/usr/share/applications/app.desktop"]);
        assert_eq!(expand_exec("my-app", &entry, file), vec!["my-app"]);
    }

    #[test]
    fn only_entries_that_accept_files_are_displayable() {
        let parse = |body: &str| parse_desktop(body);
        let files =
            |exec: &str| format!("[Desktop Entry]\nType=Application\nName=App\nExec={exec}\n");
        assert!(displayable(&parse(&files("app %f")), &[]));
        assert!(displayable(&parse(&files("app %U")), &[]));
        assert!(!displayable(&parse(&files("app")), &[]), "no file code");
        assert!(!displayable(
            &parse("[Desktop Entry]\nType=Application\nName=App\nExec=app %f\nNoDisplay=true\n"),
            &[]
        ));
        assert!(!displayable(
            &parse("[Desktop Entry]\nType=Link\nName=Link\nExec=app %f\n"),
            &[]
        ));
        assert!(!displayable(
            &parse("[Desktop Entry]\nType=Application\nName=App\nExec=app %f\nTryExec=/nonexistent/rustyview-test-bin\n"),
            &[]
        ));
        assert!(displayable(
            &parse("[Desktop Entry]\nType=Application\nName=App\nExec=app %f\nOnlyShowIn=KDE;\n"),
            &["KDE".to_string()]
        ));
        assert!(!displayable(
            &parse("[Desktop Entry]\nType=Application\nName=App\nExec=app %f\nOnlyShowIn=GNOME;\n"),
            &["KDE".to_string()]
        ));
        assert!(!displayable(
            &parse("[Desktop Entry]\nType=Application\nName=App\nExec=app %f\nNotShowIn=KDE;\n"),
            &["KDE".to_string()]
        ));
    }

    #[test]
    fn discovery_orders_default_added_then_name_and_honors_removals() {
        let root = TempDir::new("openwith-order");
        let dirs = empty_dirs(&root.0);

        let user_apps = dirs.data_home.join("applications");
        let sys_apps = dirs.data_dirs[0].join("applications");
        write_desktop(
            &user_apps,
            "alpha.desktop",
            "[Desktop Entry]\nType=Application\nName=Alpha\nExec=alpha %f\nMimeType=image/png;\n",
        );
        write_desktop(
            &user_apps,
            "beta.desktop",
            "[Desktop Entry]\nType=Application\nName=Beta\nExec=beta %U\nMimeType=image/png;\n",
        );
        write_desktop(
            &user_apps,
            "gamma.desktop",
            "[Desktop Entry]\nType=Application\nName=Gamma\nExec=gamma %f\nMimeType=image/jpeg;\n",
        );
        // User override of a system entry wins on the shared ID.
        write_desktop(
            &user_apps,
            "delta.desktop",
            "[Desktop Entry]\nType=Application\nName=Delta User\nExec=delta-user %f\nMimeType=image/png;\n",
        );
        write_desktop(
            &sys_apps,
            "delta.desktop",
            "[Desktop Entry]\nType=Application\nName=Delta System\nExec=delta-system %f\nMimeType=image/png;\n",
        );
        write_desktop(
            &sys_apps,
            "epsilon.desktop",
            "[Desktop Entry]\nType=Application\nName=Epsilon\nExec=eps %f\nMimeType=image/png;image/jpeg;\n",
        );
        // Hidden and self entries never show up.
        write_desktop(
            &user_apps,
            "hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden %f\nNoDisplay=true\nMimeType=image/png;\n",
        );
        write_desktop(
            &user_apps,
            "rustyview.desktop",
            "[Desktop Entry]\nType=Application\nName=Rustyview\nExec=rustyview %F\nMimeType=image/png;\n",
        );

        std::fs::create_dir_all(&dirs.config_home).unwrap();
        std::fs::write(
            dirs.config_home.join("mimeapps.list"),
            "[Default Applications]\nimage/png=beta.desktop;\n[Added Associations]\nimage/png=epsilon.desktop;beta.desktop;\n[Removed Associations]\nimage/png=alpha.desktop;\n",
        )
        .unwrap();

        let apps = apps_for_mime("image/png", &dirs);
        let names: Vec<&str> = apps.iter().map(|app| app.name.as_str()).collect();
        // Default (Beta) first, then added (Epsilon), then the rest by name
        // (Delta User, Beta, Epsilon are already placed; Alpha is removed;
        // Hidden / Rustyview / Gamma never appear).
        assert_eq!(names, vec!["Beta", "Epsilon", "Delta User"]);
        // The user's delta.desktop shadowed the system one.
        assert!(apps[2].desktop_file.starts_with(&user_apps));
        assert_eq!(apps[0].exec, "beta %U");

        // A different MIME type sees its own association.
        let jpeg_apps = apps_for_mime("image/jpeg", &dirs);
        let jpeg: Vec<&str> = jpeg_apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(jpeg, vec!["Epsilon", "Gamma"]);
    }

    #[test]
    fn icon_lookup_prefers_the_better_size_and_theme() {
        let root = TempDir::new("openwith-icons");
        let dirs = empty_dirs(&root.0);
        let icons = dirs.data_home.join("icons");
        let write = |relative: &str| {
            let path = icons.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"icon").unwrap();
            path
        };
        // Breeze is searched before hicolor, so an icon present in both uses
        // the Breeze copy.
        let breeze = write("breeze/apps/48/app.svg");
        write("hicolor/48x48/apps/app.png");
        // Within hicolor, the scalable SVG beats the bitmaps.
        write("hicolor/16x16/apps/hi.png");
        write("hicolor/48x48/apps/hi.png");
        let hi_svg = write("hicolor/scalable/apps/hi.svg");
        // Explicit extensions restrict the match.
        let only_png = write("hicolor/48x48/apps/only.png");
        let only_svg = write("hicolor/scalable/apps/only.svg");
        // A theme only installed in the data home is still found.
        let loose = write("custom/apps/loose.svg");

        let resolver = IconResolver::new(&dirs);
        assert_eq!(resolver.resolve("app"), Some(breeze.clone()));
        assert_eq!(resolver.resolve("hi"), Some(hi_svg.clone()));
        assert_eq!(resolver.resolve("only.png"), Some(only_png.clone()));
        assert_eq!(resolver.resolve("only.svg"), Some(only_svg.clone()));
        assert_eq!(resolver.resolve("loose"), Some(loose.clone()));
        // Absolute paths are used directly.
        assert_eq!(
            resolver.resolve(only_png.to_str().unwrap()),
            Some(only_png.clone())
        );
    }

    #[test]
    fn unknown_icon_names_resolve_to_none() {
        let root = TempDir::new("openwith-noicon");
        let dirs = empty_dirs(&root.0);
        let resolver = IconResolver::new(&dirs);
        assert_eq!(resolver.resolve("definitely-not-an-installed-icon"), None);
        assert_eq!(resolver.resolve(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn launch_runs_the_expanded_exec_line() {
        use std::os::unix::fs::PermissionsExt;

        let root = TempDir::new("openwith-launch");
        let script = root.0.join("fake-app.sh");
        let marker = root.0.join("argv.txt");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let entry = AppEntry {
            id: "fake.desktop".into(),
            desktop_file: root.0.join("fake.desktop"),
            name: "Fake".into(),
            exec: format!("{} --file=%f", script.display()),
            icon: None,
            icon_file: None,
            terminal: false,
        };
        let file = root.0.join("some image.png");
        launch(&entry, &file).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let written = loop {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "helper script never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(written, format!("--file={}\n", file.display()));
    }
}

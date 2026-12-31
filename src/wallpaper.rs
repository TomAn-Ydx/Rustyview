//! KDE Plasma wallpaper integration ("Set as Wallpaper").
//!
//! Plasma 6 removed the old D-Bus scripting interface; the supported way
//! to change the wallpaper is the `org.kde.PlasmaShell.setWallpaper`
//! method on the session bus:
//!
//! ```text
//! setWallpaper(s wallpaperPlugin, a{sv} parameters, u screenNum)
//! ```
//!
//! We call it through `gdbus`, which the Flatpak runtime ships, so the
//! feature works from the sandbox too — the same shell-out pattern
//! `open_with` uses to launch applications, and no D-Bus stack to link.
//!
//! Verified live on Plasma 6.8: `setWallpaper` *merges* the given keys
//! into the wallpaper's configuration, so sending only `Image` leaves the
//! user's fill mode, slideshow settings and everything else untouched.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

/// Whether the current session is KDE Plasma.
///
/// `XDG_CURRENT_DESKTOP` is a colon-separated list of fragments (e.g.
/// `KDE` or `KDE:Plasma`); Flatpak forwards it into the sandbox. As a
/// fallback, `XDG_SESSION_DESKTOP` is checked for `plasma`.
pub fn is_kde_plasma() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .map(|value| desktop_is_kde(&value))
        .unwrap_or_else(|_| {
            std::env::var("XDG_SESSION_DESKTOP")
                .map(|value| value.eq_ignore_ascii_case("plasma"))
                .unwrap_or(false)
        })
}

/// True when a `XDG_CURRENT_DESKTOP`-style value names KDE Plasma.
///
/// Fragments are compared as a whole (case-insensitive), so `SKDE` does
/// not match.
fn desktop_is_kde(value: &str) -> bool {
    value.split(':').any(|fragment| {
        fragment.eq_ignore_ascii_case("kde") || fragment.eq_ignore_ascii_case("plasma")
    })
}

/// The `file://` URI for `path`, percent-encoded per RFC 8089.
fn file_uri(path: &Path) -> Result<String> {
    url::Url::from_file_path(path)
        .map(|url| url.as_str().to_string())
        .map_err(|()| anyhow::anyhow!("not an absolute path: {}", path.display()))
}

/// Escape a string for embedding in a GVariant single-quoted string.
///
/// Only `'` and `\` can appear (the URI is already percent-encoded), but
/// both are GVariant escapes, so handle them generically.
fn gvariant_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\'' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Build the `gdbus call` argument list that sets `uri` as the wallpaper
/// on `screen`. Kept separate from [`set_image`] so it can be tested.
fn gdbus_args(uri: &str, screen: u32) -> Vec<String> {
    vec![
        "call".to_string(),
        "--session".to_string(),
        "--dest".to_string(),
        "org.kde.plasmashell".to_string(),
        "--object-path".to_string(),
        "/PlasmaShell".to_string(),
        "--method".to_string(),
        "org.kde.PlasmaShell.setWallpaper".to_string(),
        "'org.kde.image'".to_string(),
        format!("{{'Image': <'{}'>}}", gvariant_escape(uri)),
        format!("uint32 {screen}"),
    ]
}

/// Set `path` as the wallpaper on `screen` (0 = the first screen).
///
/// Blocks until `gdbus` exits; call from a background thread. D-Bus
/// itself imposes a timeout on the method call, so a hung plasmashell
/// cannot wedge the caller forever.
pub fn set_image(path: &Path, screen: u32) -> Result<()> {
    let uri = file_uri(path)?;
    let status = Command::new("gdbus")
        .args(gdbus_args(&uri, screen))
        .status()
        .context("could not run gdbus — is a D-Bus session available?")?;
    anyhow::ensure!(status.success(), "gdbus failed with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_kde_desktops() {
        assert!(desktop_is_kde("KDE"));
        assert!(desktop_is_kde("kde"));
        assert!(desktop_is_kde("KDE:Plasma"));
        assert!(desktop_is_kde("plasma"));
        assert!(!desktop_is_kde("GNOME"));
        assert!(!desktop_is_kde("X-CINNAMON"));
        assert!(!desktop_is_kde("ubuntu:GNOME"));
        // Fragments match as a whole, not as a substring.
        assert!(!desktop_is_kde("SKDE"));
        assert!(!desktop_is_kde("KDEPLUS"));
    }

    #[test]
    fn file_uri_percent_encodes() {
        let uri = file_uri(Path::new("/home/tim/my pictures/#1 100%.png")).unwrap();
        assert!(uri.starts_with("file:///home/tim/my%20pictures/"), "{uri}");
        assert!(uri.contains("%231"), "{uri}"); // '#'
        assert!(uri.contains("100%25"), "{uri}"); // '%'
        assert!(uri.ends_with(".png"), "{uri}");
    }

    #[test]
    fn file_uri_encodes_non_ascii() {
        let uri = file_uri(Path::new("/tmp/ünïcodé.png")).unwrap();
        assert!(uri.starts_with("file:///tmp/%"), "{uri}");
        assert!(!uri[7..].contains('ü'), "{uri}");
    }

    #[test]
    fn file_uri_rejects_relative_paths() {
        assert!(file_uri(Path::new("relative.png")).is_err());
    }

    #[test]
    fn gvariant_escape_handles_quotes_and_backslashes() {
        assert_eq!(gvariant_escape("plain"), "plain");
        assert_eq!(gvariant_escape("it's"), r"it\'s");
        assert_eq!(gvariant_escape(r"a\b"), r"a\\b");
        // Both escapes at once: ' \  ->  \' \\
        assert_eq!(gvariant_escape("'\\"), "\\'\\\\");
    }

    #[test]
    fn gdbus_args_shape() {
        let args = gdbus_args("file:///tmp/a.png", 0);
        assert_eq!(args[0], "call");
        assert!(args
            .windows(2)
            .any(|w| w == ["--dest", "org.kde.plasmashell"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--object-path", "/PlasmaShell"]));
        assert!(args
            .windows(2)
            .any(|w| { w == ["--method", "org.kde.PlasmaShell.setWallpaper",] }));
        assert!(args.contains(&"'org.kde.image'".to_string()));
        assert!(args.contains(&"{'Image': <'file:///tmp/a.png'>}".to_string()));
        assert!(args.contains(&"uint32 0".to_string()));
        assert_eq!(args.len(), 11);
    }

    #[test]
    fn gdbus_args_escape_awkward_uris() {
        // The url crate leaves `'` unencoded in path segments; it must be
        // escaped for the GVariant string, or the argument would break.
        let uri = file_uri(Path::new("/tmp/it's.png")).unwrap();
        assert!(uri.contains('\''), "expected a literal quote in {uri}");
        let args = gdbus_args(&uri, 0);
        let dict = args.iter().find(|arg| arg.starts_with("{'Image'")).unwrap();
        assert_eq!(
            dict,
            &format!("{{'Image': <'{}'>}}", r"file:///tmp/it\'s.png")
        );
    }
}

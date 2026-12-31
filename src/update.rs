//! Update check against the GitHub releases page, and the one-click update
//! that follows from it.
//!
//! The check is a `curl` of the releases API — the app ships no HTTP stack
//! and no TLS code of its own — parsed with serde_json and compared against
//! the version baked into the binary. Results are cached for a day
//! (`update-check.json` next to the settings file) so launching the viewer
//! repeatedly does not hammer the API; failed checks are cached too, so a
//! dead network stays quiet instead of retrying on every launch. Inside the
//! Flatpak sandbox curl runs on the host via `flatpak-spawn --host`, since
//! the sandbox's network namespace may have no DNS or routes.
//!
//! The update itself depends on how Rustyview was installed:
//!
//! * **Flatpak** (`FLATPAK_ID` set): `flatpak update --noninteractive`, on
//!   whichever installation actually holds the app. Inside the sandbox the
//!   host's flatpak runs through `flatpak-spawn --host` (the manifest
//!   grants `--talk-name=org.freedesktop.Flatpak` for this).
//! * **Native packages**: the release asset matching the system's package
//!   manager (`.deb` / `.rpm` / `.pkg.tar.zst`) is downloaded to a temp
//!   directory with curl, then installed through `pkexec` + that package
//!   manager, so the user approves the privileged step in a polkit dialog.
//! * Anything else (or a failure the user cannot act on): the caller falls
//!   back to opening the release page in a browser.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The releases endpoint of this project on GitHub.
const RELEASES_API: &str = "https://api.github.com/repos/TomAn-Ydx/Rustyview/releases/latest";

/// Cache file name inside the config directory.
const CACHE_FILE: &str = "update-check.json";

/// How long a check (successful or failed) stays valid.
const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// The package name our native packages install under.
const PACKAGE_NAME: &str = "rustyview";

/// One entry of a GitHub release's asset list.
#[derive(Clone, Debug, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

/// The fields of a GitHub release we care about.
#[derive(Clone, Debug, Deserialize)]
pub struct LatestRelease {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

/// How Rustyview was installed on this system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallMethod {
    /// A Flatpak; the value is its application id (`FLATPAK_ID`).
    Flatpak(String),
    /// A `.deb` installed through apt.
    Debian,
    /// An `.rpm` installed through dnf.
    RedHat,
    /// An `.rpm` installed through zypper.
    Suse,
    /// A `.pkg.tar.zst` installed through pacman.
    Arch,
    /// Nothing recognisable — the caller should offer the release page.
    Unknown,
}

/// The persisted result of the last check.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CheckCache {
    /// Unix seconds when the check ran.
    pub checked_at: u64,
    /// Tag of the newest release seen then; `None` when the check failed.
    pub latest_tag: Option<String>,
}

/// Parse a version like "v1.2.3", "1.2" or "1.2.3-rc1" into a comparable
/// tuple. Suffixes are ignored: every release this project ships is a plain
/// `vX.Y.Z` tag, and the numeric core is enough to tell them apart.
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// The version this binary was built from.
pub fn current_version() -> (u64, u64, u64) {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

/// Whether a release tag (e.g. "v0.5.0") is strictly newer than the running
/// version. Unparseable tags are never "newer".
pub fn tag_is_newer(tag: &str) -> bool {
    parse_version(tag).is_some_and(|latest| latest > current_version())
}

/// Whether `release`'s tag is strictly newer than the running version.
pub fn release_is_newer(release: &LatestRelease) -> bool {
    tag_is_newer(&release.tag_name)
}

// --- daily check cache ---------------------------------------------------------

fn cache_path() -> PathBuf {
    #[cfg(test)]
    {
        // Unit tests never touch the real config dir (same pattern as the
        // decode cache); a per-process temp dir keeps them isolated.
        std::env::temp_dir()
            .join(format!("rustyview-update-test-{}", std::process::id()))
            .join(CACHE_FILE)
    }
    #[cfg(not(test))]
    {
        crate::settings::Settings::config_dir().join(CACHE_FILE)
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The cached check, if the file exists and parses.
pub fn load_cache() -> Option<CheckCache> {
    let data = std::fs::read(cache_path()).ok()?;
    serde_json::from_slice(&data).ok()
}

/// Whether a cached check is less than a day old.
pub fn cache_is_fresh(cache: &CheckCache) -> bool {
    now_secs().saturating_sub(cache.checked_at) < CHECK_INTERVAL_SECS
}

/// Record a check. `latest_tag` is `None` when the check failed — a failed
/// check is cached too, so a dead network does not retry on every launch.
pub fn save_cache(latest_tag: Option<&str>) {
    let cache = CheckCache {
        checked_at: now_secs(),
        latest_tag: latest_tag.map(str::to_string),
    };
    let Ok(data) = serde_json::to_vec(&cache) else {
        return;
    };
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, data);
}

// --- the GitHub API, through curl ----------------------------------------------

/// Run curl and return its stdout. Callers pass `-sS -f`, so HTTP and
/// network failures land on stderr with a non-zero exit status, which
/// becomes the error message.
///
/// Inside the Flatpak sandbox the app's network namespace may have no DNS
/// or routes at all (observed with flatpak 1.18 on CachyOS), so curl runs
/// on the host through `flatpak-spawn --host` — the bundle manifest grants
/// `--talk-name=org.freedesktop.Flatpak` for exactly this. The host has
/// both curl and a working network.
fn curl(args: &[&str]) -> Result<String, String> {
    let inside_sandbox = std::env::var_os("FLATPAK_ID").is_some();
    let (program, prefix): (&str, Vec<&str>) = if inside_sandbox {
        ("flatpak-spawn", vec!["--host", "curl"])
    } else {
        ("curl", Vec::new())
    };
    let output = Command::new(program)
        .args(prefix.iter().copied().chain(args.iter().copied()))
        .output()
        .map_err(|err| format!("cannot run {program}: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("curl failed with {status}", status = output.status)
        } else {
            stderr
        });
    }
    String::from_utf8(output.stdout).map_err(|_| "curl returned invalid UTF-8".to_string())
}

/// Fetch the newest release from the GitHub API.
pub fn fetch_latest() -> Result<LatestRelease, String> {
    let body = curl(&[
        "-sS",
        "-f",
        "--max-time",
        "10",
        "-H",
        "Accept: application/vnd.github+json",
        RELEASES_API,
    ])?;
    serde_json::from_str(&body).map_err(|err| format!("release JSON unreadable: {err}"))
}

/// Download `asset` to `dest`.
pub fn download(asset: &ReleaseAsset, dest: &Path) -> Result<(), String> {
    let dest = dest.to_string_lossy().into_owned();
    curl(&[
        "-sS",
        "-f",
        "-L",
        "--max-time",
        "300",
        "-o",
        dest.as_str(),
        asset.browser_download_url.as_str(),
    ])?;
    let len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return Err("downloaded package is empty".to_string());
    }
    Ok(())
}

// --- install-method detection ---------------------------------------------------

/// Run a command quietly and report whether it exited successfully.
fn probe(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Which package manager (if any) owns this install. `probe` is injectable
/// so the decision logic can be tested without a real package database.
fn detect_with(flatpak_id: Option<String>, probe: impl Fn(&str) -> bool) -> InstallMethod {
    if let Some(id) = flatpak_id {
        return InstallMethod::Flatpak(id);
    }
    if probe(&format!("rpm -q {PACKAGE_NAME}")) {
        // Both dnf and zypper systems answer `rpm -q`; the package manager
        // actually present tells them apart.
        if probe("zypper --version") {
            InstallMethod::Suse
        } else {
            InstallMethod::RedHat
        }
    } else if probe(&format!("dpkg-query -W {PACKAGE_NAME}")) {
        InstallMethod::Debian
    } else if probe(&format!("pacman -Q {PACKAGE_NAME}")) {
        InstallMethod::Arch
    } else {
        InstallMethod::Unknown
    }
}

/// Detect how Rustyview was installed on this system.
pub fn detect_install_method() -> InstallMethod {
    let flatpak_id = std::env::var("FLATPAK_ID").ok().filter(|id| !id.is_empty());
    detect_with(flatpak_id, |command| {
        let mut parts = command.split_whitespace();
        let Some(program) = parts.next() else {
            return false;
        };
        let args = parts.collect::<Vec<_>>();
        probe(program, &args)
    })
}

/// The release asset matching `method`, if this system has one. Only x86_64
/// packages are published, so other architectures fall through to the
/// release page.
pub fn asset_for<'a>(
    release: &'a LatestRelease,
    method: &InstallMethod,
) -> Option<&'a ReleaseAsset> {
    if std::env::consts::ARCH != "x86_64" {
        return None;
    }
    let suffix = match method {
        InstallMethod::Debian => "_amd64.deb",
        InstallMethod::RedHat | InstallMethod::Suse => ".rpm",
        InstallMethod::Arch => ".pkg.tar.zst",
        InstallMethod::Flatpak(_) | InstallMethod::Unknown => return None,
    };
    release
        .assets
        .iter()
        .find(|asset| asset.name.ends_with(suffix))
}

// --- performing the update ------------------------------------------------------

/// The message shown to the user once an update is installed.
const INSTALLED_MESSAGE: &str = "Update installed — restart Rustyview to use it";

/// Install the update for `release`, blocking. Call from a background
/// thread; the user sees a polkit dialog for native packages.
pub fn perform_update(release: &LatestRelease, method: &InstallMethod) -> Result<String, String> {
    match method {
        InstallMethod::Flatpak(id) => flatpak_update(id),
        InstallMethod::Debian
        | InstallMethod::RedHat
        | InstallMethod::Suse
        | InstallMethod::Arch => native_update(release, method),
        InstallMethod::Unknown => Err("no update path for this install".to_string()),
    }
}

/// Whether `id` is present in a flatpak installation (`--user`/`--system`),
/// asked through the same command shape [`flatpak_update`] will use.
fn flatpak_installed_in(program: &str, prefix: &[&str], scope: &str, id: &str) -> bool {
    let args = prefix
        .iter()
        .copied()
        .chain(["list", scope, "--app", "--columns=application"]);
    let Ok(output) = Command::new(program).args(args).output() else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.trim() == id)
}

/// `flatpak update` defaults to the system installation, and a user and a
/// system install of the same app are different refs — update whichever
/// installation actually holds the app.
///
/// Inside the Flatpak sandbox there is no `flatpak` CLI, so the host's
/// runs through `flatpak-spawn --host` — the manifest grants
/// `--talk-name=org.freedesktop.Flatpak` for exactly this. Outside the
/// sandbox, `flatpak` runs directly.
fn flatpak_update(id: &str) -> Result<String, String> {
    let inside_sandbox = std::env::var_os("FLATPAK_ID").is_some();
    let (program, prefix): (&str, Vec<&str>) = if inside_sandbox {
        ("flatpak-spawn", vec!["--host", "flatpak"])
    } else {
        ("flatpak", Vec::new())
    };
    let scope = if flatpak_installed_in(program, &prefix, "--user", id) {
        "--user"
    } else {
        "--system"
    };
    let mut args = prefix;
    args.push("update");
    args.push("--noninteractive");
    args.push(scope);
    args.push(id);
    let status =
        Command::new(program)
            .args(&args)
            .status()
            .map_err(|err| match inside_sandbox {
                true => format!("cannot reach the host flatpak ({err}) — run: flatpak update {id}"),
                false => format!("cannot run flatpak: {err}"),
            })?;
    if status.success() {
        Ok(INSTALLED_MESSAGE.to_string())
    } else {
        Err("flatpak update failed — see the release page".to_string())
    }
}

/// Download the release's package for `method` and install it through the
/// package manager, escalated with pkexec.
fn native_update(release: &LatestRelease, method: &InstallMethod) -> Result<String, String> {
    let asset = asset_for(release, method)
        .ok_or_else(|| "no package for this system in the release".to_string())?;
    let dir = std::env::temp_dir().join(format!("rustyview-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|err| format!("cannot create temp dir: {err}"))?;
    let file = dir.join(&asset.name);
    let result = download(asset, &file).and_then(|()| install_with_pkexec(method, &file));
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Install `file` through the package manager, escalated with pkexec (the
/// user approves a polkit dialog).
fn install_with_pkexec(method: &InstallMethod, file: &Path) -> Result<String, String> {
    let file = file.to_string_lossy().into_owned();
    let file = file.as_str();
    let (program, args): (&str, Vec<&str>) = match method {
        InstallMethod::Debian => ("pkexec", vec!["apt-get", "install", "-y", file]),
        InstallMethod::RedHat => ("pkexec", vec!["dnf", "install", "-y", file]),
        InstallMethod::Suse => (
            "pkexec",
            vec!["zypper", "--non-interactive", "install", file],
        ),
        InstallMethod::Arch => ("pkexec", vec!["pacman", "-U", "--noconfirm", file]),
        InstallMethod::Flatpak(_) | InstallMethod::Unknown => {
            return Err("no package manager for this install".to_string())
        }
    };
    let status = Command::new(program)
        .args(&args)
        .status()
        .map_err(|err| format!("cannot run {program}: {err}"))?;
    if status.success() {
        Ok(INSTALLED_MESSAGE.to_string())
    } else {
        Err(format!(
            "{program} exited with {status} — update not installed"
        ))
    }
}

/// Open a URL in the user's default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| format!("cannot open browser: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> LatestRelease {
        LatestRelease {
            tag_name: tag.to_string(),
            html_url: "https://github.com/TomAn-Ydx/Rustyview/releases/x".to_string(),
            assets: vec![
                ReleaseAsset {
                    name: "rustyview_0.4.0-1_amd64.deb".to_string(),
                    browser_download_url: "https://example.invalid/a.deb".to_string(),
                },
                ReleaseAsset {
                    name: "rustyview-0.4.0-1.x86_64.rpm".to_string(),
                    browser_download_url: "https://example.invalid/a.rpm".to_string(),
                },
                ReleaseAsset {
                    name: "rustyview-0.4.0-1-x86_64.pkg.tar.zst".to_string(),
                    browser_download_url: "https://example.invalid/a.tar.zst".to_string(),
                },
                ReleaseAsset {
                    name: "rustyview-0.4.0-x86_64.flatpak".to_string(),
                    browser_download_url: "https://example.invalid/a.flatpak".to_string(),
                },
            ],
        }
    }

    #[test]
    fn versions_parse_and_compare() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("v0.5.0-rc1"), Some((0, 5, 0)));
        assert_eq!(parse_version("garbage"), None);
        assert!(parse_version("v1.10.0") > parse_version("v1.9.9"));
        assert!(!(parse_version("v1.2.3") > parse_version("v1.2.3")));
    }

    #[test]
    fn newer_check_ignores_unparseable_tags() {
        let same = LatestRelease {
            tag_name: format!("v{}", env!("CARGO_PKG_VERSION")),
            ..release("v0.0.1")
        };
        assert!(!release_is_newer(&same));
        assert!(release_is_newer(&release("v99.0.0")));
        assert!(!release_is_newer(&release("not-a-version")));
    }

    #[test]
    fn each_method_picks_its_own_asset() {
        let r = release("v9.9.9");
        assert!(asset_for(&r, &InstallMethod::Debian)
            .unwrap()
            .name
            .ends_with("_amd64.deb"));
        assert!(asset_for(&r, &InstallMethod::RedHat)
            .unwrap()
            .name
            .ends_with(".rpm"));
        assert!(asset_for(&r, &InstallMethod::Suse)
            .unwrap()
            .name
            .ends_with(".rpm"));
        assert!(asset_for(&r, &InstallMethod::Arch)
            .unwrap()
            .name
            .ends_with(".pkg.tar.zst"));
        // Flatpak updates through flatpak itself; Unknown goes to the page.
        assert!(asset_for(&r, &InstallMethod::Flatpak("x".into())).is_none());
        assert!(asset_for(&r, &InstallMethod::Unknown).is_none());
    }

    #[test]
    fn install_method_detection_order() {
        // A flatpak id always wins.
        let method = detect_with(Some("io.github.TomAn_Ydx.Rustyview".into()), |_| true);
        assert_eq!(
            method,
            InstallMethod::Flatpak("io.github.TomAn_Ydx.Rustyview".into())
        );

        // rpm + zypper is openSUSE, rpm alone is Fedora/RHEL.
        let suse = detect_with(None, |cmd| cmd.contains("rpm") || cmd.contains("zypper"));
        assert_eq!(suse, InstallMethod::Suse);
        let redhat = detect_with(None, |cmd| cmd.contains("rpm"));
        assert_eq!(redhat, InstallMethod::RedHat);

        // dpkg and pacman paths, and nothing-found.
        let debian = detect_with(None, |cmd| cmd.contains("dpkg-query"));
        assert_eq!(debian, InstallMethod::Debian);
        let arch = detect_with(None, |cmd| cmd.contains("pacman"));
        assert_eq!(arch, InstallMethod::Arch);
        let unknown = detect_with(None, |_| false);
        assert_eq!(unknown, InstallMethod::Unknown);
    }

    #[test]
    fn cache_round_trips() {
        save_cache(Some("v9.9.9"));
        let cache = load_cache().expect("cache written");
        assert_eq!(cache.latest_tag.as_deref(), Some("v9.9.9"));
        assert!(cache_is_fresh(&cache));
        save_cache(None);
        let cache = load_cache().expect("cache rewritten");
        assert_eq!(cache.latest_tag, None);
    }
}

# Rustyview

A pure-Rust image viewer inspired by the
[GNOME Image Viewer (Loupe)](https://gitlab.gnome.org/GNOME/loupe), built on
[gpui](https://gpui.rs) — the GPU-accelerated UI framework from Zed.

Pure Rust end to end: decoding, rotation, thumbnails and metadata all run on
pure-Rust crates (`image`, `kamadak-exif`), rendered by a single Rust UI stack.

![Rustyview in its light theme with the info panel open](docs/screenshot.png)

## Install

Prebuilt packages for every release are on the
[releases page](https://github.com/TomAn-Ydx/Rustyview/releases). Pick your
distribution and copy & paste the commands:

**Debian / Ubuntu (and derivatives)**

```sh
wget https://github.com/TomAn-Ydx/Rustyview/releases/download/v0.2.0/rustyview_0.2.0-1_amd64.deb
sudo apt install ./rustyview_0.2.0-1_amd64.deb
```

**Fedora / RHEL / AlmaLinux / Rocky / openSUSE**

```sh
wget https://github.com/TomAn-Ydx/Rustyview/releases/download/v0.2.0/rustyview-0.2.0-1.x86_64.rpm
sudo dnf install ./rustyview-0.2.0-1.x86_64.rpm   # openSUSE: sudo zypper install ./…
```

**Arch Linux / CachyOS / Manjaro**

```sh
wget https://github.com/TomAn-Ydx/Rustyview/releases/download/v0.2.0/rustyview-0.2.0-1-x86_64.pkg.tar.zst
sudo pacman -U ./rustyview-0.2.0-1-x86_64.pkg.tar.zst
```

**Flatpak (any distribution)**

```sh
wget https://github.com/TomAn-Ydx/Rustyview/releases/download/v0.2.0/rustyview-0.2.0-x86_64.flatpak
flatpak install --user ./rustyview-0.2.0-x86_64.flatpak
```

The `.deb` and `.rpm` packages need glibc ≥ 2.39 (Ubuntu 24.04+, Fedora 40+,
Debian 13+). The Flatpak bundle uses the `org.freedesktop.Platform//25.08`
runtime, which Flatpak fetches automatically if missing.

## Features

- **Toolbar** under the native titlebar: open folder, fullscreen, light/dark
  theme switch, centered file name, plus crop / info / menu buttons
- **Viewer canvas** — fit-to-window / actual size / continuous zoom (mouse
  wheel, touchpad scroll or pinch — all anchored on the cursor / pinch
  centre — or the zoom pill), pan by dragging, 90° rotation, horizontal
  flip, animated GIF / WebP / PNG / JPEG XL / HEIF-sequence playback; images that fit the window
  open at 100% and larger ones are shrunk to fit
- **Upright camera photos** — JPEGs are decoded with their EXIF orientation
  tag applied, so shots taken in portrait or flipped display the way they
  were meant to; the same upright pixels feed the crop editor, the clipboard
  and the reported dimensions
- **Natural folder sorting** — the sidebar orders files numeric-aware, so
  `img2.jpg` comes before `img10.jpg` (and case is ignored)
- **Floating pills** — prev/next navigation bottom-left (arrows dim and
  disable at the folder ends), zoom controls
  bottom-right: the magnifier expands into a logarithmic slider (gpui-kit
  `Slider`) with a live percentage readout, the chevron opens the preset menu
- **Card-style info panel** (`i`) — folder, image size / DPI / format
  (flagged `Transparent` when the pixels are) / file size, created /
  modified stamps, and EXIF details (camera, exposure, ISO, GPS, …) from
  every format that carries them (JPEG, TIFF, PNG, WebP, HEIF); the row list
  is deduplicated, so double ISO tags or repeated date stamps collapse to
  one entry; the panel scrolls with an auto-hiding scrollbar when it overflows
- **Crop editor** (crop button) — drag the rectangle (or draw a new one)
  with corner/edge handles, lock it to an aspect ratio (Free, Original,
  Square, 5:4, 4:3, 3:2, 16:9, 9:16, 4:5, 2:3), rotate or flip the working
  image, and save back over the original or to a new file; once the
  selection is smaller than the picture a floating ✓ button bakes the
  crop into the working image (editor-only — nothing is written to disk
  until Save) without zooming the view; `Esc` (or Cancel) leaves the
  editor — with unsaved edits a *Save Changes?* dialog offers Save /
  Discard / Cancel first
- **Hamburger menu** — open, open with, rotate, flip, copy to clipboard,
  move to trash (with Undo toast), fullscreen, keyboard shortcuts, check
  for updates and about (modal cards over the viewer that block it until
  dismissed with Esc, the ✕ or a click outside)
- **Update check** — once a day (cached for 24 h, `curl` against the
  GitHub releases API, no HTTP stack shipped) Rustyview looks for a newer
  release; when one exists a toast offers a one-click **Update** — Flatpak
  apps update in place, native packages are downloaded and installed
  through the system package manager behind a `pkexec` approval, and the
  About dialog always carries **Update** / **Release notes** buttons
- **Open With** — submenu listing the applications associated with the
  current image's MIME type, resolved in pure Rust from XDG `.desktop`
  entries and `mimeapps.list` (user overrides, defaults, added/removed
  associations), each with its icon from the desktop's icon theme; clicking
  a row launches that app on the current file
- **Set as wallpaper** — pushes the current image to KDE Plasma's
  `org.kde.PlasmaShell.setWallpaper` D-Bus interface; the call merges
  keys, so fill mode and slideshow settings are preserved. Works from the
  native packages and the Flatpak (the runtime ships `gdbus`); on other
  desktops a toast explains that KDE Plasma is required
- **Light and dark themes** — toggle with the sun/moon button
- **Remembered preferences** — theme and info-panel state persist in
  `~/.config/rustyview/settings.json` between launches
- **Disk decode cache** — decoded images are cached under
  `~/.cache/rustyview/`, so revisiting a folder or relaunching the viewer
  loads pixels straight off disk instead of decoding again — the biggest
  win on slow sources like camera RAW. Entries are keyed by file identity
  (path + mtime + size), the cache is capped at 1 GiB with oldest-first
  eviction, and any hiccup falls through to a plain decode
- **Instant navigation** — the images beside the current one start
  decoding in the background as soon as it is selected, so ←/→ and the
  sidebar usually show them at once instead of behind the loading
  spinner; folder scans likewise parse image headers in parallel, so
  even folders with thousands of files open quickly
- **Formats** — reads JPEG, PNG (still and animated APNG), WebP (still and
  animated), GIF (animated),
  AVIF and JPEG XL (still and animated; both decoded in pure Rust — no
  libavif/libjxl), BMP,
  TIFF, ICO, TGA, PNM/PBM/PPM/PGM, HDR, QOI, PSD (the flattened composite
  Photoshop stores alongside the layers; view only), DDS (view only),
  HEIC/HEIF (multi-image sequences play as an animation; decoding is pure
  Rust, but like every HEVC decoder HEIC carries no HEVC patent licence),
  JPEG 2000 (JP2/J2K/JPH) and OpenEXR
  (HDR; view only — shown with a clamp + sRGB display transform, so
  highlights beyond the display range clip),
  SVG (static, rasterized with resvg, system fonts included) and camera RAW
  (CR2, CR3, NEF, NRW, ARW, SRW, IIQ, RAF, RW2, ORF, PEF, DNG, … via
  rawler — shows the embedded JPEG the camera stored, decoding the sensor
  data when none is; view only, RAW files are never written); crop-save
  writes JPEG, PNG, WebP, BMP, TIFF, HEIC (quality 90), JPEG 2000
  (lossless), GIF (keeps the animation) and ICO (capped at 256×256)

## Keyboard shortcuts

| Key | Action |
|---|---|
| `→` `↓` `space` `PageDown` | next image |
| `←` `↑` `PageUp` | previous image |
| `+` `=` / `-` | zoom in / out |
| `0` | actual size (100%) |
| `f` | fit to window |
| `r` / `Shift+R` | rotate clockwise / counter-clockwise |
| `s` | toggle slideshow |
| `i` | toggle info panel |
| `Ctrl+C` | copy image to clipboard |
| `Del` | move to trash (Undo from the toast) |
| `F11` | fullscreen |
| `Ctrl+O` | open folder… |
| `Ctrl+Q` | quit |
| `Esc` | cancel crop editing (asks first when there are unsaved edits) |

## Build & run

```sh
cargo run -- /path/to/photos        # browse a folder
cargo run -- /path/to/photo.jpg     # open one image (its folder is browsed)
cargo test                          # headless key-binding / EXIF / trash tests
```

Requires Linux with Wayland or X11 and fontconfig; the `gpui_platform`
features in `Cargo.toml` control the windowing backend.

### App icon

The window carries the app icon on X11 (`WindowOptions.icon`, rasterized from
`assets/icon.svg`). On Wayland the compositor has no icon channel for
gpui 0.3, so KDE resolves it via the `rustyview` app id and a `.desktop`
entry — install both once with:

```sh
mkdir -p ~/.local/share/applications
sed -e "s|^Exec=rustyview %F|Exec=$PWD/target/debug/rustyview %F|" \
    -e "s|^Icon=rustyview|Icon=$HOME/.local/share/icons/hicolor/256x256/apps/rustyview.png|" \
    assets/rustyview.desktop > ~/.local/share/applications/rustyview.desktop
for size in 16 22 24 32 48 64 96 128 256 512; do
    mkdir -p ~/.local/share/icons/hicolor/${size}x${size}/apps
    rsvg-convert -w "$size" -h "$size" assets/icon.svg \
        -o ~/.local/share/icons/hicolor/${size}x${size}/apps/rustyview.png
done
```

Without the `.desktop` entry, KDE shows its generic "unknown window" icon
instead.

## Architecture

| Module | Responsibility |
|---|---|
| `src/main.rs` | thin binary entry point |
| `src/lib.rs` | app wiring: actions, key bindings, window |
| `src/viewer.rs` | the window: toolbar, canvas, pills, info cards, menu, toast |
| `src/decode.rs` | file → `RenderImage` (rotation, flip, thumbnails, GIF/WebP/APNG/JPEG XL/HEIF-sequence animation frames, EXR display transform) as a gpui `Asset`, so decoding happens off the main thread and is cached |
| `src/cache.rs` | on-disk cache of decoded frames (`~/.cache/rustyview/`), keyed by file identity, size-capped with oldest-first eviction |
| `src/library.rs` | folder scan + sorted image list |
| `src/open_with.rs` | XDG desktop entries, MIME associations, icon theme lookup and launching for the Open With submenu |
| `src/exif.rs` | EXIF and file metadata for the info panel |
| `src/theme.rs` | light/dark color palettes |
| `src/settings.rs` | persisted preferences (`~/.config/rustyview/settings.json`) |
| `src/icons.rs` | inline SVG icon set, tinted per theme |
| `src/trash.rs` | FreeDesktop trash move/restore (for the Undo toast) |
| `src/wallpaper.rs` | KDE Plasma wallpaper via the `setWallpaper` D-Bus method (spawns `gdbus`) |

## Roadmap

0.4 is done — animated JPEG XL playback, HEIF sequences and CI
(fmt/clippy/tests on every push), on top of 0.3's PSD, APNG, DDS,
HEIC/HEIF, JPEG 2000 and OpenEXR (all pure-Rust decoders; crop-save
additionally writes HEIC and JPEG 2000).

## License

Apache-2.0

Third-party dependencies keep their own licenses — notably `rawler`
(camera RAW decoding) is LGPL-2.1.

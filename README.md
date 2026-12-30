# Rustyview

A pure-Rust image viewer inspired by [KDE's Gwenview](https://github.com/kde/gwenview),
built on [gpui](https://gpui.rs) — the GPU-accelerated UI framework from Zed.

No C++, no KDE Frameworks: decoding, rotation, thumbnails and metadata all run on
pure-Rust crates (`image`, `kamadak-exif`), rendered by a single Rust UI stack.

![Rustyview showing a folder of test images](docs/screenshot.png)

## Features (MVP)

- **Folder browsing** — sidebar with virtualized list, thumbnails and names;
  open a folder from the command line or with `Ctrl+O` (native file dialog)
- **Viewer canvas** — fit-to-window / actual size / continuous zoom (mouse wheel,
  `+`/`-`), pan by dragging, rotation in 90° steps, animated GIF playback
- **Navigation** — arrow keys / space / PageUp / PageDown, stops at the ends
- **Info panel** (`i`) — EXIF metadata: camera, lens, exposure time, aperture,
  ISO, focal length (+35 mm equiv.), date taken, GPS coordinates, …
- **Slideshow** (`s`) — advances every 5 seconds
- **Status bar** — file name, position in folder, dimensions, zoom, rotation
- **Formats** — JPEG, PNG, WebP (still), GIF (animated), BMP, TIFF, ICO, TGA,
  PNM/PBM/PPM/PGM, HDR, QOI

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
| `Ctrl+O` | open folder… |
| `Ctrl+Q` | quit |

## Build & run

```sh
cargo run -- /path/to/photos        # browse a folder
cargo run -- /path/to/photo.jpg     # open one image (its folder is browsed)
cargo test                          # headless key-binding / EXIF tests
```

Requires a Linux with Wayland or X11 and fontconfig; on other platforms the
`gpui_platform` features in `Cargo.toml` control the windowing backend.

## Architecture

| Module | Responsibility |
|---|---|
| `src/main.rs` | thin binary entry point |
| `src/lib.rs` | app wiring: actions, key bindings, menus, window |
| `src/viewer.rs` | the window: sidebar, canvas, info panel, status bar |
| `src/decode.rs` | file → `RenderImage` (rotation, thumbnails, GIF frames) as a gpui `Asset`, so decoding happens off the main thread and is cached |
| `src/library.rs` | folder scan + sorted image list |
| `src/exif.rs` | EXIF extraction and human-readable formatting |

## Roadmap (what Gwenview has that rustyview doesn't yet)

- AVIF / JPEG-XL decoding, animated WebP
- Honoring EXIF orientation on display
- On-disk thumbnail cache (thumbnails are re-decoded per session)
- File operations: rename, move, copy, delete
- Editing: crop, resize, rotate-and-save, set as wallpaper
- Zoom centered on the cursor, fullscreen mode, image collection view
- Natural (numeric-aware) filename sorting

## License

MIT
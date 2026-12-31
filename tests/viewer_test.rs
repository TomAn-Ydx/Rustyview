//! Headless tests: key bindings, action dispatch and view state.

use std::path::Path;

use gpui::{px, size, AppContext, TestAppContext};
use rustyview::decode::{DecodeRequest, ImageAsset};
use rustyview::viewer::{Viewer, Zoom};
use rustyview::RustyviewApp;

fn write_test_images(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let colors = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255]];
    for (index, color) in colors.iter().enumerate() {
        let image =
            image::ImageBuffer::from_pixel(8, 8, image::Rgba([color[0], color[1], color[2], 255]));
        let file = std::fs::File::create(dir.join(format!("image-{index}.png"))).unwrap();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::BufWriter::new(file), image::ImageFormat::Png)
            .unwrap();
    }
}

/// Point the settings file at a temp location so tests never touch (or are
/// affected by) the user's real config. Same value in every test: the env
/// var is process-wide and the tests run in parallel.
fn use_test_config() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("rustyview-test-config");
    std::env::set_var("RUSTYVIEW_CONFIG_DIR", &dir);
    // Headless runs never reach the network for update checks.
    std::env::set_var("RUSTYVIEW_NO_UPDATE_CHECK", "1");
    dir.join("settings.json")
}

#[gpui::test]
fn opens_a_single_image_file(cx: &mut TestAppContext) {
    use_test_config();
    let dir = std::env::temp_dir().join(format!("rustyview-test-file-{}", std::process::id()));
    write_test_images(&dir);

    let app = RustyviewApp::default();
    cx.update(|cx| app.register(cx));

    let mut viewer: Option<gpui::Entity<Viewer>> = None;
    let window = cx.open_window(size(px(800.0), px(600.0)), |_, cx| {
        viewer = Some(cx.entity());
        Viewer::new(Some(dir.join("image-2.png")), cx)
    });
    let viewer = viewer.unwrap();
    app.set_root_view(viewer.clone());
    // The folder scan runs in the background; let it finish first.
    cx.run_until_parked();

    // Opening a file selects it inside its containing folder.
    assert_eq!(
        cx.read_entity(&viewer, |viewer, _| {
            viewer.current().map(|entry| entry.file_name.to_string())
        }),
        Some("image-2.png".to_string())
    );
    assert_eq!(
        cx.read_entity(&viewer, |viewer, _| {
            viewer.library_folder().map(|folder| folder.ends_with(&dir))
        }),
        Some(true)
    );

    // Navigation works relative to that selection.
    cx.simulate_keystrokes(window.into(), "left");
    assert_eq!(
        cx.read_entity(&viewer, |viewer, _| {
            viewer.current().map(|entry| entry.file_name.to_string())
        }),
        Some("image-1.png".to_string())
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn exif_fields_are_extracted() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/exif_sample.jpg");
    let info = rustyview::exif::load_info(&fixture);
    let field = |label: &str| {
        info.exif_fields
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.clone())
    };

    assert_eq!(field("Camera make").as_deref(), Some("FixtureCam"));
    assert_eq!(field("Camera model").as_deref(), Some("FC-1"));
    assert_eq!(field("Exposure time").as_deref(), Some("1/125 s"));
    assert_eq!(field("Aperture").as_deref(), Some("ƒ/2.8"));
    assert_eq!(field("ISO").as_deref(), Some("100"));
    assert_eq!(field("Focal length").as_deref(), Some("5 mm"));
    assert!(info.file_size.is_some());
    assert!(info.modified.is_some());
}

/// EXIF must be extracted from every format that can carry it, and the row
/// list must stay free of duplicates (double ISO tags, repeated date stamps).
#[test]
fn exif_rows_are_unique_per_format() {
    let fixture = |name: &str| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    };

    for name in ["jpg", "png", "webp"] {
        let info = rustyview::exif::load_info(&fixture(&format!("exif_sample.{name}")));
        assert!(
            info.exif_fields
                .iter()
                .any(|(label, value)| label == "Camera make" && value == "FixtureCam"),
            "no EXIF extracted from {name}"
        );
        let mut seen = std::collections::HashSet::new();
        for (label, _) in &info.exif_fields {
            assert!(
                seen.insert(label.as_str()),
                "duplicate row {label:?} in {name}"
            );
        }
    }

    // The dupe fixture carries both ISO tags and DateTime == DateTimeOriginal.
    let info = rustyview::exif::load_info(&fixture("exif_dupes.jpg"));
    let iso: Vec<_> = info
        .exif_fields
        .iter()
        .filter(|(label, _)| label == "ISO")
        .collect();
    assert_eq!(iso.len(), 1, "both ISO tags should collapse to one row");
    assert_eq!(iso[0].1, "100");
    let dates: Vec<_> = info
        .exif_fields
        .iter()
        .filter(|(label, _)| label.starts_with("Date") || label == "Digitized")
        .collect();
    assert_eq!(dates.len(), 1, "repeated stamps should collapse to one row");
    assert_eq!(dates[0].1, "2022:11:06 12:00:00");
}

/// DPI comes from XResolution/YResolution + ResolutionUnit; transparency is
/// detected from actual decoded pixels (JPEGs never report it).
#[test]
fn dpi_and_transparency_detected() {
    let fixture = |name: &str| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    };

    // The PNG fixture records 300 dpi (inch unit) and has transparent pixels.
    let info = rustyview::exif::load_info(&fixture("exif_sample.png"));
    assert_eq!(info.dpi.as_deref(), Some("300"));
    assert!(info.transparent, "PNG fixture contains a transparent pixel");

    // The JPG fixture carries no resolution tags and no alpha channel.
    let info = rustyview::exif::load_info(&fixture("exif_sample.jpg"));
    assert!(!info.transparent, "JPEGs cannot be transparent");
}

#[test]
fn trash_move_and_restore_round_trip() {
    let dir = std::env::temp_dir().join(format!("rustyview-trash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Keep the test away from the user's real trash.
    std::env::set_var("RUSTYVIEW_TRASH_DIR", &dir);

    let file = dir.join("doomed.png");
    std::fs::write(&file, b"pixels").unwrap();

    let record = rustyview::trash::move_to_trash(&file).unwrap();
    assert!(
        !file.exists(),
        "file should be gone from its original place"
    );
    assert!(record.trashed.exists(), "file should live in the trash");
    assert!(record.info_file.exists(), "trashinfo sidecar should exist");

    rustyview::trash::restore(&record).unwrap();
    assert!(file.exists(), "restore should put the file back");
    assert_eq!(std::fs::read(&file).unwrap(), b"pixels");

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn neighbours_are_prefetched_into_the_asset_cache(cx: &mut TestAppContext) {
    use_test_config();
    let dir = std::env::temp_dir().join(format!("rustyview-test-prefetch-{}", std::process::id()));
    write_test_images(&dir);

    let app = RustyviewApp::default();
    cx.update(|cx| app.register(cx));

    let mut viewer: Option<gpui::Entity<Viewer>> = None;
    cx.open_window(size(px(800.0), px(600.0)), |_, cx| {
        viewer = Some(cx.entity());
        Viewer::new(Some(dir.clone()), cx)
    });
    let viewer = viewer.unwrap();
    app.set_root_view(viewer.clone());
    // Let the folder scan finish and the prefetch it triggers complete.
    cx.run_until_parked();

    // Opening the folder selects image-0; its right neighbour should
    // already be decoded into the asset cache, so navigating to it
    // renders at once instead of behind the loading spinner.
    let request = DecodeRequest {
        path: dir.join("image-1.png"),
        rotation: 0,
        flip_horizontal: false,
        flip_vertical: false,
        max_dimension: None,
        generation: 0,
    };
    let prefetched = cx.update(|app| app.has_asset::<ImageAsset>(&request));
    assert!(
        prefetched,
        "the next image should be prefetched into the asset cache"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn keyboard_navigation_and_panels(cx: &mut TestAppContext) {
    let config = use_test_config();
    // Seed persisted preferences so we can check they are restored on launch
    // and re-saved when toggled.
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "{\n  \"dark\": false,\n  \"show_info\": true\n}").unwrap();
    let dir = std::env::temp_dir().join(format!("rustyview-test-{}", std::process::id()));
    write_test_images(&dir);

    let app = RustyviewApp::default();
    cx.update(|cx| app.register(cx));

    let mut viewer: Option<gpui::Entity<Viewer>> = None;
    let window = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        viewer = Some(cx.entity());
        Viewer::new(Some(dir.clone()), cx)
    });
    let viewer = viewer.unwrap();
    app.set_root_view(viewer.clone());
    // The folder scan runs in the background; let it finish first.
    cx.run_until_parked();

    // Preferences from the settings file are restored on launch.
    let (info_at_start, dark_at_start) = cx.read_entity(&viewer, |viewer, _| {
        (viewer.info_visible(), viewer.dark_theme())
    });
    assert!(
        info_at_start,
        "show_info should be restored from the settings file"
    );
    assert!(
        !dark_at_start,
        "theme should be restored from the settings file"
    );

    let current_name = |cx: &mut TestAppContext| {
        cx.read_entity(&viewer, |viewer, _| {
            viewer.current().map(|entry| entry.file_name.to_string())
        })
    };

    // The first image is selected on open.
    assert_eq!(current_name(cx), Some("image-0.png".to_string()));

    // Arrow-key navigation.
    cx.simulate_keystrokes(window.into(), "right");
    assert_eq!(current_name(cx), Some("image-1.png".to_string()));

    cx.simulate_keystrokes(window.into(), "left left");
    assert_eq!(current_name(cx), Some("image-0.png".to_string()));

    // Navigation stops at the ends instead of wrapping.
    cx.simulate_keystrokes(window.into(), "left");
    assert_eq!(current_name(cx), Some("image-0.png".to_string()));

    // Info panel toggle, persisted to the settings file.
    cx.simulate_keystrokes(window.into(), "i");
    assert!(!cx.read_entity(&viewer, |viewer, _| viewer.info_visible()));
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("\"show_info\": false"),
        "closing the info panel should be saved to the settings file"
    );
    cx.simulate_keystrokes(window.into(), "i");
    assert!(cx.read_entity(&viewer, |viewer, _| viewer.info_visible()));

    // Theme toggle, persisted as well.
    cx.update_entity(&viewer, |viewer, cx| viewer.toggle_theme(cx));
    assert!(cx.read_entity(&viewer, |viewer, _| viewer.dark_theme()));
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("\"dark\": true"),
        "the theme choice should be saved to the settings file"
    );

    // Zoom and rotation.
    cx.simulate_keystrokes(window.into(), "=");
    assert!(matches!(
        cx.read_entity(&viewer, |viewer, _| viewer.zoom_mode()),
        Zoom::Level(_)
    ));

    cx.simulate_keystrokes(window.into(), "r");
    assert_eq!(cx.read_entity(&viewer, |viewer, _| viewer.rotation()), 90);

    cx.simulate_keystrokes(window.into(), "shift-r");
    assert_eq!(cx.read_entity(&viewer, |viewer, _| viewer.rotation()), 0);

    // Flip is menu-only, so drive it through the entity directly.
    cx.update_entity(&viewer, |viewer, cx| viewer.toggle_flip(cx));
    assert!(cx.read_entity(&viewer, |viewer, _| viewer.is_flipped()));
    cx.update_entity(&viewer, |viewer, cx| viewer.toggle_flip(cx));
    assert!(!cx.read_entity(&viewer, |viewer, _| viewer.is_flipped()));

    // Selecting through the sidebar list.
    cx.simulate_keystrokes(window.into(), "pagedown");
    assert_eq!(current_name(cx), Some("image-1.png".to_string()));

    std::fs::remove_dir_all(&dir).ok();
}

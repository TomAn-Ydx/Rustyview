//! Inline SVG icon set (lucide-style strokes), tinted per theme.
//!
//! Icons are generated as SVG markup and fed to gpui's [`gpui::svg`] element
//! via `svg().data(..)`, so they recolor with the theme without a sprite sheet.

/// Every icon we ship, by id.
pub const ICONS: [&str; 23] = [
    "folder",
    "folder-open",
    "scan",
    "crop",
    "info",
    "menu",
    "chevron-down",
    "chevron-up",
    "chevron-left",
    "chevron-right",
    "x",
    "rotate-ccw",
    "rotate-cw",
    "flip-horizontal",
    "copy",
    "trash",
    "maximize",
    "keyboard",
    "external-link",
    "zoom-in",
    "zoom-out",
    "sun",
    "moon",
];

/// Inner markup of each icon: a 24x24 stroke drawing.
fn paths(name: &str) -> &'static str {
    match name {
        "folder" => "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z",
        "folder-open" => "M6 14l1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.55 6a2 2 0 0 1-1.94 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2",
        "scan" => "M3 7V5a2 2 0 0 1 2-2h2 M17 3h2a2 2 0 0 1 2 2v2 M21 17v2a2 2 0 0 1-2 2h-2 M7 21H5a2 2 0 0 1-2-2v-2",
        "crop" => "M6 2v14a2 2 0 0 0 2 2h14 M18 22V8a2 2 0 0 0-2-2H2",
        "info" => "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z M12 16v-4 M12 8h.01",
        "menu" => "M4 6h16 M4 12h16 M4 18h16",
        "chevron-down" => "m6 9 6 6 6-6",
        "chevron-up" => "m18 15-6-6-6 6",
        "chevron-left" => "m15 18-6-6 6-6",
        "chevron-right" => "m9 18 6-6-6-6",
        "x" => "M18 6 6 18 M6 6l12 12",
        "rotate-ccw" => "M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8 M3 3v5h5",
        "rotate-cw" => "M21 12a9 9 0 1 1-9-9 9.75 9.75 0 0 1 6.74 2.74L21 8 M21 3v5h-5",
        "flip-horizontal" => "M8 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h3 M16 3h3a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-3 M12 20v2 M12 14v2 M12 8v2 M12 2v2",
        "copy" => "M8 8h14v14H8Z M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2",
        "trash" => "M3 6h18 M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6 M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2 M10 11v6 M14 11v6",
        "maximize" => "M8 3H5a2 2 0 0 0-2 2v3 M21 8V5a2 2 0 0 0-2-2h-3 M3 16v3a2 2 0 0 0 2 2h3 M16 21h3a2 2 0 0 0 2-2v-3",
        "keyboard" => "M2 4h20v16H2Z M6 8h.01 M10 8h.01 M14 8h.01 M18 8h.01 M8 12h.01 M12 12h.01 M16 12h.01 M7 16h10",
        "external-link" => "M15 3h6v6 M10 14 21 3 M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6",
        "zoom-in" => "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z M21 21l-4.3-4.3 M11 8v6 M8 11h6",
        "zoom-out" => "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z M21 21l-4.3-4.3 M8 11h6",
        "sun" => "M12 17a5 5 0 1 0 0-10 5 5 0 0 0 0 10Z M12 1v2 M12 21v2 M4.22 4.22l1.42 1.42 M18.36 18.36l1.42 1.42 M1 12h2 M21 12h2 M4.22 19.78l1.42-1.42 M18.36 5.64l1.42-1.42",
        "moon" => "M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z",
        _ => "",
    }
}

/// SVG document for `name`, stroked in `color`, rendered at `size` px.
pub fn svg(name: &str, color: u32, size: u32) -> String {
    format!(
        concat!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{size}\" height=\"{size}\" ",
            "viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#{color:06x}\" ",
            "stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
            "<path d=\"{paths}\"/></svg>"
        ),
        size = size,
        color = color,
        paths = paths(name),
    )
}
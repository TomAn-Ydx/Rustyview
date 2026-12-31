//! Inline SVG icon set (lucide-style strokes), tinted per theme.
//!
//! Icons are generated as SVG markup and fed to gpui's [`gpui::svg`] element
//! via `svg().data(..)`, so they recolor with the theme without a sprite sheet.

/// Every icon we ship, by id.
pub const ICONS: [&str; 30] = [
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
    "flip-vertical",
    "copy",
    "trash",
    "maximize",
    "keyboard",
    "external-link",
    "zoom-in",
    "zoom-out",
    "sun",
    "moon",
    "image-landscape",
    "image-portrait",
    "save",
    "check",
    "app-window",
    "refresh-cw",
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
        "flip-vertical" => "M3 8V5a2 2 0 0 1 2-2h3 M21 8V5a2 2 0 0 0-2-2h-3 M3 16v3a2 2 0 0 0 2 2h3 M21 16v3a2 2 0 0 1-2 2h-3 M20 12h2 M14 12h2 M8 12h2 M2 12h2",
        "copy" => "M8 8h14v14H8Z M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2",
        "trash" => "M3 6h18 M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6 M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2 M10 11v6 M14 11v6",
        "maximize" => "M8 3H5a2 2 0 0 0-2 2v3 M21 8V5a2 2 0 0 0-2-2h-3 M3 16v3a2 2 0 0 0 2 2h3 M16 21h3a2 2 0 0 0 2-2v-3",
        "keyboard" => "M2 4h20v16H2Z M6 8h.01 M10 8h.01 M14 8h.01 M18 8h.01 M8 12h.01 M12 12h.01 M16 12h.01 M7 16h10",
        "external-link" => "M15 3h6v6 M10 14 21 3 M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6",
        "zoom-in" => "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z M21 21l-4.3-4.3 M11 8v6 M8 11h6",
        "zoom-out" => "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z M21 21l-4.3-4.3 M8 11h6",
        "sun" => "M12 17a5 5 0 1 0 0-10 5 5 0 0 0 0 10Z M12 1v2 M12 21v2 M4.22 4.22l1.42 1.42 M18.36 18.36l1.42 1.42 M1 12h2 M21 12h2 M4.22 19.78l1.42-1.42 M18.36 5.64l1.42-1.42",
        "moon" => "M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z",
        "image-landscape" => "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z M9 7a2 2 0 1 1 0 4 2 2 0 1 1 0-4 M21 15l-3.1-3.1a2 2 0 0 0-2.8 0L6 21",
        "image-portrait" => "M7 3h10a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z M12 6.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 1 1 0-5 M7.5 18a4.5 4.5 0 0 1 9 0",
        "save" => "M15.2 3a2 2 0 0 1 1.4.6l3.8 3.8a2 2 0 0 1 .6 1.4V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z M17 21v-7a1 1 0 0 0-1-1H8a1 1 0 0 0-1 1v7 M7 3v4a1 1 0 0 0 1 1h7",
        "check" => "M20 6 9 17l-5-5",
        "app-window" => "M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Z M10 4v4 M2 8h20 M6 4v4",
        "refresh-cw" => "M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8 M21 3v5h-5 M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16 M8 16H3v5",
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

/// A rounded frame icon centred in the 24px viewBox whose width:height is
/// `aspect`; the "free" ratio button draws it dashed.
pub fn frame_svg(aspect: f32, color: u32, size: u32, dashed: bool) -> String {
    let max = 16.0;
    let (w, h) = if aspect >= 1.0 {
        (max, (max / aspect).clamp(4.0, max))
    } else {
        ((max * aspect).clamp(4.0, max), max)
    };
    let x0 = (24.0 - w) / 2.0;
    let y0 = (24.0 - h) / 2.0;
    let r = 2.0;
    let d = format!(
        "M{x0} {y0} h{a} a{r} {r} 0 0 1 {r} {r} v{b} a{r} {r} 0 0 1 -{r} {r} h-{c} a{r} {r} 0 0 1 -{r} -{r} v-{d} a{r} {r} 0 0 1 {r} -{r} Z",
        a = w - 2.0 * r,
        b = h - 2.0 * r,
        c = w - 2.0 * r,
        d = h - 2.0 * r,
    );
    let dash = if dashed {
        " stroke-dasharray=\"3 3\""
    } else {
        ""
    };
    format!(
        concat!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{size}\" height=\"{size}\" ",
            "viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#{color:06x}\" ",
            "stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">",
            "<path{dash} d=\"{d}\"/></svg>"
        ),
        size = size,
        color = color,
        dash = dash,
        d = d,
    )
}

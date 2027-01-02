//! Light and dark color palettes for the Task Manager interface,
//! matched to the Windows 11 Task Manager look.

pub struct Theme {
    pub dark: bool,

    /// Window background: titlebar and side panels.
    pub window_bg: u32,
    /// Main content area background.
    pub content_bg: u32,
    /// Sidebar background.
    pub sidebar_bg: u32,
    /// Card/panel background for graphs and info boxes.
    pub card_bg: u32,
    pub card_border: u32,
    /// Hover background for sidebar items and buttons.
    pub hover: u32,
    /// Background of a selected/active sidebar item.
    pub active: u32,
    /// Accent color for selection indicator.
    pub accent: u32,

    pub text: u32,
    pub text_muted: u32,
    pub text_faint: u32,

    /// Graph line color (CPU blue, etc.)
    pub graph_cpu: u32,
    pub graph_memory: u32,
    pub graph_disk: u32,
    pub graph_wifi: u32,
    pub graph_gpu: u32,
    /// Graph fill/area color.
    pub graph_fill: u32,
    /// Graph grid lines.
    pub graph_grid: u32,

    pub divider: u32,
}

impl Theme {
    pub const LIGHT: Theme = Theme {
        dark: false,
        window_bg: 0xf3f3f3,
        content_bg: 0xffffff,
        sidebar_bg: 0xf9f9f9,
        card_bg: 0xffffff,
        card_border: 0xe5e5e5,
        hover: 0xf0f0f0,
        active: 0xe8e8e8,
        accent: 0x0078d4,

        text: 0x1a1a1a,
        text_muted: 0x6e6e6e,
        text_faint: 0xa0a0a0,

        graph_cpu: 0x0078d4,
        graph_memory: 0x605e5c,
        graph_disk: 0x107c10,
        graph_wifi: 0x8661c5,
        graph_gpu: 0xca5010,
        graph_fill: 0x0078d4,
        graph_grid: 0xe8e8e8,

        divider: 0xe5e5e5,
    };

    pub const DARK: Theme = Theme {
        dark: true,
        window_bg: 0x202020,
        content_bg: 0x2b2b2b,
        sidebar_bg: 0x272727,
        card_bg: 0x2b2b2b,
        card_border: 0x3d3d3d,
        hover: 0x3a3a3a,
        active: 0x404040,
        accent: 0x4cc2ff,

        text: 0xffffff,
        text_muted: 0xa0a0a0,
        text_faint: 0x606060,

        graph_cpu: 0x4cc2ff,
        graph_memory: 0xa0a0a0,
        graph_disk: 0x6ccb5f,
        graph_wifi: 0xb39ddb,
        graph_gpu: 0xff8a65,
        graph_fill: 0x4cc2ff,
        graph_grid: 0x3d3d3d,

        divider: 0x3d3d3d,
    };

    pub fn current(dark: bool) -> &'static Theme {
        if dark {
            &Theme::DARK
        } else {
            &Theme::LIGHT
        }
    }
}

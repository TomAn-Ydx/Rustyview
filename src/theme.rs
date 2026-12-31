//! Light and dark color palettes, matched to the GUI mockup.

pub struct Theme {
    pub dark: bool,

    /// Window background: titlebar and side panels.
    pub window_bg: u32,
    /// Area behind the image canvas.
    pub canvas_bg: u32,
    /// Background of the info cards and floating pills.
    pub card_bg: u32,
    pub card_border: u32,
    /// Background of the hamburger menu popover.
    pub menu_bg: u32,
    pub menu_hover: u32,
    /// Hover background for icon buttons and list rows.
    pub hover: u32,
    /// Background of a pressed/active icon button.
    pub active: u32,

    pub text: u32,
    pub text_muted: u32,
    /// Faintest ink, for disabled controls.
    pub text_faint: u32,
    /// Accent used for the toast action button.
    pub accent: u32,
    pub accent_text: u32,
    /// Destructive action (e.g. "Discard" in the crop confirmation).
    pub danger_bg: u32,
    pub danger_text: u32,

    pub divider: u32,
    pub scrim: u32,
}

impl Theme {
    pub const LIGHT: Theme = Theme {
        dark: false,
        window_bg: 0xf0f1f3,
        canvas_bg: 0xf7f7f8,
        card_bg: 0xffffff,
        card_border: 0xe2e3e5,
        menu_bg: 0xfbfbfc,
        menu_hover: 0xe8e9eb,
        hover: 0xe2e3e6,
        active: 0xd9dadd,
        text: 0x1c1d1f,
        text_muted: 0x6e7076,
        text_faint: 0xb0b2b7,
        accent: 0x3d5a80,
        accent_text: 0xffffff,
        danger_bg: 0xf7e0e0,
        danger_text: 0xd0342c,
        divider: 0xe8e9eb,
        scrim: 0x000000,
    };

    pub const DARK: Theme = Theme {
        dark: true,
        window_bg: 0x26262a,
        canvas_bg: 0x1a1a1e,
        card_bg: 0x2d2d32,
        card_border: 0x3d3d44,
        menu_bg: 0x303036,
        menu_hover: 0x3c3c43,
        hover: 0x38383e,
        active: 0x43434a,
        text: 0xe7e7ea,
        text_muted: 0x9c9ca4,
        text_faint: 0x5a5a61,
        accent: 0x557799,
        accent_text: 0xffffff,
        danger_bg: 0x45282c,
        danger_text: 0xe06c75,
        divider: 0x3a3a41,
        scrim: 0x000000,
    };

    pub fn current(dark: bool) -> &'static Theme {
        if dark {
            &Theme::DARK
        } else {
            &Theme::LIGHT
        }
    }

    /// Scrim opacity behind modal dialogs.
    pub fn scrim_opacity(&self) -> f32 {
        if self.dark {
            0.55
        } else {
            0.35
        }
    }
}

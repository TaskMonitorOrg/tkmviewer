// SPDX-License-Identifier: GPL-3.0-or-later

//! Color themes: hardcoded palettes the user can pick in the settings window
//! instead of the native look.
//!
//! [`ColorTheme::Native`] (the default) keeps the per-platform look from
//! [`super::platform`] untouched. Every other theme is a dark [`Palette`]
//! that replaces the surface, text, accent and status colors of
//! [`super::widgets::color`]; [`super::platform::apply_theme`] rebuilds the
//! egui `Visuals` from it, so panels, windows, widgets and chart series all
//! change together and at once. Fonts, sizes and corner radii stay native.
//!
//! # See also
//!
//! - Gruvbox: <https://github.com/morhetz/gruvbox>
//! - Dracula: <https://draculatheme.com/contribute>
//! - Nord: <https://www.nordtheme.com/docs/colors-and-palettes>
//! - Monokai (Wimer Hazenberg's original TextMate theme): <https://monokai.nl>

/// Theme choice in the settings window.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, serde::Serialize, serde::Deserialize)]
pub enum ColorTheme {
    /// The host platform's own look, light or dark (see `AppTheme`).
    #[default]
    Native,
    /// Gruvbox dark (medium contrast).
    Gruvbox,
    /// Dracula.
    Dracula,
    /// Nord.
    Nord,
    /// Monokai.
    Monokai,
}

impl ColorTheme {
    /// Every choice, in the order the settings window lists them.
    pub const ALL: [ColorTheme; 5] = [ColorTheme::Native, ColorTheme::Gruvbox, ColorTheme::Dracula, ColorTheme::Nord, ColorTheme::Monokai];

    /// Text shown in the settings window.
    pub fn label(self) -> &'static str {
        match self {
            ColorTheme::Native => "Native",
            ColorTheme::Gruvbox => "Gruvbox",
            ColorTheme::Dracula => "Dracula",
            ColorTheme::Nord => "Nord",
            ColorTheme::Monokai => "Monokai",
        }
    }

    /// The theme's palette; `None` for [`ColorTheme::Native`].
    pub fn palette(self) -> Option<&'static Palette> {
        match self {
            ColorTheme::Native => None,
            ColorTheme::Gruvbox => Some(&GRUVBOX),
            ColorTheme::Dracula => Some(&DRACULA),
            ColorTheme::Nord => Some(&NORD),
            ColorTheme::Monokai => Some(&MONOKAI),
        }
    }

    /// Position in [`Self::ALL`].
    pub fn index(self) -> u8 {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as u8
    }

    /// The theme at `i` in [`Self::ALL`]; out of range gives `Native`.
    pub fn from_index(i: u8) -> Self {
        Self::ALL.get(i as usize).copied().unwrap_or_default()
    }

    /// Parses a name such as `gruvbox` (any case), for the
    /// `TKMVIEWER_COLOR_THEME` override.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.label().eq_ignore_ascii_case(name.trim()))
    }
}

/// The colors of one theme, as `0xRRGGBB`.
///
/// Status colors double as chart series colors (see
/// `widgets::color::series`), so they come from the theme's accent set.
#[derive(Debug)]
pub struct Palette {
    /// Window and main panel background.
    pub bg: u32,
    /// Box (card), header bar and dialog background.
    pub card: u32,
    /// Box, window and separator borders.
    pub border: u32,
    /// Button and combo box fills: inactive, hovered, pressed.
    pub widget: [u32; 3],
    /// Text field and table stripe background (darkest).
    pub extreme: u32,
    /// Unfilled part of meter bars.
    pub track: u32,
    /// Primary text.
    pub text: u32,
    /// Secondary text.
    pub dim: u32,
    /// Selection, headings, links and the text cursor.
    pub accent: u32,
    /// Green.
    pub green: u32,
    /// Yellow.
    pub yellow: u32,
    /// Red.
    pub red: u32,
    /// Blue.
    pub blue: u32,
    /// Purple.
    pub purple: u32,
    /// Orange.
    pub orange: u32,
    /// Cyan.
    pub cyan: u32,
    /// Pink (or the theme's nearest extra hue).
    pub pink: u32,
}

/// Gruvbox dark, medium contrast: bg0 window, bg0_s cards, bright accents.
pub static GRUVBOX: Palette = Palette {
    bg: 0x282828,
    card: 0x32302f,
    border: 0x504945,
    widget: [0x3c3836, 0x504945, 0x665c54],
    extreme: 0x1d2021,
    track: 0x3c3836,
    text: 0xebdbb2,
    dim: 0xa89984,
    accent: 0xfe8019,
    green: 0xb8bb26,
    yellow: 0xfabd2f,
    red: 0xfb4934,
    blue: 0x83a598,
    purple: 0xb16286,
    orange: 0xfe8019,
    cyan: 0x8ec07c,
    pink: 0xd3869b,
};

/// Dracula: the darker sidebar shade for the window, Background for cards,
/// Current Line for borders and buttons.
pub static DRACULA: Palette = Palette {
    bg: 0x21222c,
    card: 0x282a36,
    border: 0x44475a,
    widget: [0x343746, 0x44475a, 0x565a70],
    extreme: 0x191a21,
    track: 0x44475a,
    text: 0xf8f8f2,
    // Comment (#6272a4) lightened so small captions stay readable.
    dim: 0x9ea8d0,
    accent: 0xbd93f9,
    green: 0x50fa7b,
    yellow: 0xf1fa8c,
    red: 0xff5555,
    // Dracula has no blue; its comment color stands in.
    blue: 0x6272a4,
    purple: 0xbd93f9,
    orange: 0xffb86c,
    cyan: 0x8be9fd,
    pink: 0xff79c6,
};

/// Nord: Polar Night surfaces, Snow Storm text, Frost accent, Aurora status.
pub static NORD: Palette = Palette {
    bg: 0x2e3440,
    card: 0x3b4252,
    border: 0x4c566a,
    widget: [0x434c5e, 0x4c566a, 0x5a657b],
    extreme: 0x272c36,
    track: 0x434c5e,
    text: 0xeceff4,
    dim: 0xb0b8c6,
    accent: 0x88c0d0,
    green: 0xa3be8c,
    yellow: 0xebcb8b,
    red: 0xbf616a,
    blue: 0x81a1c1,
    purple: 0xb48ead,
    orange: 0xd08770,
    cyan: 0x8fbcbb,
    // Nord has no pink; the deep Frost blue (nord10) keeps series apart.
    pink: 0x5e81ac,
};

/// Monokai: the classic editor background for cards, a darker window.
pub static MONOKAI: Palette = Palette {
    bg: 0x1e1f1c,
    card: 0x272822,
    border: 0x49483e,
    widget: [0x3e3d32, 0x49483e, 0x5b5a4c],
    extreme: 0x1a1a17,
    track: 0x3e3d32,
    text: 0xf8f8f2,
    dim: 0xa59f85,
    accent: 0x66d9ef,
    green: 0xa6e22e,
    yellow: 0xe6db74,
    red: 0xf92672,
    blue: 0x66d9ef,
    purple: 0xae81ff,
    orange: 0xfd971f,
    // Monokai's blue is already a cyan; these two come from the terminal
    // ports' bright cyan and magenta so eight series stay apart.
    cyan: 0xa1efe4,
    pink: 0xfd5ff0,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance of `0xRRGGBB`.
    fn luminance(c: u32) -> f64 {
        let ch = |v: u32| {
            let s = (v & 0xff) as f64 / 255.0;
            if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(c >> 16) + 0.7152 * ch(c >> 8) + 0.0722 * ch(c)
    }

    /// WCAG contrast ratio between two colors.
    fn contrast(a: u32, b: u32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn names_round_trip() {
        for t in ColorTheme::ALL {
            assert_eq!(ColorTheme::from_index(t.index()), t);
            assert_eq!(ColorTheme::from_name(&t.label().to_uppercase()), Some(t));
        }
        assert_eq!(ColorTheme::from_index(200), ColorTheme::Native);
        assert_eq!(ColorTheme::from_name("solarized"), None);
        assert!(ColorTheme::Native.palette().is_none());
    }

    #[test]
    fn text_is_readable_on_every_surface() {
        for t in ColorTheme::ALL {
            let Some(p) = t.palette() else { continue };
            for bg in [p.bg, p.card, p.widget[0], p.extreme] {
                assert!(contrast(p.text, bg) >= 7.0, "{t:?} text on {bg:06x}");
            }
            // Captions sit on panels and cards, not on buttons.
            for bg in [p.bg, p.card, p.extreme] {
                assert!(contrast(p.dim, bg) >= 4.5, "{t:?} dim text on {bg:06x}");
            }
            assert!(contrast(p.accent, p.card) >= 4.5, "{t:?} accent headings");
        }
    }
}

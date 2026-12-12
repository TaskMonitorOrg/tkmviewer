// SPDX-License-Identifier: GPL-3.0-or-later

//! Native look per platform (macOS, Windows, Linux on Wayland or X11):
//! window options, the system UI and monospace fonts, the OS accent color,
//! light/dark following the OS, and widget metrics close to each platform's
//! own toolkit (AppKit, WinUI 3 / Fluent, libadwaita).
//!
//! # Usage
//!
//! `main` passes [`native_options`] to `eframe::run_native`; [`crate::ui::TkmApp::new`]
//! calls [`setup`] once and then [`apply_theme`] with the saved theme; every
//! frame calls [`sync_theme`]. A color theme ([`super::themes`]) swaps the
//! colors but keeps the native fonts and metrics.
//!
//! # See also
//!
//! - Apple Human Interface Guidelines: <https://developer.apple.com/design/human-interface-guidelines>
//! - Fluent 2 / WinUI 3 design: <https://fluent2.microsoft.design>
//! - GNOME Human Interface Guidelines (libadwaita): <https://developer.gnome.org/hig/>
//! - fontique system font lookup: <https://docs.rs/fontique>

use std::process::Command;
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme, Visuals};

use super::themes::ColorTheme;
use super::widgets::color;

/// Application id in reverse-domain form: the Flatpak id, the macOS bundle
/// identifier, the Wayland `app_id` and the X11 window class. It must match
/// the desktop file name (`packaging/linux/ro.tribootech.taskmonitor.viewer.desktop`)
/// so the compositor shows the right name and icon. eframe also names the
/// folder of the saved window state after it.
pub const APP_ID: &str = "ro.tribootech.taskmonitor.viewer";

/// Host platform families with their own look.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    /// macOS (AppKit look).
    MacOs,
    /// Windows 10/11 (Fluent look).
    Windows,
    /// Linux and other Unix systems (libadwaita look).
    Linux,
}

/// The platform this binary was built for, fixed at compile time.
pub const OS: Os = if cfg!(target_os = "macos") {
    Os::MacOs
} else if cfg!(target_os = "windows") {
    Os::Windows
} else {
    Os::Linux
};

/// True where the app draws its own window decorations: a libadwaita-style
/// header bar on Linux ([`crate::ui::headerbar`]). TKMVIEWER_HEADERBAR=0
/// gives the window manager's title bar back; =1 turns it on elsewhere too
/// (screenshots, testing).
pub fn client_decorations() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("TKMVIEWER_HEADERBAR").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => OS == Os::Linux,
    })
}

/// True for the macOS unified title bar, where the traffic lights sit on
/// top of the app's top bar.
fn macos_titlebar() -> bool {
    OS == Os::MacOs && !client_decorations()
}

/// Width kept free at the left of the top bar for the macOS traffic lights,
/// which sit on top of the content (unified title bar).
pub fn titlebar_inset() -> f32 {
    if macos_titlebar() { 72.0 } else { 0.0 }
}

/// True where the app draws into the title bar: the macOS unified title bar
/// or the Linux header bar. The top bar moves the window there.
pub fn unified_titlebar() -> bool {
    OS == Os::MacOs || client_decorations()
}

/// eframe options for the host platform.
pub fn native_options() -> eframe::NativeOptions {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("TkmViewer")
        .with_app_id(APP_ID)
        .with_icon(Arc::new(icon()))
        .with_inner_size([1360.0, 880.0])
        .with_min_inner_size([900.0, 600.0]);
    if client_decorations() {
        // The app draws the header bar, rounded corners and border itself.
        viewport = viewport.with_decorations(false).with_transparent(true);
    } else if macos_titlebar() {
        // Unified title bar like Finder or Activity Monitor: the tab bar sits
        // in the title bar area next to the traffic lights.
        viewport = viewport
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false);
    }
    eframe::NativeOptions {
        viewport,
        // wgpu draws through Metal, Direct3D 12 or Vulkan: each OS's own API.
        renderer: eframe::Renderer::Wgpu,
        // Reopen where the user left the window, at the size they chose.
        persist_window: true,
        centered: true,
        // Glyphs our fonts lack (CJK process names, symbols) come from the OS.
        system_font_fallback: true,
        // Screenshot tours keep their state apart from the user's settings.
        persistence_path: std::env::var_os("TKMVIEWER_SNAPSHOT_DIR").map(|d| std::path::PathBuf::from(d).join("state.ron")),
        ..Default::default()
    }
}

/// One-time setup on the egui context: fonts, sizes, both themes' visuals,
/// and following the OS light/dark setting.
pub fn setup(ctx: &egui::Context) {
    install_fonts(ctx);
    let accent = accent();
    if let Some(a) = accent {
        log::info!("OS accent color #{:02x}{:02x}{:02x}", a.r(), a.g(), a.b());
    }
    color::set_accent(accent);
    let (dark, light) = surfaces();
    color::set_surfaces(dark, light);
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            color::set_dark(theme == Theme::Dark);
            style.visuals = visuals(theme);
            style.text_styles = text_styles();
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = match OS {
                Os::MacOs => egui::vec2(8.0, 3.0),
                Os::Windows => egui::vec2(11.0, 4.0),
                Os::Linux => egui::vec2(10.0, 4.0),
            };
            style.spacing.interact_size.y = match OS {
                Os::MacOs => 22.0,
                _ => 26.0,
            };
            style.spacing.combo_height = 300.0;
            style.interaction.selectable_labels = false;
        });
    }
    apply_theme(ctx, egui::ThemePreference::System, ColorTheme::Native);
}

/// Switches the theme and color theme, at once and without a restart.
///
/// Color themes are dark: with one active, `pref` is ignored. The visuals
/// of both egui themes are rebuilt from the new palette, so every panel,
/// window and widget changes on the next frame. TKMVIEWER_THEME=light|dark
/// and TKMVIEWER_COLOR_THEME=native|gruvbox|dracula|nord|monokai override
/// the choices (screenshots, testing).
///
/// # Arguments
///
/// * `ctx` - egui context.
/// * `pref` - System, Light or Dark (see [`crate::ui::AppTheme`]).
/// * `theme` - Native or one of the hardcoded color themes.
pub fn apply_theme(ctx: &egui::Context, pref: egui::ThemePreference, theme: ColorTheme) {
    let theme = std::env::var("TKMVIEWER_COLOR_THEME").ok().and_then(|n| ColorTheme::from_name(&n)).unwrap_or(theme);
    color::set_theme(theme);
    for t in [Theme::Dark, Theme::Light] {
        color::set_dark(t == Theme::Dark);
        ctx.style_mut_of(t, |style| style.visuals = visuals(t));
    }
    let pref = match std::env::var("TKMVIEWER_THEME").as_deref() {
        _ if theme.palette().is_some() => egui::ThemePreference::Dark,
        Ok("light") => egui::ThemePreference::Light,
        Ok("dark") => egui::ThemePreference::Dark,
        _ => pref,
    };
    ctx.set_theme(pref);
    sync_theme(ctx);
}

/// Call every frame: keeps the palette in step with the active theme.
pub fn sync_theme(ctx: &egui::Context) {
    color::set_dark(ctx.theme() == Theme::Dark);
}

/// Widget visuals for one theme: accent-colored selection and hyperlinks,
/// platform corner radii and surface colors ([`surfaces`]), and subtle
/// borders. With a color theme active, the surfaces, widget fills and text
/// come from its palette instead.
///
/// # Arguments
///
/// * `theme` - dark or light.
fn visuals(theme: Theme) -> Visuals {
    let dark = theme == Theme::Dark;
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let palette = color::palette();
    let rgb = |c: u32| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let accent = color::accent();
    let radius = match OS {
        Os::MacOs => 6,
        Os::Windows => 4,
        Os::Linux => 6,
    };
    v.panel_fill = color::bg();
    v.window_fill = color::panel_bg();
    v.faint_bg_color = if dark { Color32::from_white_alpha(6) } else { Color32::from_black_alpha(8) };
    v.extreme_bg_color = match palette {
        Some(p) => rgb(p.extreme),
        None if dark => Color32::from_gray(0x16),
        None => Color32::WHITE,
    };
    v.override_text_color = None;
    v.hyperlink_color = color::accent_text();
    // Theme accents are lighter than OS accents, so they get a softer fill.
    v.selection.bg_fill = accent.gamma_multiply(if palette.is_some() { 0.4 } else if dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(
        1.0,
        match palette {
            Some(_) => color::title(),
            None if dark => Color32::WHITE,
            None => Color32::BLACK,
        },
    );
    if palette.is_some() {
        v.warn_fg_color = color::orange();
        v.error_fg_color = color::red();
    }
    v.window_corner_radius = CornerRadius::same(if OS == Os::Windows { 8 } else { 10 });
    v.menu_corner_radius = CornerRadius::same(if OS == Os::Windows { 8 } else { 6 });
    v.window_stroke = Stroke::new(1.0, color::border());
    v.text_cursor.stroke = Stroke::new(2.0, accent);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;

    let text = color::title();
    let w = &mut v.widgets;
    for (wv, strength) in [(&mut w.inactive, 0usize), (&mut w.hovered, 1), (&mut w.active, 2), (&mut w.open, 1)] {
        wv.corner_radius = CornerRadius::same(radius);
        wv.fg_stroke = Stroke::new(1.0, text);
        let fill = match palette {
            Some(p) => rgb(p.widget[strength]),
            None => {
                let (base, step): (i32, i32) = if dark { (0x3a, 0x0a) } else { (0xff, -0x0c) };
                Color32::from_gray((base + step * strength as i32).clamp(0, 255) as u8)
            }
        };
        wv.weak_bg_fill = fill;
        wv.bg_fill = fill;
        wv.bg_stroke = Stroke::new(
            1.0,
            match palette {
                Some(_) => color::border(),
                None if dark => Color32::from_gray(0x50),
                None => Color32::from_gray(0xc8),
            },
        );
        wv.expansion = 0.0;
    }
    w.noninteractive.corner_radius = CornerRadius::same(radius);
    w.noninteractive.fg_stroke = Stroke::new(1.0, text);
    w.noninteractive.bg_stroke = Stroke::new(1.0, color::border());
    w.noninteractive.bg_fill = color::bg();
    w.noninteractive.weak_bg_fill = color::bg();
    v
}

/// `[window, card, border]` for dark and light, after each platform's
/// default window and grouped-content backgrounds.
fn surfaces() -> ([Color32; 3], [Color32; 3]) {
    let g = Color32::from_rgb;
    match OS {
        // NSColor.windowBackgroundColor / controlBackgroundColor / separatorColor.
        Os::MacOs => ([g(0x1e, 0x1e, 0x1e), g(0x28, 0x28, 0x28), g(0x3d, 0x3d, 0x3d)], [g(0xec, 0xec, 0xec), g(0xf7, 0xf7, 0xf7), g(0xd5, 0xd5, 0xd5)]),
        // WinUI 3: Mica fallback / card background / card stroke.
        Os::Windows => ([g(0x20, 0x20, 0x20), g(0x2b, 0x2b, 0x2b), g(0x3a, 0x3a, 0x3a)], [g(0xf3, 0xf3, 0xf3), g(0xfb, 0xfb, 0xfb), g(0xe5, 0xe5, 0xe5)]),
        // libadwaita: window_bg / card_bg / borders.
        Os::Linux => ([g(0x22, 0x22, 0x26), g(0x2e, 0x2e, 0x32), g(0x3c, 0x3c, 0x42)], [g(0xfa, 0xfa, 0xfb), g(0xff, 0xff, 0xff), g(0xdd, 0xdd, 0xe0)]),
    }
}

/// Body text sizes in points: 13 on macOS, 14 on Windows (Segoe UI body),
/// 14.5 on Linux (11 pt at 96 dpi, the GNOME default).
fn text_styles() -> std::collections::BTreeMap<TextStyle, FontId> {
    let body: f32 = match OS {
        Os::MacOs => 13.0,
        Os::Windows => 14.0,
        Os::Linux => 14.5,
    };
    [
        (TextStyle::Small, FontId::proportional(body - 2.0)),
        (TextStyle::Body, FontId::proportional(body)),
        (TextStyle::Button, FontId::proportional(body)),
        (TextStyle::Heading, FontId::proportional(body + 5.0)),
        (TextStyle::Monospace, FontId::monospace(body - 0.5)),
    ]
    .into()
}

/// Puts the OS UI font and monospace font in front of egui's own fonts, which
/// stay as fallbacks.
fn install_fonts(ctx: &egui::Context) {
    use fontique::{Collection, CollectionOptions, GenericFamily};
    let mut fonts = FontDefinitions::default();
    let mut coll = Collection::new(CollectionOptions { shared: false, system_fonts: true });
    for (generic, family, key) in [
        (GenericFamily::SystemUi, FontFamily::Proportional, "system-ui"),
        (GenericFamily::Monospace, FontFamily::Monospace, "system-mono"),
    ] {
        // Named families first: the generic monospace on macOS is Courier,
        // while Terminal and Xcode use SF Mono / Menlo.
        let preferred: &[&str] = match (generic, OS) {
            (GenericFamily::Monospace, Os::MacOs) => &["SF Mono", ".SF NS Mono", "Menlo"],
            (GenericFamily::Monospace, Os::Windows) => &["Cascadia Mono", "Consolas"],
            (GenericFamily::SystemUi, Os::Windows) => &["Segoe UI Variable Text", "Segoe UI"],
            _ => &[],
        };
        let mut fams: Vec<_> = preferred.iter().filter_map(|n| coll.family_by_name(n)).collect();
        let generic_ids: Vec<_> = coll.generic_families(generic).collect();
        fams.extend(generic_ids.into_iter().filter_map(|id| coll.family(id)));
        let found = fams.into_iter().find_map(|fam| {
            // Upright face closest to regular weight. Some italic files report
            // a normal style (SFNSMonoItalic.ttf), so the file name is checked too.
            let upright = |f: &&fontique::FontInfo| {
                let italic_file = match &f.source().kind {
                    fontique::SourceKind::Path(p) => {
                        let n = p.to_string_lossy().to_lowercase();
                        n.contains("italic") || n.contains("oblique")
                    }
                    _ => false,
                };
                f.style() == fontique::FontStyle::Normal && !italic_file
            };
            let font = fam
                .fonts()
                .iter()
                .filter(upright)
                .min_by(|a, b| (a.weight().value() - 400.0).abs().total_cmp(&(b.weight().value() - 400.0).abs()))?
                .clone();
            let blob = font.load(None)?;
            Some((fam.name().to_string(), font.index(), blob.data().to_vec()))
        });
        match found {
            Some((name, index, data)) => {
                log::info!("{key} font: {name}");
                let mut fd = FontData::from_owned(data);
                fd.index = index;
                fonts.font_data.insert(key.into(), Arc::new(fd));
                fonts.families.entry(family).or_default().insert(0, key.into());
            }
            None => log::info!("no system {key} font found; using egui's"),
        }
    }
    ctx.set_fonts(fonts);
}

/// The accent color the user picked in the OS settings, if it can be read.
pub fn accent() -> Option<Color32> {
    match OS {
        Os::MacOs => macos_accent(),
        Os::Windows => windows_accent(),
        Os::Linux => linux_accent(),
    }
}

/// Runs a command and returns its trimmed standard output.
///
/// On Windows the child gets `CREATE_NO_WINDOW` so no console flashes up.
///
/// # Returns
///
/// `None` when the command cannot start or exits with an error.
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let out = c.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `defaults read -g AppleAccentColor`: absent means the default blue.
///
/// The values are -1 graphite, 0 red, 1 orange, 2 yellow, 3 green, 5 purple
/// and 6 pink; the colors are the macOS system colors.
fn macos_accent() -> Option<Color32> {
    let g = Color32::from_rgb;
    let v = run("defaults", &["read", "-g", "AppleAccentColor"]).and_then(|s| s.parse::<i32>().ok());
    Some(match v {
        Some(-1) => g(0x8c, 0x8c, 0x8c),
        Some(0) => g(0xff, 0x52, 0x57),
        Some(1) => g(0xf7, 0x82, 0x1b),
        Some(2) => g(0xff, 0xc6, 0x00),
        Some(3) => g(0x62, 0xba, 0x46),
        Some(5) => g(0xa5, 0x50, 0xa7),
        Some(6) => g(0xf7, 0x4f, 0x9e),
        _ => g(0x00, 0x7a, 0xff),
    })
}

/// `HKCU\Software\Microsoft\Windows\DWM\AccentColor`, a DWORD in ABGR order.
///
/// Read with `reg query` to avoid a registry crate dependency.
fn windows_accent() -> Option<Color32> {
    let out = run("reg", &["query", r"HKCU\Software\Microsoft\Windows\DWM", "/v", "AccentColor"])?;
    let hex = out.split_whitespace().find_map(|w| w.strip_prefix("0x"))?;
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb(v as u8, (v >> 8) as u8, (v >> 16) as u8))
}

/// GNOME 47+ `accent-color`, then KDE's `AccentColor` in kdeglobals.
///
/// GNOME names map to the libadwaita accent palette; KDE stores `r,g,b`.
///
/// # See also
///
/// <https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/enum.AccentColor.html>
fn linux_accent() -> Option<Color32> {
    let g = Color32::from_rgb;
    if let Some(name) = run("gsettings", &["get", "org.gnome.desktop.interface", "accent-color"]) {
        let c = match name.trim_matches('\'') {
            "blue" => Some(g(0x35, 0x84, 0xe4)),
            "teal" => Some(g(0x21, 0x90, 0xa4)),
            "green" => Some(g(0x3a, 0x94, 0x4a)),
            "yellow" => Some(g(0xc8, 0x88, 0x00)),
            "orange" => Some(g(0xed, 0x5b, 0x00)),
            "red" => Some(g(0xe6, 0x2d, 0x42)),
            "pink" => Some(g(0xd5, 0x61, 0x99)),
            "purple" => Some(g(0x91, 0x41, 0xac)),
            "slate" => Some(g(0x6f, 0x83, 0x96)),
            _ => None,
        };
        if c.is_some() {
            return c;
        }
    }
    let kde = dirs::config_dir()?.join("kdeglobals");
    let text = std::fs::read_to_string(kde).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("AccentColor="))?;
    let p: Vec<u8> = line.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (p.len() >= 3).then(|| g(p[0], p[1], p[2]))
}

/// Window icon, from the masters in assets/icon (see build.sh there). macOS
/// gets the variant drawn on Apple's icon grid so it sits right in the Dock.
pub fn icon() -> egui::IconData {
    let png: &[u8] = if OS == Os::MacOs {
        include_bytes!("../../assets/icon/png/tkmviewer-macos-512.png")
    } else {
        include_bytes!("../../assets/icon/png/tkmviewer-256.png")
    };
    eframe::icon_data::from_png_bytes(png).unwrap_or_default()
}

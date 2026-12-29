//! The window's look (Settings > General): the theme and the accent
//! color, made into egui's [`Visuals`].

use eframe::egui::{Color32, Stroke, Visuals};
use serde::{Deserialize, Serialize};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// The Solarized colors.
const BASE03: Color32 = rgb(0x002b36);
const BASE02: Color32 = rgb(0x073642);
const BASE01: Color32 = rgb(0x586e75);
const BASE0: Color32 = rgb(0x839496);
const BASE1: Color32 = rgb(0x93a1a1);
const BASE2: Color32 = rgb(0xeee8d5);
const BASE3: Color32 = rgb(0xfdf6e3);
const YELLOW: Color32 = rgb(0xb58900);
const ORANGE: Color32 = rgb(0xcb4b16);
const RED: Color32 = rgb(0xdc322f);
const MAGENTA: Color32 = rgb(0xd33682);
const VIOLET: Color32 = rgb(0x6c71c4);
const BLUE: Color32 = rgb(0x268bd2);
const CYAN: Color32 = rgb(0x2aa198);
const GREEN: Color32 = rgb(0x859900);

/// Text on a selected row keeps at least this contrast (WCAG AA).
const READABLE: f32 = 4.5;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// Follows the system's dark or light setting.
    #[default]
    System,
    Dark,
    Light,
    SolarizedDark,
    SolarizedLight,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Accent {
    /// The system's accent color.
    #[default]
    System,
    Blue,
    Cyan,
    Green,
    Yellow,
    Orange,
    Red,
    Magenta,
    Violet,
}

impl Theme {
    pub const ALL: [Theme; 5] = [
        Theme::System,
        Theme::Dark,
        Theme::Light,
        Theme::SolarizedDark,
        Theme::SolarizedLight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Dark => "Dark",
            Theme::Light => "Light",
            Theme::SolarizedDark => "Solarized dark",
            Theme::SolarizedLight => "Solarized light",
        }
    }
}

impl Accent {
    pub const ALL: [Accent; 9] = [
        Accent::System,
        Accent::Blue,
        Accent::Cyan,
        Accent::Green,
        Accent::Yellow,
        Accent::Orange,
        Accent::Red,
        Accent::Magenta,
        Accent::Violet,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Accent::System => "System",
            Accent::Blue => "Blue",
            Accent::Cyan => "Cyan",
            Accent::Green => "Green",
            Accent::Yellow => "Yellow",
            Accent::Orange => "Orange",
            Accent::Red => "Red",
            Accent::Magenta => "Magenta",
            Accent::Violet => "Violet",
        }
    }

    /// The color: the system's for System, Blue when the system gives none.
    fn color(self, system: Option<Color32>) -> Color32 {
        match self {
            Accent::System => system.unwrap_or(BLUE),
            Accent::Blue => BLUE,
            Accent::Cyan => CYAN,
            Accent::Green => GREEN,
            Accent::Yellow => YELLOW,
            Accent::Orange => ORANGE,
            Accent::Red => RED,
            Accent::Magenta => MAGENTA,
            Accent::Violet => VIOLET,
        }
    }
}

/// The look for `theme` and `accent`. `system_dark`: the system's setting is
/// dark. `system_accent`: the system's accent color, if it gives one.
pub fn visuals(
    theme: Theme,
    accent: Accent,
    system_dark: bool,
    system_accent: Option<Color32>,
) -> Visuals {
    let mut v = match theme {
        Theme::System if system_dark => Visuals::dark(),
        Theme::System => Visuals::light(),
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
        Theme::SolarizedDark => solarized(true),
        Theme::SolarizedLight => solarized(false),
    };
    // Warnings, errors and explanations are read as text.
    v.warn_fg_color = readable_on(v.warn_fg_color, v.panel_fill);
    v.error_fg_color = readable_on(v.error_fg_color, v.panel_fill);
    v.weak_text_color = Some(readable_on(
        mix(v.text_color(), v.panel_fill, 0.35),
        v.panel_fill,
    ));
    let color = accent.color(system_accent);
    v.hyperlink_color = color;
    v.selection.bg_fill = selection_fill(color, v.panel_fill, v.text_color());
    // egui draws selected text and the chosen list item in this color on
    // the selection fill, and the focused text box's border in it.
    v.selection.stroke = Stroke::new(1.0_f32, readable_on(color, v.selection.bg_fill));
    v.widgets.hovered.bg_stroke.color = color;
    v.widgets.active.bg_stroke.color = color;
    v
}

/// How something is, as a status shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// All is fine, or it is working.
    Fine,
    Warning,
    Error,
}

impl State {
    /// The background of the status and the text on it, the same in every
    /// theme.
    pub const fn colors(self) -> (Color32, Color32) {
        match self {
            Self::Fine => (rgb(0x1e7b1e), Color32::WHITE),
            Self::Warning => (rgb(0xffb000), Color32::BLACK),
            Self::Error => (rgb(0xd0001f), Color32::WHITE),
        }
    }
}

/// The look of the Settings pages: headings, options, descriptions and
/// lines each in a color of their own.
pub fn settings(mut v: Visuals) -> Visuals {
    let (option, description, title, line) = match (v.panel_fill, v.dark_mode) {
        (BASE03, _) => (rgb(0xb9c4c4), BASE0, BASE2, rgb(0x17505d)),
        (BASE3, _) => (BASE02, BASE01, BASE03, rgb(0xd3cbb3)),
        (_, true) => (rgb(0xc8c8c8), rgb(0x9a9a9a), Color32::WHITE, rgb(0x4a4a4a)),
        (_, false) => (rgb(0x303030), rgb(0x5f5f5f), Color32::BLACK, rgb(0xbebebe)),
    };
    v.override_text_color = Some(option);
    v.weak_text_color = Some(description);
    v.widgets.active.fg_stroke.color = title;
    v.widgets.noninteractive.bg_stroke.color = line;
    // The edge of a text box, which can have the color of the page.
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, v.widgets.inactive.weak_bg_fill);
    v
}

/// Windows' colorization color (`0xAARRGGBB`), without its alpha.
pub fn from_argb(argb: u32) -> Color32 {
    Color32::from_rgb((argb >> 16) as u8, (argb >> 8) as u8, argb as u8)
}

/// The Settings portal's accent color (red, green, blue from 0 to 1);
/// none when a part is outside that range, which means no color is set.
pub fn from_portal(red: f64, green: f64, blue: f64) -> Option<Color32> {
    let part = |v: f64| (0.0..=1.0).contains(&v).then(|| (v * 255.0).round() as u8);
    Some(Color32::from_rgb(part(red)?, part(green)?, part(blue)?))
}

/// Solarized on egui's dark or light look.
fn solarized(dark: bool) -> Visuals {
    // Background, highlight, body text, emphasized text, secondary content.
    // Light body text is base01, not base00: base00 on base3 is below 4.5:1.
    let (bg, hl, text, strong, weak) = if dark {
        (BASE03, BASE02, BASE0, BASE1, BASE01)
    } else {
        (BASE3, BASE2, BASE01, BASE02, BASE1)
    };
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = bg;
    v.window_fill = bg;
    v.extreme_bg_color = hl;
    v.faint_bg_color = mix(bg, hl, 0.5);
    v.code_bg_color = hl;
    v.override_text_color = Some(text);
    v.warn_fg_color = ORANGE;
    v.error_fg_color = RED;
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = bg;
    w.noninteractive.weak_bg_fill = bg;
    w.noninteractive.bg_stroke.color = weak;
    w.noninteractive.fg_stroke.color = text;
    for state in [&mut w.inactive, &mut w.open] {
        state.bg_fill = hl;
        state.weak_bg_fill = hl;
        state.fg_stroke.color = text;
    }
    for state in [&mut w.hovered, &mut w.active] {
        state.bg_fill = mix(hl, weak, 0.35);
        state.weak_bg_fill = mix(hl, weak, 0.35);
        state.fg_stroke.color = strong;
    }
    v
}

/// The accent laid over the background, then darkened (light text) or
/// lightened (dark text) until `text` on it is [`READABLE`].
fn selection_fill(accent: Color32, bg: Color32, text: Color32) -> Color32 {
    let away = if luminance(text) > luminance(bg) {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    let mut fill = mix(bg, accent, 0.45);
    for _ in 0..40 {
        if contrast(text, fill) >= READABLE {
            break;
        }
        fill = mix(fill, away, 0.1);
    }
    fill
}

/// `color` darkened or lightened, whichever `bg` allows, until it is
/// [`READABLE`] on `bg`; one of black and white always is.
fn readable_on(color: Color32, bg: Color32) -> Color32 {
    let away = if contrast(Color32::BLACK, bg) > contrast(Color32::WHITE, bg) {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    let mut c = color;
    for _ in 0..40 {
        if contrast(c, bg) >= READABLE {
            break;
        }
        c = mix(c, away, 0.1);
    }
    c
}

/// `a` turned toward `b` by `share` (0 to 1).
fn mix(a: Color32, b: Color32, share: f32) -> Color32 {
    let part = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * share).round() as u8;
    Color32::from_rgb(part(a.r(), b.r()), part(a.g(), b.g()), part(a.b(), b.b()))
}

/// WCAG contrast ratio, 1 to 21.
fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// WCAG relative luminance.
fn luminance(c: Color32) -> f32 {
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEM_ACCENTS: [Option<Color32>; 5] = [
        None,
        Some(Color32::from_rgb(0, 120, 212)),
        Some(Color32::WHITE),
        Some(Color32::BLACK),
        Some(Color32::from_rgb(255, 255, 0)),
    ];

    #[test]
    fn each_theme_is_dark_or_light_as_named() {
        for system_dark in [false, true] {
            let dark = |t| visuals(t, Accent::Blue, system_dark, None).dark_mode;
            assert_eq!(dark(Theme::System), system_dark);
            assert!(dark(Theme::Dark));
            assert!(!dark(Theme::Light));
            assert!(dark(Theme::SolarizedDark));
            assert!(!dark(Theme::SolarizedLight));
        }
    }

    #[test]
    fn the_solarized_themes_use_the_solarized_base_colors() {
        let d = visuals(Theme::SolarizedDark, Accent::Blue, false, None);
        assert_eq!(d.panel_fill, BASE03);
        assert_eq!(d.text_color(), BASE0);
        let l = visuals(Theme::SolarizedLight, Accent::Blue, true, None);
        assert_eq!(l.panel_fill, BASE3);
        assert_eq!(l.text_color(), BASE01);
    }

    #[test]
    fn dark_and_light_are_egui_s_own() {
        let d = visuals(Theme::Dark, Accent::Blue, false, None);
        assert_eq!(d.panel_fill, Visuals::dark().panel_fill);
        let l = visuals(Theme::Light, Accent::Blue, true, None);
        assert_eq!(l.panel_fill, Visuals::light().panel_fill);
    }

    #[test]
    fn each_accent_gives_its_solarized_color() {
        for (accent, color) in [
            (Accent::Blue, BLUE),
            (Accent::Cyan, CYAN),
            (Accent::Green, GREEN),
            (Accent::Yellow, YELLOW),
            (Accent::Orange, ORANGE),
            (Accent::Red, RED),
            (Accent::Magenta, MAGENTA),
            (Accent::Violet, VIOLET),
        ] {
            let v = visuals(Theme::Dark, accent, false, Some(Color32::WHITE));
            assert_eq!(v.hyperlink_color, color, "{accent:?}");
            assert_eq!(v.widgets.hovered.bg_stroke.color, color, "{accent:?}");
            assert_eq!(v.widgets.active.bg_stroke.color, color, "{accent:?}");
        }
    }

    #[test]
    fn the_system_accent_is_the_system_color_or_blue() {
        let c = Color32::from_rgb(0, 120, 212);
        assert_eq!(
            visuals(Theme::Light, Accent::System, false, Some(c)).hyperlink_color,
            c
        );
        assert_eq!(
            visuals(Theme::Light, Accent::System, false, None).hyperlink_color,
            BLUE
        );
    }

    #[test]
    fn selected_rows_stay_readable() {
        for theme in Theme::ALL {
            for system_dark in [false, true] {
                for accent in Accent::ALL {
                    for system in SYSTEM_ACCENTS {
                        let v = visuals(theme, accent, system_dark, system);
                        assert!(contrast(v.text_color(), v.panel_fill) >= 4.5, "{theme:?}");
                        let fill = v.selection.bg_fill;
                        assert_ne!(fill, v.panel_fill, "{theme:?} {accent:?}");
                        let ratio = contrast(v.text_color(), fill);
                        assert!(ratio >= 4.5, "{theme:?} {accent:?} {system:?}: {ratio}");
                        // The frame around a setting that was found.
                        let ratio = contrast(v.selection.stroke.color, v.panel_fill);
                        assert!(ratio >= 3.0, "frame {theme:?} {accent:?}: {ratio}");
                        // Selected text in the search box and the chosen
                        // list item are drawn in the selection stroke color.
                        let ratio = contrast(v.selection.stroke.color, fill);
                        assert!(
                            ratio >= 4.5,
                            "stroke {theme:?} {accent:?} {system:?}: {ratio}"
                        );
                    }
                }
            }
        }
    }

    /// The window draws its own colors in Windows' high contrast mode too:
    /// only dark or light and the accent color come from the system.
    #[test]
    fn explanations_warnings_and_errors_are_readable_in_every_theme() {
        for theme in Theme::ALL {
            for high_contrast_dark in [false, true] {
                for system in SYSTEM_ACCENTS {
                    let v = visuals(theme, Accent::System, high_contrast_dark, system);
                    let looks = [v.warn_fg_color, v.error_fg_color, v.weak_text_color()];
                    for bg in [v.panel_fill, v.window_fill] {
                        for (color, kind) in looks.iter().zip(["warning", "error", "explanation"]) {
                            let ratio = contrast(*color, bg);
                            assert!(ratio >= READABLE, "{kind} {theme:?}: {ratio}");
                        }
                    }
                    assert_ne!(looks[0], looks[1], "{theme:?}");
                    assert_ne!(looks[2], v.text_color(), "{theme:?}");
                }
            }
        }
    }

    /// Options, descriptions and headings of Settings, on the page, on a
    /// button and on the open page's row.
    #[test]
    fn every_text_of_settings_is_readable_in_every_theme() {
        for theme in Theme::ALL {
            for system_dark in [false, true] {
                for accent in Accent::ALL {
                    for system in SYSTEM_ACCENTS {
                        let v = settings(visuals(theme, accent, system_dark, system));
                        let (option, title) = (v.text_color(), v.strong_text_color());
                        let description = v.weak_text_color();
                        for (text, bg, what) in [
                            (option, v.panel_fill, "option"),
                            (title, v.panel_fill, "title"),
                            (description, v.panel_fill, "description"),
                            (v.warn_fg_color, v.panel_fill, "warning"),
                            (v.error_fg_color, v.panel_fill, "error"),
                            (option, v.widgets.inactive.weak_bg_fill, "button"),
                            (
                                option,
                                v.widgets.hovered.weak_bg_fill,
                                "button under the mouse",
                            ),
                            (option, v.widgets.active.weak_bg_fill, "pressed button"),
                            (option, v.selection.bg_fill, "open page"),
                        ] {
                            let ratio = contrast(text, bg);
                            assert!(ratio >= READABLE, "{what} {theme:?} {accent:?}: {ratio}");
                        }
                        let edge = v.widgets.inactive.bg_stroke;
                        assert!(edge.width > 0.0 && edge.color != v.panel_fill, "{theme:?}");
                        assert_ne!(option, description, "{theme:?}");
                        assert_ne!(option, title, "{theme:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_status_is_readable_and_its_colors_are_told_apart() {
        let all = [State::Fine, State::Warning, State::Error];
        for state in all {
            let (fill, text) = state.colors();
            let ratio = contrast(text, fill);
            assert!(ratio >= READABLE, "{state:?}: {ratio}");
        }
        assert_eq!(State::Fine.colors(), (rgb(0x1e7b1e), Color32::WHITE));
        assert_eq!(State::Warning.colors(), (rgb(0xffb000), Color32::BLACK));
        assert_eq!(State::Error.colors(), (rgb(0xd0001f), Color32::WHITE));
    }

    #[test]
    fn contrast_of_black_and_white() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 0.01);
    }

    #[test]
    fn a_windows_colorization_color_is_read_as_rgb() {
        assert_eq!(
            from_argb(0xC4_00_78_D4),
            Color32::from_rgb(0x00, 0x78, 0xD4)
        );
    }

    #[test]
    fn a_portal_color_inside_the_range_is_used() {
        assert_eq!(
            from_portal(0.0, 0.5, 1.0),
            Some(Color32::from_rgb(0, 128, 255))
        );
    }

    #[test]
    fn a_portal_color_outside_the_range_means_none() {
        // The Settings portal gives a value outside 0 to 1 when no accent
        // color is set.
        assert_eq!(from_portal(-1.0, -1.0, -1.0), None);
        assert_eq!(from_portal(0.2, 1.5, 0.2), None);
        assert_eq!(from_portal(f64::NAN, 0.2, 0.2), None);
    }

    #[test]
    fn every_choice_has_a_name() {
        assert_eq!(Theme::ALL.len(), 5);
        assert_eq!(Accent::ALL.len(), 9);
        assert_eq!(Theme::SolarizedDark.name(), "Solarized dark");
        assert_eq!(Accent::System.name(), "System");
        assert_eq!(Accent::Violet.name(), "Violet");
    }
}

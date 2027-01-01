//! Browser themes (phase 4, PLAN.md §10.3): named chrome colors for the tab
//! strip (which is also the window's title bar), caption buttons, toolbar,
//! omnibox, bookmarks bar, popups/dialogs/bubbles and the new-tab page.
//!
//! A [`Theme`] is a plain value (≈ 160 B) resolved once per change from the
//! user's [`ThemeId`] and the OS light/dark preference; the chrome builders
//! read it by reference, nothing is cached per tab. Its `scheme` is the
//! `prefers-color-scheme` the engines get (`EngineCommand::SetColorScheme`).
//!
//! Owner: P4-Themes (palettes, `resolve`, chrome usage). Field set is the
//! contract with P4-Frame (caption colors) and P4-Settings (theme picker).

use lumen_common::style::{Color, ColorScheme};

/// A theme the user can pick (persisted by `settings` as [`ThemeId::as_str`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeId {
    /// Light or Dark, following the OS app theme (live).
    #[default]
    System,
    Light,
    Dark,
    /// Light base, blue frame.
    Ocean,
    /// Dark base, green frame.
    Forest,
    /// Light base, warm rose frame.
    Rose,
    /// Dark base, purple frame.
    Midnight,
}

impl ThemeId {
    /// Every choice, in picker order.
    pub const ALL: [ThemeId; 7] = [
        ThemeId::System,
        ThemeId::Light,
        ThemeId::Dark,
        ThemeId::Ocean,
        ThemeId::Forest,
        ThemeId::Rose,
        ThemeId::Midnight,
    ];

    /// Stable key used in `settings.tsv` and `about:settings` forms.
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeId::System => "system",
            ThemeId::Light => "light",
            ThemeId::Dark => "dark",
            ThemeId::Ocean => "ocean",
            ThemeId::Forest => "forest",
            ThemeId::Rose => "rose",
            ThemeId::Midnight => "midnight",
        }
    }

    pub fn parse(s: &str) -> Option<ThemeId> {
        ThemeId::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// Name shown in the picker.
    pub fn label(self) -> &'static str {
        match self {
            ThemeId::System => "Follow system",
            ThemeId::Light => "Light",
            ThemeId::Dark => "Dark",
            ThemeId::Ocean => "Ocean",
            ThemeId::Forest => "Forest",
            ThemeId::Rose => "Rose",
            ThemeId::Midnight => "Midnight",
        }
    }
}

/// Every color the chrome draws with. Field names say where it is used.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// The palette this was resolved to (never `System`).
    pub id: ThemeId,
    /// Light/dark base: pages' `prefers-color-scheme`, the canvas of tabs
    /// without a frame yet, DWM dark-mode border (P4-Frame).
    pub scheme: ColorScheme,

    // Tab strip = window title bar.
    /// Tab strip background while the window is active.
    pub frame: Color,
    /// Tab strip background while the window is inactive.
    pub frame_inactive: Color,
    /// Active tab body (joins the toolbar).
    pub tab_active: Color,
    pub tab_hover: Color,
    pub tab_text: Color,
    pub tab_text_inactive: Color,
    /// Line between two inactive tabs.
    pub tab_separator: Color,
    /// Loading ring: `accent` on this track.
    pub spinner_track: Color,

    // Caption buttons (minimize / maximize-restore / close), P4-Frame.
    pub caption_icon: Color,
    pub caption_icon_inactive: Color,
    pub caption_hover: Color,
    pub caption_pressed: Color,
    /// Close button hover background (Windows: #C42B1C) and its glyph.
    pub caption_close_hover: Color,
    pub caption_close_icon_hover: Color,

    // Toolbar.
    pub toolbar: Color,
    /// Bottom line of the toolbar (or of the bookmarks bar).
    pub toolbar_line: Color,
    pub icon: Color,
    pub icon_disabled: Color,
    pub button_hover: Color,

    // Omnibox.
    pub omnibox: Color,
    pub omnibox_hover: Color,
    pub omnibox_focused: Color,
    pub omnibox_text: Color,
    pub omnibox_placeholder: Color,
    /// Focus ring of the omnibox and dialog fields; links, loading ring.
    pub accent: Color,
    /// Text selection background in the omnibox and dialog fields.
    pub selection: Color,

    // Bookmarks bar (below the toolbar, same background).
    pub bookmark_text: Color,

    // Dialogs, select lists, validation/status bubbles, page notice.
    pub surface: Color,
    pub surface_text: Color,
    pub surface_muted: Color,
    pub surface_line: Color,
    /// Highlighted row in a select list, its text.
    pub highlight: Color,
    pub highlight_text: Color,
    pub status_bubble: Color,
    pub status_text: Color,
    pub warning: Color,
    /// The dot of a tab that uses a camera or microphone.
    pub capture: Color,
    /// Groups of tabs, in the order of `GroupColor::ALL`, and the names on
    /// them.
    pub groups: [Color; 8],
    pub group_text: Color,

    // New-tab page (`about:newtab`, served by the shell).
    pub ntp_background: Color,
    pub ntp_text: Color,
    pub ntp_field: Color,
}

impl Default for Theme {
    fn default() -> Theme {
        light()
    }
}

/// The palette for `id`; `System` follows `os` (the OS app theme).
pub fn resolve(id: ThemeId, os: ColorScheme) -> Theme {
    match id {
        ThemeId::System => match os {
            ColorScheme::Light => light(),
            ColorScheme::Dark => dark(),
        },
        ThemeId::Light => light(),
        ThemeId::Dark => dark(),
        ThemeId::Ocean => ocean(),
        ThemeId::Forest => forest(),
        ThemeId::Rose => rose(),
        ThemeId::Midnight => midnight(),
    }
}

/// `0xRRGGBB` → opaque color.
const fn c(rgb: u32) -> Color {
    Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

// Palettes. Every text color reaches WCAG 4.5:1 on the backgrounds it is
// drawn on, icons and focus rings 3:1 (checked by the tests below).

const LIGHT_GROUPS: [Color; 8] = [
    c(0x5F6368),
    c(0x1967D2),
    c(0xC5221F),
    c(0xA85300),
    c(0x137333),
    c(0xB80672),
    c(0x8430CE),
    c(0x00707A),
];
const DARK_GROUPS: [Color; 8] = [
    c(0xBDC1C6),
    c(0x8AB4F8),
    c(0xF28B82),
    c(0xFCAD70),
    c(0x81C995),
    c(0xFF8BCB),
    c(0xC58AF9),
    c(0x78D9EC),
];

/// Light: the chrome's colors before phase 4 (Chrome-like).
pub fn light() -> Theme {
    Theme {
        id: ThemeId::Light,
        scheme: ColorScheme::Light,
        frame: c(0xDEE1E6),
        frame_inactive: c(0xE8EAED),
        tab_active: c(0xFFFFFF),
        tab_hover: c(0xECEEF1),
        tab_text: c(0x3C4043),
        tab_text_inactive: c(0x5F6368),
        tab_separator: c(0xA0A4A8),
        spinner_track: c(0xC4C7C5),
        caption_icon: c(0x202124),
        caption_icon_inactive: c(0x80868B),
        caption_hover: c(0xC8CBD0),
        caption_pressed: c(0xB4B8BE),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0xFFFFFF),
        toolbar_line: c(0xDADCE0),
        icon: c(0x5F6368),
        icon_disabled: c(0xBDC1C6),
        button_hover: c(0xE8EAED),
        omnibox: c(0xF1F3F4),
        omnibox_hover: c(0xE8EAED),
        omnibox_focused: c(0xFFFFFF),
        omnibox_text: c(0x202124),
        omnibox_placeholder: c(0x80868B),
        accent: c(0x1A73E8),
        selection: c(0xA8C7FA),
        bookmark_text: c(0x3C4043),
        surface: c(0xFFFFFF),
        surface_text: c(0x202124),
        surface_muted: c(0x9AA0A6),
        surface_line: c(0xC4C7C5),
        highlight: c(0x1A73E8),
        highlight_text: c(0xFFFFFF),
        status_bubble: c(0xF1F3F4),
        status_text: c(0x3C4043),
        warning: c(0xE37400),
        capture: c(0xD93025),
        groups: LIGHT_GROUPS,
        group_text: c(0xFFFFFF),
        ntp_background: c(0xFFFFFF),
        ntp_text: c(0x202124),
        ntp_field: c(0xF1F3F4),
    }
}

/// Dark: Chrome-like dark grey.
fn dark() -> Theme {
    Theme {
        id: ThemeId::Dark,
        scheme: ColorScheme::Dark,
        frame: c(0x202124),
        frame_inactive: c(0x292A2D),
        tab_active: c(0x35363A),
        tab_hover: c(0x2D2E31),
        tab_text: c(0xE8EAED),
        tab_text_inactive: c(0x9AA0A6),
        tab_separator: c(0x5F6368),
        spinner_track: c(0x5F6368),
        caption_icon: c(0xE8EAED),
        caption_icon_inactive: c(0x9AA0A6),
        caption_hover: c(0x3C3D41),
        caption_pressed: c(0x4A4B4F),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0x35363A),
        toolbar_line: c(0x4A4C50),
        icon: c(0xC4C7C5),
        icon_disabled: c(0x6A6D70),
        button_hover: c(0x4A4B4F),
        omnibox: c(0x202124),
        omnibox_hover: c(0x2A2B2E),
        omnibox_focused: c(0x202124),
        omnibox_text: c(0xE8EAED),
        omnibox_placeholder: c(0x9AA0A6),
        accent: c(0x8AB4F8),
        selection: c(0x3B5A8C),
        bookmark_text: c(0xE8EAED),
        surface: c(0x292A2D),
        surface_text: c(0xE8EAED),
        surface_muted: c(0x9AA0A6),
        surface_line: c(0x5F6368),
        highlight: c(0x8AB4F8),
        highlight_text: c(0x202124),
        status_bubble: c(0x35363A),
        status_text: c(0xE8EAED),
        warning: c(0xF29900),
        capture: c(0xF2645A),
        groups: DARK_GROUPS,
        group_text: c(0x202124),
        ntp_background: c(0x202124),
        ntp_text: c(0xE8EAED),
        ntp_field: c(0x303134),
    }
}

/// Incognito windows: the dark palette a step deeper, so an incognito
/// window stays recognisable next to a normal window in the Dark theme
/// (not user-pickable; resolved for incognito windows only).
pub fn incognito() -> Theme {
    Theme {
        frame: c(0x17181A),
        frame_inactive: c(0x1F2023),
        tab_active: c(0x2A2B2E),
        tab_hover: c(0x222326),
        caption_hover: c(0x323336),
        caption_pressed: c(0x3E3F43),
        toolbar: c(0x2A2B2E),
        toolbar_line: c(0x3E3F43),
        button_hover: c(0x3E3F43),
        omnibox: c(0x17181A),
        omnibox_hover: c(0x1F2023),
        omnibox_focused: c(0x17181A),
        status_bubble: c(0x2A2B2E),
        ..dark()
    }
}

/// Ocean: light base, pale blue frame, navy text.
fn ocean() -> Theme {
    Theme {
        id: ThemeId::Ocean,
        scheme: ColorScheme::Light,
        frame: c(0xC2DDF5),
        frame_inactive: c(0xD6E8F8),
        tab_active: c(0xF5F9FD),
        tab_hover: c(0xD6E8F8),
        tab_text: c(0x0B3A61),
        tab_text_inactive: c(0x2D5577),
        tab_separator: c(0x7FA8CC),
        spinner_track: c(0xA8C7E6),
        caption_icon: c(0x0B3A61),
        caption_icon_inactive: c(0x557A99),
        caption_hover: c(0xACCFEE),
        caption_pressed: c(0x97C1E8),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0xF5F9FD),
        toolbar_line: c(0xC9DCEE),
        icon: c(0x2D5577),
        icon_disabled: c(0xA9BFD3),
        button_hover: c(0xE1EDF8),
        omnibox: c(0xE3EEF8),
        omnibox_hover: c(0xD6E6F5),
        omnibox_focused: c(0xFFFFFF),
        omnibox_text: c(0x0E2233),
        omnibox_placeholder: c(0x5E7A92),
        accent: c(0x0B67C2),
        selection: c(0xA8CDF5),
        bookmark_text: c(0x1E3F5C),
        surface: c(0xFFFFFF),
        surface_text: c(0x0E2233),
        surface_muted: c(0x7F95A8),
        surface_line: c(0xA9C3DA),
        highlight: c(0x0B67C2),
        highlight_text: c(0xFFFFFF),
        status_bubble: c(0xE3EEF8),
        status_text: c(0x1E3F5C),
        warning: c(0xD96C00),
        capture: c(0xD93025),
        groups: LIGHT_GROUPS,
        group_text: c(0xFFFFFF),
        ntp_background: c(0xEEF5FC),
        ntp_text: c(0x0E2233),
        ntp_field: c(0xFFFFFF),
    }
}

/// Forest: dark base, deep green frame, mint accent.
fn forest() -> Theme {
    Theme {
        id: ThemeId::Forest,
        scheme: ColorScheme::Dark,
        frame: c(0x1A2B22),
        frame_inactive: c(0x22332A),
        tab_active: c(0x2A4034),
        tab_hover: c(0x243A2E),
        tab_text: c(0xE3F1E8),
        tab_text_inactive: c(0xA9C4B3),
        tab_separator: c(0x4A6656),
        spinner_track: c(0x4A6656),
        caption_icon: c(0xE3F1E8),
        caption_icon_inactive: c(0x8BA597),
        caption_hover: c(0x2E463A),
        caption_pressed: c(0x3A5446),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0x2A4034),
        toolbar_line: c(0x3A5446),
        icon: c(0xC4DCCD),
        icon_disabled: c(0x5E7A6A),
        button_hover: c(0x3A5446),
        omnibox: c(0x1A2B22),
        omnibox_hover: c(0x22352B),
        omnibox_focused: c(0x1A2B22),
        omnibox_text: c(0xE3F1E8),
        omnibox_placeholder: c(0x8FAA9B),
        accent: c(0x7FD1A0),
        selection: c(0x2F6B4A),
        bookmark_text: c(0xE3F1E8),
        surface: c(0x22332A),
        surface_text: c(0xE3F1E8),
        surface_muted: c(0x8BA597),
        surface_line: c(0x4A6656),
        highlight: c(0x7FD1A0),
        highlight_text: c(0x0F1F16),
        status_bubble: c(0x2A4034),
        status_text: c(0xE3F1E8),
        warning: c(0xF0A030),
        capture: c(0xF2645A),
        groups: DARK_GROUPS,
        group_text: c(0x202124),
        ntp_background: c(0x15241C),
        ntp_text: c(0xE3F1E8),
        ntp_field: c(0x22352B),
    }
}

/// Rose: light base, warm rose frame, wine text.
fn rose() -> Theme {
    Theme {
        id: ThemeId::Rose,
        scheme: ColorScheme::Light,
        frame: c(0xF3D3DA),
        frame_inactive: c(0xF8E3E7),
        tab_active: c(0xFFF8F9),
        tab_hover: c(0xF8E3E7),
        tab_text: c(0x5A1F2E),
        tab_text_inactive: c(0x7A3A4A),
        tab_separator: c(0xC9919E),
        spinner_track: c(0xEBC0CA),
        caption_icon: c(0x4A1724),
        caption_icon_inactive: c(0x9C6E79),
        caption_hover: c(0xE9BFC9),
        caption_pressed: c(0xDFAAB7),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0xFFF8F9),
        toolbar_line: c(0xF0D6DC),
        icon: c(0x7A3A4A),
        icon_disabled: c(0xD4B3BB),
        button_hover: c(0xF8E3E7),
        omnibox: c(0xF9EBEE),
        omnibox_hover: c(0xF4DDE2),
        omnibox_focused: c(0xFFFFFF),
        omnibox_text: c(0x3A1420),
        omnibox_placeholder: c(0x8E5D69),
        accent: c(0xB3264A),
        selection: c(0xF4B8C6),
        bookmark_text: c(0x5A1F2E),
        surface: c(0xFFFFFF),
        surface_text: c(0x3A1420),
        surface_muted: c(0xA07D86),
        surface_line: c(0xE0BCC5),
        highlight: c(0xB3264A),
        highlight_text: c(0xFFFFFF),
        status_bubble: c(0xF9EBEE),
        status_text: c(0x5A1F2E),
        warning: c(0xC25E00),
        capture: c(0xD93025),
        groups: LIGHT_GROUPS,
        group_text: c(0xFFFFFF),
        ntp_background: c(0xFFF5F7),
        ntp_text: c(0x3A1420),
        ntp_field: c(0xFFFFFF),
    }
}

/// Midnight: dark base, deep purple frame, lavender accent.
fn midnight() -> Theme {
    Theme {
        id: ThemeId::Midnight,
        scheme: ColorScheme::Dark,
        frame: c(0x1C1830),
        frame_inactive: c(0x241F3A),
        tab_active: c(0x2D2748),
        tab_hover: c(0x28223F),
        tab_text: c(0xECE8FA),
        tab_text_inactive: c(0xB3AAD6),
        tab_separator: c(0x554B80),
        spinner_track: c(0x554B80),
        caption_icon: c(0xECE8FA),
        caption_icon_inactive: c(0x8E86B0),
        caption_hover: c(0x302A4E),
        caption_pressed: c(0x3C355E),
        caption_close_hover: c(0xC42B1C),
        caption_close_icon_hover: c(0xFFFFFF),
        toolbar: c(0x2D2748),
        toolbar_line: c(0x3C355E),
        icon: c(0xCFC8EE),
        icon_disabled: c(0x615889),
        button_hover: c(0x3C355E),
        omnibox: c(0x1C1830),
        omnibox_hover: c(0x241F3A),
        omnibox_focused: c(0x1C1830),
        omnibox_text: c(0xECE8FA),
        omnibox_placeholder: c(0x9A92C0),
        accent: c(0xB39DFF),
        selection: c(0x4E3F8F),
        bookmark_text: c(0xECE8FA),
        surface: c(0x241F3A),
        surface_text: c(0xECE8FA),
        surface_muted: c(0x8E86B0),
        surface_line: c(0x554B80),
        highlight: c(0xB39DFF),
        highlight_text: c(0x1C1830),
        status_bubble: c(0x2D2748),
        status_text: c(0xECE8FA),
        warning: c(0xF2A23C),
        capture: c(0xF2645A),
        groups: DARK_GROUPS,
        group_text: c(0x202124),
        ntp_background: c(0x151226),
        ntp_text: c(0xECE8FA),
        ntp_field: c(0x241F3A),
    }
}

/// WCAG 2 contrast ratio of two opaque colors (1–21).
#[cfg(test)]
pub(crate) fn contrast(a: Color, b: Color) -> f64 {
    fn luminance(c: Color) -> f64 {
        let lin = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

impl Theme {
    /// Every color of the palette (tests: chrome lists use nothing else).
    #[cfg(test)]
    pub(crate) fn colors(&self) -> Vec<Color> {
        let Theme {
            id: _,
            scheme: _,
            frame,
            frame_inactive,
            tab_active,
            tab_hover,
            tab_text,
            tab_text_inactive,
            tab_separator,
            spinner_track,
            caption_icon,
            caption_icon_inactive,
            caption_hover,
            caption_pressed,
            caption_close_hover,
            caption_close_icon_hover,
            toolbar,
            toolbar_line,
            icon,
            icon_disabled,
            button_hover,
            omnibox,
            omnibox_hover,
            omnibox_focused,
            omnibox_text,
            omnibox_placeholder,
            accent,
            selection,
            bookmark_text,
            surface,
            surface_text,
            surface_muted,
            surface_line,
            highlight,
            highlight_text,
            status_bubble,
            status_text,
            warning,
            capture,
            groups,
            group_text,
            ntp_background,
            ntp_text,
            ntp_field,
        } = *self;
        let mut all = vec![
            frame,
            frame_inactive,
            tab_active,
            tab_hover,
            tab_text,
            tab_text_inactive,
            tab_separator,
            spinner_track,
            caption_icon,
            caption_icon_inactive,
            caption_hover,
            caption_pressed,
            caption_close_hover,
            caption_close_icon_hover,
            toolbar,
            toolbar_line,
            icon,
            icon_disabled,
            button_hover,
            omnibox,
            omnibox_hover,
            omnibox_focused,
            omnibox_text,
            omnibox_placeholder,
            accent,
            selection,
            bookmark_text,
            surface,
            surface_text,
            surface_muted,
            surface_line,
            highlight,
            highlight_text,
            status_bubble,
            status_text,
            warning,
            capture,
            group_text,
            ntp_background,
            ntp_text,
            ntp_field,
        ];
        all.extend(groups);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for id in ThemeId::ALL {
            assert_eq!(ThemeId::parse(id.as_str()), Some(id));
        }
        assert_eq!(ThemeId::parse("nope"), None);
    }

    #[test]
    fn system_follows_os() {
        assert_eq!(
            resolve(ThemeId::System, ColorScheme::Dark).scheme,
            ColorScheme::Dark
        );
        assert_eq!(
            resolve(ThemeId::System, ColorScheme::Light).scheme,
            ColorScheme::Light
        );
        assert_ne!(
            resolve(ThemeId::System, ColorScheme::Dark).id,
            ThemeId::System
        );
    }

    fn palettes() -> Vec<Theme> {
        ThemeId::ALL
            .into_iter()
            .filter(|&id| id != ThemeId::System)
            .map(|id| resolve(id, ColorScheme::Light))
            .collect()
    }

    #[test]
    fn every_choice_resolves_to_its_palette() {
        for id in ThemeId::ALL {
            let theme = resolve(id, ColorScheme::Light);
            if id == ThemeId::System {
                assert_eq!(theme, light());
                assert_eq!(resolve(id, ColorScheme::Dark), dark());
            } else {
                assert_eq!(theme.id, id);
            }
        }
        let dark_ids = [ThemeId::Dark, ThemeId::Forest, ThemeId::Midnight];
        for theme in palettes() {
            let expected = if dark_ids.contains(&theme.id) {
                ColorScheme::Dark
            } else {
                ColorScheme::Light
            };
            assert_eq!(theme.scheme, expected, "{:?}", theme.id);
        }
        // Six distinct palettes.
        let all = palettes();
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| b.frame != a.frame));
        }
    }

    #[test]
    fn text_is_readable_on_every_palette() {
        // (foreground, background, minimum ratio): text 4.5:1 (WCAG AA),
        // icons, focus rings and the warning mark 3:1.
        type Pick = fn(&Theme) -> Color;
        let pairs: &[(&str, Pick, Pick, f64)] = &[
            ("tab_text/frame", |t| t.tab_text, |t| t.frame, 4.5),
            (
                "tab_text/frame_inactive",
                |t| t.tab_text,
                |t| t.frame_inactive,
                4.5,
            ),
            ("capture/frame", |t| t.capture, |t| t.frame, 3.0),
            ("capture/tab_active", |t| t.capture, |t| t.tab_active, 3.0),
            ("capture/tab_hover", |t| t.capture, |t| t.tab_hover, 3.0),
            ("tab_text/tab_active", |t| t.tab_text, |t| t.tab_active, 4.5),
            ("tab_text/tab_hover", |t| t.tab_text, |t| t.tab_hover, 4.5),
            (
                "tab_text_inactive/frame",
                |t| t.tab_text_inactive,
                |t| t.frame,
                4.5,
            ),
            (
                "tab_text_inactive/frame_inactive",
                |t| t.tab_text_inactive,
                |t| t.frame_inactive,
                4.5,
            ),
            (
                "tab_text_inactive/tab_hover",
                |t| t.tab_text_inactive,
                |t| t.tab_hover,
                4.5,
            ),
            (
                "omnibox_text/omnibox",
                |t| t.omnibox_text,
                |t| t.omnibox,
                4.5,
            ),
            (
                "omnibox_text/omnibox_hover",
                |t| t.omnibox_text,
                |t| t.omnibox_hover,
                4.5,
            ),
            (
                "omnibox_text/omnibox_focused",
                |t| t.omnibox_text,
                |t| t.omnibox_focused,
                4.5,
            ),
            (
                "omnibox_text/selection",
                |t| t.omnibox_text,
                |t| t.selection,
                4.5,
            ),
            (
                "omnibox_placeholder/omnibox",
                |t| t.omnibox_placeholder,
                |t| t.omnibox,
                3.0,
            ),
            (
                "bookmark_text/toolbar",
                |t| t.bookmark_text,
                |t| t.toolbar,
                4.5,
            ),
            (
                "bookmark_text/button_hover",
                |t| t.bookmark_text,
                |t| t.button_hover,
                4.5,
            ),
            (
                "surface_text/surface",
                |t| t.surface_text,
                |t| t.surface,
                4.5,
            ),
            (
                "surface_text/selection",
                |t| t.surface_text,
                |t| t.selection,
                4.5,
            ),
            ("accent/surface", |t| t.accent, |t| t.surface, 4.5),
            (
                "highlight_text/highlight",
                |t| t.highlight_text,
                |t| t.highlight,
                4.5,
            ),
            (
                "highlight_text/accent",
                |t| t.highlight_text,
                |t| t.accent,
                4.5,
            ),
            (
                "status_text/status_bubble",
                |t| t.status_text,
                |t| t.status_bubble,
                4.5,
            ),
            (
                "ntp_text/ntp_background",
                |t| t.ntp_text,
                |t| t.ntp_background,
                4.5,
            ),
            ("ntp_text/ntp_field", |t| t.ntp_text, |t| t.ntp_field, 4.5),
            ("caption_icon/frame", |t| t.caption_icon, |t| t.frame, 4.5),
            (
                "caption_icon/caption_hover",
                |t| t.caption_icon,
                |t| t.caption_hover,
                4.5,
            ),
            (
                "caption_icon/caption_pressed",
                |t| t.caption_icon,
                |t| t.caption_pressed,
                4.5,
            ),
            (
                "caption_close",
                |t| t.caption_close_icon_hover,
                |t| t.caption_close_hover,
                4.5,
            ),
            (
                "caption_icon_inactive/frame_inactive",
                |t| t.caption_icon_inactive,
                |t| t.frame_inactive,
                3.0,
            ),
            ("icon/toolbar", |t| t.icon, |t| t.toolbar, 3.0),
            ("icon/button_hover", |t| t.icon, |t| t.button_hover, 3.0),
            (
                "accent/omnibox_focused",
                |t| t.accent,
                |t| t.omnibox_focused,
                3.0,
            ),
            (
                "accent/ntp_background",
                |t| t.accent,
                |t| t.ntp_background,
                3.0,
            ),
            ("surface/warning", |t| t.surface, |t| t.warning, 3.0),
        ];
        for theme in palettes().into_iter().chain([incognito()]) {
            for (name, fg, bg, min) in pairs {
                let ratio = contrast(fg(&theme), bg(&theme));
                assert!(ratio >= *min, "{:?} {name}: {ratio:.2} < {min}", theme.id);
            }
            for (i, group) in theme.groups.into_iter().enumerate() {
                let name = contrast(theme.group_text, group);
                assert!(name >= 4.5, "{:?} name on group {i}: {name:.2}", theme.id);
                // (Its line below the tabs, and its chip.)
                for strip in [theme.frame, theme.frame_inactive, theme.tab_active] {
                    let line = contrast(group, strip);
                    assert!(line >= 3.0, "{:?} group {i}: {line:.2}", theme.id);
                }
            }
        }
    }

    #[test]
    fn contrast_matches_wcag_examples() {
        assert!((contrast(Color::BLACK, Color::WHITE) - 21.0).abs() < 1e-9);
        assert!((contrast(Color::WHITE, Color::WHITE) - 1.0).abs() < 1e-9);
        // #767676 on white is the classic 4.54:1.
        assert!((contrast(c(0x767676), Color::WHITE) - 4.54).abs() < 0.01);
    }
}

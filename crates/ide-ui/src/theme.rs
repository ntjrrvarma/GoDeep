//! Clean, neutral System / Dark / Light color themes for GoDeep.
//!
//! Uses calm neutral graphite surfaces in Dark mode (VS Code Dark Modern / Cursor
//! aesthetic) and crisp neutral surfaces in Light mode, with automatic OS theme
//! tracking in System Default mode.

use eframe::egui::{self, Color32, Stroke, Theme, Visuals};

/// User-selectable appearance mode persisted in `.godeep/config.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeId {
    System,
    Dark,
    Light,
}

impl ThemeId {
    pub const ALL: &'static [ThemeId] = &[ThemeId::System, ThemeId::Dark, ThemeId::Light];

    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System Default",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "dark" | "obsidian" | "tokyo_night" | "catppuccin_mocha" | "nord_frost"
            | "gruvbox_dark" => Self::Dark,
            "light" | "clean_light" => Self::Light,
            _ => Self::System,
        }
    }

    /// Resolve whether this theme should render dark using the OS system theme.
    pub fn resolves_dark(self, system_theme: Option<Theme>) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::System => !matches!(system_theme, Some(Theme::Light)),
        }
    }

    pub fn palette(self, system_theme: Option<Theme>) -> ThemePalette {
        if self.resolves_dark(system_theme) {
            ThemePalette::dark()
        } else {
            ThemePalette::light()
        }
    }
}

/// Resolved semantic color tokens for the active IDE theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub canvas: Color32,
    pub panel: Color32,
    pub rail: Color32,
    pub card: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
}

impl ThemePalette {
    /// Calm neutral graphite palette (VS Code Dark Modern / Cursor style — zero blue cast).
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            canvas: Color32::from_rgb(30, 30, 30),      // #1E1E1E
            panel: Color32::from_rgb(24, 24, 24),       // #181818
            rail: Color32::from_rgb(20, 20, 20),        // #141414
            card: Color32::from_rgb(37, 37, 38),        // #252526
            border: Color32::from_rgb(51, 51, 51),      // #333333
            text: Color32::from_rgb(228, 228, 231),     // #E4E4E7
            muted: Color32::from_rgb(142, 142, 147),    // #8E8E93
            accent: Color32::from_rgb(96, 165, 250),    // #60A5FA (clean subtle accent)
            green: Color32::from_rgb(74, 222, 128),     // #4ADE80
            amber: Color32::from_rgb(251, 191, 36),     // #FBBF24
            red: Color32::from_rgb(248, 113, 113),      // #F87171
        }
    }

    /// Crisp neutral daylight palette (VS Code Light Modern / macOS style).
    pub const fn light() -> Self {
        Self {
            is_dark: false,
            canvas: Color32::from_rgb(255, 255, 255),   // #FFFFFF
            panel: Color32::from_rgb(245, 245, 245),    // #F5F5F5
            rail: Color32::from_rgb(236, 236, 236),     // #ECECEC
            card: Color32::from_rgb(250, 250, 250),     // #FAFAFA
            border: Color32::from_rgb(218, 218, 222),   // #DADADE
            text: Color32::from_rgb(24, 24, 27),        // #18181B
            muted: Color32::from_rgb(113, 113, 122),    // #71717A
            accent: Color32::from_rgb(37, 99, 235),     // #2563EB
            green: Color32::from_rgb(22, 163, 74),      // #16A34A
            amber: Color32::from_rgb(217, 119, 6),      // #D97706
            red: Color32::from_rgb(220, 38, 38),        // #DC2626
        }
    }
}

/// Apply `theme` cleanly to the global `egui::Context`, respecting the OS theme in System mode.
pub fn apply_theme(ctx: &egui::Context, theme: ThemeId) -> ThemePalette {
    let p = theme.palette(ctx.system_theme());
    let mut visuals = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.panel_fill = p.panel;
    visuals.window_fill = p.panel;
    visuals.extreme_bg_color = p.canvas;
    visuals.faint_bg_color = p.card;
    visuals.widgets.noninteractive.bg_fill = p.panel;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.bg_fill = p.card;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.hovered.bg_fill = if p.is_dark {
        Color32::from_rgb(48, 48, 50)
    } else {
        Color32::from_rgb(232, 232, 236)
    };
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.selection.bg_fill =
        Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 54);
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    ctx.set_visuals(visuals);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_theme_ids() {
        for &theme in ThemeId::ALL {
            assert_eq!(ThemeId::from_id(theme.id()), theme);
        }
        assert_eq!(ThemeId::from_id("unknown"), ThemeId::System);
        assert!(ThemeId::System.resolves_dark(Some(Theme::Dark)));
        assert!(!ThemeId::System.resolves_dark(Some(Theme::Light)));
    }
}

//! Built-in VS Code / Zed-inspired color themes for GoDeep (`v0.8`).

use eframe::egui::{self, Color32, Stroke, Visuals};

/// Named color theme identifiers persisted in `.godeep/config.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeId {
    Obsidian,
    TokyoNight,
    CatppuccinMocha,
    NordFrost,
    GruvboxDark,
    CleanLight,
}

impl ThemeId {
    pub const ALL: &'static [ThemeId] = &[
        ThemeId::Obsidian,
        ThemeId::TokyoNight,
        ThemeId::CatppuccinMocha,
        ThemeId::NordFrost,
        ThemeId::GruvboxDark,
        ThemeId::CleanLight,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Obsidian => "obsidian",
            Self::TokyoNight => "tokyo_night",
            Self::CatppuccinMocha => "catppuccin_mocha",
            Self::NordFrost => "nord_frost",
            Self::GruvboxDark => "gruvbox_dark",
            Self::CleanLight => "clean_light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Obsidian => "Obsidian Dark",
            Self::TokyoNight => "Tokyo Night",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::NordFrost => "Nord Frost",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::CleanLight => "Clean Light",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "tokyo_night" | "tokyo-night" => Self::TokyoNight,
            "catppuccin_mocha" | "catppuccin" => Self::CatppuccinMocha,
            "nord_frost" | "nord" => Self::NordFrost,
            "gruvbox_dark" | "gruvbox" => Self::GruvboxDark,
            "clean_light" | "light" => Self::CleanLight,
            _ => Self::Obsidian,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Obsidian => ThemePalette {
                is_dark: true,
                canvas: Color32::from_rgb(11, 15, 23),
                panel: Color32::from_rgb(16, 21, 31),
                rail: Color32::from_rgb(13, 17, 26),
                card: Color32::from_rgb(24, 31, 45),
                border: Color32::from_rgb(38, 48, 68),
                text: Color32::from_rgb(226, 232, 240),
                muted: Color32::from_rgb(139, 149, 167),
                accent: Color32::from_rgb(56, 189, 248),
                green: Color32::from_rgb(52, 211, 153),
                amber: Color32::from_rgb(251, 191, 36),
                red: Color32::from_rgb(248, 113, 113),
            },
            Self::TokyoNight => ThemePalette {
                is_dark: true,
                canvas: Color32::from_rgb(26, 27, 38),
                panel: Color32::from_rgb(22, 22, 30),
                rail: Color32::from_rgb(18, 19, 26),
                card: Color32::from_rgb(36, 40, 59),
                border: Color32::from_rgb(52, 59, 88),
                text: Color32::from_rgb(192, 202, 245),
                muted: Color32::from_rgb(120, 129, 164),
                accent: Color32::from_rgb(122, 162, 247),
                green: Color32::from_rgb(158, 206, 106),
                amber: Color32::from_rgb(224, 175, 104),
                red: Color32::from_rgb(247, 118, 142),
            },
            Self::CatppuccinMocha => ThemePalette {
                is_dark: true,
                canvas: Color32::from_rgb(30, 30, 46),
                panel: Color32::from_rgb(24, 24, 37),
                rail: Color32::from_rgb(17, 17, 27),
                card: Color32::from_rgb(49, 50, 68),
                border: Color32::from_rgb(69, 71, 90),
                text: Color32::from_rgb(205, 214, 244),
                muted: Color32::from_rgb(166, 173, 200),
                accent: Color32::from_rgb(137, 180, 250),
                green: Color32::from_rgb(166, 227, 161),
                amber: Color32::from_rgb(249, 226, 175),
                red: Color32::from_rgb(243, 139, 168),
            },
            Self::NordFrost => ThemePalette {
                is_dark: true,
                canvas: Color32::from_rgb(46, 52, 64),
                panel: Color32::from_rgb(36, 41, 51),
                rail: Color32::from_rgb(30, 34, 42),
                card: Color32::from_rgb(59, 66, 82),
                border: Color32::from_rgb(76, 86, 106),
                text: Color32::from_rgb(236, 239, 244),
                muted: Color32::from_rgb(160, 172, 192),
                accent: Color32::from_rgb(136, 192, 208),
                green: Color32::from_rgb(163, 190, 140),
                amber: Color32::from_rgb(235, 203, 139),
                red: Color32::from_rgb(191, 97, 106),
            },
            Self::GruvboxDark => ThemePalette {
                is_dark: true,
                canvas: Color32::from_rgb(40, 40, 40),
                panel: Color32::from_rgb(29, 32, 33),
                rail: Color32::from_rgb(22, 24, 25),
                card: Color32::from_rgb(60, 56, 54),
                border: Color32::from_rgb(80, 73, 69),
                text: Color32::from_rgb(235, 219, 178),
                muted: Color32::from_rgb(168, 153, 132),
                accent: Color32::from_rgb(254, 128, 25),
                green: Color32::from_rgb(184, 187, 38),
                amber: Color32::from_rgb(250, 189, 47),
                red: Color32::from_rgb(251, 73, 52),
            },
            Self::CleanLight => ThemePalette {
                is_dark: false,
                canvas: Color32::from_rgb(252, 253, 255),
                panel: Color32::from_rgb(241, 245, 249),
                rail: Color32::from_rgb(226, 232, 240),
                card: Color32::from_rgb(255, 255, 255),
                border: Color32::from_rgb(203, 213, 225),
                text: Color32::from_rgb(15, 23, 42),
                muted: Color32::from_rgb(100, 116, 139),
                accent: Color32::from_rgb(2, 132, 199),
                green: Color32::from_rgb(5, 150, 105),
                amber: Color32::from_rgb(217, 119, 6),
                red: Color32::from_rgb(220, 38, 38),
            },
        }
    }
}

/// Resolved semantic color tokens for the active IDE theme.
#[derive(Debug, Clone, Copy)]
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

/// Apply `theme` cleanly to the global `egui::Context`.
pub fn apply_theme(ctx: &egui::Context, theme: ThemeId) -> ThemePalette {
    let p = theme.palette();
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
        Color32::from_rgb(
            p.card.r().saturating_add(14),
            p.card.g().saturating_add(16),
            p.card.b().saturating_add(20),
        )
    } else {
        Color32::from_rgb(226, 232, 240)
    };
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 64);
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
        assert_eq!(ThemeId::from_id("unknown"), ThemeId::Obsidian);
    }
}

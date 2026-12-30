//! Crisp, anti-aliased vector icons drawn via `egui::Painter` for the Activity Bar.
//!
//! Uses pixel-aligned geometric strokes (Lucide / VS Code Codicon aesthetic)
//! with zero external font or image dependencies.

use std::f32::consts::TAU;

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};

use crate::theme::ThemePalette;

/// Activity Bar navigation icons rendered on the far-left rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityIcon {
    Explorer,
    Search,
    Git,
    History,
    Extensions,
    Debug,
    Settings,
}

/// Render a VS Code / Zed-style Activity Bar icon button with:
/// - a crisp left-edge active indicator bar,
/// - subtle rounded hover/active surface,
/// - an optional small badge dot (e.g., active debugger or dirty Git tree).
pub fn activity_rail_button(
    ui: &mut Ui,
    icon: ActivityIcon,
    active: bool,
    accent_override: Option<Color32>,
    pal: ThemePalette,
    tooltip: &str,
    badge_dot: Option<Color32>,
) -> Response {
    let size = Vec2::new(40.0, 38.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let id = ui.make_persistent_id(format!("activity_rail_{icon:?}"));
    let response = ui.interact(rect, id, Sense::click());
    let hovered = response.hovered();

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let active_color = accent_override.unwrap_or(pal.accent);

        // Subtle rounded background on active or hover
        if active || hovered {
            let bg = if active {
                Color32::from_rgba_unmultiplied(
                    active_color.r(),
                    active_color.g(),
                    active_color.b(),
                    28,
                )
            } else {
                Color32::from_rgba_unmultiplied(pal.text.r(), pal.text.g(), pal.text.b(), 16)
            };
            painter.rect_filled(rect.shrink2(Vec2::new(4.0, 2.0)), CornerRadius::same(7), bg);
        }

        // Signature left-edge vertical active indicator bar
        if active {
            let bar = Rect::from_min_max(
                Pos2::new(rect.left() - 1.0, rect.top() + 8.0),
                Pos2::new(rect.left() + 2.0, rect.bottom() - 8.0),
            );
            painter.rect_filled(bar, CornerRadius::same(2), active_color);
        }

        let icon_color = if active {
            active_color
        } else if hovered {
            pal.text
        } else {
            accent_override.unwrap_or(pal.muted)
        };

        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
        paint_icon(painter, icon_rect, icon, icon_color);

        if let Some(dot_color) = badge_dot {
            let dot_center = Pos2::new(rect.right() - 9.0, rect.top() + 9.0);
            painter.circle_filled(dot_center, 3.2, dot_color);
        }
    }

    response.on_hover_text(tooltip)
}

fn paint_icon(painter: &egui::Painter, r: Rect, icon: ActivityIcon, color: Color32) {
    let stroke = Stroke::new(1.6_f32, color);
    let thin = Stroke::new(1.3_f32, color);
    let c = r.center();

    match icon {
        ActivityIcon::Explorer => {
            // Layered clean document icon (front sheet + back sheet corner)
            let front = Rect::from_min_max(
                Pos2::new(r.left() + 2.0, r.top() + 1.0),
                Pos2::new(r.right() - 4.0, r.bottom() - 2.0),
            );
            painter.rect_stroke(front, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
            // Folded page lines inside front sheet
            painter.line_segment(
                [
                    Pos2::new(front.left() + 3.0, front.top() + 5.5),
                    Pos2::new(front.right() - 3.0, front.top() + 5.5),
                ],
                thin,
            );
            painter.line_segment(
                [
                    Pos2::new(front.left() + 3.0, front.top() + 9.5),
                    Pos2::new(front.right() - 4.5, front.top() + 9.5),
                ],
                thin,
            );
            // Subtle back document edge on right & bottom
            painter.line_segment(
                [
                    Pos2::new(front.right() + 3.0, front.top() + 3.5),
                    Pos2::new(front.right() + 3.0, front.bottom() + 2.5),
                ],
                thin,
            );
            painter.line_segment(
                [
                    Pos2::new(front.left() + 3.5, front.bottom() + 2.5),
                    Pos2::new(front.right() + 3.0, front.bottom() + 2.5),
                ],
                thin,
            );
        }

        ActivityIcon::Search => {
            // Crisp magnifying glass
            let glass_center = Pos2::new(c.x - 1.5, c.y - 1.5);
            let radius = 5.6;
            painter.circle_stroke(glass_center, radius, stroke);
            let handle_start = Pos2::new(glass_center.x + 4.1, glass_center.y + 4.1);
            let handle_end = Pos2::new(r.right() - 1.2, r.bottom() - 1.2);
            painter.line_segment([handle_start, handle_end], Stroke::new(1.8_f32, color));
        }

        ActivityIcon::Git => {
            // Classic 3-node Git branch graph
            let top_left = Pos2::new(r.left() + 4.5, r.top() + 3.5);
            let bot_left = Pos2::new(r.left() + 4.5, r.bottom() - 3.5);
            let top_right = Pos2::new(r.right() - 4.0, r.top() + 5.5);

            painter.line_segment(
                [
                    Pos2::new(top_left.x, top_left.y + 2.2),
                    Pos2::new(bot_left.x, bot_left.y - 2.2),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(top_right.x, top_right.y + 2.2),
                    Pos2::new(top_right.x, c.y + 1.5),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(top_right.x, c.y + 1.5),
                    Pos2::new(bot_left.x + 1.8, bot_left.y - 1.2),
                ],
                stroke,
            );
            for node in [top_left, bot_left, top_right] {
                painter.circle_stroke(node, 2.2, stroke);
            }
        }

        ActivityIcon::History => {
            // Counter-clockwise undo/history ring + clock hands
            let radius = 6.8;
            let segments = 18;
            let start_angle = -TAU * 0.35;
            let sweep = TAU * 0.80;
            let mut pts = Vec::with_capacity(segments + 1);
            for i in 0..=segments {
                let a = start_angle + sweep * (i as f32 / segments as f32);
                pts.push(Pos2::new(c.x + radius * a.cos(), c.y + radius * a.sin()));
            }
            painter.add(egui::Shape::line(pts, stroke));

            // Arrowhead at top-left
            let tip = Pos2::new(c.x - 4.8, c.y - 4.8);
            painter.line_segment([tip, Pos2::new(tip.x + 3.8, tip.y - 0.5)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x + 0.3, tip.y + 3.8)], stroke);

            // Minimal clock hands
            painter.line_segment([c, Pos2::new(c.x, c.y - 3.2)], thin);
            painter.line_segment([c, Pos2::new(c.x + 2.6, c.y + 1.4)], thin);
        }

        ActivityIcon::Extensions => {
            // Iconic VS Code 4-block bento grid (3 aligned + 1 offset top-right)
            let b = 6.2;
            let gap = 2.0;
            let bl = Rect::from_min_size(Pos2::new(r.left() + 1.5, c.y + gap * 0.5), Vec2::splat(b));
            let tl = Rect::from_min_size(
                Pos2::new(r.left() + 1.5, c.y - gap * 0.5 - b),
                Vec2::splat(b),
            );
            let br = Rect::from_min_size(
                Pos2::new(r.left() + 1.5 + b + gap, c.y + gap * 0.5),
                Vec2::splat(b),
            );
            let tr = Rect::from_min_size(
                Pos2::new(r.left() + 1.5 + b + gap + 1.5, c.y - gap * 0.5 - b - 1.5),
                Vec2::splat(b),
            );
            for block in [tl, bl, br, tr] {
                painter.rect_stroke(block, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
            }
        }

        ActivityIcon::Debug => {
            // Crisp Run/Debug triangle + circular breakpoint halo
            let tri = vec![
                Pos2::new(r.left() + 4.5, r.top() + 3.0),
                Pos2::new(r.right() - 2.5, c.y),
                Pos2::new(r.left() + 4.5, r.bottom() - 3.0),
            ];
            painter.add(egui::Shape::closed_line(tri, stroke));
            painter.circle_filled(Pos2::new(r.left() + 2.0, r.top() + 3.5), 1.8, color);
        }

        ActivityIcon::Settings => {
            // Clean 8-tooth geometric gear ring + center bore
            painter.circle_stroke(c, 3.0, stroke);
            painter.circle_stroke(c, 6.0, thin);
            for i in 0..8 {
                let angle = (i as f32) * (TAU / 8.0);
                let inner = Pos2::new(c.x + 6.0 * angle.cos(), c.y + 6.0 * angle.sin());
                let outer = Pos2::new(c.x + 8.3 * angle.cos(), c.y + 8.3 * angle.sin());
                painter.line_segment([inner, outer], Stroke::new(1.8_f32, color));
            }
        }
    }
}

/// Compact 24×24 vector toolbar buttons used in the Explorer and Top Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarIcon {
    NewFile,
    NewFolder,
    ExpandTree,
    CollapseAll,
    Refresh,
}

/// Render a subtle hover-pill vector icon button (VS Code Explorer header style).
pub fn toolbar_icon_button(
    ui: &mut Ui,
    icon: ToolbarIcon,
    pal: ThemePalette,
    tooltip: &str,
) -> Response {
    let size = Vec2::new(24.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if hovered {
            let bg = Color32::from_rgba_unmultiplied(pal.text.r(), pal.text.g(), pal.text.b(), 20);
            painter.rect_filled(rect, CornerRadius::same(5), bg);
        }
        let color = if hovered { pal.text } else { pal.muted };
        let r = Rect::from_center_size(rect.center(), Vec2::splat(14.0));
        let stroke = Stroke::new(1.4_f32, color);
        let c = r.center();

        match icon {
            ToolbarIcon::NewFile => {
                // Page outline with small '+' badge in bottom-right
                let doc = Rect::from_min_max(
                    Pos2::new(r.left() + 1.5, r.top() + 1.0),
                    Pos2::new(r.right() - 2.5, r.bottom() - 1.0),
                );
                painter.rect_stroke(doc, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
                let plus = Pos2::new(r.right() - 2.0, r.bottom() - 2.5);
                let p_stroke = Stroke::new(1.6_f32, pal.green);
                painter.line_segment(
                    [Pos2::new(plus.x - 2.8, plus.y), Pos2::new(plus.x + 2.8, plus.y)],
                    p_stroke,
                );
                painter.line_segment(
                    [Pos2::new(plus.x, plus.y - 2.8), Pos2::new(plus.x, plus.y + 2.8)],
                    p_stroke,
                );
            }
            ToolbarIcon::NewFolder => {
                paint_folder_glyph(painter, r, false, color);
                let plus = Pos2::new(r.right() - 1.5, r.bottom() - 2.0);
                let p_stroke = Stroke::new(1.6_f32, pal.accent);
                painter.line_segment(
                    [Pos2::new(plus.x - 2.5, plus.y), Pos2::new(plus.x + 2.5, plus.y)],
                    p_stroke,
                );
                painter.line_segment(
                    [Pos2::new(plus.x, plus.y - 2.5), Pos2::new(plus.x, plus.y + 2.5)],
                    p_stroke,
                );
            }
            ToolbarIcon::ExpandTree => {
                // Unfold / expand chevrons pointing up and down
                painter.line_segment(
                    [Pos2::new(c.x - 3.5, c.y - 1.5), Pos2::new(c.x, c.y - 5.0)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x, c.y - 5.0), Pos2::new(c.x + 3.5, c.y - 1.5)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x - 3.5, c.y + 1.5), Pos2::new(c.x, c.y + 5.0)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x, c.y + 5.0), Pos2::new(c.x + 3.5, c.y + 1.5)],
                    stroke,
                );
            }
            ToolbarIcon::CollapseAll => {
                // Fold / collapse chevrons pointing inward toward center
                painter.line_segment(
                    [Pos2::new(c.x - 3.5, c.y - 5.0), Pos2::new(c.x, c.y - 1.8)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x, c.y - 1.8), Pos2::new(c.x + 3.5, c.y - 5.0)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x - 3.5, c.y + 5.0), Pos2::new(c.x, c.y + 1.8)],
                    stroke,
                );
                painter.line_segment(
                    [Pos2::new(c.x, c.y + 1.8), Pos2::new(c.x + 3.5, c.y + 5.0)],
                    stroke,
                );
            }
            ToolbarIcon::Refresh => {
                let radius = 5.0;
                let mut pts = Vec::with_capacity(14);
                for i in 0..=13 {
                    let a = -TAU * 0.25 + TAU * 0.78 * (i as f32 / 13.0);
                    pts.push(Pos2::new(c.x + radius * a.cos(), c.y + radius * a.sin()));
                }
                painter.add(egui::Shape::line(pts, stroke));
                let tip = Pos2::new(c.x + 0.5, c.y - radius);
                painter.line_segment([tip, Pos2::new(tip.x - 3.2, tip.y - 1.2)], stroke);
                painter.line_segment([tip, Pos2::new(tip.x - 1.6, tip.y + 2.6)], stroke);
            }
        }
    }

    response.on_hover_text(tooltip)
}

/// Draw a crisp 1.4px vector chevron (`>` collapsed, `v` expanded).
pub fn paint_chevron(painter: &egui::Painter, rect: Rect, expanded: bool, color: Color32) {
    let stroke = Stroke::new(1.4_f32, color);
    let c = rect.center();
    if expanded {
        painter.line_segment(
            [Pos2::new(c.x - 3.2, c.y - 1.5), Pos2::new(c.x, c.y + 2.0)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x, c.y + 2.0), Pos2::new(c.x + 3.2, c.y - 1.5)],
            stroke,
        );
    } else {
        painter.line_segment(
            [Pos2::new(c.x - 1.5, c.y - 3.2), Pos2::new(c.x + 2.0, c.y)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x + 2.0, c.y), Pos2::new(c.x - 1.5, c.y + 3.2)],
            stroke,
        );
    }
}

/// Draw a crisp vector folder icon (closed or open).
pub fn paint_folder_glyph(painter: &egui::Painter, rect: Rect, open: bool, color: Color32) {
    let stroke = Stroke::new(1.3_f32, color);
    let l = rect.left() + 1.0;
    let r = rect.right() - 1.0;
    let t = rect.top() + 2.5;
    let b = rect.bottom() - 1.5;
    let tab_x = l + (r - l) * 0.42;

    let outline = vec![
        Pos2::new(l, t + 1.5),
        Pos2::new(l, t),
        Pos2::new(tab_x, t),
        Pos2::new(tab_x + 1.8, t + 1.8),
        Pos2::new(r, t + 1.8),
        Pos2::new(r, b),
        Pos2::new(l, b),
    ];
    painter.add(egui::Shape::closed_line(outline, stroke));
    if open {
        painter.line_segment(
            [Pos2::new(l + 1.5, t + 4.5), Pos2::new(r - 1.0, t + 4.5)],
            Stroke::new(1.1_f32, color),
        );
    }
}

/// Draw a crisp vector document icon with a subtle colored language indicator bar.
pub fn paint_file_glyph(
    painter: &egui::Painter,
    rect: Rect,
    accent: Color32,
    border: Color32,
) {
    let l = rect.left() + 2.0;
    let r = rect.right() - 2.0;
    let t = rect.top() + 1.2;
    let b = rect.bottom() - 1.2;
    let fold = 3.2;

    let outline = vec![
        Pos2::new(l, t),
        Pos2::new(r - fold, t),
        Pos2::new(r, t + fold),
        Pos2::new(r, b),
        Pos2::new(l, b),
    ];
    painter.add(egui::Shape::closed_line(outline, Stroke::new(1.2_f32, border)));
    // Colored language stripe inside the document icon
    painter.line_segment(
        [Pos2::new(l + 2.2, b - 3.2), Pos2::new(r - 2.2, b - 3.2)],
        Stroke::new(2.0_f32, accent),
    );
}

/// Draw a crisp 12×12 vector Git branch glyph (replaces missing Unicode `⎇` tofu).
pub fn paint_git_branch_glyph(painter: &egui::Painter, rect: Rect, color: Color32) {
    let st = Stroke::new(1.3_f32, color);
    let l = rect.left() + 3.0;
    let r = rect.right() - 2.5;
    let t = rect.top() + 2.5;
    let b = rect.bottom() - 2.5;
    let mid_y = rect.center().y;
    painter.line_segment([Pos2::new(l, t + 1.8), Pos2::new(l, b - 1.8)], st);
    painter.line_segment([Pos2::new(l, mid_y + 1.2), Pos2::new(r, t + 2.2)], st);
    painter.circle_stroke(Pos2::new(l, t + 1.2), 1.6, st);
    painter.circle_stroke(Pos2::new(l, b - 1.2), 1.6, st);
    painter.circle_stroke(Pos2::new(r, t + 1.8), 1.6, st);
}

/// Draw a crisp 4-point AI spark glyph via two convex diamonds (zero Unicode tofu).
pub fn paint_ai_spark(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let rx = rect.width() * 0.46;
    let ry = rect.height() * 0.46;
    let waist = 0.24;
    let vert = vec![
        Pos2::new(c.x, c.y - ry),
        Pos2::new(c.x + rx * waist, c.y),
        Pos2::new(c.x, c.y + ry),
        Pos2::new(c.x - rx * waist, c.y),
    ];
    let horiz = vec![
        Pos2::new(c.x - rx, c.y),
        Pos2::new(c.x, c.y - ry * waist),
        Pos2::new(c.x + rx, c.y),
        Pos2::new(c.x, c.y + ry * waist),
    ];
    painter.add(egui::Shape::convex_polygon(vert, color, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(horiz, color, Stroke::NONE));
}

/// Top-bar workspace switcher pill: vector folder + workspace name + vector chevron.
pub fn workspace_switcher_button(
    ui: &mut Ui,
    ws_name: &str,
    pal: ThemePalette,
    tooltip: &str,
) -> Response {
    let font = crate::theme::semibold_font(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(ws_name.to_string(), font, pal.text);
    let width = (16.0 + 6.0 + galley.size().x + 6.0 + 10.0 + 14.0).max(76.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if hovered {
            if pal.is_dark {
                Color32::from_rgb(48, 48, 52)
            } else {
                Color32::from_rgb(230, 230, 235)
            }
        } else {
            pal.card
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(6),
            bg,
            Stroke::new(1.0_f32, pal.border),
            egui::StrokeKind::Inside,
        );

        let folder_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 14.0, rect.center().y),
            Vec2::splat(13.0),
        );
        paint_folder_glyph(painter, folder_rect, false, pal.muted);

        let text_pos = Pos2::new(
            folder_rect.right() + 6.0,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, pal.text);

        let chev_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 12.0, rect.center().y),
            Vec2::splat(10.0),
        );
        paint_chevron(painter, chev_rect, true, pal.muted);
    }

    response.on_hover_text(tooltip)
}

/// Top-bar VS Code / Cursor-style Command Center search pill with vector magnifying glass.
pub fn command_palette_bar_button(
    ui: &mut Ui,
    hint: &str,
    shortcut: &str,
    pal: ThemePalette,
) -> Response {
    let width = 310.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if hovered {
            if pal.is_dark {
                Color32::from_rgb(44, 44, 48)
            } else {
                Color32::from_rgb(234, 234, 238)
            }
        } else {
            pal.card
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(6),
            bg,
            Stroke::new(1.0_f32, pal.border),
            egui::StrokeKind::Inside,
        );

        // Vector magnifying glass on left
        let lens = Pos2::new(rect.left() + 13.0, rect.center().y - 1.0);
        let stroke = Stroke::new(1.3_f32, pal.muted);
        painter.circle_stroke(lens, 4.0, stroke);
        painter.line_segment(
            [Pos2::new(lens.x + 2.8, lens.y + 2.8), Pos2::new(lens.x + 5.6, lens.y + 5.6)],
            stroke,
        );

        let hint_galley = ui.painter().layout_no_wrap(
            hint.to_string(),
            egui::FontId::proportional(12.0),
            pal.muted,
        );
        painter.galley(
            Pos2::new(rect.left() + 26.0, rect.center().y - hint_galley.size().y * 0.5),
            hint_galley,
            pal.muted,
        );

        let kbd_galley = ui.painter().layout_no_wrap(
            shortcut.to_string(),
            egui::FontId::monospace(10.5),
            pal.muted,
        );
        let kbd_w = kbd_galley.size().x + 10.0;
        let kbd_rect = Rect::from_min_size(
            Pos2::new(rect.right() - kbd_w - 5.0, rect.center().y - 8.5),
            Vec2::new(kbd_w, 17.0),
        );
        painter.rect(
            kbd_rect,
            CornerRadius::same(4),
            pal.panel,
            Stroke::new(1.0_f32, pal.border),
            egui::StrokeKind::Inside,
        );
        painter.galley(
            Pos2::new(
                kbd_rect.center().x - kbd_galley.size().x * 0.5,
                kbd_rect.center().y - kbd_galley.size().y * 0.5,
            ),
            kbd_galley,
            pal.muted,
        );
    }
    response.on_hover_text(format!("Open Command Palette ({shortcut})"))
}

/// Top-bar vector AI Agent toggle button (crisp 4-point spark + "AI").
pub fn ai_spark_toggle_button(
    ui: &mut Ui,
    active: bool,
    pal: ThemePalette,
    tooltip: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(48.0, 24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let fg = if active {
            pal.accent
        } else if hovered {
            pal.text
        } else {
            pal.muted
        };
        let painter = ui.painter();
        if active || hovered {
            let bg = if active {
                Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 28)
            } else {
                Color32::from_rgba_unmultiplied(pal.text.r(), pal.text.g(), pal.text.b(), 16)
            };
            painter.rect_filled(rect, CornerRadius::same(6), bg);
        }
        let spark_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 14.0, rect.center().y),
            Vec2::splat(13.0),
        );
        paint_ai_spark(painter, spark_rect, fg);

        let galley = ui
            .painter()
            .layout_no_wrap("AI".to_string(), crate::theme::semibold_font(12.0), fg);
        painter.galley(
            Pos2::new(spark_rect.right() + 4.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    response.on_hover_text(tooltip)
}

/// Icon variants for the Welcome screen START action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeIcon {
    OpenFolder,
    NewFile,
    CommandPalette,
}

/// Clean Welcome screen action button with vector glyph (zero emojis).
pub fn welcome_action_button(
    ui: &mut Ui,
    icon: WelcomeIcon,
    label: &str,
    primary: bool,
    pal: ThemePalette,
) -> Response {
    let fg = if primary { pal.accent } else { pal.text };
    let font = if primary {
        crate::theme::semibold_font(12.5)
    } else {
        egui::FontId::proportional(12.5)
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let width = 14.0 + 6.0 + galley.size().x + 20.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if primary {
            let alpha = if hovered { 42 } else { 24 };
            Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), alpha)
        } else if hovered {
            if pal.is_dark {
                Color32::from_rgb(50, 50, 54)
            } else {
                Color32::from_rgb(232, 232, 236)
            }
        } else {
            pal.panel
        };
        let border = if primary {
            Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 110)
        } else {
            pal.border
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(7),
            bg,
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 17.0, rect.center().y),
            Vec2::splat(13.0),
        );
        match icon {
            WelcomeIcon::OpenFolder => paint_folder_glyph(painter, icon_rect, true, fg),
            WelcomeIcon::NewFile => paint_file_glyph(painter, icon_rect, pal.accent, fg),
            WelcomeIcon::CommandPalette => {
                // Crisp `>_` command icon
                let st = Stroke::new(1.4_f32, fg);
                let c = icon_rect.center();
                painter.line_segment(
                    [Pos2::new(c.x - 4.5, c.y - 3.5), Pos2::new(c.x - 0.5, c.y)],
                    st,
                );
                painter.line_segment(
                    [Pos2::new(c.x - 0.5, c.y), Pos2::new(c.x - 4.5, c.y + 3.5)],
                    st,
                );
                painter.line_segment(
                    [Pos2::new(c.x + 1.0, c.y + 3.2), Pos2::new(c.x + 5.2, c.y + 3.2)],
                    st,
                );
            }
        }

        painter.galley(
            Pos2::new(icon_rect.right() + 7.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_button_in_bottom_up_activity_bar_receives_clicks() {
        let ctx = egui::Context::default();
        let pal = ThemePalette::dark();
        let mut settings_rect = Rect::NOTHING;
        let mut clicked = false;

        let draw = |ctx: &egui::Context, settings_rect: &mut Rect, clicked: &mut bool| {
            egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
                ui.label("top");
            });
            egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
                ui.label("status");
            });
            egui::SidePanel::left("activity_bar")
                .resizable(false)
                .exact_width(48.0)
                .frame(egui::Frame::default().fill(pal.rail).inner_margin(4))
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        for icon in [
                            ActivityIcon::Explorer,
                            ActivityIcon::Search,
                            ActivityIcon::Git,
                            ActivityIcon::History,
                            ActivityIcon::Extensions,
                            ActivityIcon::Debug,
                        ] {
                            let _ = activity_rail_button(ui, icon, false, None, pal, "tip", None);
                            ui.add_space(4.0);
                        }
                        ui.allocate_ui_with_layout(
                            ui.available_size(),
                            egui::Layout::bottom_up(egui::Align::Center),
                            |ui| {
                                ui.add_space(2.0);
                                let r = activity_rail_button(
                                    ui,
                                    ActivityIcon::Settings,
                                    false,
                                    None,
                                    pal,
                                    "Settings",
                                    None,
                                );
                                *settings_rect = r.rect;
                                if r.clicked() {
                                    *clicked = true;
                                }
                            },
                        );
                    });
                });
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("center");
            });
        };

        // Frame 1: measure layout
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let _ = ctx.run(raw.clone(), |ctx| draw(ctx, &mut settings_rect, &mut clicked));
        eprintln!("SETTINGS RECT: {settings_rect:?}");

        // Frame 2: pointer down at settings center
        let pos = settings_rect.center();
        raw.events = vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let _ = ctx.run(raw.clone(), |ctx| draw(ctx, &mut settings_rect, &mut clicked));

        // Frame 3: pointer up at settings center
        raw.events = vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }];
        let _ = ctx.run(raw, |ctx| draw(ctx, &mut settings_rect, &mut clicked));
        assert!(clicked, "Settings button click was NOT registered! rect={settings_rect:?}");
    }
}

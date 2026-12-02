//! Color themes (Settings → Display → Colors).

use eframe::egui::{self, Color32, Stroke, Visuals};
use uncmd_core::settings::ColorTheme;

/// Use `theme` for all windows.
pub fn apply(ctx: &egui::Context, theme: ColorTheme) {
    match theme {
        ColorTheme::Dark => {
            // egui's own look (dark, or light when the system is light).
            ctx.set_visuals_of(egui::Theme::Dark, Visuals::dark());
            ctx.set_visuals_of(egui::Theme::Light, Visuals::light());
            ctx.set_theme(egui::ThemePreference::System);
        }
        ColorTheme::DarkBlue => {
            ctx.set_visuals_of(egui::Theme::Dark, dark_blue());
            ctx.set_theme(egui::ThemePreference::Dark);
        }
        ColorTheme::ClassicBlue => {
            ctx.set_visuals_of(egui::Theme::Dark, classic_blue());
            ctx.set_theme(egui::ThemePreference::Dark);
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// As dark as egui's dark theme, with a slight blue tint.
fn dark_blue() -> Visuals {
    let mut v = Visuals::dark();
    v.panel_fill = rgb(24, 28, 38);
    v.window_fill = rgb(26, 31, 42);
    v.extreme_bg_color = rgb(13, 16, 24);
    v.faint_bg_color = rgb(30, 35, 48);
    v.code_bg_color = rgb(36, 42, 58);
    v.window_stroke = Stroke::new(1.0, rgb(50, 58, 78));
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = v.window_fill;
    w.noninteractive.weak_bg_fill = v.window_fill;
    w.noninteractive.bg_stroke = Stroke::new(1.0, rgb(52, 60, 80));
    w.inactive.bg_fill = rgb(44, 52, 70);
    w.inactive.weak_bg_fill = rgb(40, 47, 64);
    w.hovered.bg_fill = rgb(58, 68, 92);
    w.hovered.weak_bg_fill = rgb(54, 64, 86);
    w.hovered.bg_stroke = Stroke::new(1.0, rgb(100, 120, 160));
    w.active.bg_fill = rgb(66, 78, 106);
    w.active.weak_bg_fill = rgb(62, 74, 100);
    w.open.bg_fill = rgb(40, 47, 64);
    w.open.weak_bg_fill = rgb(40, 47, 64);
    v.selection.bg_fill = rgb(32, 86, 150);
    v.selection.stroke = Stroke::new(1.0, rgb(200, 225, 255));
    v
}

/// Blue panels, cyan text, white folders, yellow marks, a cyan cursor bar.
fn classic_blue() -> Visuals {
    let mut v = Visuals::dark();
    let cyan = rgb(110, 230, 235);
    let white = rgb(255, 255, 255);
    v.panel_fill = rgb(0, 30, 120);
    v.window_fill = rgb(0, 36, 132);
    v.extreme_bg_color = rgb(0, 18, 86);
    v.faint_bg_color = rgb(0, 38, 134);
    v.code_bg_color = rgb(0, 48, 150);
    v.window_stroke = Stroke::new(1.0, rgb(90, 160, 220));
    v.error_fg_color = rgb(255, 235, 80); // marked items
    v.warn_fg_color = rgb(255, 200, 80);
    v.hyperlink_color = rgb(160, 220, 255);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = v.window_fill;
    w.noninteractive.weak_bg_fill = v.window_fill;
    w.noninteractive.bg_stroke = Stroke::new(1.0, rgb(60, 120, 200));
    w.noninteractive.fg_stroke = Stroke::new(1.0, cyan);
    w.inactive.bg_fill = rgb(0, 64, 160);
    w.inactive.weak_bg_fill = rgb(0, 58, 150);
    w.inactive.fg_stroke = Stroke::new(1.0, cyan);
    w.hovered.bg_fill = rgb(0, 90, 185);
    w.hovered.weak_bg_fill = rgb(0, 84, 178);
    w.hovered.bg_stroke = Stroke::new(1.0, cyan);
    w.hovered.fg_stroke = Stroke::new(1.5, white);
    w.active.bg_fill = rgb(0, 110, 200);
    w.active.weak_bg_fill = rgb(0, 104, 196);
    w.active.fg_stroke = Stroke::new(2.0, white);
    w.open.bg_fill = rgb(0, 58, 150);
    w.open.weak_bg_fill = rgb(0, 58, 150);
    w.open.fg_stroke = Stroke::new(1.0, white);
    // (Dark enough for white text on the cursor bar.)
    v.selection.bg_fill = rgb(0, 122, 138);
    v.selection.stroke = Stroke::new(1.0, white);
    v
}

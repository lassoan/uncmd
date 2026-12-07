//! File icons: the system's icons on Windows, simple drawn icons elsewhere.

use std::collections::HashMap;

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use uncmd_core::listing::Entry;
use uncmd_core::settings::ToolButton;

pub const ICON_SIZE: f32 = 16.0;

#[derive(Default)]
pub struct IconCache {
    /// None = the system has no icon for this key (draw our own).
    #[allow(dead_code)] // only filled on Windows
    textures: HashMap<String, Option<egui::TextureHandle>>,
}

impl IconCache {
    /// Draw the icon for `entry` into a 16x16 cell.
    /// `local`: the entry is a real local file (allows per-file icons).
    pub fn show(&mut self, ui: &mut egui::Ui, entry: &Entry, parent: bool, local: bool) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(ICON_SIZE), egui::Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        if parent {
            draw_up(ui, rect);
            return;
        }
        // Hidden and system items are drawn faded, like in Explorer;
        // system items also get a small orange badge.
        let faded = entry.hidden || entry.system;
        #[cfg(windows)]
        let drawn = if let Some(tex) = self.system_icon(ui.ctx(), entry, local) {
            let tint = if faded { Color32::from_white_alpha(110) } else { Color32::WHITE };
            egui::Image::new((tex.id(), rect.size())).tint(tint).paint_at(ui, rect);
            true
        } else {
            false
        };
        #[cfg(not(windows))]
        let drawn = false;
        if !drawn {
            let _ = local;
            draw_builtin(ui, rect, entry);
            if faded {
                let bg = ui.visuals().panel_fill;
                ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 150));
            }
        }
        if entry.system {
            let c = rect.right_bottom() - Vec2::splat(3.5);
            ui.painter().circle(c, 3.0, Color32::from_rgb(235, 130, 30), Stroke::new(1.0, Color32::from_gray(30)));
        }
    }

    /// A large icon (thumbnail grid) into `rect`: the system's large icon if
    /// given (Windows), else the drawn one scaled up.
    pub fn paint_large(&mut self, ui: &egui::Ui, rect: Rect, entry: &Entry, parent: bool, system: Option<egui::TextureHandle>) {
        if !ui.is_rect_visible(rect) {
            return;
        }
        if parent {
            draw_up(ui, rect);
            return;
        }
        let faded = entry.hidden || entry.system;
        if let Some(tex) = system {
            let tint = if faded { Color32::from_white_alpha(110) } else { Color32::WHITE };
            let size = tex.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            egui::Image::new((tex.id(), size * scale)).tint(tint).paint_at(ui, Rect::from_center_size(rect.center(), size * scale));
        } else {
            draw_builtin(ui, rect, entry);
            if faded {
                let bg = ui.visuals().panel_fill;
                ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 150));
            }
        }
        if entry.system {
            let s = rect.width() / ICON_SIZE;
            let c = rect.right_bottom() - Vec2::splat(3.5 * s);
            ui.painter().circle(c, 3.0 * s, Color32::from_rgb(235, 130, 30), Stroke::new(s, Color32::from_gray(30)));
        }
    }

    /// The icon of a toolbar button: its icon file, else its program's icon
    /// (Windows; elsewhere buttons show their text only).
    pub fn button_icon(&mut self, ctx: &egui::Context, b: &ToolButton) -> Option<egui::TextureHandle> {
        #[cfg(windows)]
        {
            let key = format!("button:{}|{}", b.icon, b.command);
            if let Some(t) = self.textures.get(&key) {
                return t.clone();
            }
            // Relative paths: relative to the settings file's folder.
            use uncmd_core::command::{find_program, resolve_relative};
            let base = uncmd_core::settings::Settings::base_dir();
            let icon = resolve_relative(&b.icon, base.as_deref(), false);
            let file = if icon.trim().is_empty() {
                find_program(&resolve_relative(&b.command, base.as_deref(), true))
            } else {
                Some(icon.trim().trim_matches('"').into())
            };
            let tex = file.and_then(|f: std::path::PathBuf| crate::winshell::file_icon(&f, f.is_dir(), false)).map(|img| {
                let image = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba);
                ctx.load_texture(format!("icon:{key}"), image, egui::TextureOptions::LINEAR)
            });
            self.textures.insert(key, tex.clone());
            tex
        }
        #[cfg(not(windows))]
        {
            let _ = (ctx, b);
            None
        }
    }

    #[cfg(windows)]
    fn system_icon(&mut self, ctx: &egui::Context, entry: &Entry, local: bool) -> Option<egui::TextureHandle> {
        // Executables, shortcuts and icon files have their own icons; everything
        // else shares the icon of its type (no disk access).
        const OWN_ICON: &[&str] = &["exe", "lnk", "ico", "url", "msc", "cpl", "scr", "appref-ms"];
        let ext = entry.extension().to_ascii_lowercase();
        // (Not for online files: reading their icon would download them.)
        let per_file = local && !entry.is_dir && !entry.online && OWN_ICON.contains(&ext.as_str());
        let key = if entry.is_dir {
            "<folder>".to_owned()
        } else if per_file {
            entry.path.display().to_string()
        } else {
            format!(".{ext}")
        };
        if let Some(t) = self.textures.get(&key) {
            return t.clone();
        }
        if self.textures.len() > 4000 {
            self.textures.clear(); // bound memory when browsing many executables
        }
        let probe: &std::path::Path = if per_file { &entry.path } else { std::path::Path::new(if entry.is_dir { "folder" } else { key.as_str() }) };
        let tex = crate::winshell::file_icon(probe, entry.is_dir, !per_file).map(|img| {
            let image = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba);
            ctx.load_texture(format!("icon:{key}"), image, egui::TextureOptions::LINEAR)
        });
        self.textures.insert(key, tex.clone());
        tex
    }
}

/// File categories for the drawn icons.
fn category(entry: &Entry) -> (Color32, &'static str) {
    let ext = entry.extension().to_ascii_lowercase();
    match ext.as_str() {
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "xz" | "bz2" | "zst" | "jar" => (Color32::from_rgb(181, 137, 0), "zip"),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "webp" | "tif" | "tiff" | "ico" | "heic" => {
            (Color32::from_rgb(76, 175, 80), "img")
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" => (Color32::from_rgb(156, 39, 176), "snd"),
        "mp4" | "mkv" | "avi" | "mov" | "webm" => (Color32::from_rgb(229, 57, 53), "vid"),
        "rs" | "py" | "c" | "h" | "cpp" | "hpp" | "js" | "ts" | "java" | "go" | "cs" | "sh" | "toml" | "json" | "yml"
        | "yaml" | "xml" | "html" | "css" | "cmake" => (Color32::from_rgb(30, 136, 229), "code"),
        "exe" | "msi" | "app" | "bat" | "cmd" | "ps1" | "appimage" | "deb" | "rpm" | "dmg" => {
            (Color32::from_rgb(96, 125, 139), "app")
        }
        "pdf" => (Color32::from_rgb(211, 47, 47), "doc"),
        _ => (Color32::from_gray(150), "file"),
    }
}

/// A small cloud `w` wide centered at `center` (online files, download
/// button); with `arrow`, a down arrow in that color on it.
pub fn paint_cloud(p: &egui::Painter, center: Pos2, w: f32, fill: Color32, arrow: Option<Color32>) {
    let h = w * 0.62;
    let base = Rect::from_center_size(center + Vec2::new(0.0, h * 0.2), Vec2::new(w, h * 0.5));
    p.rect_filled(base, h * 0.25, fill);
    p.circle_filled(center + Vec2::new(-w * 0.2, h * 0.05), w * 0.21, fill);
    p.circle_filled(center + Vec2::new(w * 0.1, -h * 0.1), w * 0.29, fill);
    if let Some(c) = arrow {
        let a = w * 0.15;
        let tip = center + Vec2::new(0.0, h * 0.4);
        p.line_segment([center + Vec2::new(0.0, -h * 0.25), tip - Vec2::new(0.0, a * 0.9)], Stroke::new(w * 0.09, c));
        p.add(egui::Shape::convex_polygon(vec![tip, tip + Vec2::new(a, -a), tip + Vec2::new(-a, -a)], c, Stroke::NONE));
    }
}

// The drawn icons are designed on a 16x16 grid and scale with the rect.

fn draw_up(ui: &egui::Ui, r: Rect) {
    let s = r.width() / ICON_SIZE;
    let c = ui.visuals().text_color();
    let p = ui.painter();
    let mid = r.center().x;
    // A filled head keeps the tip sharp at any size (thick strokes meeting at
    // a point leave a blunt, chipped tip).
    let tip = Pos2::new(mid, r.top() + 2.0 * s);
    let head_base = r.top() + 8.0 * s;
    p.add(egui::Shape::convex_polygon(
        vec![tip, Pos2::new(mid + 4.5 * s, head_base), Pos2::new(mid - 4.5 * s, head_base)],
        c,
        Stroke::NONE,
    ));
    p.line_segment([Pos2::new(mid, head_base - 0.5 * s), Pos2::new(mid, r.bottom() - 2.5 * s)], Stroke::new(1.75 * s, c));
}

fn draw_builtin(ui: &egui::Ui, r: Rect, entry: &Entry) {
    let s = r.width() / ICON_SIZE;
    let v = |x: f32, y: f32| Vec2::new(x * s, y * s);
    let p = ui.painter();
    if entry.is_dir {
        let yellow = Color32::from_rgb(240, 190, 60);
        let tab = Rect::from_min_size(r.min + v(1.0, 2.0), v(6.0, 3.0));
        let body = Rect::from_min_max(r.min + v(1.0, 4.0), r.max - v(1.0, 2.0));
        p.rect_filled(tab, s, yellow);
        p.rect_filled(body, 1.5 * s, yellow);
        p.rect_stroke(body, 1.5 * s, Stroke::new(s, Color32::from_rgb(190, 140, 20)), egui::StrokeKind::Inside);
        return;
    }
    let (color, _) = category(entry);
    let page = Rect::from_min_max(r.min + v(3.0, 1.0), r.max - v(3.0, 1.0));
    p.rect_filled(page, s, Color32::from_gray(245));
    p.rect_stroke(page, s, Stroke::new(s, Color32::from_gray(120)), egui::StrokeKind::Inside);
    // Colored band showing the type.
    let band = Rect::from_min_max(
        Pos2::new(page.left() + s, page.bottom() - 6.0 * s),
        Pos2::new(page.right() - s, page.bottom() - s),
    );
    p.rect_filled(band, 0.0, color);
}

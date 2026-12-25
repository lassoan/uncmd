//! The Find window and the larger dialogs (Settings, Connect, Favorites…) as
//! separate OS windows ("viewports"), which can be moved outside the main
//! window and onto other monitors. Where egui cannot open more windows (native
//! Wayland, the headless tests) they are drawn inside the main window, as before.
//!
//! The windows are "immediate" viewports: drawn during the main window's frame,
//! with direct access to the app state. Their keyboard input goes straight to
//! their widgets (`raw_input_hook` only sees the main window's input).

use std::sync::{Arc, OnceLock};

use eframe::egui::{self, IconData, Pos2, Vec2, ViewportBuilder, ViewportClass, ViewportCommand, ViewportId};

/// The app icon, also used by these windows (set by `main`).
pub static ICON: OnceLock<Arc<IconData>> = OnceLock::new();

pub struct Spec<'a> {
    /// Identifies the window (and remembers its position).
    pub id: &'a str,
    pub title: &'a str,
    /// Size at the first opening.
    pub size: Vec2,
    /// Fit the window to its contents (not resizable by the user), like a
    /// dialog; otherwise a resizable window of `size`.
    pub fit: bool,
    /// Open over this part of the main window (in its coordinates), e.g. the
    /// active panel, each time; otherwise centered at the first opening and
    /// then where the user left it.
    pub over: Option<egui::Rect>,
}

/// Where a window of `size` opens over `area` (both in the same coordinates):
/// centered on it horizontally, near its top, kept inside `bounds`.
fn place_over(area: egui::Rect, size: Vec2, bounds: egui::Rect) -> Pos2 {
    let p = egui::pos2(area.center().x - size.x / 2.0, area.min.y + area.height() * 0.08);
    let max = (bounds.max - size).max(bounds.min);
    p.clamp(bounds.min, max)
}

pub struct Shown<R> {
    /// What `body` returned (None if it did not run).
    pub inner: Option<R>,
    /// The window's close button (×) was clicked.
    pub close: bool,
}

/// Are these windows separate OS windows (false: drawn inside the main one)?
pub fn separate(ctx: &egui::Context) -> bool {
    !ctx.embed_viewports()
}

pub fn viewport_id(id: &str) -> ViewportId {
    ViewportId::from_hash_of(("uncmd-viewport", id))
}

/// Bring this window to the front with the keyboard focus.
pub fn focus(ctx: &egui::Context, id: &str) {
    ctx.send_viewport_cmd_to(viewport_id(id), ViewportCommand::Focus);
}

/// Bring the main window to the front.
pub fn focus_main(ctx: &egui::Context) {
    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
}

/// Show the window for this frame (call it every frame while it is open;
/// stopping closes it). Call from the main window's frame.
pub fn show<R>(ctx: &egui::Context, spec: &Spec, body: impl FnOnce(&mut egui::Ui) -> R) -> Shown<R> {
    if !separate(ctx) {
        return show_inside(ctx, spec, body);
    }
    let vid = viewport_id(spec.id);
    // First opening: centered over the main window. Later: where it was left
    // (the builder's position only applies when the window is created).
    let pos_id = egui::Id::unique(("uncmd-viewport-pos", spec.id));
    let over = spec.over.filter(|r| r.is_positive()).and_then(|area| {
        let main = ctx.input(|i| i.viewport().inner_rect)?;
        Some(place_over(area.translate(main.min.to_vec2()), spec.size, main))
    });
    let pos = over.or_else(|| ctx.data(|d| d.get_temp::<Pos2>(pos_id))).or_else(|| {
        let main = ctx.input(|i| i.viewport().outer_rect)?;
        // Dialogs grow to fit their contents: start them in the upper part.
        let top = if spec.fit { main.min.y + main.height() * 0.12 } else { main.center().y - spec.size.y / 2.0 };
        let p = egui::pos2(main.center().x - spec.size.x / 2.0, top).max(main.min);
        ctx.data_mut(|d| d.insert_temp(pos_id, p));
        Some(p)
    });
    let mut builder = ViewportBuilder::default()
        .with_title(spec.title)
        .with_inner_size(spec.size)
        .with_resizable(!spec.fit);
    if spec.fit {
        builder = builder.with_minimize_button(false).with_maximize_button(false);
    } else {
        builder = builder.with_min_inner_size([320.0, 240.0]);
    }
    if let Some(p) = pos {
        builder = builder.with_position(p);
    }
    if let Some(icon) = ICON.get() {
        builder = builder.with_icon(icon.clone());
    }
    // A new OS window is blank (white) until its first frame is painted, and
    // a dialog's first frames measure and resize it: keep it hidden for those
    // frames, then show it. The count restarts when the window was closed
    // (not shown in the main window's previous pass).
    let frames_id = egui::Id::unique(("uncmd-viewport-frames", spec.id));
    let pass = ctx.cumulative_pass_nr();
    let frames = match ctx.data(|d| d.get_temp::<(u64, u32)>(frames_id)) {
        Some((last, n)) if pass <= last + 1 => n + u32::from(pass > last),
        _ => 0,
    };
    ctx.data_mut(|d| d.insert_temp(frames_id, (pass, frames)));
    const HIDDEN_FRAMES: u32 = 2;
    builder = builder.with_visible(frames >= HIDDEN_FRAMES);
    if frames < HIDDEN_FRAMES {
        ctx.request_repaint();
    } else if frames == HIDDEN_FRAMES {
        // Shown now: give it the keyboard, as a window opened visible gets.
        ctx.send_viewport_cmd_to(vid, ViewportCommand::Focus);
    }

    let mut body = Some(body);
    let fit = spec.fit;
    ctx.show_viewport_immediate(vid, builder, |ui, class| {
        let Some(body) = body.take() else { return Shown { inner: None, close: false } };
        if class == ViewportClass::EmbeddedWindow {
            return Shown { inner: Some(body(ui)), close: false };
        }
        let ctx = ui.ctx().clone();
        let close = ctx.input(|i| i.viewport().close_requested());
        // Remember where the user moved it.
        if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
            ctx.data_mut(|d| d.insert_temp(pos_id, r.min));
        }
        let whole = ui.max_rect();
        let mut inner = None;
        egui::CentralPanel::default().show(ui, |ui| {
            let r = ui.scope(body);
            inner = Some(r.inner);
            if fit {
                // Contents plus the panel's margin on both sides.
                let c = r.response.rect;
                let want = (c.max - whole.min + (c.min - whole.min)).ceil();
                let have = ctx.input(|i| i.viewport().inner_rect).map(|r| r.size());
                if have.is_some_and(|h| (h - want).abs().max_elem() > 1.0) {
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(want));
                }
            }
        });
        Shown { inner, close }
    })
}

/// The window drawn inside the main window.
pub fn show_inside<R>(ctx: &egui::Context, spec: &Spec, body: impl FnOnce(&mut egui::Ui) -> R) -> Shown<R> {
    let mut open = true;
    let mut window = egui::Window::new(spec.title).id(egui::Id::unique(spec.id)).collapsible(false);
    window = if let Some(area) = spec.over.filter(|r| r.is_positive()) {
        let size = Vec2::new(spec.size.x, 0.0);
        window.resizable(!spec.fit).fixed_pos(place_over(area, size, ctx.content_rect()))
    } else if spec.fit {
        window.resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
    } else {
        window.resizable(true).default_size(spec.size).open(&mut open)
    };
    let inner = window.show(ctx, body).and_then(|r| r.inner);
    Shown { inner, close: !open }
}

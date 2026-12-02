//! Drag-out spike: list a folder in an egui table and drag the selected
//! entries into the OS file manager (Explorer, Finder, Nautilus, Dolphin...).
//!
//! Usage: `cargo run -p dragout -- <folder>`

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui;
use egui_extras::{Column, TableBuilder};

struct Entry {
    name: String,
    path: PathBuf,
    size: u64,
    is_dir: bool,
}

struct App {
    dir: PathBuf,
    entries: Vec<Entry>,
    selected: Vec<bool>,
    anchor: Option<usize>,
    status: Arc<Mutex<String>>,
}

fn main() -> eframe::Result {
    #[cfg(target_os = "linux")]
    force_x11();

    let dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("current dir"));
    let dir = std::path::absolute(&dir).expect("absolute path");
    let app = App::new(dir);

    eframe::run_native(
        "uncmd drag-out spike",
        eframe::NativeOptions::default(),
        Box::new(|_cc| Ok(Box::new(app))),
    )
}

/// Our XDND implementation is X11-only. On a Wayland session, run through
/// XWayland unless UNCMD_NATIVE_WAYLAND is set.
#[cfg(target_os = "linux")]
fn force_x11() {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("UNCMD_NATIVE_WAYLAND").is_none()
    {
        eprintln!("Wayland session detected: using XWayland (set UNCMD_NATIVE_WAYLAND=1 to disable)");
        std::env::remove_var("WAYLAND_DISPLAY");
    }
}

impl App {
    fn new(dir: PathBuf) -> Self {
        let mut entries: Vec<Entry> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| {
                        let md = e.metadata().ok();
                        Entry {
                            name: e.file_name().to_string_lossy().into_owned(),
                            path: e.path(),
                            size: md.as_ref().map_or(0, |m| m.len()),
                            is_dir: md.as_ref().is_some_and(|m| m.is_dir()),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let n = entries.len();
        Self {
            dir,
            entries,
            selected: vec![false; n],
            anchor: None,
            status: Arc::new(Mutex::new("idle".to_owned())),
        }
    }

    fn click(&mut self, i: usize, m: egui::Modifiers) {
        if m.shift {
            if let Some(a) = self.anchor {
                if !m.command {
                    self.selected.fill(false);
                }
                self.selected[a.min(i)..=a.max(i)].fill(true);
                return;
            }
        }
        if m.command {
            self.selected[i] = !self.selected[i];
        } else {
            self.selected.fill(false);
            self.selected[i] = true;
        }
        self.anchor = Some(i);
    }

    fn start_drag(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = self
            .entries
            .iter()
            .zip(&self.selected)
            .filter(|(_, &s)| s)
            .map(|(e, _)| e.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        *self.status.lock().unwrap() = format!("dragging {} item(s)...", paths.len());
        let (status, ctx) = (self.status.clone(), ctx.clone());
        let on_done = move |msg: String| {
            eprintln!("{msg}");
            *status.lock().unwrap() = msg;
            ctx.request_repaint();
        };
        if let Err(err) = uncmd_dragout::start_file_drag(frame, paths, on_done) {
            *self.status.lock().unwrap() = format!("drag failed: {err}");
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // Selectable labels would swallow the row's click/drag.
        ui.style_mut().interaction.selectable_labels = false;

        ui.heading(self.dir.display().to_string());
        ui.label("Select entries (Ctrl/Cmd, Shift for multiple), then drag them onto a file manager or the desktop.");
        ui.label(format!("Status: {}", self.status.lock().unwrap()));
        ui.separator();

        let modifiers = ui.input(|i| i.modifiers);
        let ctx = ui.ctx().clone();
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let mut clicked = None;
        let mut drag_started = None;

        TableBuilder::new(ui)
            .striped(true)
            .sense(egui::Sense::click_and_drag())
            .column(Column::remainder().at_least(200.0))
            .column(Column::auto().at_least(90.0))
            .header(row_height, |mut header| {
                header.col(|ui| {
                    ui.strong("Name");
                });
                header.col(|ui| {
                    ui.strong("Size");
                });
            })
            .body(|body| {
                body.rows(row_height, self.entries.len(), |mut row| {
                    let i = row.index();
                    let e = &self.entries[i];
                    row.set_selected(self.selected[i]);
                    row.col(|ui| {
                        let name = if e.is_dir { format!("[{}]", e.name) } else { e.name.clone() };
                        ui.add(egui::Label::new(name).selectable(false));
                    });
                    row.col(|ui| {
                        let size = if e.is_dir { "<DIR>".to_owned() } else { e.size.to_string() };
                        ui.add(egui::Label::new(size).selectable(false));
                    });
                    let resp = row.response();
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    if resp.drag_started() {
                        drag_started = Some(i);
                    }
                });
            });

        if let Some(i) = clicked {
            self.click(i, modifiers);
        }
        if let Some(i) = drag_started {
            if !self.selected[i] {
                self.click(i, egui::Modifiers::NONE);
            }
            self.start_drag(frame, &ctx);
        }
    }
}

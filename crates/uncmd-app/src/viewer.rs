//! The built-in file viewer (F3 when no viewer program is set): text with a
//! selectable character encoding, binary (fixed line length), hex, and
//! images. Each file opens in its own window (see `viewport`).
//!
//! Keys: 1 text, 2 binary, 3 hex, 4 image; A ANSI, S DOS, 7 UTF-8,
//! 6 UTF-16; W wrap; arrows / PgUp / PgDn / Home / End scroll; Esc closes.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Key, RichText};
use uncmd_core::textcodec::{self, Codec};
use uncmd_core::thumbnail::{Thumbnail, Thumbnailer};
use uncmd_core::util::format_size;

use crate::viewport;

/// Files are read up to this size (the rest is not shown).
const MAX_BYTES: u64 = 256 << 20;
/// Bytes per line in the binary view.
const BINARY_WIDTH: usize = 80;
/// The largest image side uploaded as a texture.
const MAX_IMAGE_SIDE: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Text,
    Binary,
    Hex,
    Image,
}

enum ImageState {
    Loading(Receiver<Result<Thumbnail, String>>),
    Ready(egui::TextureHandle, [u32; 2]),
    Failed(String),
}

pub struct Viewer {
    /// Window name (each viewer is its own window).
    name: String,
    path: PathBuf,
    bytes: Vec<u8>,
    /// Size on disk (more than `bytes` when cut at MAX_BYTES).
    file_size: u64,
    error: Option<String>,
    mode: Mode,
    codec: Codec,
    /// The encoding was detected (not chosen).
    auto_codec: bool,
    wrap: bool,
    /// Decoded text and its line ranges, for `codec`.
    text: Option<(Codec, String, Vec<Range<usize>>)>,
    /// Wrapped rows: (columns, ranges into the text).
    wrapped: Option<(usize, Vec<Range<usize>>)>,
    image: Option<ImageState>,
    /// Scroll position (rows) last frame, and a scroll requested by a key.
    first_row: usize,
    page_rows: usize,
    scroll_to: Option<usize>,
}

/// What the app should do after a frame.
pub enum ViewerAction {
    None,
    Close,
    /// Open the file with the system's default program.
    OpenExternally(PathBuf),
}

impl Viewer {
    pub fn open(path: &Path, serial: u64) -> Viewer {
        let (bytes, file_size, error) = match read_start(path) {
            Ok((b, size)) => (b, size, None),
            Err(e) => (Vec::new(), 0, Some(e.to_string())),
        };
        let codec = textcodec::detect(&bytes);
        let mode = if Thumbnailer::with_raster().supports(path) {
            Mode::Image
        } else if textcodec::looks_binary(&bytes) {
            Mode::Hex
        } else {
            Mode::Text
        };
        Viewer {
            name: format!("viewer-{serial}"),
            path: path.to_path_buf(),
            bytes,
            file_size,
            error,
            mode,
            codec,
            auto_codec: true,
            wrap: false,
            text: None,
            wrapped: None,
            image: None,
            first_row: 0,
            page_rows: 20,
            scroll_to: None,
        }
    }

    /// Draw the window; returns what the app should do.
    pub fn show(&mut self, ctx: &egui::Context) -> ViewerAction {
        let title = format!("{} - uncmd viewer", self.path.display());
        let name = self.name.clone();
        let spec = viewport::Spec { id: &name, title: &title, size: egui::vec2(1000.0, 720.0), fit: false, over: None };
        let shown = viewport::show(ctx, &spec, |ui| self.contents(ui));
        if shown.close {
            return ViewerAction::Close;
        }
        shown.inner.unwrap_or(ViewerAction::None)
    }

    fn contents(&mut self, ui: &mut egui::Ui) -> ViewerAction {
        let mut action = ViewerAction::None;
        // Keys (no text field here, so plain letters are free).
        let keys = ui.ctx().input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            let p = |k| plain && i.key_pressed(k);
            (
                [p(Key::Num1), p(Key::Num2), p(Key::Num3), p(Key::Num4)],
                [p(Key::A), p(Key::S), p(Key::Num7), p(Key::Num6), p(Key::W)],
                i.key_pressed(Key::Escape),
                [
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::PageUp),
                    i.key_pressed(Key::PageDown),
                    i.key_pressed(Key::Home),
                    i.key_pressed(Key::End),
                ],
            )
        });
        let (modes, [ansi, dos, utf8, utf16, wrap], escape, nav) = keys;
        if escape {
            return ViewerAction::Close;
        }
        for (i, m) in [Mode::Text, Mode::Binary, Mode::Hex, Mode::Image].into_iter().enumerate() {
            if modes[i] {
                self.set_mode(m);
            }
        }
        if ansi {
            self.set_codec(textcodec::ansi());
        }
        if dos {
            self.set_codec(textcodec::dos());
        }
        if utf8 {
            self.set_codec(Codec::Utf8);
        }
        if utf16 {
            self.set_codec(Codec::Utf16Le);
        }
        if wrap {
            self.wrap = !self.wrap;
        }

        egui::containers::menu::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Open with the default program").clicked() {
                    action = ViewerAction::OpenExternally(self.path.clone());
                }
                if ui.add(egui::Button::new("Close").shortcut_text("Esc")).clicked() {
                    action = ViewerAction::Close;
                }
            });
            ui.menu_button("View", |ui| {
                for (m, label, key) in [
                    (Mode::Text, "Text", "1"),
                    (Mode::Binary, "Binary (fixed line length)", "2"),
                    (Mode::Hex, "Hex", "3"),
                    (Mode::Image, "Image", "4"),
                ] {
                    if ui.add(egui::Button::selectable(self.mode == m, label).shortcut_text(key)).clicked() {
                        self.set_mode(m);
                    }
                }
                ui.separator();
                if ui.add(egui::Button::selectable(self.wrap, "Wrap text").shortcut_text("W")).clicked() {
                    self.wrap = !self.wrap;
                }
            });
            ui.menu_button("Encoding", |ui| {
                let detected = textcodec::detect(&self.bytes);
                if ui.add(egui::Button::selectable(self.auto_codec, format!("Detect ({})", detected.name()))).clicked() {
                    self.codec = detected;
                    self.auto_codec = true;
                }
                ui.separator();
                let (ansi, dos) = (textcodec::ansi(), textcodec::dos());
                let sel = |c: Codec| !self.auto_codec && self.codec == c;
                let mut pick = None;
                if ui.add(egui::Button::selectable(sel(ansi), format!("ANSI ({})", ansi.name())).shortcut_text("A")).clicked() {
                    pick = Some(ansi);
                }
                if ui.add(egui::Button::selectable(sel(dos), format!("DOS ({})", dos.name())).shortcut_text("S")).clicked() {
                    pick = Some(dos);
                }
                ui.separator();
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    for (label, c) in textcodec::choices() {
                        let key = match c {
                            Codec::Utf8 => "7",
                            Codec::Utf16Le => "6",
                            _ => "",
                        };
                        if ui.add(egui::Button::selectable(sel(c), label).shortcut_text(key)).clicked() {
                            pick = Some(c);
                        }
                    }
                });
                if let Some(c) = pick {
                    self.set_codec(c);
                }
            });
        });

        // Status line at the bottom.
        let status = self.status();
        egui::Panel::bottom(egui::Id::unique(("viewer-status", &self.name))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.weak(status);
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
                return;
            }
            match self.mode {
                Mode::Image => self.image_ui(ui),
                _ => self.rows_ui(ui, nav),
            }
        });
        action
    }

    fn status(&self) -> String {
        let mode = match self.mode {
            Mode::Text => "Text",
            Mode::Binary => "Binary",
            Mode::Hex => "Hex",
            Mode::Image => "Image",
        };
        let mut s = format!("{mode} · {} · {}", self.codec.name(), format_size(self.file_size));
        if (self.bytes.len() as u64) < self.file_size {
            s += &format!(" (first {} shown)", format_size(self.bytes.len() as u64));
        }
        if let (Mode::Text, Some((_, _, lines))) = (self.mode, &self.text) {
            s += &format!(" · {} lines", lines.len());
        }
        s += " · 1-4 view, A/S/7/6 encoding, W wrap, Esc close";
        s
    }

    fn set_mode(&mut self, m: Mode) {
        if self.mode != m {
            self.mode = m;
            self.scroll_to = Some(0);
        }
    }

    fn set_codec(&mut self, c: Codec) {
        self.codec = c;
        self.auto_codec = false;
    }

    /// Text / binary / hex: rows drawn only where visible.
    fn rows_ui(&mut self, ui: &mut egui::Ui, nav: [bool; 6]) {
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);
        if self.mode == Mode::Text {
            self.ensure_text();
            let cols = ((ui.available_width() - 20.0) / char_w).floor().max(20.0) as usize;
            if self.wrap && self.wrapped.as_ref().is_none_or(|(c, _)| *c != cols) {
                let (_, text, lines) = self.text.as_ref().expect("decoded");
                self.wrapped = Some((cols, wrap_lines(text, lines, cols)));
            }
        }
        let rows = self.row_count();
        let [up, down, pgup, pgdn, home, end] = nav;
        let page = self.page_rows.max(1);
        let target = if up {
            Some(self.first_row.saturating_sub(1))
        } else if down {
            Some(self.first_row + 1)
        } else if pgup {
            Some(self.first_row.saturating_sub(page))
        } else if pgdn {
            Some(self.first_row + page)
        } else if home {
            Some(0)
        } else if end {
            Some(rows)
        } else {
            None
        };
        if target.is_some() {
            self.scroll_to = target;
        }
        let spacing = ui.spacing().item_spacing.y;
        let mut area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt("viewer-rows");
        if let Some(r) = self.scroll_to.take() {
            let max_first = rows.saturating_sub(page);
            area = area.vertical_scroll_offset(r.min(max_first) as f32 * (row_h + spacing));
        }
        let out = area.show_rows(ui, row_h, rows, |ui, range| {
            for i in range {
                let line = self.row_text(i);
                ui.add(egui::Label::new(RichText::new(line).monospace()).extend());
            }
        });
        let stride = row_h + spacing;
        self.first_row = (out.state.clamped_offset().y / stride).round() as usize;
        self.page_rows = ((out.inner_rect.height() / stride) as usize).saturating_sub(1).max(1);
    }

    fn ensure_text(&mut self) {
        if self.text.as_ref().is_some_and(|(c, _, _)| *c == self.codec) {
            return;
        }
        let text = textcodec::decode(&self.bytes, self.codec);
        let lines = split_lines(&text);
        self.text = Some((self.codec, text, lines));
        self.wrapped = None;
    }

    fn row_count(&self) -> usize {
        match self.mode {
            Mode::Text => {
                if self.wrap {
                    self.wrapped.as_ref().map_or(0, |(_, r)| r.len())
                } else {
                    self.text.as_ref().map_or(0, |(_, _, l)| l.len())
                }
            }
            Mode::Binary => self.bytes.len().div_ceil(BINARY_WIDTH),
            Mode::Hex => self.bytes.len().div_ceil(16),
            Mode::Image => 0,
        }
    }

    fn row_text(&self, i: usize) -> String {
        match self.mode {
            Mode::Text => {
                let Some((_, text, lines)) = &self.text else { return String::new() };
                let r = if self.wrap {
                    self.wrapped.as_ref().and_then(|(_, w)| w.get(i)).cloned()
                } else {
                    lines.get(i).cloned()
                };
                r.map(|r| printable(&text[r])).unwrap_or_default()
            }
            Mode::Binary => {
                let start = i * BINARY_WIDTH;
                let chunk = &self.bytes[start..(start + BINARY_WIDTH).min(self.bytes.len())];
                chunk.iter().map(|&b| textcodec::byte_char(b, self.codec)).collect()
            }
            Mode::Hex => hex_row(&self.bytes, i * 16, self.codec),
            Mode::Image => String::new(),
        }
    }

    fn image_ui(&mut self, ui: &mut egui::Ui) {
        if self.image.is_none() {
            let (tx, rx) = mpsc::channel();
            let (path, ctx) = (self.path.clone(), ui.ctx().clone());
            std::thread::spawn(move || {
                let _ = tx.send(Thumbnailer::with_raster().generate(&path, MAX_IMAGE_SIDE));
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            });
            self.image = Some(ImageState::Loading(rx));
        }
        if let Some(ImageState::Loading(rx)) = &self.image {
            if let Ok(r) = rx.try_recv() {
                self.image = Some(match r {
                    Ok(t) => {
                        let img = egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba);
                        let tex = ui.ctx().load_texture(format!("viewer:{}", self.path.display()), img, egui::TextureOptions::LINEAR);
                        ImageState::Ready(tex, [t.width, t.height])
                    }
                    Err(e) => ImageState::Failed(e),
                });
            }
        }
        match &self.image {
            Some(ImageState::Ready(tex, [w, h])) => {
                // Fit larger images to the window, centered; smaller ones 1:1.
                let avail = ui.available_size();
                let size = egui::vec2(*w as f32, *h as f32);
                let scale = (avail.x / size.x).min(avail.y / size.y).min(1.0);
                ui.centered_and_justified(|ui| {
                    ui.add(egui::Image::new((tex.id(), size * scale)));
                });
            }
            Some(ImageState::Failed(e)) => {
                ui.label(format!("Not an image this viewer can show ({e}). Press 1 for text or 3 for hex."));
            }
            _ => {
                ui.spinner();
            }
        }
    }
}

fn read_start(path: &Path) -> std::io::Result<(Vec<u8>, u64)> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    let mut bytes = Vec::with_capacity(size.min(MAX_BYTES) as usize);
    f.take(MAX_BYTES).read_to_end(&mut bytes)?;
    Ok((bytes, size))
}

/// Line ranges of `text`, without the line ends (\n, \r\n, \r).
fn split_lines(text: &str) -> Vec<Range<usize>> {
    let b = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\n' => {
                lines.push(start..i);
                start = i + 1;
            }
            b'\r' => {
                lines.push(start..i);
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < b.len() || lines.is_empty() {
        lines.push(start..b.len());
    }
    lines
}

/// Lines cut into rows of at most `cols` characters (tabs count as 8).
fn wrap_lines(text: &str, lines: &[Range<usize>], cols: usize) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(lines.len());
    for r in lines {
        let line = &text[r.clone()];
        let mut start = 0;
        let mut col = 0;
        for (i, c) in line.char_indices() {
            let w = if c == '\t' { 8 - col % 8 } else { 1 };
            if col + w > cols && i > start {
                out.push(r.start + start..r.start + i);
                start = i;
                col = 0;
            }
            col += if c == '\t' { 8 - col % 8 } else { 1 };
        }
        out.push(r.start + start..r.end);
    }
    out
}

/// Tabs expanded, other control characters shown as '·'.
fn printable(line: &str) -> String {
    let mut s = String::with_capacity(line.len());
    let mut col = 0;
    for c in line.chars() {
        if c == '\t' {
            let n = 8 - col % 8;
            s.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else {
            s.push(if c.is_control() { '·' } else { c });
            col += 1;
        }
    }
    s
}

/// "00000010  48 65 6C 6C 6F …  Hello…"
fn hex_row(bytes: &[u8], start: usize, codec: Codec) -> String {
    let chunk = &bytes[start..(start + 16).min(bytes.len())];
    let mut s = format!("{start:08X}  ");
    for i in 0..16 {
        match chunk.get(i) {
            Some(b) => s += &format!("{b:02X} "),
            None => s += "   ",
        }
        if i == 7 {
            s.push(' ');
        }
    }
    s.push(' ');
    s.extend(chunk.iter().map(|&b| textcodec::byte_char(b, codec)));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_rows_hex() {
        let t = "a\r\nbb\rc\n\tx";
        let lines = split_lines(t);
        let got: Vec<&str> = lines.iter().map(|r| &t[r.clone()]).collect();
        assert_eq!(got, ["a", "bb", "c", "\tx"]);
        assert_eq!(printable("\tx\u{1}"), "        x·");
        let long = "abcdefghij";
        let rows = wrap_lines(long, &split_lines(long), 4);
        let got: Vec<&str> = rows.iter().map(|r| &long[r.clone()]).collect();
        assert_eq!(got, ["abcd", "efgh", "ij"]);
        assert_eq!(
            hex_row(b"Hello, world!\x00\xFF.", 0, Codec::Utf8),
            "00000000  48 65 6C 6C 6F 2C 20 77  6F 72 6C 64 21 00 FF 2E  Hello, world!...",
        );
    }

    #[test]
    fn opens_files_in_the_right_mode() {
        let dir = std::env::temp_dir().join(format!("uncmd-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("a.txt");
        std::fs::write(&txt, "line 1\nline 2\n").unwrap();
        let bin = dir.join("a.bin");
        std::fs::write(&bin, b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xFF\xFF\x00\x00rest").unwrap();
        let mut v = Viewer::open(&txt, 1);
        assert_eq!(v.mode, Mode::Text);
        v.ensure_text();
        assert_eq!(v.row_count(), 2);
        assert_eq!(v.row_text(1), "line 2");
        assert_eq!(Viewer::open(&bin, 2).mode, Mode::Hex);
        assert_eq!(Viewer::open(&dir.join("x.png"), 3).mode, Mode::Image);
        assert!(Viewer::open(&dir.join("missing.txt"), 4).error.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

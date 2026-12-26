//! Windows-style access keys in dialogs. A label written as "&Start search"
//! is drawn as "Start search" with the S underlined while Alt is held
//! (always with UNCMD_MNEMONICS=always), and Alt+S activates the widget:
//! a button is clicked, a checkbox toggled, a radio button selected, and a
//! field label focuses its field. "&&" is a literal "&".
//!
//! The pressed Alt+letter is taken from the input once per frame (`begin`),
//! and the first widget drawn with that letter gets it. While the file panels
//! have the keyboard, Alt+letters never get here (they are quick search).

use eframe::egui::{self, text::LayoutJob, Color32, Response, Stroke, TextFormat, TextStyle, WidgetText};

/// One state per window (each OS window has its own input and pass numbers).
fn state_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique("uncmd-mnemonic").with(ctx.viewport_id())
}

/// Take this frame's Alt+letter (no Ctrl) from the input, with the letter's
/// text event. Calling it again in the same frame does nothing.
pub fn begin(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    let id = state_id(ctx); // not inside ctx.data: that holds the lock
    let begun = ctx.data(|d| d.get_temp::<(u64, Option<char>)>(id)).is_some_and(|(p, _)| p == pass);
    if begun {
        return;
    }
    let key = ctx.input_mut(|i| {
        let pos = i.events.iter().position(|e| {
            matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                if modifiers.alt && !modifiers.command && !modifiers.ctrl && key_letter(*key).is_some())
        })?;
        let egui::Event::Key { key, .. } = i.events.remove(pos) else { return None };
        let c = key_letter(key)?;
        i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t.chars().all(|t| t.to_ascii_lowercase() == c)));
        Some(c)
    });
    ctx.data_mut(|d| d.insert_temp(id, (pass, key)));
}

/// Did Alt + this label's letter get pressed this frame? Consumes it.
pub fn pressed(ctx: &egui::Context, label: &str) -> bool {
    let Some(k) = key_of(label) else { return false };
    let id = state_id(ctx);
    let hit = ctx.data(|d| d.get_temp::<(u64, Option<char>)>(id)).is_some_and(|(_, key)| key == Some(k));
    if hit {
        let pass = ctx.cumulative_pass_nr(); // not inside data_mut: that holds the lock
        ctx.data_mut(|d| d.insert_temp(id, (pass, None::<char>)));
    }
    hit
}

/// A button or checkbox response, also "clicked" by its Alt+letter.
pub struct Hit {
    pub response: Response,
    key: bool,
}

impl Hit {
    pub fn clicked(&self) -> bool {
        self.key || self.response.clicked()
    }
    pub fn on_hover_text(self, text: impl Into<WidgetText>) -> Self {
        Hit { response: self.response.on_hover_text(text), key: self.key }
    }
    pub fn on_disabled_hover_text(self, text: impl Into<WidgetText>) -> Self {
        Hit { response: self.response.on_disabled_hover_text(text), key: self.key }
    }
}

pub fn button(ui: &mut egui::Ui, label: &str) -> Hit {
    button_enabled(ui, true, label)
}

pub fn button_enabled(ui: &mut egui::Ui, enabled: bool, label: &str) -> Hit {
    let response = ui.add_enabled(enabled, egui::Button::new(text(ui, label)));
    let key = enabled && ui.is_enabled() && pressed(ui.ctx(), label);
    Hit { response, key }
}

/// The dialog's default button, the one Enter presses: an ordinary button
/// with a border in the selection color (as Windows and Qt mark it).
pub fn default_button(ui: &mut egui::Ui, label: &str) -> Hit {
    let response = ui.add(default_widget(ui, label));
    let key = ui.is_enabled() && pressed(ui.ctx(), label);
    Hit { response, key }
}

/// The look of [`default_button`], for a caller that handles the Alt+letter
/// itself.
pub fn default_widget(ui: &egui::Ui, label: &str) -> egui::Button<'static> {
    let border = egui::Stroke::new(1.5, ui.visuals().selection.bg_fill);
    egui::Button::new(text(ui, label)).stroke(border)
}

pub fn checkbox(ui: &mut egui::Ui, value: &mut bool, label: &str) -> Response {
    let mut r = ui.checkbox(value, text(ui, label));
    if ui.is_enabled() && pressed(ui.ctx(), label) {
        *value = !*value;
        r.mark_changed();
    }
    r
}

pub fn radio<T: PartialEq>(ui: &mut egui::Ui, current: &mut T, value: T, label: &str) -> Response {
    let selected = *current == value;
    let mut r = ui.radio(selected, text(ui, label));
    if (r.clicked() || (ui.is_enabled() && pressed(ui.ctx(), label))) && !selected {
        *current = value;
        r.mark_changed();
    }
    r
}

/// The label of a text field: true when its Alt+letter was pressed (the
/// caller focuses the field).
pub fn field_label(ui: &mut egui::Ui, label: &str) -> bool {
    ui.label(text(ui, label));
    pressed(ui.ctx(), label)
}

/// The label text, with the access key underlined while Alt is held.
pub fn text(ui: &egui::Ui, label: &str) -> WidgetText {
    styled(ui, label, TextStyle::Button, Color32::PLACEHOLDER)
}

/// Like `text`, in the small font (for `small_button`).
pub fn small(ui: &egui::Ui, label: &str) -> WidgetText {
    styled(ui, label, TextStyle::Small, Color32::PLACEHOLDER)
}

/// PLACEHOLDER `color`: the widget's own text color (dimmed when disabled).
fn styled(ui: &egui::Ui, label: &str, style: TextStyle, color: Color32) -> WidgetText {
    let show = ui.input(|i| i.modifiers.alt) || std::env::var("UNCMD_MNEMONICS").is_ok_and(|v| v == "always");
    let font_id = style.resolve(ui.style());
    let plain = TextFormat { font_id, color, ..Default::default() };
    let underlined = TextFormat { underline: Stroke::new(1.0, color), ..plain.clone() };
    let mut job = LayoutJob::default();
    let mut run = String::new();
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c != '&' {
            run.push(c);
            continue;
        }
        match chars.next() {
            Some('&') => run.push('&'),
            Some(key) => {
                job.append(&std::mem::take(&mut run), 0.0, plain.clone());
                let mut buf = [0u8; 4];
                job.append(key.encode_utf8(&mut buf), 0.0, if show { underlined.clone() } else { plain.clone() });
            }
            None => {}
        }
    }
    job.append(&run, 0.0, plain);
    job.into()
}

/// The access key of a label ("&Start" → 's').
pub fn key_of(label: &str) -> Option<char> {
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '&' {
            match chars.next()? {
                '&' => continue,
                k => return Some(k.to_ascii_lowercase()),
            }
        }
    }
    None
}

/// The label without '&' markers (for messages and tests).
#[allow(dead_code)]
pub fn plain(label: &str) -> String {
    let mut out = String::new();
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '&' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn key_letter(key: egui::Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_labels() {
        assert_eq!(key_of("&Start search"), Some('s'));
        assert_eq!(key_of("Feed to &listbox"), Some('l'));
        assert_eq!(key_of("Save && &quit"), Some('q'));
        assert_eq!(key_of("OK"), None);
        assert_eq!(plain("Save && &quit"), "Save & quit");
        assert_eq!(key_letter(egui::Key::S), Some('s'));
        assert_eq!(key_letter(egui::Key::Num3), Some('3'));
        assert_eq!(key_letter(egui::Key::F3), None);
    }
}

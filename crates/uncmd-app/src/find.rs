//! The Find Files window (Alt+F7).

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use eframe::egui::{self, Key};
use uncmd_core::search::{self, AttrFilter, DuplicateMode, SearchHandle, SearchSpec, SizeCmp, TextQuery, Tri};
use uncmd_core::settings::OnlineFiles;
use uncmd_core::util::format_size;

use crate::mnemonic as mn;
use crate::viewport;

// Labels with access keys (Alt+letter) that are handled before drawing.
/// The window's viewport id (see `viewport`).
pub const VIEWPORT: &str = "find";
const START: &str = "&Start search";
const FEED: &str = "Feed to &listbox";
const FIND_TEXT: &str = "Find &text:";
const SEARCH_FOR: &str = "Search &for:";
const GENERAL: &str = "Ge&neral";
const ADVANCED: &str = "&Advanced";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Advanced,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeUnit {
    Minutes,
    Hours,
    Days,
    Weeks,
    Months,
    Years,
}

impl TimeUnit {
    const ALL: [TimeUnit; 6] =
        [TimeUnit::Minutes, TimeUnit::Hours, TimeUnit::Days, TimeUnit::Weeks, TimeUnit::Months, TimeUnit::Years];
    fn label(self) -> &'static str {
        match self {
            TimeUnit::Minutes => "minute(s)",
            TimeUnit::Hours => "hour(s)",
            TimeUnit::Days => "day(s)",
            TimeUnit::Weeks => "week(s)",
            TimeUnit::Months => "month(s)",
            TimeUnit::Years => "year(s)",
        }
    }
    fn secs(self) -> u64 {
        match self {
            TimeUnit::Minutes => 60,
            TimeUnit::Hours => 3600,
            TimeUnit::Days => 86_400,
            TimeUnit::Weeks => 7 * 86_400,
            TimeUnit::Months => 30 * 86_400,
            TimeUnit::Years => 365 * 86_400,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeUnit {
    Bytes,
    KB,
    MB,
    GB,
}

impl SizeUnit {
    const ALL: [SizeUnit; 4] = [SizeUnit::Bytes, SizeUnit::KB, SizeUnit::MB, SizeUnit::GB];
    fn label(self) -> &'static str {
        match self {
            SizeUnit::Bytes => "bytes",
            SizeUnit::KB => "kbytes",
            SizeUnit::MB => "Mbytes",
            SizeUnit::GB => "Gbytes",
        }
    }
    fn factor(self) -> u64 {
        match self {
            SizeUnit::Bytes => 1,
            SizeUnit::KB => 1 << 10,
            SizeUnit::MB => 1 << 20,
            SizeUnit::GB => 1 << 30,
        }
    }
}

const DEPTHS: [&str; 7] =
    ["all (unlimited depth)", "current folder only", "1 level", "2 levels", "3 levels", "4 levels", "5 levels"];

/// What the window asks the app to do.
pub enum FindAction {
    None,
    /// Show this file in the active panel (and close the window).
    GoTo(PathBuf),
    /// Open it in the viewer (F3) / editor (F4); the window stays.
    View(PathBuf),
    Edit(PathBuf),
    /// Show all found items in the active panel ("Feed to listbox").
    Feed { title: String, base: PathBuf, paths: Vec<PathBuf> },
    Close,
}

pub struct FindWindow {
    tab: Tab,
    names: String,
    names_regex: bool,
    roots: String,
    depth: usize,
    text_on: bool,
    text: String,
    case_sensitive: bool,
    whole_words: bool,
    text_regex: bool,
    utf16: bool,
    not_containing: bool,
    date_between: bool,
    date_from: String,
    date_to: String,
    not_older: bool,
    not_older_n: String,
    not_older_unit: TimeUnit,
    older: bool,
    older_n: String,
    older_unit: TimeUnit,
    size_on: bool,
    size_cmp: SizeCmp,
    size_n: String,
    size_unit: SizeUnit,
    attrs_on: bool,
    attrs: AttrFilter,
    dup_on: bool,
    dup: DuplicateMode,
    handle: Option<SearchHandle>,
    error: Option<String>,
    sel: usize,
    /// Results list scroll position in the last frame.
    results_offset: f32,
    /// The selection moved by key: scroll it into view.
    scroll_to_sel: bool,
    /// Rows visible in the results list (PgUp/PgDn step).
    page_rows: usize,
    /// (row stride, list height) of the last frame, for tests.
    #[cfg(test)]
    test_geometry: (f32, f32),
    /// Arrow keys moved into the results: Enter goes to the selected file.
    in_results: bool,
    /// Alt+L was pressed: feed the results to the panel.
    feed_key: bool,
    focus_names: bool,
    /// Alt+T switched "Find text" on: focus its field with the text selected.
    focus_text: bool,
    drives: Vec<PathBuf>,
    /// Settings: may text / contents searches read (download) online files?
    pub online: OnlineFiles,
    /// The next search reads online files ("Download and search them").
    fetch_online: bool,
}

impl FindWindow {
    /// `roots`: initial "Search in" (the active panel's folder); `drives`: for the Drives button.
    pub fn new(roots: String, drives: Vec<PathBuf>) -> Self {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        FindWindow {
            tab: Tab::General,
            names: "*".into(),
            names_regex: false,
            roots,
            depth: 0,
            text_on: false,
            text: String::new(),
            case_sensitive: false,
            whole_words: false,
            text_regex: false,
            utf16: false,
            not_containing: false,
            date_between: false,
            date_from: String::new(),
            date_to: today,
            not_older: false,
            not_older_n: "1".into(),
            not_older_unit: TimeUnit::Days,
            older: false,
            older_n: "1".into(),
            older_unit: TimeUnit::Days,
            size_on: false,
            size_cmp: SizeCmp::Equal,
            size_n: "1".into(),
            size_unit: SizeUnit::KB,
            attrs_on: false,
            attrs: AttrFilter::default(),
            dup_on: false,
            dup: DuplicateMode { same_name: true, same_size: true, same_contents: false },
            handle: None,
            error: None,
            sel: 0,
            results_offset: 0.0,
            scroll_to_sel: false,
            page_rows: 15,
            #[cfg(test)]
            test_geometry: (0.0, 0.0),
            in_results: false,
            feed_key: false,
            focus_text: false,
            focus_names: true,
            drives,
            online: OnlineFiles::Ask,
            fetch_online: false,
        }
    }

    /// Start with the last search text instead of "*".
    pub fn with_names(mut self, names: &str) -> Self {
        if !names.trim().is_empty() {
            self.names = names.to_owned();
        }
        self
    }

    /// The "Search for" text (remembered for the next time).
    pub fn names(&self) -> &str {
        &self.names
    }

    #[cfg(test)]
    pub fn text_search_for_test(&self) -> (bool, &str) {
        (self.text_on, &self.text)
    }

    fn spec(&self) -> Result<SearchSpec, String> {
        let roots: Vec<PathBuf> =
            self.roots.split(';').map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from).collect();
        if let Some(r) = roots.iter().find(|r| !r.is_dir()) {
            return Err(format!("Not a folder: {}", r.display()));
        }
        let number = |s: &str, what: &str| s.trim().parse::<u64>().map_err(|_| format!("{what}: enter a whole number"));
        let mut after = None;
        let mut before = None;
        if self.date_between {
            after = Some(parse_date(&self.date_from, false)?);
            before = Some(parse_date(&self.date_to, true)?);
        }
        let now = SystemTime::now();
        if self.not_older {
            let age = Duration::from_secs(number(&self.not_older_n, "Not older than")? * self.not_older_unit.secs());
            after = Some(after.map_or(now - age, |a: SystemTime| a.max(now - age)));
        }
        if self.older {
            let age = Duration::from_secs(number(&self.older_n, "Older than")? * self.older_unit.secs());
            before = Some(before.map_or(now - age, |b: SystemTime| b.min(now - age)));
        }
        let size = if self.size_on {
            Some((self.size_cmp, number(&self.size_n, "File size")? * self.size_unit.factor()))
        } else {
            None
        };
        let text = (self.text_on && !self.text.is_empty()).then(|| TextQuery {
            text: self.text.clone(),
            case_sensitive: self.case_sensitive,
            whole_words: self.whole_words,
            regex: self.text_regex,
            utf16: self.utf16,
            not_containing: self.not_containing,
        });
        Ok(SearchSpec {
            roots,
            names: self.names.clone(),
            names_regex: self.names_regex,
            depth: match self.depth {
                0 => None,
                n => Some(n - 1),
            },
            text,
            modified_after: after,
            modified_before: before,
            size,
            attrs: if self.attrs_on { self.attrs } else { AttrFilter::default() },
            duplicates: self.dup_on.then_some(self.dup),
            read_online: self.online == OnlineFiles::Always || self.fetch_online,
        })
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.error = None;
        self.sel = 0;
        self.scroll_to_sel = true; // back to the top
        self.in_results = false;
        let ctx = ctx.clone();
        let spec = self.spec();
        self.fetch_online = false; // once, for the search started by the button
        match spec.and_then(|s| search::start(s, move || ctx.request_repaint_of(egui::ViewportId::ROOT))) {
            Ok(h) => self.handle = Some(h),
            Err(e) => self.error = Some(e),
        }
    }

    /// Whether the selected result is fully inside the visible part of the list.
    #[cfg(test)]
    pub fn selection_visible_for_test(&self) -> (usize, bool) {
        let (stride, view_h) = self.test_geometry;
        let top = self.sel as f32 * stride;
        (self.sel, top >= self.results_offset - 0.5 && top + stride <= self.results_offset + view_h + 0.5)
    }

    #[cfg(test)]
    pub fn hit_count_for_test(&self) -> usize {
        self.handle.as_ref().map_or(0, |h| h.snapshot(|p| if p.done { p.hits.len() } else { 0 }))
    }

    fn hit_count(&self) -> usize {
        self.handle.as_ref().map_or(0, |h| h.snapshot(|p| p.hits.len()))
    }

    /// Draw the window (a separate OS window where possible, see `viewport`).
    /// Keyboard: Enter starts the search (or, after using ↑/↓ in the results,
    /// goes to the selected file); Esc closes. `enabled`: false while a
    /// message about it is shown (the window stays, greyed out).
    pub fn show(&mut self, ctx: &egui::Context, enabled: bool) -> FindAction {
        let spec = viewport::Spec { id: VIEWPORT, title: "Find Files", size: egui::vec2(780.0, 560.0), fit: false, over: None };
        let shown = viewport::show(ctx, &spec, |ui| {
            if enabled {
                self.contents(ui)
            } else {
                ui.add_enabled_ui(false, |ui| self.draw(ui)).inner
            }
        });
        if shown.close {
            return FindAction::Close;
        }
        shown.inner.unwrap_or(FindAction::None)
    }

    /// Alt+F7 while open: bring the window to the front, "Search for" focused.
    pub fn raise(&mut self, ctx: &egui::Context) {
        self.tab = Tab::General;
        self.focus_names = true;
        self.in_results = false;
        viewport::focus(ctx, VIEWPORT);
    }

    /// The keys, then the widgets.
    fn contents(&mut self, ui: &mut egui::Ui) -> FindAction {
        let ctx = &ui.ctx().clone();
        let (enter, escape, up, down, pgup, pgdn) = ctx.input(|i| {
            (
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::PageUp),
                i.key_pressed(Key::PageDown),
            )
        });
        // Alt+letters (see `mnemonic`). These three work from either tab and
        // while the buttons are hidden; the others act where they are drawn.
        mn::begin(ctx);
        // Alt+S: start the search.
        let alt_s = mn::pressed(ctx, START);
        // Alt+L: "Feed to listbox" (handled where the results are drawn).
        self.feed_key = mn::pressed(ctx, FEED);
        // Alt+F: "Search for", focused with its text selected.
        if mn::pressed(ctx, SEARCH_FOR) {
            self.tab = Tab::General;
            self.focus_names = true;
            self.in_results = false;
        }
        // Alt+T: switch "Find text" on (focus its field, text selected) / off.
        if mn::pressed(ctx, FIND_TEXT) {
            self.text_on = !self.text_on;
            self.in_results = false;
            if self.text_on {
                self.tab = Tab::General;
                self.focus_text = true;
            } else {
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
            }
        }
        if alt_s {
            self.start(ctx);
        }
        let hits = self.hit_count();
        if hits > 0 && (up || down || pgup || pgdn) {
            if !self.in_results {
                self.in_results = true;
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
            } else if down {
                self.sel = (self.sel + 1).min(hits - 1);
            } else if up {
                self.sel = self.sel.saturating_sub(1);
            } else if pgdn {
                self.sel = (self.sel + self.page_rows).min(hits - 1);
            } else {
                self.sel = self.sel.saturating_sub(self.page_rows);
            }
            self.scroll_to_sel = true; // keep the selected result in view
        }
        if escape {
            return FindAction::Close;
        }
        let (f3, f4) = ctx.input(|i| (i.key_pressed(Key::F3), i.key_pressed(Key::F4)));
        if self.in_results && (f3 || f4) {
            if let Some(path) = self.selected_path().filter(|p| !p.is_dir()) {
                return if f4 { FindAction::Edit(path) } else { FindAction::View(path) };
            }
        }
        if enter {
            if self.in_results {
                if let Some(path) = self.selected_path() {
                    return FindAction::GoTo(path);
                }
            } else {
                self.start(ctx);
            }
        }
        self.draw(ui)
    }

    fn draw(&mut self, ui: &mut egui::Ui) -> FindAction {
        let mut action = FindAction::None;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::General, mn::text(ui, GENERAL));
            ui.selectable_value(&mut self.tab, Tab::Advanced, mn::text(ui, ADVANCED));
            if mn::pressed(ui.ctx(), GENERAL) {
                self.tab = Tab::General;
            } else if mn::pressed(ui.ctx(), ADVANCED) {
                self.tab = Tab::Advanced;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let running = self.handle.as_ref().is_some_and(|h| !h.snapshot(|p| p.done));
                if running {
                    if ui.button("Stop").clicked() {
                        if let Some(h) = &self.handle {
                            h.cancel();
                        }
                    }
                } else if ui.add(mn::default_widget(ui, START)).on_hover_text("Enter or Alt+S").clicked() {
                    self.start(ui.ctx());
                }
            });
        });
        ui.separator();
        let edited = match self.tab {
            Tab::General => self.general_ui(ui),
            Tab::Advanced => self.advanced_ui(ui),
        };
        if edited {
            self.in_results = false;
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.separator();
        if let Some(a) = self.results_ui(ui) {
            action = a;
        }
        action
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.handle.as_ref()?.snapshot(|p| p.hits.get(self.sel).map(|h| h.path.clone()))
    }

    /// Returns true if the user edited a field (leaves results mode).
    fn general_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut edited = false;
        egui::Grid::new("find-general").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label(mn::text(ui, SEARCH_FOR));
            let out = egui::TextEdit::singleline(&mut self.names)
                .desired_width(f32::INFINITY)
                .hint_text("*.pdf;*.docx   (wildcards, ';' separated; plain text matches anywhere)")
                .show(ui);
            let r = out.response;
            if std::mem::take(&mut self.focus_names) {
                // Focus with all text selected: typing replaces the old search.
                focus_select_all(ui, r.id, out.state, self.names.chars().count());
            }
            edited |= r.has_focus();
            ui.end_row();

            let focus_roots = mn::field_label(ui, "Search &in:");
            ui.horizontal(|ui| {
                let w = ui.available_width() - 70.0;
                let r = ui.add(egui::TextEdit::singleline(&mut self.roots).desired_width(w));
                if focus_roots {
                    r.request_focus();
                }
                edited |= r.has_focus();
                if mn::button(ui, "&Drives").on_hover_text("Search all drives / volumes").clicked() {
                    self.roots =
                        self.drives.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(";");
                }
            });
            ui.end_row();

            ui.label("");
            mn::checkbox(ui, &mut self.names_regex, "&RegEx (\"Search for\" is a regular expression)");
            ui.end_row();

            ui.label("Subdirectories:");
            egui::ComboBox::from_id_salt("find-depth").selected_text(DEPTHS[self.depth]).width(220.0).show_ui(ui, |ui| {
                for (i, d) in DEPTHS.iter().enumerate() {
                    ui.selectable_value(&mut self.depth, i, *d);
                }
            });
            ui.end_row();
        });
        ui.add_space(4.0);
        ui.separator();
        ui.horizontal(|ui| {
            if ui.checkbox(&mut self.text_on, mn::text(ui, FIND_TEXT)).changed() && self.text_on {
                self.focus_text = true;
            }
            ui.add_enabled_ui(self.text_on, |ui| {
                let out = egui::TextEdit::singleline(&mut self.text).desired_width(f32::INFINITY).show(ui);
                if std::mem::take(&mut self.focus_text) {
                    focus_select_all(ui, out.response.id, out.state, self.text.chars().count());
                }
                edited |= out.response.has_focus();
            });
        });
        ui.add_enabled_ui(self.text_on, |ui| {
            egui::Grid::new("find-text-opts").num_columns(2).spacing([40.0, 4.0]).show(ui, |ui| {
                mn::checkbox(ui, &mut self.whole_words, "&Whole words only");
                mn::checkbox(ui, &mut self.utf16, "Also UTF-1&6 (Unicode) text");
                ui.end_row();
                mn::checkbox(ui, &mut self.case_sensitive, "&Case sensitive");
                mn::checkbox(ui, &mut self.not_containing, "Find files N&OT containing the text");
                ui.end_row();
                mn::checkbox(ui, &mut self.text_regex, "RegE&x");
                ui.label("");
                ui.end_row();
            });
        });
        edited
    }

    fn advanced_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut edited = false;
        egui::Grid::new("find-advanced").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
            mn::checkbox(ui, &mut self.date_between, "Date &between:");
            ui.add_enabled_ui(self.date_between, |ui| {
                ui.horizontal(|ui| {
                    edited |= ui
                        .add(egui::TextEdit::singleline(&mut self.date_from).hint_text("YYYY-MM-DD").desired_width(110.0))
                        .has_focus();
                    ui.label("and");
                    edited |= ui
                        .add(egui::TextEdit::singleline(&mut self.date_to).hint_text("YYYY-MM-DD").desired_width(110.0))
                        .has_focus();
                });
            });
            ui.end_row();

            mn::checkbox(ui, &mut self.not_older, "Not &older than:");
            ui.add_enabled_ui(self.not_older, |ui| {
                ui.horizontal(|ui| {
                    edited |= ui.add(egui::TextEdit::singleline(&mut self.not_older_n).desired_width(60.0)).has_focus();
                    unit_combo(ui, "find-not-older", &mut self.not_older_unit);
                });
            });
            ui.end_row();

            mn::checkbox(ui, &mut self.older, "Older t&han:");
            ui.add_enabled_ui(self.older, |ui| {
                ui.horizontal(|ui| {
                    edited |= ui.add(egui::TextEdit::singleline(&mut self.older_n).desired_width(60.0)).has_focus();
                    unit_combo(ui, "find-older", &mut self.older_unit);
                });
            });
            ui.end_row();

            mn::checkbox(ui, &mut self.size_on, "File si&ze:");
            ui.add_enabled_ui(self.size_on, |ui| {
                ui.horizontal(|ui| {
                    let label = |c: SizeCmp| match c {
                        SizeCmp::Equal => "=",
                        SizeCmp::Less => "<",
                        SizeCmp::Greater => ">",
                    };
                    egui::ComboBox::from_id_salt("find-size-cmp").selected_text(label(self.size_cmp)).width(40.0).show_ui(
                        ui,
                        |ui| {
                            for c in [SizeCmp::Equal, SizeCmp::Less, SizeCmp::Greater] {
                                ui.selectable_value(&mut self.size_cmp, c, label(c));
                            }
                        },
                    );
                    edited |= ui.add(egui::TextEdit::singleline(&mut self.size_n).desired_width(80.0)).has_focus();
                    egui::ComboBox::from_id_salt("find-size-unit").selected_text(self.size_unit.label()).show_ui(
                        ui,
                        |ui| {
                            for u in SizeUnit::ALL {
                                ui.selectable_value(&mut self.size_unit, u, u.label());
                            }
                        },
                    );
                });
            });
            ui.end_row();

            mn::checkbox(ui, &mut self.attrs_on, "Attrib&utes:");
            ui.add_enabled_ui(self.attrs_on, |ui| {
                ui.horizontal(|ui| {
                    tri(ui, "Hidden", &mut self.attrs.hidden);
                    tri(ui, "System", &mut self.attrs.system);
                    tri(ui, "Read only", &mut self.attrs.readonly);
                    tri(ui, "Directory", &mut self.attrs.directory);
                });
            });
            ui.end_row();

            mn::checkbox(ui, &mut self.dup_on, "Find du&plicate files:");
            ui.add_enabled_ui(self.dup_on, |ui| {
                ui.horizontal(|ui| {
                    mn::checkbox(ui, &mut self.dup.same_name, "same na&me");
                    mn::checkbox(ui, &mut self.dup.same_size, "same s&ize");
                    mn::checkbox(ui, &mut self.dup.same_contents, "same &contents");
                });
            });
            ui.end_row();
        });
        ui.weak("Attributes: click to cycle  – any · ✔ must have · ✖ must not have");
        edited
    }

    /// Returns a path when a result was double-clicked.
    fn results_ui(&mut self, ui: &mut egui::Ui) -> Option<FindAction> {
        let Some(h) = &self.handle else {
            ui.weak("Enter or Alt+S starts the search · ↑/↓ then Enter goes to a found file · Esc closes");
            return None;
        };
        let mut go = None;
        let roots = self.roots.clone();
        let names = self.names.clone();
        let feed_key = std::mem::take(&mut self.feed_key);
        let mut fetch = false;
        h.snapshot(|p| {
            let status = if p.done {
                format!(
                    "{}{} found · {} folders, {} files searched",
                    if p.cancelled { "Stopped: " } else { "" },
                    p.hits.len(),
                    p.dirs_scanned,
                    p.files_scanned
                )
            } else {
                format!("Searching… {} found · {}", p.hits.len(), p.current)
            };
            ui.horizontal(|ui| {
                if !p.done {
                    ui.spinner();
                }
                ui.add(egui::Label::new(status).truncate());
            });
            if !p.errors.is_empty() {
                ui.weak(format!("{} folder(s) could not be read", p.errors.len())).on_hover_text(p.errors.join("\n"));
            }
            if p.online_skipped > 0 {
                // Same rule as thumbnails (Settings: Online files).
                ui.horizontal(|ui| {
                    ui.weak(format!(
                        "☁ {} online file(s) not searched: stored only in the cloud, not downloaded",
                        p.online_skipped
                    ))
                    .on_hover_text("Settings → Online files: Never / Ask / Always download");
                    if p.done && self.online == OnlineFiles::Ask {
                        fetch = ui
                            .button("☁ Download and search them")
                            .on_hover_text("Search again, reading (and so downloading) the online files")
                            .clicked();
                    }
                });
            }
            let row_h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
            // Leave room for the buttons below the list.
            let buttons_h = ui.spacing().interact_size.y + 12.0;
            // The column header row is above the list.
            let header_h = row_h + ui.spacing().item_spacing.y;
            let view_h = (ui.available_height() - buttons_h - header_h).max(row_h * 3.0);
            // show_rows places rows row_h + spacing apart and draws only the
            // visible ones, so keyboard moves scroll by setting the offset.
            let stride = row_h + ui.spacing().item_spacing.y;
            self.page_rows = ((view_h / stride) as usize).saturating_sub(1).max(1);
            #[cfg(test)]
            {
                self.test_geometry = (stride, view_h);
            }
            let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(view_h);
            if std::mem::take(&mut self.scroll_to_sel) {
                let top = self.sel as f32 * stride;
                let off = if top < self.results_offset {
                    top
                } else if top + stride > self.results_offset + view_h {
                    top + stride - view_h
                } else {
                    self.results_offset
                };
                area = area.vertical_scroll_offset(off.max(0.0));
            }
            // Columns as in the file panel: Name (relative to the search
            // folder, as "Feed to listbox" shows it), Ext, Size, Date.
            let base = first_root(&roots).filter(|r| p.hits.iter().all(|h| h.path.starts_with(r)));
            let header_rect = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::hover()).0;
            let font = egui::TextStyle::Body.resolve(ui.style());
            {
                let v = ui.visuals();
                let painter = ui.painter();
                painter.rect_filled(header_rect, 0.0, v.faint_bg_color);
                for (text, rect) in ["Name", "Ext", "Size", "Date"].into_iter().zip(columns(header_rect)) {
                    paint_cell(painter, rect, text, &font, v.strong_text_color());
                }
            }
            let out = area.show_rows(ui, row_h, p.hits.len(), |ui, range| {
                for i in range {
                    let hit = &p.hits[i];
                    let selected = i == self.sel;
                    let (rect, r) =
                        ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::click());
                    let v = ui.visuals();
                    let base_fg = if hit.is_dir { v.strong_text_color() } else { v.text_color() };
                    let (fg, fill) = if selected && self.in_results {
                        (v.selection.stroke.color, v.selection.bg_fill)
                    } else if selected {
                        (v.strong_text_color(), v.widgets.inactive.weak_bg_fill)
                    } else {
                        (base_fg, egui::Color32::TRANSPARENT)
                    };
                    let painter = ui.painter();
                    painter.rect_filled(rect, 0.0, fill);
                    let cells = row_cells(hit, base.as_deref());
                    let cols = columns(rect);
                    for (k, text) in cells.iter().enumerate() {
                        paint_cell(painter, cols[k], text, &font, fg);
                    }
                    let r = r.on_hover_text(hit.path.display().to_string());
                    if r.clicked() {
                        self.sel = i;
                        self.in_results = true;
                    }
                    if r.double_clicked() {
                        go = Some(FindAction::GoTo(hit.path.clone()));
                    }
                }
            });
            self.results_offset = out.state.clamped_offset().y;
            // What to do with the results (TC style).
            ui.add_space(4.0);
            let selected = p.hits.get(self.sel);
            ui.horizontal(|ui| {
                let file = selected.filter(|h| !h.is_dir).map(|h| h.path.clone());
                if mn::button_enabled(ui, file.is_some(), "&View (F3)").clicked() {
                    go = file.clone().map(FindAction::View);
                }
                if mn::button_enabled(ui, file.is_some(), "&Edit (F4)").clicked() {
                    go = file.map(FindAction::Edit);
                }
                if mn::button_enabled(ui, selected.is_some(), "&Go to file").on_hover_text("Enter").clicked() {
                    go = selected.map(|h| FindAction::GoTo(h.path.clone()));
                }
                let feed = ui
                    .add_enabled(!p.hits.is_empty(), egui::Button::new(mn::text(ui, FEED)))
                    .on_hover_text("Show all found files and folders in the active panel, to copy, delete, … them there");
                if feed.clicked() || (feed_key && !p.hits.is_empty()) {
                    go = Some(feed_action(&names, &roots, &p.hits));
                }
            });
        });
        if fetch {
            self.fetch_online = true;
            self.start(&ui.ctx().clone());
        }
        go
    }
}

/// Focus a text field with all of its `len` characters selected, so typing
/// replaces the old text.
fn focus_select_all(ui: &egui::Ui, id: egui::Id, mut state: egui::text_edit::TextEditState, len: usize) {
    ui.memory_mut(|m| m.request_focus(id));
    let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(len));
    state.cursor.set_char_range(Some(all));
    state.store(ui.ctx(), id);
}

fn first_root(roots: &str) -> Option<PathBuf> {
    roots.split(';').map(str::trim).find(|s| !s.is_empty()).map(PathBuf::from)
}

/// The Name, Ext, Size and Date columns of a results row (widths as in the
/// file panel).
fn columns(row: egui::Rect) -> [egui::Rect; 4] {
    let (ext_w, size_w, date_w) = (55.0, 125.0, 125.0);
    let date = egui::Rect::from_min_max(egui::pos2(row.right() - date_w, row.top()), row.max);
    let size = egui::Rect::from_min_max(egui::pos2(date.left() - size_w, row.top()), egui::pos2(date.left(), row.bottom()));
    let ext = egui::Rect::from_min_max(egui::pos2(size.left() - ext_w, row.top()), egui::pos2(size.left(), row.bottom()));
    let name = egui::Rect::from_min_max(row.min, egui::pos2(ext.left(), row.bottom()));
    [name, ext, size, date]
}

/// Name (relative to `base` when inside it, without the extension), Ext,
/// Size (<DIR> for folders) and Date of a found item.
fn row_cells(hit: &uncmd_core::search::Hit, base: Option<&std::path::Path>) -> [String; 4] {
    let shown = base.and_then(|b| hit.path.strip_prefix(b).ok()).filter(|r| !r.as_os_str().is_empty()).unwrap_or(&hit.path);
    let full = shown.display().to_string();
    let ext = if hit.is_dir { None } else { hit.path.extension().map(|e| e.to_string_lossy().into_owned()) };
    let mut name = match &ext {
        // "a.b.txt" → "a.b" + "txt", as in the panel.
        Some(e) if full.len() > e.len() + 1 => full[..full.len() - e.len() - 1].to_owned(),
        _ => full,
    };
    if let Some(g) = hit.group {
        name = format!("[{g}] {name}");
    }
    let size = if hit.is_dir { "<DIR>".to_owned() } else { format_size(hit.size) };
    let date = hit
        .modified
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    [name, ext.unwrap_or_default(), size, date]
}

fn paint_cell(painter: &egui::Painter, rect: egui::Rect, text: &str, font: &egui::FontId, color: egui::Color32) {
    let inner = rect.shrink2(egui::vec2(4.0, 0.0));
    let painter = painter.with_clip_rect(inner.intersect(painter.clip_rect()));
    painter.text(inner.left_center(), egui::Align2::LEFT_CENTER, text, font.clone(), color);
}

/// "Feed to listbox": the found paths, shown relative to the (first) search
/// folder when they are inside it.
pub(crate) fn feed_action(names: &str, roots: &str, hits: &[uncmd_core::search::Hit]) -> FindAction {
    let paths: Vec<PathBuf> = hits.iter().map(|h| h.path.clone()).collect();
    let base = first_root(roots)
        .filter(|r| paths.iter().all(|p| p.starts_with(r)))
        .or_else(|| paths.first().and_then(|p| p.parent()).map(PathBuf::from))
        .unwrap_or_default();
    let title = format!("Found: {} in {} ({} items)", names.trim(), roots.trim(), paths.len());
    FindAction::Feed { title, base, paths }
}

fn unit_combo(ui: &mut egui::Ui, id: &str, unit: &mut TimeUnit) {
    egui::ComboBox::from_id_salt(id).selected_text(unit.label()).show_ui(ui, |ui| {
        for u in TimeUnit::ALL {
            ui.selectable_value(unit, u, u.label());
        }
    });
}

/// A three-state toggle: – (any), ✔ (must have), ✖ (must not have).
fn tri(ui: &mut egui::Ui, label: &str, value: &mut Tri) {
    let mark = match value {
        Tri::Any => "–",
        Tri::Yes => "✔",
        Tri::No => "✖",
    };
    if ui.button(format!("{mark} {label}")).clicked() {
        *value = match value {
            Tri::Any => Tri::Yes,
            Tri::Yes => Tri::No,
            Tri::No => Tri::Any,
        };
    }
}

/// "YYYY-MM-DD" in local time; `end_of_day` makes the date inclusive.
fn parse_date(s: &str, end_of_day: bool) -> Result<SystemTime, String> {
    use chrono::{Local, NaiveDate, TimeZone};
    let d = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").map_err(|_| format!("Date {s:?}: use YYYY-MM-DD"))?;
    let t = if end_of_day { d.and_hms_opt(23, 59, 59) } else { d.and_hms_opt(0, 0, 0) }.ok_or("invalid date")?;
    let local = Local.from_local_datetime(&t).earliest().ok_or_else(|| format!("Date {s:?} does not exist here"))?;
    Ok(local.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_spec_from_form() {
        let dir = std::env::temp_dir();
        let mut f = FindWindow::new(dir.display().to_string(), Vec::new());
        f.names = "*.txt".into();
        f.depth = 1; // current folder only
        f.text_on = true;
        f.text = "x".into();
        f.size_on = true;
        f.size_cmp = SizeCmp::Greater;
        f.size_n = "2".into();
        f.size_unit = SizeUnit::KB;
        f.date_between = true;
        f.date_from = "2024-01-31".into();
        f.date_to = "2024-02-01".into();
        let s = f.spec().unwrap();
        assert_eq!(s.depth, Some(0));
        assert_eq!(s.size, Some((SizeCmp::Greater, 2048)));
        assert_eq!(s.text.as_ref().map(|t| t.text.as_str()), Some("x"));
        let span = s.modified_before.unwrap().duration_since(s.modified_after.unwrap()).unwrap();
        assert_eq!(span.as_secs(), 2 * 86_400 - 1, "both days inclusive");

        f.date_from = "31.01.2024".into();
        assert!(f.spec().unwrap_err().contains("YYYY-MM-DD"));
        f.date_between = false;
        f.roots = "Z:\\definitely\\missing".into();
        assert!(f.spec().is_err());
    }
}

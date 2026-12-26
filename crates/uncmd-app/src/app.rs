use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Key, Modifiers, RichText};
use uncmd_core::archive;
use uncmd_core::command::{self, Parsed};
use uncmd_core::listing::Visibility;
use uncmd_core::ops::{Conflict, Job, Operation, Phase, Resolution, Target};
use uncmd_core::remote::{self, ConnectError, ConnectionInfo, Credentials, Protocol, RemoteFs};
use uncmd_core::settings::{
    ColorTheme, Favorite, OnlineFiles, PanelView, Settings, SourceOrder, ToolButton, MAX_COMMANDS, THUMBNAIL_SIZES,
};
use uncmd_core::system::{home_dir, open_with_system, roots, temp_open_dir};
use uncmd_core::util::{format_bytes_exact, format_size};

use crate::actions::{keymap, Action, CursorMove, FKEY_BAR, HOTKEYS};
use crate::find::{FindAction, FindWindow};
use crate::icons::IconCache;
use crate::mnemonic as mn;
use crate::viewer::{Viewer, ViewerAction};
use crate::viewport;
use crate::dirsizes::DirSizes;
use crate::thumbs::ThumbService;
use crate::panel::{Location, Opened, Panel, PanelOutput, RenderOpts};

enum Dialog {
    Input { purpose: InputPurpose, title: String, prompt: String, text: String, focus: bool },
    Confirm { purpose: ConfirmPurpose, title: String, message: String },
    Message { title: String, text: String },
    Connect(ConnectForm),
    /// Ctrl+D: jump to a favorite location (state lives in the app).
    /// `rename`: the new display name being typed for the selected favorite.
    /// `editing`: the edit buttons are shown (Edit…, or an editing key was used).
    Favorites { focus: bool, rename: Option<String>, editing: bool },
    /// Alt+F8: command line history (shares the filter/selection state).
    History { focus: bool },
    /// F1: all keyboard shortcuts (filter shared with Favorites/History).
    Help { focus: bool },
    Options,
}

impl Dialog {
    /// The larger dialogs are separate windows (see `viewport`), named by
    /// this; short prompts (None) stay inside the main window.
    fn window_name(&self) -> Option<&'static str> {
        match self {
            Dialog::Input { .. } | Dialog::Confirm { .. } | Dialog::Message { .. } => None,
            Dialog::Connect(_) => Some("connect"),
            Dialog::Favorites { .. } => Some("favorites"),
            Dialog::History { .. } => Some("history"),
            Dialog::Help { .. } => Some("help"),
            Dialog::Options => Some("settings"),
        }
    }

    /// Shown in a separate OS window (keys in the main window bring it forward).
    fn separate(&self, ctx: &egui::Context) -> bool {
        self.window_name().is_some() && viewport::separate(ctx)
    }
}

enum InputPurpose {
    MkDir { panel: usize },
    Rename { panel: usize, path: PathBuf },
    /// Shift+F5: copy one item under a new name (or to another path).
    CopyAs { panel: usize, path: PathBuf },
    LocalTransfer { sources: Vec<PathBuf>, is_move: bool },
    Extract { archive: PathBuf, items: Vec<String>, base: String },
    Download { fs: Arc<dyn RemoteFs>, sources: Vec<String>, is_move: bool },
    Upload { fs: Arc<dyn RemoteFs>, sources: Vec<PathBuf>, is_move: bool },
    Pack { sources: Vec<PathBuf> },
}

enum ConfirmPurpose {
    Delete { sources: Vec<PathBuf>, permanent: bool },
    RemoteDelete { fs: Arc<dyn RemoteFs>, sources: Vec<String> },
    TrustHost { panel: usize, info: ConnectionInfo, password: String, fingerprint: String },
}

struct ConnectForm {
    panel: usize,
    protocol: Protocol,
    host: String,
    port: String,
    user: String,
    password: String,
    path: String,
    focus: bool,
    error: Option<String>,
}

impl ConnectForm {
    fn new(panel: usize, info: Option<&ConnectionInfo>) -> Self {
        let mut f = ConnectForm {
            panel,
            protocol: Protocol::Sftp,
            host: String::new(),
            port: "22".into(),
            user: String::new(),
            password: String::new(),
            path: String::new(),
            focus: true,
            error: None,
        };
        if let Some(i) = info {
            f.fill(i);
        }
        f
    }

    fn fill(&mut self, i: &ConnectionInfo) {
        self.protocol = i.protocol;
        self.host = i.host.clone();
        self.port = i.port.to_string();
        self.user = i.user.clone();
        self.path = i.path.clone();
    }

    fn info(&self) -> Result<ConnectionInfo, String> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err("Enter a host name.".into());
        }
        let port = self.port.trim().parse().map_err(|_| "The port must be a number.".to_owned())?;
        Ok(ConnectionInfo {
            protocol: self.protocol,
            host: host.to_owned(),
            port,
            user: self.user.trim().to_owned(),
            path: self.path.trim().to_owned(),
        })
    }
}

/// Keyboard input captured from egui.
enum Input {
    Key(Key, Modifiers),
    /// Auto-repeat of a key that is held down.
    Repeat(Key, Modifiers),
    Text(String),
}

/// A command started from the command line, with its output once done.
/// Exit code and combined output, or why the command could not start.
type CommandOutput = Result<(Option<i32>, String), String>;

/// How to open a file: Enter (the system's default program), F3 (viewer),
/// F4 (editor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Open,
    View,
    Edit,
}

struct CommandRun {
    id: u64,
    command: String,
    rx: Option<Receiver<CommandOutput>>,
    output: Option<CommandOutput>,
    /// Just finished and nothing else was done since: Enter / Esc close it.
    fresh: bool,
}

struct Connecting {
    panel: usize,
    info: ConnectionInfo,
    password: String,
    rx: Receiver<Result<Arc<dyn RemoteFs>, ConnectError>>,
}

pub struct UncmdApp {
    /// The visible tab of each side.
    panels: [Panel; 2],
    /// The other tabs of each side, in order, without the visible one.
    bg_tabs: [Vec<Panel>; 2],
    /// Position of the visible tab among all tabs of its side.
    current_tab: [usize; 2],
    favorites_filter: String,
    /// The Find Files window, while open (it owns the keyboard then).
    find: Option<FindWindow>,
    /// The last Find Files "Search for" text (offered, selected, next time).
    find_names: String,
    favorites_sel: usize,
    /// Settings: the toolbar button being edited.
    button_sel: usize,
    /// The page shown in Settings.
    settings_page: usize,
    active: usize,
    vis: Visibility,
    roots: Vec<(String, PathBuf)>,
    settings: Settings,
    saved_settings: String,
    dialog: Option<Dialog>,
    pending_messages: VecDeque<(String, String)>,
    jobs: Vec<Job>,
    /// After job `id` finishes, put the cursor of `panel` on `name`.
    focus_after_job: HashMap<u64, (usize, String)>,
    /// After job `id` finishes, open this file (`true` = in an editor).
    open_after_job: HashMap<u64, (PathBuf, How)>,
    /// After job `id` finishes, delete this temporary folder (dropped mail
    /// attachments saved there).
    remove_after_job: HashMap<u64, PathBuf>,
    /// The color theme last applied to the context.
    applied_theme: Option<ColorTheme>,
    /// Windows: drops received by our own drop target (None: not registered yet).
    #[cfg(windows)]
    drops: Option<crate::windrop::Queue>,
    /// Built-in viewer windows (F3), and a counter naming them.
    viewers: Vec<Viewer>,
    viewer_serial: u64,
    connecting: Option<Connecting>,
    /// Keyboard input taken away from egui in `raw_input_hook`, in order.
    inputs: Vec<Input>,
    /// The panel key held down (egui has not marked repeats yet when the
    /// keys are captured).
    held_key: Option<Key>,
    /// Alt+letter was handled as a key; drop the matching text event.
    skip_text: Option<char>,
    icons: IconCache,
    /// Thumbnails for the grid view (made on background threads).
    thumbs: ThumbService,
    /// Folder sizes counted with Space / Alt+Shift+Enter.
    dir_sizes: DirSizes,
    /// The command line (typing goes here while the panels have focus).
    cmdline: String,
    cmd_focus: bool,
    /// With `cmd_focus`: select the whole line (Left/Right from the panel).
    cmd_select_all: bool,
    /// Position while browsing the history with Up/Down in the command line.
    cmd_history_pos: Option<usize>,
    commands: Vec<CommandRun>,
    /// A text field or dialog had keyboard focus last frame.
    keyboard_to_widgets: bool,
    panel_rects: [egui::Rect; 2],
    last_disk_check: f64,
    title: String,
}

impl UncmdApp {
    /// `args`: optional start folders for the left and right panel.
    pub fn new(args: &[PathBuf]) -> Self {
        Self::with_settings(Settings::load(), args)
    }

    /// Restores the saved tabs of both sides. A folder given on the command
    /// line selects the tab already showing it, or else opens in a new tab
    /// (a side with a single tab just shows it), so the saved tabs survive.
    fn with_settings(settings: Settings, args: &[PathBuf]) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let fallback = [cwd.clone(), home_dir().unwrap_or(cwd)];
        let vis = Visibility { hidden: settings.show_hidden, system: settings.show_system };
        let mut bg_tabs: [Vec<Panel>; 2] = Default::default();
        let mut current_tab = [0; 2];
        let panels = [0, 1].map(|i| {
            let ps = &settings.panels[i];
            let mk = |d: PathBuf| {
                let mut p = Panel::new(d, vis, ps.sort, ps.ascending);
                p.view = ps.view;
                p
            };
            // A folder that is gone (or a drive not attached) falls back to its
            // nearest existing parent, so the tab itself is kept.
            let saved: Vec<PathBuf> = ps.tabs.iter().filter_map(|t| existing_dir(t)).collect();
            let (mut all, mut cur) = if saved.len() >= 2 {
                let cur = ps.current_tab.min(saved.len() - 1);
                (saved.into_iter().map(mk).collect::<Vec<_>>(), cur)
            } else {
                let dir = ps.dir.as_deref().and_then(existing_dir).unwrap_or_else(|| fallback[i].clone());
                (vec![mk(dir)], 0)
            };
            if let Some(arg) = args.get(i).and_then(|p| std::path::absolute(p).ok()).filter(|p| p.is_dir()) {
                if let Some(k) = all.iter().position(|p| p.loc.local_dir().is_some_and(|d| same_dir(d, &arg))) {
                    cur = k;
                } else if all.len() == 1 {
                    all[0] = mk(arg);
                } else {
                    cur += 1;
                    all.insert(cur, mk(arg));
                }
            }
            let visible = all.remove(cur);
            bg_tabs[i] = all;
            current_tab[i] = cur;
            visible
        });
        UncmdApp {
            panels,
            bg_tabs,
            current_tab,
            favorites_filter: String::new(),
            find: None,
            find_names: String::new(),
            favorites_sel: 0,
            button_sel: 0,
            settings_page: 0,
            active: settings.active.min(1),
            vis,
            roots: roots(),
            saved_settings: settings.to_text(),
            settings,
            dialog: None,
            pending_messages: VecDeque::new(),
            jobs: Vec::new(),
            focus_after_job: HashMap::new(),
            open_after_job: HashMap::new(),
            remove_after_job: HashMap::new(),
            applied_theme: None,
            #[cfg(windows)]
            drops: None,
            viewers: Vec::new(),
            viewer_serial: 0,
            connecting: None,
            inputs: Vec::new(),
            held_key: None,
            skip_text: None,
            icons: IconCache::default(),
            thumbs: ThumbService::default(),
            dir_sizes: DirSizes::default(),
            cmdline: String::new(),
            cmd_focus: false,
            cmd_select_all: false,
            cmd_history_pos: None,
            commands: Vec::new(),
            keyboard_to_widgets: false,
            panel_rects: [egui::Rect::NOTHING; 2],
            last_disk_check: 0.0,
            title: String::new(),
        }
    }

    fn other(&self) -> usize {
        1 - self.active
    }

    fn message(&mut self, title: impl Into<String>, text: impl Into<String>) {
        self.pending_messages.push_back((title.into(), text.into()));
    }

    // ---- tabs ----
    //
    // Each side shows `panels[side]`; its other tabs wait in `bg_tabs[side]`.
    // All tabs in order = bg_tabs with the visible one inserted at `current_tab`.

    fn tab_count(&self, side: usize) -> usize {
        self.bg_tabs[side].len() + 1
    }

    /// Labels of all tabs of a side, in order.
    fn tab_labels(&self, side: usize) -> Vec<String> {
        let mut labels: Vec<String> = self.bg_tabs[side].iter().map(Panel::tab_label).collect();
        labels.insert(self.current_tab[side], self.panels[side].tab_label());
        labels
    }

    /// Open a new tab right after the current one, showing the same location.
    fn new_tab(&mut self, side: usize) {
        let p = &self.panels[side];
        let mut tab = Panel::at(p.loc.clone(), self.vis, p.sort, p.ascending);
        tab.view = p.view;
        let cur = self.current_tab[side];
        let old = std::mem::replace(&mut self.panels[side], tab);
        self.bg_tabs[side].insert(cur, old);
        self.current_tab[side] = cur + 1;
    }

    fn switch_tab(&mut self, side: usize, to: usize) {
        let cur = self.current_tab[side];
        if to == cur || to >= self.tab_count(side) {
            return;
        }
        let new = self.bg_tabs[side].remove(if to > cur { to - 1 } else { to });
        let old = std::mem::replace(&mut self.panels[side], new);
        self.bg_tabs[side].insert(if cur > to { cur - 1 } else { cur }, old);
        self.current_tab[side] = to;
        self.panels[side].refresh(self.vis); // it may be stale
    }

    /// Close tab `idx` of a side (the last tab stays).
    fn close_tab(&mut self, side: usize, idx: usize) {
        let cur = self.current_tab[side];
        if self.tab_count(side) < 2 || idx >= self.tab_count(side) {
            return;
        }
        if idx != cur {
            self.bg_tabs[side].remove(if idx > cur { idx - 1 } else { idx });
            if idx < cur {
                self.current_tab[side] = cur - 1;
            }
            return;
        }
        // Closing the visible tab: show the next one (or the previous at the end).
        let next = if cur < self.bg_tabs[side].len() { cur } else { cur - 1 };
        self.panels[side] = self.bg_tabs[side].remove(next);
        self.current_tab[side] = next;
        self.panels[side].refresh(self.vis);
    }

    /// Jump to a favorite (same rules as typing it into the path bar).
    fn go_favorite(&mut self, text: &str) {
        let a = self.active;
        self.path_entered(a, text);
    }

    fn read_only(&mut self) {
        self.message(
            "Archive is read-only",
            "Archives can be browsed and extracted (F5), but not changed.\nUse Alt+F5 to create a new zip file.",
        );
    }

    fn refresh_all(&mut self) {
        for p in &mut self.panels {
            p.refresh(self.vis);
        }
    }

    fn spawn_job(&mut self, op: Operation, ctx: &egui::Context) -> u64 {
        let ctx = ctx.clone();
        let job = Job::spawn(op, move || ctx.request_repaint());
        let id = job.id;
        self.jobs.push(job);
        id
    }

    fn input(&mut self, purpose: InputPurpose, title: &str, prompt: String, text: String) {
        self.dialog = Some(Dialog::Input { purpose, title: title.to_owned(), prompt, text, focus: true });
    }

    // ---- actions ----

    fn perform(&mut self, action: Action, ctx: &egui::Context) {
        let vis = self.vis;
        let a = self.active;
        match action {
            // In the details view plain Left/Right edit the command line,
            // with all of it selected (to copy, or replace by typing).
            Action::Cursor(CursorMove::Left | CursorMove::Right, select) if self.panels[a].view == PanelView::Details => {
                if !select {
                    self.cmd_focus = true;
                    self.cmd_select_all = true;
                }
            }
            Action::Cursor(mv, select) => self.panels[a].move_cursor(mv, select),
            Action::SetView(v) => {
                self.panels[a].view = v;
                self.panels[a].reveal_cursor();
            }
            Action::ToggleView => {
                let p = &mut self.panels[a];
                p.view = if p.view == PanelView::Details { PanelView::Thumbnails } else { PanelView::Details };
                p.reveal_cursor();
            }
            Action::Open => self.open_cursor(a, How::Open, ctx),
            Action::OpenInside => {
                let idx = self.panels[a].cursor;
                let opened = self.panels[a].open_row(idx, vis, true);
                self.open_item(opened, How::Open, ctx);
            }
            Action::Up =>self.panels[a].go_up(vis),
            Action::Root => {
                let loc = match self.panels[a].loc.clone() {
                    Location::Local(d) | Location::List { base: d, .. } => d.ancestors().last().map(|r| Location::Local(r.to_path_buf())),
                    Location::Archive { file, index, .. } => Some(Location::Archive { file, inner: String::new(), index }),
                    Location::Remote { fs, .. } => Some(Location::Remote { fs, path: "/".into() }),
                };
                if let Some(loc) = loc {
                    self.panels[a].go(loc, vis, None);
                }
            }
            Action::SwitchPanel => self.active = self.other(),
            // Space: mark, and on a folder also count its size (shown in the Size column).
            Action::ToggleMark => {
                let p = &self.panels[a];
                let folder = match (&p.loc, p.cursor_entry()) {
                    (Location::Local(_), Some(r)) if r.entry.is_dir && !r.parent => Some(r.entry.path.clone()),
                    _ => None,
                };
                self.panels[a].toggle_mark(false);
                if let Some(f) = folder {
                    self.dir_sizes.request(ctx, [f]);
                }
            }
            Action::FolderSizes => {
                let p = &self.panels[a];
                if p.loc.is_local_files() {
                    let dirs: Vec<PathBuf> = p.rows.iter().filter(|r| r.entry.is_dir && !r.parent).map(|r| r.entry.path.clone()).collect();
                    self.dir_sizes.request(ctx, dirs);
                }
            }
            Action::ToggleMarkDown => self.panels[a].toggle_mark(true),
            Action::MarkAll => self.panels[a].mark_all(true),
            Action::UnmarkAll => self.panels[a].mark_all(false),
            Action::InvertMarks => self.panels[a].invert_marks(),
            Action::View => self.open_cursor(a, How::View, ctx),
            Action::Edit => {
                if self.panels[a].cursor_entry().is_some_and(|r| !r.entry.is_dir) {
                    self.open_cursor(a, How::Edit, ctx);
                }
            }
            Action::Copy => self.transfer_dialog(false),
            Action::Move => self.transfer_dialog(true),
            Action::Rename => self.rename_dialog(false),
            Action::CopyAs => self.rename_dialog(true),
            Action::MkDir => {
                if matches!(self.panels[a].loc, Location::Archive { .. }) {
                    return self.read_only();
                }
                let prompt = format!("Create folder in {}:", self.panels[a].loc.display());
                self.input(InputPurpose::MkDir { panel: a }, "New folder", prompt, String::new());
            }
            Action::Delete | Action::DeletePermanent => self.delete_dialog(action == Action::DeletePermanent),
            Action::Refresh => {
                self.dir_sizes.clear(); // folders may have changed: count again on request
                self.roots = roots();
                self.refresh_all();
            }
            Action::ToggleHidden => {
                self.vis.hidden = !self.vis.hidden;
                self.refresh_all();
            }
            Action::SwapPanels => {
                self.panels.swap(0, 1);
                self.bg_tabs.swap(0, 1);
                self.current_tab.swap(0, 1);
                self.active = self.other();
            }
            Action::OtherPanelHere => {
                let loc = self.panels[a].loc.clone();
                self.panels[self.other()].go(loc, vis, None);
            }
            Action::FocusPath => self.panels[a].focus_path = true,
            Action::CopyPath => {
                let p = &self.panels[a];
                let paths: Vec<String> = match &p.loc {
                    Location::Local(_) | Location::List { .. } => p.selected_paths().iter().map(|x| x.display().to_string()).collect(),
                    Location::Archive { file, .. } => {
                        p.selected_strings().iter().map(|m| format!("{}/{m}", file.display())).collect()
                    }
                    Location::Remote { fs, .. } => p
                        .selected_strings()
                        .into_iter()
                        .map(|path| ConnectionInfo { path, ..fs.info().clone() }.url())
                        .collect(),
                };
                if !paths.is_empty() {
                    ctx.copy_text(paths.join("\n"));
                }
            }
            Action::Pack => self.pack_dialog(),
            Action::Unpack => self.unpack_dialog(),
            Action::NewTab => self.new_tab(a),
            Action::CloseTab => {
                let cur = self.current_tab[a];
                self.close_tab(a, cur);
            }
            Action::NextTab | Action::PrevTab => {
                let n = self.tab_count(a);
                let cur = self.current_tab[a];
                let to = if action == Action::NextTab { (cur + 1) % n } else { (cur + n - 1) % n };
                self.switch_tab(a, to);
            }
            Action::History => {
                self.favorites_filter.clear();
                self.favorites_sel = 0;
                self.dialog = Some(Dialog::History { focus: true });
            }
            Action::Help => {
                self.favorites_filter.clear();
                self.dialog = Some(Dialog::Help { focus: true });
            }
            Action::Favorites => {
                self.favorites_filter.clear();
                self.favorites_sel = 0;
                self.dialog = Some(Dialog::Favorites { focus: true, rename: None, editing: false });
            }
            Action::Connect => {
                let last = self.settings.connections.first().cloned();
                self.dialog = Some(Dialog::Connect(ConnectForm::new(a, last.as_ref())));
            }
            Action::Options => self.dialog = Some(Dialog::Options),
            Action::Find if self.find.is_some() => {
                if let Some(f) = &mut self.find {
                    f.raise(ctx);
                }
            }
            Action::Find => {
                let here = self.panels[a].loc.local_anchor().map(|d| d.display().to_string()).unwrap_or_default();
                let drives = self.roots.iter().filter(|(l, _)| l != "~").map(|(_, p)| p.clone()).collect();
                self.find = Some(FindWindow::new(here, drives).with_names(&self.find_names));
            }
            Action::FocusCommandLine => self.cmd_focus = true,
            Action::Drives(side) => {
                self.active = side;
                self.roots = roots(); // pick up drives attached since the start
                self.panels[side].open_drive_menu(&self.roots);
            }
            Action::InsertName | Action::InsertPath => {
                let text = if action == Action::InsertPath {
                    self.panels[a].cursor_full_path()
                } else {
                    self.panels[a].cursor_name()
                };
                if let Some(name) = text {
                    if !self.cmdline.is_empty() && !self.cmdline.ends_with(' ') {
                        self.cmdline.push(' ');
                    }
                    self.cmdline += &quote_arg(&name);
                    self.cmdline.push(' ');
                }
            }
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Open a local file: Enter with the system's default program; F3 in the
    /// viewer set in Settings, else the built-in viewer; F4 in the editor set
    /// in Settings, else the system's editor.
    fn open_file(&mut self, path: &std::path::Path, how: How) -> std::io::Result<()> {
        let template = match how {
            How::Open => return open_with_system(path, false),
            How::View => &self.settings.viewer_command,
            How::Edit => &self.settings.editor_command,
        };
        if template.trim().is_empty() {
            if how == How::Edit {
                return open_with_system(path, true);
            }
            self.viewer_serial += 1;
            self.viewers.push(Viewer::open(path, self.viewer_serial));
            return Ok(());
        }
        let dir = path.parent().unwrap_or(std::path::Path::new("."));
        command::spawn_detached(&command::with_file(template, path), dir)
    }

    /// The built-in viewer windows.
    fn show_viewers(&mut self, ctx: &egui::Context) {
        let mut i = 0;
        while i < self.viewers.len() {
            match self.viewers[i].show(ctx) {
                ViewerAction::None => i += 1,
                ViewerAction::Close => {
                    self.viewers.remove(i);
                    if viewport::separate(ctx) {
                        viewport::focus_main(ctx);
                    }
                }
                ViewerAction::OpenExternally(path) => {
                    if let Err(e) = open_with_system(&path, false) {
                        self.message("Open", format!("{}: {e}", path.display()));
                    }
                    i += 1;
                }
            }
        }
    }

    fn open_cursor(&mut self, panel: usize, how: How, ctx: &egui::Context) {
        let idx = self.panels[panel].cursor;
        let opened = self.panels[panel].open_row(idx, self.vis, false);
        self.open_item(opened, how, ctx);
    }

    /// Open a file with the OS; archive members and remote files are first
    /// copied to a temporary folder.
    fn open_item(&mut self, opened: Opened, how: How, ctx: &egui::Context) {
        let temp = || temp_open_dir().map_err(|e| format!("Cannot create a temporary folder: {e}"));
        let result = match opened {
            Opened::Nothing => Ok(()),
            Opened::LocalFile(path) => self.open_file(&path, how).map_err(|e| format!("{}: {e}", path.display())),
            Opened::ArchiveMember { archive, member } => temp().map(|dir| {
                let base = member.rfind('/').map(|i| member[..i].to_owned()).unwrap_or_default();
                let file = dir.join(remote::file_name(&member));
                let id = self.spawn_job(Operation::Extract { archive, items: vec![member], base, dest: dir }, ctx);
                self.open_after_job.insert(id, (file, how));
            }),
            Opened::RemoteFile { fs, path } => temp().map(|dir| {
                let file = dir.join(remote::file_name(&path));
                let id = self.spawn_job(Operation::Download { fs, sources: vec![path], dest: dir, delete_source: false }, ctx);
                self.open_after_job.insert(id, (file, how));
            }),
        };
        if let Err(e) = result {
            self.message("Cannot open file", e);
        }
    }

    fn transfer_dialog(&mut self, is_move: bool) {
        let (src, dst) = (&self.panels[self.active], &self.panels[self.other()]);
        let verb = if is_move { "Move" } else { "Copy" };
        let sel = src.selected_paths();
        if sel.is_empty() {
            return;
        }
        let what = describe(&sel);
        let with_sep = |s: String| {
            if s.ends_with(['/', '\\']) {
                s
            } else {
                format!("{s}{}", std::path::MAIN_SEPARATOR)
            }
        };
        match (&src.loc, &dst.loc) {
            (_, Location::List { .. }) => self.message(
                "Copy / move",
                "The other panel shows a list of found files, not a folder.\nOpen a folder there first.",
            ),
            (Location::Local(_) | Location::List { .. }, Location::Local(d)) => {
                let text = with_sep(d.display().to_string());
                self.input(InputPurpose::LocalTransfer { sources: sel, is_move }, verb, format!("{verb} {what} to:"), text);
            }
            (Location::Archive { .. }, _) if is_move => self.read_only(),
            (Location::Archive { file, inner, .. }, Location::Local(d)) => {
                let purpose = InputPurpose::Extract { archive: file.clone(), items: src.selected_strings(), base: inner.clone() };
                let text = with_sep(d.display().to_string());
                self.input(purpose, "Extract", format!("Extract {what} to:"), text);
            }
            (Location::Local(_) | Location::List { .. }, Location::Remote { fs, path }) => {
                let purpose = InputPurpose::Upload { fs: fs.clone(), sources: sel, is_move };
                let text = path.clone();
                self.input(purpose, verb, format!("{verb} {what} to the server folder:"), text);
            }
            (Location::Remote { fs, .. }, Location::Local(d)) => {
                let purpose = InputPurpose::Download { fs: fs.clone(), sources: src.selected_strings(), is_move };
                let text = with_sep(d.display().to_string());
                self.input(purpose, verb, format!("{verb} {what} to:"), text);
            }
            (_, Location::Archive { .. }) => self.read_only(),
            (Location::Remote { .. }, Location::Remote { .. }) | (Location::Archive { .. }, Location::Remote { .. }) => {
                self.message(
                    "Not supported",
                    "Copying directly between two servers, or from an archive to a server, is not supported.\n\
                     Copy to a local folder first.",
                )
            }
        }
    }

    /// F2 / Shift+F6 rename, Shift+F5 copy (`copy`) the item under the cursor:
    /// its full name, all selected, to edit. A name, or a path (relative to
    /// its folder, or absolute) to put it elsewhere.
    fn rename_dialog(&mut self, copy: bool) {
        let a = self.active;
        if matches!(self.panels[a].loc, Location::Archive { .. }) {
            return self.read_only();
        }
        if copy && !self.panels[a].loc.is_local_files() {
            return self.message("Copy", "Copying under a new name works in local folders.");
        }
        if let Some(r) = self.panels[a].cursor_entry().filter(|r| !r.parent) {
            let path = r.entry.path.clone();
            // (In a found-files list the shown name is a relative path.)
            let name = match &self.panels[a].loc {
                Location::List { .. } => r.entry.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                _ => r.entry.name.clone(),
            };
            let (purpose, title, prompt) = if copy {
                (InputPurpose::CopyAs { panel: a, path }, "Copy", format!("Copy \"{name}\" to:"))
            } else {
                (InputPurpose::Rename { panel: a, path }, "Rename", format!("New name for \"{name}\":"))
            };
            self.input(purpose, title, prompt, name);
        }
    }

    fn delete_dialog(&mut self, permanent: bool) {
        let p = &self.panels[self.active];
        let sel = p.selected_paths();
        if sel.is_empty() {
            return;
        }
        let what = describe(&sel);
        let (purpose, title, message) = match &p.loc {
            Location::Archive { .. } => return self.read_only(),
            Location::Remote { fs, .. } => (
                ConfirmPurpose::RemoteDelete { fs: fs.clone(), sources: p.selected_strings() },
                "Delete on server",
                format!("Permanently delete {what} on the server?\nThis cannot be undone."),
            ),
            Location::Local(_) | Location::List { .. } if permanent => (
                ConfirmPurpose::Delete { sources: sel, permanent },
                "Delete permanently",
                format!("Permanently delete {what}?\nThis cannot be undone."),
            ),
            Location::Local(_) | Location::List { .. } => {
                (ConfirmPurpose::Delete { sources: sel, permanent }, "Move to trash", format!("Move {what} to the trash?"))
            }
        };
        self.dialog = Some(Dialog::Confirm { purpose, title: title.to_owned(), message });
    }

    fn pack_dialog(&mut self) {
        let p = &self.panels[self.active];
        let Location::Local(dir) = &p.loc else {
            return self.message("Pack", "Only local files can be packed.");
        };
        let sources = p.selected_paths();
        let name = match sources.as_slice() {
            [] => return,
            [one] => one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into()),
            _ => dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into()),
        };
        let target_dir = self.panels[self.other()].loc.local_dir().unwrap_or(dir).to_path_buf();
        let text = target_dir.join(format!("{name}.zip")).display().to_string();
        let prompt = format!("Pack {} into the zip file:", describe(&sources));
        self.input(InputPurpose::Pack { sources }, "Pack", prompt, text);
    }

    fn unpack_dialog(&mut self) {
        let a = self.active;
        let Some(r) = self.panels[a].cursor_entry().filter(|r| !r.parent && !r.entry.is_dir) else { return };
        let file = r.entry.path.clone();
        if !self.panels[a].loc.is_local_files() || archive::kind_of(&file).is_none() {
            return self.message("Extract", "Put the cursor on a local .zip, .tar or .tar.gz file.");
        }
        let Some(dest) = self.panels[self.other()].loc.local_anchor() else {
            return self.message("Extract", "The other panel must show a local folder.");
        };
        let prompt = format!("Extract all of \"{}\" to:", r.entry.name);
        let purpose = InputPurpose::Extract { archive: file, items: Vec::new(), base: String::new() };
        self.input(purpose, "Extract", prompt, dest.display().to_string());
    }

    // ---- dialogs ----

    fn confirm_dialog(&mut self, dialog: Dialog, ctx: &egui::Context) {
        match dialog {
            Dialog::Options | Dialog::Help { .. } => {}
            Dialog::History { .. } => {
                let matches = filter_history(&self.settings.commands, &self.favorites_filter);
                if let Some(cmd) = matches.get(self.favorites_sel).map(|&i| self.settings.commands[i].clone()) {
                    self.cmdline = cmd;
                    self.cmd_focus = true;
                    self.cmd_history_pos = None;
                }
            }
            Dialog::Favorites { .. } => {
                let matches = filter_favorites(&self.settings.favorites, &self.favorites_filter);
                if let Some(text) = matches.get(self.favorites_sel).map(|&i| self.settings.favorites[i].target.clone()) {
                    self.go_favorite(&text);
                }
            }
            Dialog::Input { purpose, text, .. } => {
                let text = text.trim().to_owned();
                if !text.is_empty() {
                    self.confirm_input(purpose, text, ctx);
                }
            }
            Dialog::Confirm { purpose, .. } => match purpose {
                ConfirmPurpose::Delete { sources, permanent } => {
                    self.spawn_job(Operation::Delete { sources, permanent }, ctx);
                }
                ConfirmPurpose::RemoteDelete { fs, sources } => {
                    self.spawn_job(Operation::RemoteDelete { fs, sources }, ctx);
                }
                ConfirmPurpose::TrustHost { panel, info, password, fingerprint } => {
                    self.start_connect(panel, info, password, Some(fingerprint), ctx);
                }
            },
            Dialog::Message { .. } => {}
            Dialog::Connect(form) => match form.info() {
                Ok(info) => self.start_connect(form.panel, info, form.password, None, ctx),
                Err(e) => self.dialog = Some(Dialog::Connect(ConnectForm { error: Some(e), focus: true, ..form })),
            },
        }
    }

    /// A local path typed by the user, relative to the active panel's folder.
    fn local_path(&self, text: &str) -> PathBuf {
        let p = PathBuf::from(text);
        match self.panels[self.active].loc.local_anchor() {
            Some(base) if p.is_relative() => base.join(p),
            _ => p,
        }
    }

    fn confirm_input(&mut self, purpose: InputPurpose, text: String, ctx: &egui::Context) {
        let vis = self.vis;
        // "*.txt", "name.*": fill in the current name / extension.
        let text = match &purpose {
            InputPurpose::Rename { path, .. } | InputPurpose::CopyAs { path, .. } => with_name_pattern(text.trim(), path),
            _ => text,
        };
        match purpose {
            InputPurpose::MkDir { panel } => {
                let first = text.split(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(&text).to_owned();
                let result = match &self.panels[panel].loc {
                    Location::Local(dir) => std::fs::create_dir_all(dir.join(&text)).map_err(|e| e.to_string()),
                    Location::Remote { fs, path } => fs.mkdir(&remote::join(path, &text)).map_err(|e| e.to_string()),
                    Location::Archive { .. } => Err("archives are read-only".into()),
                    Location::List { .. } => Err("this is a list of found files, not a folder".into()),
                };
                match result {
                    Ok(()) => {
                        let p = &mut self.panels[panel];
                        p.refresh(vis);
                        p.set_cursor_by_name(&first);
                    }
                    Err(e) => self.message("Cannot create folder", format!("{text}: {e}")),
                }
            }
            InputPurpose::CopyAs { panel, path } => {
                let Some(dir) = path.parent() else { return };
                // A name, or a path relative to the item's folder (or absolute).
                let dst = dir.join(text.trim());
                if dst != path && !text.trim().is_empty() {
                    let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let id = self.spawn_job(Operation::Copy { sources: vec![path.clone()], target: Target::Exact(dst) }, ctx);
                    self.focus_after_job.insert(id, (panel, name));
                }
            }
            InputPurpose::Rename { panel, path } => match self.panels[panel].loc.clone() {
                Location::Local(_) | Location::List { .. } => {
                    let Some(dir) = path.parent() else { return };
                    let dst = dir.join(text.trim());
                    if dst != path && !text.trim().is_empty() {
                        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let id = self.spawn_job(Operation::Move { sources: vec![path.clone()], target: Target::Exact(dst) }, ctx);
                        self.focus_after_job.insert(id, (panel, name));
                    }
                }
                Location::Remote { fs, path: dir } => {
                    let from = path.to_string_lossy().into_owned();
                    let to = remote::join(&dir, &text);
                    match fs.rename(&from, &to) {
                        Ok(()) => {
                            let p = &mut self.panels[panel];
                            p.refresh(vis);
                            p.set_cursor_by_name(&text);
                        }
                        Err(e) => self.message("Cannot rename", format!("{from}: {e}")),
                    }
                }
                Location::Archive { .. } => self.read_only(),
            },
            InputPurpose::LocalTransfer { sources, is_move } => {
                let dest = self.local_path(&text);
                let ends_with_sep = text.ends_with(['/', '\\']);
                let target = if sources.len() == 1 && !ends_with_sep && !dest.is_dir() {
                    Target::Exact(dest)
                } else {
                    Target::IntoDir(dest)
                };
                let op = if is_move { Operation::Move { sources, target } } else { Operation::Copy { sources, target } };
                self.spawn_job(op, ctx);
            }
            InputPurpose::Extract { archive, items, base } => {
                let dest = self.local_path(&text);
                self.spawn_job(Operation::Extract { archive, items, base, dest }, ctx);
            }
            InputPurpose::Download { fs, sources, is_move } => {
                let dest = self.local_path(&text);
                self.spawn_job(Operation::Download { fs, sources, dest, delete_source: is_move }, ctx);
            }
            InputPurpose::Upload { fs, sources, is_move } => {
                self.spawn_job(Operation::Upload { fs, sources, dest: text, delete_source: is_move }, ctx);
            }
            InputPurpose::Pack { sources } => {
                let archive = self.local_path(&text);
                self.spawn_job(Operation::Pack { sources, archive }, ctx);
            }
        }
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        if self.dialog.is_none() {
            if let Some((title, text)) = self.pending_messages.pop_front() {
                self.dialog = Some(Dialog::Message { title, text });
            }
        }
        let current_place = self.panels[self.active].favorite_text();
        let active_rect = self.panel_rects[self.active];
        let Some(dialog) = &mut self.dialog else { return };
        let history = &self.settings.connections;
        let favorites = &mut self.settings.favorites;
        let commands = &mut self.settings.commands;
        let (fav_filter, fav_sel) = (&mut self.favorites_filter, &mut self.favorites_sel);
        let shell_menu = &mut self.settings.shell_context_menu;
        let show_icons = &mut self.settings.show_icons;
        let thumb_size = &mut self.settings.thumbnail_size;
        let thumb_source = &mut self.settings.thumbnail_source;
        let online_files = &mut self.settings.online_files;
        let theme = &mut self.settings.theme;
        let vis = &mut self.vis;
        let vis_before = *vis;
        let viewer = &mut self.settings.viewer_command;
        let editor = &mut self.settings.editor_command;
        let (buttons, button_sel) = (&mut self.settings.buttons, &mut self.button_sel);
        let quick_filter = &mut self.settings.quick_filter;
        let mut make_portable = false;
        let mut go_to_settings_file = false;
        let page = &mut self.settings_page;
        // Clicking a favorite jumps to it right away.
        let mut jump = false;
        // Enter/Esc were used inside the dialog (e.g. finishing a rename).
        let mut keys_used = false;
        // Read in the dialog's own window (it may be a separate OS window).
        let (mut enter, mut escape) = (false, false);
        let title = match dialog {
            Dialog::Input { title, .. } | Dialog::Confirm { title, .. } | Dialog::Message { title, .. } => title.clone(),
            Dialog::Connect(_) => "Connect to server".to_owned(),
            Dialog::Favorites { .. } => "Favorites".to_owned(),
            Dialog::History { .. } => "Command history".to_owned(),
            Dialog::Help { .. } => "Keyboard shortcuts".to_owned(),
            Dialog::Options => "Settings".to_owned(),
        };
        let is_message = matches!(dialog, Dialog::Message { .. } | Dialog::Options | Dialog::Help { .. });
        let is_options = matches!(dialog, Dialog::Options);
        let mut result: Option<bool> = None;
        // The larger dialogs are separate windows; short prompts stay inside.
        let window_name = dialog.window_name();
        let spec = viewport::Spec {
            id: window_name.unwrap_or("dialog"),
            title: &title,
            size: egui::vec2(456.0, 200.0),
            fit: true,
            // Ctrl+D opens over the panel it acts on.
            over: matches!(dialog, Dialog::Favorites { .. }).then_some(active_rect),
        };
        let body = |ui: &mut egui::Ui| {
                let ctx = ui.ctx().clone();
                mn::begin(&ctx);
                let (up, down) = ctx.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                (enter, escape) = ctx.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                ui.set_min_width(440.0);
                match dialog {
                    Dialog::Input { prompt, text, focus, .. } => {
                        ui.label(prompt.as_str());
                        let out = egui::TextEdit::singleline(text).desired_width(f32::INFINITY).show(ui);
                        if std::mem::take(focus) {
                            // All of the text selected: typing replaces it.
                            let id = out.response.id;
                            ui.memory_mut(|m| m.request_focus(id));
                            let mut state = out.state;
                            let all = egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(text.chars().count()),
                            );
                            state.cursor.set_char_range(Some(all));
                            state.store(ui.ctx(), id);
                        }
                    }
                    Dialog::Confirm { message, .. } => {
                        ui.label(message.as_str());
                    }
                    Dialog::Message { text, .. } => {
                        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                            ui.label(text.as_str());
                        });
                    }
                    Dialog::Connect(f) => connect_form_ui(ui, f, history),
                    Dialog::Favorites { focus, rename, editing } => {
                        let nav = FavoritesNav { up, down, focus: std::mem::take(focus) };
                        let r = favorites_ui(ui, favorites, fav_filter, fav_sel, &current_place, rename, editing, nav);
                        jump = r.jump;
                        keys_used = r.keys_used;
                    }
                    Dialog::History { focus } => {
                        let nav = FavoritesNav { up, down, focus: std::mem::take(focus) };
                        jump = history_ui(ui, commands, fav_filter, fav_sel, nav);
                    }
                    Dialog::Help { focus } => help_ui(ui, fav_filter, std::mem::take(focus)),
                    Dialog::Options => {
                        // Ctrl+Tab / Ctrl+Shift+Tab (or Ctrl+PgDn / PgUp): next / previous page.
                        let (next, prev) = ui.input_mut(|i| {
                            // (Ctrl+Shift+Tab first: the Ctrl+Tab check also matches it.)
                            let prev = i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, Key::Tab)
                                || i.consume_key(egui::Modifiers::CTRL, Key::PageUp);
                            let next = i.consume_key(egui::Modifiers::CTRL, Key::Tab)
                                || i.consume_key(egui::Modifiers::CTRL, Key::PageDown);
                            (next, prev)
                        });
                        let n = SETTINGS_PAGES.len();
                        if next {
                            *page = (*page + 1) % n;
                        }
                        if prev {
                            *page = (*page + n - 1) % n;
                        }
                        *page = (*page).min(n - 1);
                        let mut line_x = 0.0;
                        let pages = ui.horizontal_top(|ui| {
                            // The pages, on the left.
                            ui.vertical(|ui| {
                                ui.set_width(130.0);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for (k, name) in SETTINGS_PAGES.iter().enumerate() {
                                    let b = egui::Button::selectable(*page == k, *name).min_size(egui::vec2(130.0, 28.0));
                                    if ui.add(b).clicked() {
                                        *page = k;
                                    }
                                }
                            });
                            // (A drawn line: a separator here would take all the height.)
                            line_x = ui.cursor().min.x + 8.0;
                            ui.add_space(16.0);
                            ui.vertical(|ui| {
                                ui.set_width(540.0);
                                ui.set_min_height(380.0);
                                ui.label(egui::RichText::new(SETTINGS_PAGES[*page]).heading());
                                ui.separator();
                                ui.add_space(4.0);
                                match *page {
                                    0 => {
                                        egui::Grid::new("uncmd-settings-display").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                                            ui.label("Colors:");
                                            ui.horizontal(|ui| {
                                                mn::radio(ui, theme, ColorTheme::Dark, "Dark &gray");
                                                mn::radio(ui, theme, ColorTheme::DarkBlue, "Dark bl&ue");
                                                mn::radio(ui, theme, ColorTheme::ClassicBlue, "Classic blue");
                                            });
                                            ui.end_row();
                                            ui.label("File icons:");
                                            mn::checkbox(ui, show_icons, "Show file &icons");
                                            ui.end_row();
                                            ui.label("Thumbnail size:");
                                            ui.horizontal(|ui| {
                                                for &n in THUMBNAIL_SIZES {
                                                    ui.radio_value(thumb_size, n, n.to_string());
                                                }
                                            });
                                            ui.end_row();
                                            let system = if cfg!(windows) {
                                                "Windows thumbnail handlers (as in Explorer)"
                                            } else if cfg!(target_os = "macos") {
                                                "QuickLook / ffmpeg"
                                            } else {
                                                "ffmpegthumbnailer / ffmpeg"
                                            };
                                            ui.label("Thumbnails from:");
                                            ui.horizontal(|ui| {
                                                mn::radio(ui, thumb_source, SourceOrder::SystemFirst, "&System first")
                                                    .on_hover_text(format!("{system}, then uncmd's built-in image decoders"));
                                                mn::radio(ui, thumb_source, SourceOrder::BuiltinFirst, "&Built-in first")
                                                    .on_hover_text(format!("uncmd's built-in image decoders, then {system}"));
                                            });
                                            ui.end_row();
                                            ui.label("Online files:").on_hover_text(
                                                "Files stored only in the cloud (OneDrive, Dropbox, iCloud…): \
                                                 whether thumbnails and Find may download them",
                                            );
                                            ui.horizontal(|ui| {
                                                mn::radio(ui, online_files, OnlineFiles::Never, "&Never download")
                                                    .on_hover_text("Thumbnails of files stored only in the cloud come from the system's cache only");
                                                mn::radio(ui, online_files, OnlineFiles::Ask, "As&k")
                                                    .on_hover_text("Like \"Never\", plus a ☁ button next to the path to download the folder's online files");
                                                mn::radio(ui, online_files, OnlineFiles::Always, "&Always download")
                                                    .on_hover_text("Thumbnails and Find read online files like local ones, which downloads them");
                                            });
                                            ui.end_row();
                                        });
                                    }
                                    1 => {
                                        ui.spacing_mut().item_spacing.y = 10.0;
                                        mn::checkbox(ui, &mut vis.hidden, "Show &hidden files (Ctrl+H)");
                                        if cfg!(windows) {
                                            mn::checkbox(ui, &mut vis.system, "Show s&ystem files (protected operating system files)");
                                        }
                                        mn::checkbox(ui, quick_filter, "&Quick search (Alt+letters) shows only the matching items");
                                        if cfg!(windows) {
                                            mn::checkbox(ui, shell_menu, "Right-click shows the Windows &Explorer menu")
                                                .on_hover_text("Off: uncmd's own menu.");
                                        }
                                    }
                                    2 => {
                                        let help = "A command line; %s is replaced by the file path (added at the end if missing).\n\
                                                    Example: \"C:\\Program Files\\Notepad++\\notepad++.exe\" %s";
                                        egui::Grid::new("uncmd-settings-programs").num_columns(3).spacing([8.0, 10.0]).show(ui, |ui| {
                                            for (label, value, hint) in [
                                                ("&Viewer (F3):", &mut *viewer, "built-in viewer"),
                                                ("Edi&tor (F4):", &mut *editor, "system default"),
                                            ] {
                                                let focus = mn::field_label(ui, label);
                                                // (Sized: in a grid a text box only gets the column's width.)
                                                let h = ui.spacing().interact_size.y;
                                                let r = ui.add_sized([380.0, h], egui::TextEdit::singleline(value).hint_text(hint)).on_hover_text(help);
                                                if focus {
                                                    r.request_focus();
                                                }
                                                if ui.button("…").on_hover_text("Choose the program").clicked() {
                                                    if let Some(f) = browse(value, false) {
                                                        *value = if f.contains(' ') { format!("\"{f}\"") } else { f };
                                                    }
                                                }
                                                ui.end_row();
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.weak("%s is replaced by the file path (added at the end if missing).");
                                    }
                                    3 => toolbar_buttons_ui(ui, buttons, button_sel),
                                    _ => {
                                        ui.label("uncmd saves its settings, including the open folders, in:");
                                        let mut path = Settings::default_path().map(|p| p.display().to_string()).unwrap_or_else(|| "(none)".into());
                                        // (Selectable and copyable; edits are not kept.)
                                        ui.add(egui::TextEdit::singleline(&mut path).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            if mn::button(ui, "&Go to the file").on_hover_text("Show it in the active panel").clicked() {
                                                go_to_settings_file = true;
                                            }
                                            if !Settings::is_portable()
                                                && mn::button(ui, "Make po&rtable")
                                                    .on_hover_text(
                                                        "Copy these settings next to the uncmd program and use that file from now on.\n\
                                                         Toolbar button paths in its folder (or one level up) become relative to it.",
                                                    )
                                                    .clicked()
                                            {
                                                make_portable = true;
                                            }
                                        });
                                        ui.add_space(8.0);
                                        if Settings::is_portable() {
                                            ui.weak("Portable: the settings file next to the uncmd program is used.");
                                        } else {
                                            ui.weak(
                                                "Portable use: a settings.conf next to the uncmd program is used instead\n\
                                                 (Make portable creates it), so uncmd and its tools can be copied together.",
                                            );
                                        }
                                    }
                                }
                            });
                        });
                        let r = pages.response.rect;
                        let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                        ui.painter().vline(line_x, r.y_range(), stroke);
                    }
                }
                ui.add_space(6.0);
                if is_options {
                    // Changes apply right away: just Close, on the right.
                    ui.separator();
                    // (One row high: the window fits its contents, which must not take all the height.)
                    let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if mn::default_button(ui, "  Close  ").clicked() {
                            result = Some(true);
                        }
                        ui.weak("Changes apply immediately and are saved.");
                    });
                } else {
                    ui.horizontal(|ui| {
                        // (Enter is OK.)
                        if mn::default_button(ui, "OK").clicked() {
                            result = Some(true);
                        }
                        if !is_message && ui.button("Cancel").clicked() {
                            result = Some(false);
                        }
                    });
                }
        };
        let shown = if window_name.is_some() {
            viewport::show(ctx, &spec, body)
        } else {
            // Inside the main window even where separate windows are possible.
            viewport::show_inside(ctx, &spec, body)
        };
        if shown.close {
            result = Some(false);
        }

        if jump {
            result = Some(true);
        }
        if go_to_settings_file {
            if let Some(file) = Settings::default_path() {
                if let Some(dir) = file.parent() {
                    let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
                    let vis = self.vis;
                    self.panels[self.active].navigate(dir, vis, name.as_deref());
                    result = Some(true);
                }
            }
        }
        if make_portable {
            self.capture_state();
            match self.settings.make_portable() {
                Ok(path) => {
                    self.saved_settings = self.settings.to_text();
                    self.message("Portable", format!("Settings are now stored in\n{}", path.display()));
                }
                Err(e) => self.message("Cannot make portable", format!("Cannot write next to the uncmd program: {e}")),
            }
        }
        if self.vis != vis_before {
            self.refresh_all();
        }
        if result.is_none() && !keys_used {
            if enter {
                result = Some(true);
            } else if escape {
                result = Some(false);
            }
        }
        if let Some(ok) = result {
            if let Some(d) = self.dialog.take() {
                if d.separate(ctx) {
                    viewport::focus_main(ctx);
                }
                if ok {
                    self.confirm_dialog(d, ctx);
                }
            }
        }
    }

    // ---- connections ----

    fn start_connect(
        &mut self,
        panel: usize,
        info: ConnectionInfo,
        password: String,
        trusted: Option<String>,
        ctx: &egui::Context,
    ) {
        let (tx, rx) = mpsc::channel();
        let creds = Credentials { password: password.clone(), trusted_fingerprint: trusted, ..Default::default() };
        let (info2, ctx2) = (info.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(remote::connect(&info2, &creds));
            ctx2.request_repaint();
        });
        self.connecting = Some(Connecting { panel, info, password, rx });
    }

    fn poll_connect(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.connecting else { return };
        let mut cancel = false;
        egui::Window::new("Connecting")
            .id(egui::Id::unique("uncmd-connecting"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Connecting to {}…", c.info.url()));
                });
                cancel = ui.button("Cancel").clicked();
            });
        let result = match c.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) if !cancel => return,
            Err(TryRecvError::Empty) => {
                self.connecting = None;
                return;
            }
            Err(TryRecvError::Disconnected) => Err(ConnectError::Other("connection attempt failed".into())),
        };
        let Some(c) = self.connecting.take() else { return };
        match result {
            Ok(fs) => {
                let path = if c.info.path.is_empty() { fs.home() } else { c.info.path.clone() };
                self.active = c.panel;
                self.panels[c.panel].go(Location::Remote { fs, path }, self.vis, None);
                self.settings.remember_connection(&c.info);
            }
            Err(ConnectError::UnknownHostKey { fingerprint }) => {
                let message = format!(
                    "The authenticity of host {}:{} cannot be established.\n\n\
                     Key fingerprint: {fingerprint}\n\n\
                     Check this fingerprint with the server's administrator. \
                     Trust it, remember it in known_hosts, and connect?",
                    c.info.host, c.info.port
                );
                let purpose = ConfirmPurpose::TrustHost { panel: c.panel, info: c.info, password: c.password, fingerprint };
                self.dialog = Some(Dialog::Confirm { purpose, title: "Unknown host key".into(), message });
            }
            Err(e) => self.message("Connection failed", format!("{}: {e}", c.info.url())),
        }
    }

    /// Text entered in a panel's path bar: a local path, an archive, a
    /// remote path on the current server, or a server URL.
    fn path_entered(&mut self, i: usize, text: &str) {
        let vis = self.vis;
        if let Some(info) = ConnectionInfo::parse(text) {
            if let Location::Remote { fs, .. } = &self.panels[i].loc {
                let cur = fs.info();
                if (cur.protocol, &cur.host, cur.port, &cur.user) == (info.protocol, &info.host, info.port, &info.user) {
                    let path = if info.path.is_empty() { "/".to_owned() } else { info.path.clone() };
                    let fs = fs.clone();
                    return self.panels[i].go(Location::Remote { fs, path }, vis, None);
                }
            }
            self.dialog = Some(Dialog::Connect(ConnectForm::new(i, Some(&info))));
            return;
        }
        if let Location::Remote { fs, .. } = &self.panels[i].loc {
            if text.starts_with('/') {
                let fs = fs.clone();
                return self.panels[i].go(Location::Remote { fs, path: text.to_owned() }, vis, None);
            }
        }
        let mut path = PathBuf::from(text);
        if path.is_relative() {
            if let Some(base) = self.panels[i].loc.local_anchor() {
                path = base.join(path);
            }
        }
        let p = &mut self.panels[i];
        if path.is_dir() {
            p.navigate(&path, vis, None);
        } else if path.is_file() && archive::is_plain_archive(&path) {
            p.open_archive(&path, vis);
        } else if let (true, Some(dir)) = (path.is_file(), path.parent()) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            p.navigate(dir, vis, name.as_deref());
        } else {
            p.error = Some(format!("{}: not found", path.display()));
        }
    }

    // ---- jobs ----

    fn show_jobs(&mut self, ctx: &egui::Context) {
        let mut finished = Vec::new();
        for (n, job) in self.jobs.iter().enumerate() {
            let p = job.progress();
            if p.is_finished() {
                finished.push(job.id);
                continue;
            }
            egui::Window::new(p.title.clone())
                .id(egui::Id::unique(("uncmd-job", job.id)))
                .collapsible(false)
                .resizable(false)
                .default_pos([200.0 + 30.0 * n as f32, 150.0 + 30.0 * n as f32])
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    if p.phase == Phase::Scanning {
                        ui.label("Counting files…");
                    }
                    ui.add(egui::Label::new(p.current.as_str()).truncate());
                    match p.fraction() {
                        Some(f) => ui.add(egui::ProgressBar::new(f).show_percentage()),
                        None => ui.add(egui::ProgressBar::new(0.0).animate(true)),
                    };
                    let mut line = format!("{} / {} item(s)", p.done_items, p.total_items);
                    if p.total_bytes > 0 {
                        line += &format!(", {} / {}", format_size(p.done_bytes), format_size(p.total_bytes));
                    }
                    ui.label(line);
                    if !p.errors.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, format!("{} error(s)", p.errors.len()));
                    }
                    if let Some(c) = &p.conflict {
                        conflict_ui(ui, c, job);
                    }
                    ui.add_space(4.0);
                    if ui.button("Cancel").clicked() {
                        job.cancel();
                    }
                });
        }

        for id in finished {
            let Some(pos) = self.jobs.iter().position(|j| j.id == id) else { continue };
            let job = self.jobs.remove(pos);
            let p = job.progress();
            self.refresh_all();
            if let Some((panel, name)) = self.focus_after_job.remove(&id) {
                self.panels[panel].set_cursor_by_name(&name);
            }
            if let Some(dir) = self.remove_after_job.remove(&id) {
                let _ = std::fs::remove_dir_all(dir);
            }
            if let Some((file, how)) = self.open_after_job.remove(&id) {
                if p.errors.is_empty() && p.phase == Phase::Done {
                    if let Err(e) = self.open_file(&file, how) {
                        self.message("Cannot open file", format!("{}: {e}", file.display()));
                    }
                }
            }
            if !p.errors.is_empty() {
                let shown: Vec<&str> = p.errors.iter().take(50).map(String::as_str).collect();
                let mut text = shown.join("\n");
                if p.errors.len() > shown.len() {
                    text += &format!("\n… and {} more", p.errors.len() - shown.len());
                }
                self.message(format!("{}: {} error(s)", p.title, p.errors.len()), text);
            }
        }
    }

    // ---- input ----

    /// Route captured keyboard input (Total Commander style):
    /// - Alt+letters open the quick search box of the active panel; while it is
    ///   open, letters extend it, Backspace edits it, Enter opens, Esc closes.
    /// - Other typing goes to the command line; Backspace/Enter/Esc act on the
    ///   command line while it has text.
    /// - Everything else is a panel shortcut (see `keymap`).
    fn handle_input(&mut self, ctx: &egui::Context) {
        for p in &mut self.panels {
            p.quick_filter = self.settings.quick_filter;
        }
        for ev in std::mem::take(&mut self.inputs) {
            if self.dialog.is_some() {
                break; // a key opened a dialog: the rest belongs to it
            }
            match ev {
                Input::Key(key, m) => self.handle_key(key, m, ctx),
                Input::Repeat(key, m) => {
                    let a = self.active;
                    self.panels[a].key_repeat = true;
                    self.handle_key(key, m, ctx);
                    self.panels[a].key_repeat = false;
                }
                Input::Text(text) => {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        if self.skip_text.take().is_some_and(|s| s.to_lowercase().eq(ch.to_lowercase())) {
                            continue;
                        }
                        let p = &mut self.panels[self.active];
                        if p.quick.is_some() {
                            p.quick_push(ch);
                        } else if ch != ' ' || !self.cmdline.is_empty() {
                            self.cmdline.push(ch);
                        }
                    }
                }
            }
        }
    }

    fn handle_key(&mut self, key: Key, m: Modifiers, ctx: &egui::Context) {
        let plain = !m.command && !m.alt;
        let p = &mut self.panels[self.active];

        // Alt+letter: quick search (Alt+. searches the extensions).
        if m.alt && !m.command {
            if let Some(ch) = key_char(key).or((key == Key::Period).then_some('.')) {
                p.quick_push(ch);
                self.skip_text = Some(ch);
                return;
            }
        }
        // Letters and digits without Ctrl/Alt arrive as text events.
        if plain && key_char(key).is_some() {
            return;
        }
        if p.quick.is_some() {
            match key {
                Key::Backspace => return p.quick_backspace(),
                Key::Escape => return p.quick_close(),
                Key::Enter => {
                    p.quick_close();
                    return self.perform(Action::Open, ctx);
                }
                Key::Space if plain => return, // part of the text
                _ if matches!(key, Key::Minus | Key::Period | Key::Comma) => return,
                _ => {
                    // While it hides the other rows, moving and marking work
                    // in the matching ones and keep the box open.
                    let in_filter = |a: &Action| {
                        matches!(
                            a,
                            Action::Cursor(CursorMove::Up | CursorMove::Down | CursorMove::PageUp | CursorMove::PageDown | CursorMove::Home | CursorMove::End, _)
                                | Action::ToggleMarkDown
                                | Action::MarkAll
                                | Action::UnmarkAll
                                | Action::InvertMarks
                        )
                    };
                    if let Some(action) = keymap(key, m).filter(|a| p.quick_filtering() && in_filter(a)) {
                        return self.perform(action, ctx);
                    }
                    p.quick_close(); // any other key closes the box and acts normally
                }
            }
        }
        // A command just showed its output: Enter / Esc close that window
        // (instead of opening the file under the cursor). Any other key keeps
        // it open and gives these keys back to the panel.
        if self.cmdline.is_empty() {
            let close = plain && !m.shift && matches!(key, Key::Enter | Key::Escape);
            if let Some(n) = self.commands.iter().rposition(|r| r.fresh) {
                if close {
                    self.commands.remove(n);
                    return;
                }
            }
        }
        for run in &mut self.commands {
            run.fresh = false;
        }
        if !self.cmdline.is_empty() {
            match key {
                Key::Backspace if plain => {
                    self.cmdline.pop();
                    return;
                }
                Key::Enter if !m.command && !m.alt => return self.run_command(m.shift, ctx),
                Key::Escape => {
                    self.cmdline.clear();
                    return;
                }
                Key::Space if plain => return, // typed into the command line
                _ => {}
            }
        }
        if let Some(action) = keymap(key, m) {
            self.perform(action, ctx);
        }
    }

    // ---- command line ----

    /// Run the command line in the active panel's folder. `in_terminal`:
    /// Shift+Enter opens a terminal window instead of capturing the output.
    fn run_command(&mut self, in_terminal: bool, ctx: &egui::Context) {
        let line = std::mem::take(&mut self.cmdline).trim().to_owned();
        self.cmd_history_pos = None;
        if line.is_empty() {
            return;
        }
        let history = &mut self.settings.commands;
        history.retain(|c| c != &line);
        history.push(line.clone());
        if history.len() > MAX_COMMANDS {
            history.remove(0);
        }
        let Some(dir) = self.panels[self.active].loc.command_dir() else {
            return self.message("Command line", "Commands run in local folders only.");
        };
        match command::parse(&line, &dir) {
            Parsed::ChangeDir(target) => {
                if target.is_dir() {
                    let vis = self.vis;
                    self.panels[self.active].navigate(&target, vis, None);
                } else {
                    self.message("cd", format!("{}: not a folder", target.display()));
                }
            }
            Parsed::Run(cmd) if in_terminal => {
                if let Err(e) = command::run_in_terminal(&cmd, &dir) {
                    self.message("Cannot open a terminal", e.to_string());
                }
            }
            Parsed::Run(cmd) => {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let (tx, rx) = mpsc::channel();
                let (cmd2, ctx2) = (cmd.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(command::run_captured(&cmd2, &dir).map_err(|e| e.to_string()));
                    ctx2.request_repaint();
                });
                let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.commands.push(CommandRun { id, command: cmd, rx: Some(rx), output: None, fresh: false });
            }
        }
    }

    fn show_find(&mut self, ctx: &egui::Context) {
        let Some(find) = &mut self.find else { return };
        find.online = self.settings.online_files;
        // Dialogs (e.g. an error message) take the keyboard first.
        let had_dialog = self.dialog.is_some() || !self.pending_messages.is_empty();
        let action = find.show(ctx, !had_dialog);
        let closing = matches!(action, FindAction::Close | FindAction::GoTo(_) | FindAction::Feed { .. });
        if !matches!(action, FindAction::None) {
            self.find_names = find.names().to_owned();
        }
        match action {
            FindAction::None => {}
            FindAction::Close => self.find = None,
            // The window stays open for the next result.
            FindAction::View(path) => {
                if let Err(e) = self.open_file(&path, How::View) {
                    self.message("View", format!("{}: {e}", path.display()));
                }
            }
            FindAction::Edit(path) => {
                if let Err(e) = self.open_file(&path, How::Edit) {
                    self.message("Edit", format!("{}: {e}", path.display()));
                }
            }
            FindAction::Feed { title, base, paths } => {
                self.find = None;
                let vis = self.vis;
                let a = self.active;
                self.panels[a].go(Location::List { title, paths: Arc::new(paths), base }, vis, None);
            }
            FindAction::GoTo(path) => {
                self.find = None;
                let vis = self.vis;
                let a = self.active;
                match (path.parent(), path.file_name()) {
                    (Some(dir), Some(name)) => {
                        let name = name.to_string_lossy().into_owned();
                        self.panels[a].navigate(dir, vis, Some(&name));
                    }
                    _ => self.panels[a].navigate(&path, vis, None),
                }
            }
        }
        // Back to the main window: the result is shown there, or a message
        // about it (View / Edit failed) waits there for Enter.
        if viewport::separate(ctx) && (closing || (!had_dialog && !self.pending_messages.is_empty())) {
            viewport::focus_main(ctx);
        }
    }

    /// Windows showing running commands and their output.
    fn show_commands(&mut self, ctx: &egui::Context) {
        let mut close = None;
        let mut finished = false;
        for (n, run) in self.commands.iter_mut().enumerate() {
            if let Some(rx) = &run.rx {
                if let Ok(out) = rx.try_recv() {
                    run.output = Some(out);
                    run.rx = None;
                    run.fresh = true;
                    finished = true;
                }
            }
            egui::Window::new(format!("> {}", run.command))
                .id(egui::Id::unique(("uncmd-command", run.id)))
                .default_pos([160.0 + 24.0 * n as f32, 120.0 + 24.0 * n as f32])
                .default_size([640.0, 360.0])
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| {
                    match &run.output {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Running… (programs with a window keep this open until they exit)");
                            });
                        }
                        Some(Err(e)) => {
                            ui.colored_label(ui.visuals().error_fg_color, format!("Could not run: {e}"));
                        }
                        Some(Ok((code, text))) => {
                            match code {
                                Some(0) => ui.weak("Exit code 0"),
                                Some(c) => ui.colored_label(ui.visuals().warn_fg_color, format!("Exit code {c}")),
                                None => ui.weak("Terminated"),
                            };
                            egui::ScrollArea::both().auto_shrink([false, false]).max_height(ui.available_height() - 30.0).show(ui, |ui| {
                                let mut t = text.as_str();
                                ui.add(egui::TextEdit::multiline(&mut t).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
                            });
                        }
                    }
                    let label = if run.fresh { "Close (Enter)" } else { "Close" };
                    let button = if run.fresh { mn::default_widget(ui, label) } else { egui::Button::new(label) };
                    if run.output.is_some() && ui.add(button).clicked() {
                        close = Some(run.id);
                    }
                });
        }
        if let Some(id) = close {
            self.commands.retain(|r| r.id != id);
        }
        if finished {
            self.refresh_all(); // the command may have changed files
        }
    }

    fn command_line_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> bool {
        let prompt = match self.panels[self.active].loc.command_dir().as_deref() {
            Some(d) => {
                let s = d.display().to_string();
                let n = s.chars().count();
                if n > 48 {
                    format!("…{}>", s.chars().skip(n - 47).collect::<String>())
                } else {
                    format!("{s}>")
                }
            }
            None => "(not a local folder)>".to_owned(),
        };
        let mut has_focus = false;
        ui.horizontal(|ui| {
            ui.monospace(prompt);
            let out = egui::TextEdit::singleline(&mut self.cmdline)
                .id(egui::Id::unique("uncmd-cmdline"))
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY)
                .hint_text("type a command · Enter runs · Shift+Enter in a terminal · Ctrl+Enter inserts the name, Ctrl+Shift+Enter the full path")
                .show(ui);
            let r = out.response;
            if std::mem::take(&mut self.cmd_focus) {
                r.request_focus();
                let len = self.cmdline.chars().count();
                let mut state = out.state;
                let range = if std::mem::take(&mut self.cmd_select_all) {
                    egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(len))
                } else {
                    egui::text::CCursorRange::one(egui::text::CCursor::new(len))
                };
                state.cursor.set_char_range(Some(range));
                state.store(ui.ctx(), r.id);
            }
            has_focus = r.has_focus();
            if has_focus {
                // History.
                let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                let h = &self.settings.commands;
                if (up || down) && !h.is_empty() {
                    let pos = match (self.cmd_history_pos, up) {
                        (None, true) => Some(h.len() - 1),
                        (None, false) => None,
                        (Some(p), true) => Some(p.saturating_sub(1)),
                        (Some(p), false) if p + 1 < h.len() => Some(p + 1),
                        (Some(_), false) => None,
                    };
                    self.cmd_history_pos = pos;
                    self.cmdline = pos.map(|p| h[p].clone()).unwrap_or_default();
                }
            }
            if r.lost_focus() {
                let (enter, shift, escape) =
                    ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                if enter {
                    self.run_command(shift, ctx);
                } else if escape {
                    self.cmdline.clear();
                }
            }
        });
        has_focus
    }

    // ---- shell menu ----

    #[cfg(windows)]
    fn show_shell_menu(&mut self, frame: &eframe::Frame, paths: Vec<PathBuf>) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let hwnd = match frame.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => windows::Win32::Foundation::HWND(h.hwnd.get() as *mut std::ffi::c_void),
            _ => return,
        };
        match crate::winshell::show_context_menu(hwnd, &paths) {
            Ok(crate::winshell::MenuResult::Rename) => self.rename_dialog(false),
            Ok(crate::winshell::MenuResult::Done) => {}
            Err(e) => self.message("Context menu", e),
        }
        self.panels[self.active].refresh(self.vis);
    }

    #[cfg(not(windows))]
    fn show_shell_menu(&mut self, _frame: &eframe::Frame, _paths: Vec<PathBuf>) {}

    /// Picking drive `root` in a panel: the folder the other panel (`other`)
    /// shows on that drive, if it is on that drive.
    fn folder_on_drive(&self, other: usize, root: usize) -> Option<PathBuf> {
        let (label, _) = self.roots.get(root)?;
        if label == "~" {
            return None; // the home folder entry: always the home folder
        }
        let p = &self.panels[other];
        (p.current_root(&self.roots) == Some(root)).then(|| p.loc.local_anchor()).flatten()
    }

    /// Files dropped onto the window from another app: copy them into the
    /// panel under the pointer (or the active one).
    fn handle_dropped_files(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let (files, pos) = ctx.input(|i| (i.raw.dropped_files.clone(), i.pointer.hover_pos()));
        if !files.is_empty() {
            let sources: Vec<PathBuf> = files.into_iter().map(|f| f.path().to_path_buf()).collect();
            self.drop_files(ctx, sources, pos, None);
        }
        #[cfg(windows)]
        {
            // Our own drop target (also takes Outlook attachments).
            if self.drops.is_none() {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(RawWindowHandle::Win32(h)) = frame.window_handle().map(|h| h.as_raw()) {
                    let hwnd = windows::Win32::Foundation::HWND(h.hwnd.get() as *mut std::ffi::c_void);
                    match crate::windrop::register(hwnd, ctx.clone()) {
                        Ok(q) => self.drops = Some(q),
                        Err(e) => {
                            if cfg!(debug_assertions) {
                                eprintln!("uncmd: drop target: {e}");
                            }
                            // Keep winit's (real files only); don't retry.
                            self.drops = Some(Default::default());
                        }
                    }
                }
            }
            let dropped = self.drops.as_ref().map(|q| std::mem::take(&mut *q.lock().unwrap())).unwrap_or_default();
            let ppp = ctx.pixels_per_point();
            for d in dropped {
                let pos = d.pos.map(|p| egui::pos2(p.x / ppp, p.y / ppp));
                self.drop_files(ctx, d.paths, pos, d.temp);
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
    }

    /// Copy dropped items into the panel at `pos` (or the active one). `temp`:
    /// the temporary folder holding them, deleted after copying.
    fn drop_files(&mut self, ctx: &egui::Context, sources: Vec<PathBuf>, pos: Option<egui::Pos2>, temp: Option<PathBuf>) {
        let target = pos.and_then(|p| (0..2).find(|&i| self.panel_rects[i].contains(p))).unwrap_or(self.active);
        self.active = target;
        let job = match self.panels[target].loc.clone() {
            Location::Local(dir) => {
                // Skip items dropped back where they came from.
                let sources: Vec<PathBuf> = sources.into_iter().filter(|p| p.parent() != Some(dir.as_path())).collect();
                (!sources.is_empty()).then(|| self.spawn_job(Operation::Copy { sources, target: Target::IntoDir(dir) }, ctx))
            }
            Location::Remote { fs, path } => {
                Some(self.spawn_job(Operation::Upload { fs, sources, dest: path, delete_source: false }, ctx))
            }
            Location::Archive { .. } => {
                self.read_only();
                None
            }
            Location::List { .. } => {
                self.message("Drop", "This panel shows a list of found files, not a folder.");
                None
            }
        };
        if let Some(temp) = temp {
            match job {
                Some(id) => {
                    self.remove_after_job.insert(id, temp);
                }
                None => {
                    let _ = std::fs::remove_dir_all(temp);
                }
            }
        }
    }

    fn check_disk(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if now - self.last_disk_check >= 1.0 {
            self.last_disk_check = now;
            for p in &mut self.panels {
                if p.changed_on_disk() {
                    p.refresh(self.vis);
                }
            }
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    /// Save settings whenever they change (checked every frame, so the tabs
    /// on disk always match what is on screen, also after a crash).
    fn sync_settings(&mut self) {
        self.capture_state();
        let text = self.settings.to_text();
        if text != self.saved_settings {
            if let Err(e) = self.settings.save() {
                if cfg!(debug_assertions) {
                    eprintln!("uncmd: cannot save settings: {e}");
                }
            }
            self.saved_settings = text;
        }
    }

    /// Copy the panels, tabs and view options into `self.settings`.
    fn capture_state(&mut self) {
        for (i, p) in self.panels.iter().enumerate() {
            let s = &mut self.settings.panels[i];
            if let Some(dir) = p.loc.local_anchor() {
                s.dir = Some(dir);
            }
            s.sort = p.sort;
            s.ascending = p.ascending;
            s.view = p.view;
            // Tabs on servers are not restored; local/archive tabs keep their folder.
            let mut tabs: Vec<PathBuf> = self.bg_tabs[i].iter().filter_map(|t| t.loc.local_anchor()).collect();
            let cur = self.current_tab[i].min(tabs.len());
            match p.loc.local_anchor() {
                Some(dir) => {
                    tabs.insert(cur, dir);
                    s.current_tab = cur;
                }
                None => s.current_tab = cur.min(tabs.len().saturating_sub(1)),
            }
            s.tabs = if tabs.len() > 1 { tabs } else { Vec::new() };
        }
        self.settings.active = self.active;
        self.settings.show_hidden = self.vis.hidden;
        self.settings.show_system = self.vis.system;
    }

    fn start_drag(&mut self, frame: &eframe::Frame, paths: Vec<PathBuf>) {
        let on_done = |msg: String| {
            #[cfg(debug_assertions)]
            eprintln!("drag: {msg}");
            #[cfg(not(debug_assertions))]
            let _ = msg;
        };
        if let Err(e) = uncmd_dragout::start_file_drag(frame, paths, on_done) {
            self.message("Drag failed", e);
        }
    }

    // ---- layout ----

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            for (label, action, tip) in [
                ("🌐 Connect…", Action::Connect, "Ctrl+F: open an SFTP or FTP server in this panel"),
                ("📦 Pack…", Action::Pack, "Alt+F5: create a zip file from the selection"),
                ("⭐ Favorites", Action::Favorites, "Ctrl+D: jump to or add favorite folders"),
                ("🔍 Find", Action::Find, "Alt+F7: find files by name, text, date, size, attributes"),
                ("⚙ Settings", Action::Options, "Hidden and system files, icons, thumbnails, viewer and editor, context menu"),
                ("❓ Help", Action::Help, "F1: all keyboard shortcuts"),
            ] {
                if ui.button(label).on_hover_text(tip).clicked() {
                    self.perform(action, ctx);
                }
            }
            let grid = self.panels[self.active].view == PanelView::Thumbnails;
            if ui
                .add(egui::Button::new("🖼 Thumbnails").selected(grid))
                .on_hover_text("Show the active panel as a grid of thumbnails (Ctrl+Shift+F1; Ctrl+F2: details)")
                .clicked()
            {
                self.perform(Action::ToggleView, ctx);
            }
            // The user's own buttons (Settings → Toolbar buttons).
            let mut run = None;
            if !self.settings.buttons.is_empty() {
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
            for (i, b) in self.settings.buttons.iter().enumerate() {
                let icon = if self.settings.show_icons { self.icons.button_icon(ctx, b) } else { None };
                let text = button_text(b, icon.is_some());
                let button = match icon {
                    Some(t) => egui::Button::image_and_text(egui::Image::new((t.id(), egui::Vec2::splat(16.0))), text),
                    None => egui::Button::new(text),
                };
                let tip = if b.tooltip.is_empty() { format!("{} {}", b.command, b.params).trim().to_owned() } else { b.tooltip.clone() };
                if ui.add(button).on_hover_text(tip).clicked() {
                    run = Some(i);
                }
            }
            if let Some(i) = run {
                self.run_button(i);
            }
        });
    }

    /// Start toolbar button `i`'s program (see `command::expand_params`).
    fn run_button(&mut self, i: usize) {
        let Some(b) = self.settings.buttons.get(i).cloned() else { return };
        let a = self.active;
        let p = &self.panels[a];
        let folder = p.loc.command_dir().or_else(home_dir).unwrap_or_else(|| PathBuf::from("."));
        let other = self.panels[1 - a].loc.command_dir();
        let local = p.loc.is_local_files();
        let cursor = p.cursor_entry().filter(|r| local && !r.parent).map(|r| r.entry.path.clone());
        let selected = if local { p.selected_paths() } else { Vec::new() };
        let ph = command::Placeholders { folder: &folder, other: other.as_deref(), cursor: cursor.as_deref(), selected: &selected };
        let args = command::expand_params(&b.params, &ph);
        // Relative paths are relative to the settings file's folder (portable use).
        let base = Settings::base_dir();
        let program = command::resolve_relative(&b.command, base.as_deref(), true);
        let dir = if b.start_dir.trim().is_empty() {
            folder.clone()
        } else {
            PathBuf::from(command::resolve_relative(&b.start_dir, base.as_deref(), false))
        };
        if let Err(e) = command::launch(&program, &args, &dir) {
            self.message("Toolbar button", format!("{program} {args}\n{e}"));
        }
    }

    fn fkey_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut clicked = None;
        ui.columns(FKEY_BAR.len(), |cols| {
            for (col, &(label, action)) in cols.iter_mut().zip(FKEY_BAR) {
                // "F5" dimmed, the action in normal text.
                let (key, name) = label.split_once(' ').unwrap_or(("", label));
                let mut job = egui::text::LayoutJob::default();
                let font = egui::TextStyle::Button.resolve(col.style());
                let v = col.visuals();
                job.append(key, 0.0, egui::TextFormat::simple(font.clone(), v.weak_text_color()));
                job.append(name, 6.0, egui::TextFormat::simple(font, v.widgets.inactive.fg_stroke.color));
                if col.add_sized([col.available_width(), 24.0], egui::Button::new(job)).clicked() {
                    clicked = Some(action);
                }
            }
        });
        if let Some(a) = clicked {
            self.perform(a, ctx);
        }
    }
}

/// Focus a field when its label's Alt+letter was pressed.
/// A toolbar button's text: its label, or (without one and without an
/// icon) the program's name.
fn button_text(b: &ToolButton, has_icon: bool) -> String {
    if !b.label.is_empty() || has_icon {
        return b.label.clone();
    }
    let cmd = b.command.trim().trim_matches('"');
    let stem = std::path::Path::new(cmd).file_stem().map(|s| s.to_string_lossy().into_owned());
    stem.filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into())
}

/// Settings: add, remove, reorder and edit the user's toolbar buttons: the
/// list on the left, the selected button's fields on the right.
fn toolbar_buttons_ui(ui: &mut egui::Ui, buttons: &mut Vec<ToolButton>, sel: &mut usize) {
    *sel = (*sel).min(buttons.len().saturating_sub(1));
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(140.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(124.0);
                egui::ScrollArea::vertical().max_height(190.0).min_scrolled_height(190.0).show(ui, |ui| {
                    ui.set_min_height(190.0);
                    for (i, b) in buttons.iter().enumerate() {
                        let item = egui::Button::selectable(*sel == i, button_text(b, false)).min_size(egui::vec2(120.0, 0.0));
                        if ui.add(item).clicked() {
                            *sel = i;
                        }
                    }
                    if buttons.is_empty() {
                        ui.weak("No buttons yet");
                    }
                });
            });
            let n = buttons.len();
            ui.horizontal(|ui| {
                if mn::button(ui, "A&dd").on_hover_text("A new button after the selected one").clicked() {
                    let at = if buttons.is_empty() { 0 } else { *sel + 1 };
                    buttons.insert(at, ToolButton { label: "New".into(), ..Default::default() });
                    *sel = at;
                }
                if mn::button_enabled(ui, n > 0, "Re&move").clicked() {
                    buttons.remove(*sel);
                    *sel = (*sel).min(buttons.len().saturating_sub(1));
                }
            });
            ui.horizontal(|ui| {
                if ui.add_enabled(n > 0 && *sel > 0, egui::Button::new("⬆ Up")).on_hover_text("Move left on the toolbar").clicked() {
                    buttons.swap(*sel, *sel - 1);
                    *sel -= 1;
                }
                if ui.add_enabled(*sel + 1 < n, egui::Button::new("⬇ Down")).on_hover_text("Move right on the toolbar").clicked() {
                    buttons.swap(*sel, *sel + 1);
                    *sel += 1;
                }
            });
        });
        ui.add_space(8.0);
        ui.vertical(|ui| {
            let Some(b) = buttons.get_mut(*sel) else {
                ui.weak("Add a button to put a program on the toolbar.");
                return;
            };
            let params_help = "%P this folder, %T the other panel's folder,\n\
                               %F / %N the path / name under the cursor,\n\
                               %S the marked items (or the one under the cursor).\n\
                               Paths are quoted; %% is a %.";
            let relative = "A relative path is relative to the settings file's folder\n(uncmd's folder when portable).";
            egui::Grid::new("uncmd-settings-buttons").num_columns(3).spacing([8.0, 8.0]).show(ui, |ui| {
                // (label, value, hint, hover help, browse: None / Some(folder?))
                for (label, value, hint, help, pick) in [
                    ("&Label:", &mut b.label, "text on the button", "May be empty when the button has an icon.", None),
                    ("&Command:", &mut b.command, "e.g. notepad.exe", relative, Some(false)),
                    ("&Parameters:", &mut b.params, "e.g. %S", params_help, None),
                    ("Start f&older:", &mut b.start_dir, "the active panel's folder", relative, Some(true)),
                    ("Icon &file:", &mut b.icon, "the program's icon", "An .exe, .dll or .ico file.", Some(false)),
                    ("Hover te&xt:", &mut b.tooltip, "the command line", "Shown when the mouse is over the button.", None),
                ] {
                    let focus = mn::field_label(ui, label);
                    // (Sized: in a grid a text box only gets the column's width.)
                    let h = ui.spacing().interact_size.y;
                    let r = ui.add_sized([250.0, h], egui::TextEdit::singleline(value).hint_text(hint)).on_hover_text(help);
                    if focus {
                        r.request_focus();
                    }
                    match pick {
                        Some(folder) => {
                            let tip = if folder { "Choose the folder" } else { "Choose the file" };
                            if ui.button("…").on_hover_text(tip).clicked() {
                                if let Some(f) = browse(value, folder) {
                                    *value = f;
                                }
                            }
                        }
                        None => {
                            ui.label("");
                        }
                    }
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            ui.weak("Parameters: %P folder, %T other folder,\n%F / %N path / name under the cursor,\n%S marked items. Hover a field for more.");
        });
    });
}

/// A file (or `folder`) chosen in the system's dialog, starting where `current` points.
fn browse(current: &str, folder: bool) -> Option<String> {
    let cur = std::path::Path::new(current.trim().trim_matches('"'));
    let mut d = rfd::FileDialog::new();
    let start = if folder && cur.is_dir() { Some(cur) } else { cur.parent().filter(|p| p.is_dir()) };
    if let Some(dir) = start {
        d = d.set_directory(dir);
    }
    let picked = if folder { d.pick_folder() } else { d.pick_file() };
    picked.map(|p| p.display().to_string())
}

/// The pages of the Settings window.
const SETTINGS_PAGES: &[&str] = &["Display", "Files", "Programs", "Toolbar", "Settings file"];

fn focus_field(key: bool, field: egui::Response) {
    if key {
        field.request_focus();
    }
}

fn connect_form_ui(ui: &mut egui::Ui, f: &mut ConnectForm, history: &[ConnectionInfo]) {
    egui::Grid::new("uncmd-connect-grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        ui.label("Protocol:");
        ui.horizontal(|ui| {
            if mn::radio(ui, &mut f.protocol, Protocol::Sftp, "&SFTP").changed() && f.port == "21" {
                f.port = "22".into();
            }
            if mn::radio(ui, &mut f.protocol, Protocol::Ftp, "&FTP (unencrypted)").changed() && f.port == "22" {
                f.port = "21".into();
            }
        });
        ui.end_row();
        let key = mn::field_label(ui, "&Host:");
        let r = ui.add(egui::TextEdit::singleline(&mut f.host).desired_width(260.0));
        if std::mem::take(&mut f.focus) || key {
            r.request_focus();
        }
        ui.end_row();
        focus_field(mn::field_label(ui, "Po&rt:"), ui.add(egui::TextEdit::singleline(&mut f.port).desired_width(60.0)));
        ui.end_row();
        focus_field(mn::field_label(ui, "&User:"), ui.add(egui::TextEdit::singleline(&mut f.user).desired_width(260.0)));
        ui.end_row();
        let key = mn::field_label(ui, "&Password:");
        focus_field(key, ui.add(egui::TextEdit::singleline(&mut f.password).password(true).desired_width(260.0)));
        ui.end_row();
        let key = mn::field_label(ui, "F&older:");
        focus_field(key, ui.add(egui::TextEdit::singleline(&mut f.path).desired_width(260.0).hint_text("login folder")));
        ui.end_row();
    });
    if f.protocol == Protocol::Sftp {
        ui.weak("SFTP also tries your SSH keys (~/.ssh/id_ed25519, id_ecdsa, id_rsa);\nthe password is used as the key passphrase if needed.");
    } else {
        ui.colored_label(ui.visuals().warn_fg_color, "⚠ FTP sends the password and files unencrypted.");
    }
    if let Some(e) = &f.error {
        ui.colored_label(ui.visuals().error_fg_color, e);
    }
    if !history.is_empty() {
        ui.separator();
        ui.label("Recent:");
        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
            for c in history {
                if ui.selectable_label(false, c.url()).clicked() {
                    f.fill(c);
                }
            }
        });
    }
}

enum TabEvent {
    Select(usize),
    Close(usize),
    New,
}

/// A square "close" button whose X is drawn with lines, so it is centered and
/// sized to the row regardless of font glyph metrics.
fn close_button(ui: &mut egui::Ui, height: f32) -> egui::Response {
    let side = height.max(14.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let v = ui.style().interact(&resp);
        if resp.hovered() {
            ui.painter().rect_filled(rect.shrink(1.0), 3.0, v.bg_fill);
        }
        let c = rect.center();
        let h = (side * 0.22).round(); // half the X's size
        let stroke = egui::Stroke::new(1.5, v.fg_stroke.color);
        ui.painter().line_segment([c + egui::vec2(-h, -h), c + egui::vec2(h, h)], stroke);
        ui.painter().line_segment([c + egui::vec2(-h, h), c + egui::vec2(h, -h)], stroke);
    }
    resp
}

/// Tab strip above a panel: click selects, middle-click or ✕ closes, + opens a
/// tab. Tabs that do not fit in the panel's width scroll sideways (mouse
/// wheel or touchpad; there is no scroll bar, it would cover them); a newly
/// selected tab is scrolled into view.
fn tab_bar(ui: &mut egui::Ui, labels: &[String], current: usize) -> Option<TabEvent> {
    let mut ev = None;
    // Which tab was current last frame: scroll only when it changes, so the
    // strip can be scrolled away from it by hand.
    let seen_id = ui.scope_id().with("uncmd-tab-seen");
    let seen = ui.data(|d| d.get_temp::<(usize, usize)>(seen_id));
    let reveal = seen != Some((current, labels.len()));
    ui.data_mut(|d| d.insert_temp(seen_id, (current, labels.len())));
    // The + stays at the right; the tabs scroll in the rest of the row.
    let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui.small_button("+").on_hover_text("New tab (Ctrl+T)").clicked() {
            ev = Some(TabEvent::New);
        }
        // An ordinary (vertical) mouse wheel scrolls the tabs sideways too:
        // where they were last frame, and how far they could scroll.
        let wheel_id = ui.scope_id().with("uncmd-tab-wheel");
        let mut scroll = egui::ScrollArea::horizontal()
            .id_salt("uncmd-tabs")
            .auto_shrink([false, true])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
        let dy = ui.input(|i| i.smooth_scroll_delta.y);
        if let Some((rect, offset, max)) = ui.data(|d| d.get_temp::<(egui::Rect, f32, f32)>(wheel_id)) {
            if dy != 0.0 && ui.rect_contains_pointer(rect) {
                scroll = scroll.horizontal_scroll_offset((offset - dy).clamp(0.0, max));
            }
        }
        let area = scroll.show(ui, |ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                tab_strip(ui, labels, current, reveal, &mut ev);
            });
        });
        let max = (area.content_size.x - area.inner_rect.width()).max(0.0);
        ui.data_mut(|d| d.insert_temp(wheel_id, (area.inner_rect, area.state.clamped_offset().x, max)));
    });
    ev
}

/// The tabs in a row, the current one with its close button.
fn tab_strip(ui: &mut egui::Ui, labels: &[String], current: usize, reveal: bool, ev: &mut Option<TabEvent>) {
    for (k, label) in labels.iter().enumerate() {
        let r = ui.selectable_label(k == current, label.as_str()).on_hover_text("Ctrl+Tab: next tab · middle-click: close");
        if r.clicked() {
            *ev = Some(TabEvent::Select(k));
        }
        if r.middle_clicked() && labels.len() > 1 {
            *ev = Some(TabEvent::Close(k));
        }
        if k != current {
            continue;
        }
        let mut shown = r.rect;
        if labels.len() > 1 {
            let close = close_button(ui, r.rect.height()).on_hover_text("Close tab (Ctrl+W)");
            shown = shown.union(close.rect);
            if close.clicked() {
                *ev = Some(TabEvent::Close(k));
            }
        }
        if reveal {
            ui.scroll_to_rect(shown, None);
        }
    }
}

/// Favorites matching `filter` (case-insensitive), best first: display name
/// starts with it, then display name contains it, then the path contains it.
/// Within a group the user's order is kept.
fn filter_favorites(favorites: &[Favorite], filter: &str) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    let rank = |fav: &Favorite| -> Option<u8> {
        if f.is_empty() {
            return Some(0);
        }
        let name = fav.display_name().to_lowercase();
        if name.starts_with(&f) {
            Some(0)
        } else if name.contains(&f) {
            Some(1)
        } else if fav.target.to_lowercase().contains(&f) {
            Some(2)
        } else {
            None
        }
    };
    let mut hits: Vec<(u8, usize)> = favorites.iter().enumerate().filter_map(|(i, s)| rank(s).map(|r| (r, i))).collect();
    hits.sort(); // stable by (rank, original index)
    hits.into_iter().map(|(_, i)| i).collect()
}

/// `path` if it is a folder, else its nearest existing parent folder.
fn existing_dir(path: &std::path::Path) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    abs.ancestors().find(|p| p.is_dir()).map(std::path::Path::to_path_buf)
}

/// Same folder, ignoring spelling differences (case on Windows, `..`, links).
fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The shortcuts of [`HOTKEYS`] whose keys or description contain `filter`
/// (case-insensitive), by topic; topics without a match are left out.
fn filter_hotkeys(filter: &str) -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    let f = filter.trim().to_lowercase();
    HOTKEYS
        .iter()
        .map(|&(topic, keys)| {
            let topic_hit = topic.to_lowercase().contains(&f);
            let rows = keys
                .iter()
                .copied()
                .filter(|(k, what)| topic_hit || k.to_lowercase().contains(&f) || what.to_lowercase().contains(&f))
                .collect::<Vec<_>>();
            (topic, rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect()
}

/// F1: all shortcuts in a scrollable list; typing filters it.
fn help_ui(ui: &mut egui::Ui, filter: &mut String, focus: bool) {
    let r = ui.add(egui::TextEdit::singleline(filter).hint_text("Type to filter (a key or a word)…").desired_width(f32::INFINITY));
    if focus || !r.has_focus() {
        r.request_focus();
    }
    let topics = filter_hotkeys(filter);
    if topics.is_empty() {
        ui.weak("No match.");
    }
    let key_w = 210.0;
    egui::ScrollArea::vertical().max_height(480.0).auto_shrink([false, true]).show(ui, |ui| {
        ui.set_min_width(620.0);
        for (topic, rows) in topics {
            ui.add_space(6.0);
            ui.strong(topic);
            for (keys, what) in rows {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(key_w, 0.0), egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                        ui.set_min_width(key_w);
                        ui.add(egui::Label::new(RichText::new(keys).monospace()).wrap());
                    });
                    ui.add(egui::Label::new(what).wrap());
                });
            }
        }
    });
    ui.separator();
    ui.weak(if cfg!(target_os = "macos") { "Ctrl means Cmd on macOS · Esc closes" } else { "Esc closes" });
}

/// Indices of history entries containing `filter` (case-insensitive), newest first.
fn filter_history(commands: &[String], filter: &str) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    (0..commands.len()).rev().filter(|&i| f.is_empty() || commands[i].to_lowercase().contains(&f)).collect()
}

/// The Alt+F8 list: type to filter, ↑/↓, Enter copies the command to the
/// command line; Shift+Del removes an entry. Returns true on click (pick now).
fn history_ui(ui: &mut egui::Ui, commands: &mut Vec<String>, filter: &mut String, sel: &mut usize, nav: FavoritesNav) -> bool {
    let remove = ui.input(|i| i.modifiers.shift && i.key_pressed(Key::Delete));
    let r = ui.add(egui::TextEdit::singleline(filter).hint_text("Type part of a command…").desired_width(f32::INFINITY));
    if nav.focus || !r.has_focus() {
        r.request_focus();
    }
    if r.changed() {
        *sel = 0;
    }
    let mut matches = filter_history(commands, filter);
    if remove {
        if let Some(&i) = matches.get(*sel) {
            commands.remove(i);
            matches = filter_history(commands, filter);
        }
    }
    if nav.down && *sel + 1 < matches.len() {
        *sel += 1;
    }
    if nav.up {
        *sel = sel.saturating_sub(1);
    }
    *sel = (*sel).min(matches.len().saturating_sub(1));
    let mut pick = false;
    if commands.is_empty() {
        ui.weak("No commands yet. Commands you run from the command line appear here.");
    } else if matches.is_empty() {
        ui.weak("No match.");
    }
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        for (row, &i) in matches.iter().enumerate() {
            let selected = row == *sel;
            let v = ui.visuals();
            let (fg, fill) = if selected { (v.selection.stroke.color, v.selection.bg_fill) } else { (v.text_color(), egui::Color32::TRANSPARENT) };
            let r = egui::Frame::new()
                .fill(fill)
                .corner_radius(3.0)
                .inner_margin(egui::Margin::symmetric(6, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(&commands[i]).monospace().color(fg)).selectable(false).truncate());
                })
                .response
                .interact(egui::Sense::click());
            if selected {
                r.scroll_to_me(None);
            }
            if r.clicked() {
                *sel = row;
                pick = true;
            }
        }
    });
    ui.separator();
    ui.weak("↑/↓ select · Enter copies to the command line · Shift+Del remove · Esc close");
    pick
}

struct FavoritesNav {
    up: bool,
    down: bool,
    focus: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum FavEdit {
    Rename,
    Up,
    Down,
    Delete,
}

struct FavoritesResult {
    /// A favorite was clicked: go there now.
    jump: bool,
    /// Enter/Esc belonged to the rename box, not to the dialog.
    keys_used: bool,
}

/// Apply a rename/move/delete to the favorite in row `*sel` of the filtered list.
fn edit_favorite(favorites: &mut Vec<Favorite>, filter: &mut String, sel: &mut usize, rename: &mut Option<String>, edit: FavEdit) {
    let Some(&i) = filter_favorites(favorites, filter).get(*sel) else { return };
    match edit {
        FavEdit::Rename => *rename = Some(favorites[i].display_name().to_owned()),
        FavEdit::Delete => {
            favorites.remove(i);
            *sel = (*sel).min(filter_favorites(favorites, filter).len().saturating_sub(1));
        }
        FavEdit::Up | FavEdit::Down => {
            // Moving works on the user's order, so show the whole list.
            filter.clear();
            let j = if edit == FavEdit::Up { i.checked_sub(1) } else { Some(i + 1).filter(|&j| j < favorites.len()) };
            *sel = match j {
                Some(j) => {
                    favorites.swap(i, j);
                    j
                }
                None => i,
            };
        }
    }
}

/// Store a typed display name; empty or the automatic name = no custom name.
fn set_favorite_name(fav: &mut Favorite, typed: &str) {
    let typed = typed.trim();
    let auto = Favorite::new(fav.target.clone());
    fav.name = if typed.is_empty() || typed == auto.display_name() { String::new() } else { typed.to_owned() };
}

/// The Ctrl+D list, made for the keyboard: type to filter, ↑/↓ to adjust,
/// Enter to go. Ctrl+D or Insert adds the current folder; F2 renames (the
/// display name only), Ctrl+↑/↓ moves, Shift+Del removes the selected one.
#[allow(clippy::too_many_arguments)] // one UI function, the dialog's state passed in
fn favorites_ui(
    ui: &mut egui::Ui,
    favorites: &mut Vec<Favorite>,
    filter: &mut String,
    sel: &mut usize,
    current: &str,
    rename: &mut Option<String>,
    editing: &mut bool,
    nav: FavoritesNav,
) -> FavoritesResult {
    // Modifiers as carried by each key press.
    let pressed = |i: &egui::InputState, key: Key, m: fn(&Modifiers) -> bool| {
        i.events.iter().any(|e| matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key && m(modifiers)))
    };
    let (move_up, move_down, add, remove, f2, enter, esc) = ui.input(|i| {
        (
            pressed(i, Key::ArrowUp, |m| m.command),
            pressed(i, Key::ArrowDown, |m| m.command),
            i.key_pressed(Key::Insert) || pressed(i, Key::D, |m| m.command),
            pressed(i, Key::Delete, |m| m.shift),
            i.key_pressed(Key::F2),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::Escape),
        )
    });
    let ctrl = move_up || move_down;
    let renaming = rename.is_some();
    let r = ui.add_enabled(
        !renaming,
        egui::TextEdit::singleline(filter).hint_text("Type part of a folder name…").desired_width(f32::INFINITY),
    );
    if !renaming && (nav.focus || !r.has_focus()) {
        r.request_focus(); // all typing goes to the filter
    }
    if r.changed() {
        *sel = 0;
    }

    let add_current = |favorites: &mut Vec<Favorite>, filter: &mut String, sel: &mut usize| {
        if !favorites.iter().any(|f| f.target == current) {
            favorites.push(Favorite::new(current));
            filter.clear();
            *sel = favorites.len() - 1;
        }
    };
    // Any editing key shows the edit buttons.
    if !renaming && (add || remove || f2 || move_up || move_down) {
        *editing = true;
    }
    if !renaming && add {
        add_current(favorites, filter, sel);
    }
    let mut edit = None;
    if !renaming {
        if remove {
            edit = Some(FavEdit::Delete);
        } else if f2 {
            edit = Some(FavEdit::Rename);
        } else if move_up {
            edit = Some(FavEdit::Up);
        } else if move_down {
            edit = Some(FavEdit::Down);
        }
    }
    if let Some(e) = edit.take() {
        edit_favorite(favorites, filter, sel, rename, e);
    }
    let matches = filter_favorites(favorites, filter);
    if !renaming && !ctrl {
        if nav.down && *sel + 1 < matches.len() {
            *sel += 1;
        }
        if nav.up {
            *sel = sel.saturating_sub(1);
        }
    }
    *sel = (*sel).min(matches.len().saturating_sub(1));

    // Finish a rename: Enter keeps the typed name, Esc cancels.
    let mut keys_used = false;
    if renaming && (enter || esc) {
        if let (true, Some(typed), Some(&i)) = (enter, rename.as_ref(), matches.get(*sel)) {
            set_favorite_name(&mut favorites[i], typed);
        }
        *rename = None;
        keys_used = true;
    }

    let mut jump = false;
    if favorites.is_empty() {
        ui.weak("No favorites yet: press Ctrl+D (or Insert) to add the current folder.");
    } else if matches.is_empty() {
        ui.weak("No match.");
    }
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        for (row, &i) in matches.iter().enumerate() {
            let fav = &favorites[i];
            let selected = row == *sel;
            let v = ui.visuals();
            let (name_color, path_color, fill) = if selected {
                (v.selection.stroke.color, v.selection.stroke.color.gamma_multiply(0.75), v.selection.bg_fill)
            } else {
                (v.strong_text_color(), v.weak_text_color(), egui::Color32::TRANSPARENT)
            };
            // A full-width row with a clearly visible highlight for the selection.
            let frame = egui::Frame::new().fill(fill).corner_radius(3.0).inner_margin(egui::Margin::symmetric(6, 3));
            if let (true, Some(typed)) = (selected, rename.as_mut()) {
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let r = ui.add(egui::TextEdit::singleline(typed).hint_text(Favorite::new(fav.target.clone()).display_name()).desired_width(200.0));
                        r.request_focus();
                        ui.add(egui::Label::new(RichText::new(&fav.target).color(path_color)).selectable(false).truncate());
                    });
                });
                continue;
            }
            let mut job = egui::text::LayoutJob::default();
            job.append(fav.display_name(), 0.0, egui::TextFormat { color: name_color, ..Default::default() });
            job.append(&fav.target, 12.0, egui::TextFormat { color: path_color, ..Default::default() });
            let label = frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(job).selectable(false).truncate());
                })
                .response
                .interact(egui::Sense::click());
            if selected {
                label.scroll_to_me(None);
            }
            if label.clicked() && rename.is_none() {
                *sel = row;
                jump = true;
            }
        }
    });

    ui.separator();
    let is_favorite = favorites.iter().any(|f| f.target == current);
    if renaming {
        ui.weak("Type the display name (the folder stays the same; empty = folder name) · Enter keep · Esc cancel");
    } else if *editing || favorites.is_empty() {
        // The editing actions, shown only when wanted (Edit…, or an editing key).
        let mut add_clicked = false;
        let mut done = false;
        ui.horizontal(|ui| {
            add_clicked = mn::button_enabled(ui, !is_favorite, "&Add current folder (Ins)")
                .on_hover_text(current)
                .on_disabled_hover_text("This folder is already a favorite")
                .clicked();
            if !favorites.is_empty() {
                let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    done = mn::button(ui, "D&one").on_hover_text("Hide the edit buttons").clicked();
                });
            }
        });
        if !favorites.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!matches.is_empty(), |ui| {
                    for (text, e) in [
                        ("&Rename (F2)", FavEdit::Rename),
                        ("&Up (Ctrl+↑)", FavEdit::Up),
                        ("Do&wn (Ctrl+↓)", FavEdit::Down),
                        ("&Delete (Shift+Del)", FavEdit::Delete),
                    ] {
                        if mn::button(ui, text).clicked() {
                            edit = Some(e);
                        }
                    }
                });
            });
        }
        if add_clicked {
            add_current(favorites, filter, sel);
        }
        if let Some(e) = edit {
            edit_favorite(favorites, filter, sel, rename, e);
        }
        if done {
            *editing = false;
        }
        if add_clicked || edit.is_some() || done {
            ui.ctx().request_repaint();
        }
    } else {
        ui.horizontal(|ui| {
            ui.weak("↑/↓ select · Enter go · Esc close");
            let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let key = mn::pressed(ui.ctx(), "&Edit…");
                if ui
                    .small_button(mn::small(ui, "&Edit…"))
                    .on_hover_text("Add this folder, rename, reorder or delete favorites (Ins, F2, Ctrl+↑/↓, Shift+Del)")
                    .clicked()
                    || key
                {
                    *editing = true;
                }
            });
        });
    }
    FavoritesResult { jump, keys_used }
}

fn conflict_ui(ui: &mut egui::Ui, c: &Conflict, job: &Job) {
    ui.separator();
    ui.label(RichText::new("The target already exists").strong());
    let when = |t: Option<std::time::SystemTime>| {
        t.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    };
    egui::Grid::new(("conflict", job.id)).num_columns(3).show(ui, |ui| {
        ui.label("New:");
        ui.add(egui::Label::new(c.src.display().to_string()).truncate());
        ui.label(format!("{} bytes  {}", format_bytes_exact(c.src_size), when(c.src_modified)));
        ui.end_row();
        ui.label("Existing:");
        ui.add(egui::Label::new(c.dst.display().to_string()).truncate());
        ui.label(format!("{} bytes  {}", format_bytes_exact(c.dst_size), when(c.dst_modified)));
        ui.end_row();
    });
    ui.horizontal(|ui| {
        for (label, r) in [
            ("&Overwrite", Resolution::Overwrite),
            ("&Skip", Resolution::Skip),
            ("Overwrite &all", Resolution::OverwriteAll),
            ("S&kip all", Resolution::SkipAll),
        ] {
            if mn::button(ui, label).clicked() {
                job.resolve(r);
            }
        }
    });
}

/// The character a letter/digit key types (lowercase), for Alt+letter search.
fn key_char(key: Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

/// Quote a file name for the command line if it contains spaces etc.
fn quote_arg(name: &str) -> String {
    if name.chars().any(|c| c.is_whitespace() || "&()[]{}^=;!'+,`~$\"".contains(c)) {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    }
}

/// "\"name\"" for one item, "N items" for several.
fn describe(paths: &[PathBuf]) -> String {
    match paths {
        [one] => {
            let s = one.to_string_lossy();
            format!("\"{}\"", s.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or(&s))
        }
        many => format!("{} items", many.len()),
    }
}

impl eframe::App for UncmdApp {
    /// Take keyboard input away from egui while the file panels have focus,
    /// so Tab, arrows, Enter, Space etc. drive the commander instead of
    /// egui's widget focus navigation.
    ///
    /// Only the main window's input comes here: the Find window and the larger
    /// dialogs in their own OS windows get theirs directly.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Forgotten while the keys go elsewhere (put back below).
        let mut held = self.held_key.take();
        // A dialog in its own window is modal: keys typed in the main window
        // are dropped and bring the dialog to the front.
        if let Some(name) = self.dialog.as_ref().filter(|d| d.separate(ctx)).and_then(Dialog::window_name) {
            let typed = raw_input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::Key { pressed: true, .. } | egui::Event::Text(_)));
            raw_input.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            if typed {
                viewport::focus(ctx, name);
            }
            return;
        }
        // Find in its own window leaves the main window's keys to the panels.
        let find_inside = (self.find.is_some() || !self.viewers.is_empty()) && !viewport::separate(ctx);
        let drive_menu = self.panels.iter().any(|p| p.drive_menu.is_some());
        // An overwrite prompt takes the keyboard too (its Alt+letter buttons).
        let conflict = self.jobs.iter().any(|j| j.progress().conflict.is_some());
        if self.keyboard_to_widgets || self.dialog.is_some() || find_inside || drive_menu || conflict {
            return;
        }
        let inputs = &mut self.inputs;
        if std::env::var_os("UNCMD_DEBUG_KEYS").is_some() {
            for ev in &raw_input.events {
                if matches!(ev, egui::Event::Key { .. } | egui::Event::Text(_)) {
                    eprintln!("input: {ev:?}");
                }
            }
        }
        raw_input.events.retain(|ev| match ev {
            egui::Event::Key { key, pressed, modifiers, .. } => {
                if !*pressed {
                    held = None;
                } else if held.replace(*key) == Some(*key) {
                    inputs.push(Input::Repeat(*key, *modifiers));
                } else {
                    inputs.push(Input::Key(*key, *modifiers));
                }
                false
            }
            egui::Event::Text(t) => {
                inputs.push(Input::Text(t.clone()));
                false
            }
            egui::Event::WindowFocused(_) => {
                held = None; // the release may have gone to another window
                true
            }
            _ => true,
        });
        self.held_key = held;
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.applied_theme != Some(self.settings.theme) {
            self.applied_theme = Some(self.settings.theme);
            crate::theme::apply(&ctx, self.settings.theme);
        }
        ui.style_mut().interaction.selectable_labels = false;

        self.handle_dropped_files(&ctx, frame);
        self.handle_input(&ctx);
        self.check_disk(&ctx);

        // Clicking anywhere in a panel activates it.
        if let Some(pos) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None }) {
            if let Some(i) = (0..2).find(|&i| self.panel_rects[i].contains(pos)) {
                self.active = i;
            }
        }

        // Layout: toolbar on top; command line + function keys at the bottom;
        // the two panels fill the rest.
        egui::Panel::top("uncmd-toolbar").show(ui, |ui| self.toolbar(ui, &ctx));
        let mut cmd_focus = false;
        egui::Panel::bottom("uncmd-bottom").show(ui, |ui| {
            ui.add_space(3.0);
            cmd_focus = self.command_line_ui(ui, &ctx);
            ui.add_space(2.0);
            self.fkey_bar(ui, &ctx);
            ui.add_space(3.0);
        });

        let mut outputs: [PanelOutput; 2] = Default::default();
        let active = self.active;
        let labels = [self.tab_labels(0), self.tab_labels(1)];
        let current_tab = self.current_tab;
        let mut tab_event: Option<(usize, TabEvent)> = None;
        let (panels, roots, rects) = (&mut self.panels, &self.roots, &mut self.panel_rects);
        self.thumbs.order = self.settings.thumbnail_source;
        self.thumbs.begin_frame(ui.ctx());
        let mut opts = RenderOpts {
            icons: &mut self.icons,
            thumbs: &mut self.thumbs,
            thumb_size: self.settings.thumbnail_size as f32,
            online: self.settings.online_files,
            sizes: &self.dir_sizes,
            show_icons: self.settings.show_icons,
            shell_menu: cfg!(windows) && self.settings.shell_context_menu,
        };
        egui::CentralPanel::default().show(ui, |ui| {
            ui.columns(2, |cols| {
                for (i, col) in cols.iter_mut().enumerate() {
                    // What does not fit (a long tab row, wide columns) is cut
                    // off at the panel's edge instead of drawn over the other.
                    let area = col.max_rect();
                    col.set_clip_rect(area.intersect(col.clip_rect()));
                    let r = col.push_id(i, |ui| {
                        if let Some(ev) = tab_bar(ui, &labels[i], current_tab[i]) {
                            tab_event = Some((i, ev));
                        }
                        panels[i].render(ui, i == active, roots, &mut opts)
                    });
                    rects[i] = r.response.rect.intersect(area);
                    outputs[i] = r.inner;
                }
            });
        });
        if let Some((side, ev)) = tab_event {
            self.active = side;
            match ev {
                TabEvent::Select(k) => self.switch_tab(side, k),
                TabEvent::Close(k) => self.close_tab(side, k),
                TabEvent::New => self.new_tab(side),
            }
        }

        let mut text_focus = cmd_focus;
        for (i, out) in outputs.into_iter().enumerate() {
            text_focus |= out.path_has_focus;
            if let Some(text) = out.path_entered {
                self.active = i;
                self.path_entered(i, &text);
            }
            if let Some(dir) = out.navigate {
                self.active = i;
                let dir = out.drive.and_then(|k| self.folder_on_drive(1 - i, k)).unwrap_or(dir);
                self.panels[i].navigate(&dir, self.vis, None);
            }
            if let Some(idx) = out.open {
                self.active = i;
                self.panels[i].cursor = idx;
                self.open_cursor(i, How::Open, &ctx);
            }
            if let Some(paths) = out.drag {
                self.active = i;
                self.start_drag(frame, paths);
            }
            if let Some(action) = out.menu {
                self.active = i;
                self.perform(action, &ctx);
            }
            if let Some(paths) = out.shell_menu {
                self.active = i;
                self.show_shell_menu(frame, paths);
            }
        }

        // Alt+letter access keys of the windows and dialogs below.
        mn::begin(&ctx);
        self.show_jobs(&ctx);
        self.show_commands(&ctx);
        self.show_find(&ctx);
        self.show_viewers(&ctx);
        self.poll_connect(&ctx);
        self.show_dialog(&ctx);
        self.keyboard_to_widgets = text_focus || self.dialog.is_some();
        self.sync_settings();

        let title = format!("uncmd - {}", self.panels[self.active].loc.display());
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

/// A new name typed for `original` with `*` in it: in the part before the last
/// dot `*` is the current name without its extension, after it the current
/// extension ("*.txt": "report.md" -> "report.txt"; "notes.*" -> "notes.md").
/// Without a dot in the typed name, `*` is the whole current name ("copy of *").
/// Only the last part of a typed path is changed.
fn with_name_pattern(text: &str, original: &std::path::Path) -> String {
    if !text.contains('*') {
        return text.to_owned();
    }
    let name = original.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name.as_str(), ""),
    };
    let cut = text.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let (head, last) = text.split_at(cut);
    let new = match last.rfind('.') {
        Some(i) => {
            let (s, e) = (last[..i].replace('*', stem), last[i + 1..].replace('*', ext));
            if e.is_empty() { s } else { format!("{s}.{e}") }
        }
        None => last.replace('*', &name),
    };
    format!("{head}{new}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_selection() {
        assert_eq!(describe(&[PathBuf::from("/a/b.txt")]), "\"b.txt\"");
        assert_eq!(describe(&[PathBuf::from("dir/sub/")]), "\"sub\"");
        assert_eq!(describe(&[PathBuf::from("a"), PathBuf::from("b")]), "2 items");
    }

    #[test]
    fn connect_form_validation() {
        let mut f = ConnectForm::new(0, None);
        assert!(f.info().is_err());
        f.host = " example.com ".into();
        f.port = "x".into();
        assert!(f.info().is_err());
        f.port = "2222".into();
        let i = f.info().unwrap();
        assert_eq!((i.host.as_str(), i.port, i.protocol), ("example.com", 2222, Protocol::Sftp));
        f.fill(&ConnectionInfo::parse("ftp://u@h/x").unwrap());
        assert_eq!((f.protocol, f.port.as_str(), f.user.as_str(), f.path.as_str()), (Protocol::Ftp, "21", "u", "/x"));
    }

    // ---- keyboard routing, tabs, favorites (no window needed) ----

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("uncmd-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["alpha.txt", "beta.txt", "bravo.txt"] {
            std::fs::write(d.join(f), f).unwrap();
        }
        d
    }

    fn app(dir: &std::path::Path) -> UncmdApp {
        // Default settings: tests must not see (or depend on) the user's saved tabs.
        let mut a = UncmdApp::with_settings(Settings::default(), &[dir.to_path_buf(), dir.to_path_buf()]);
        a.active = 0;
        a
    }

    fn feed(a: &mut UncmdApp, inputs: Vec<Input>) {
        a.inputs = inputs;
        a.handle_input(&egui::Context::default());
    }

    fn key(k: Key) -> Input {
        Input::Key(k, Modifiers::NONE)
    }

    #[test]
    fn marking_a_marked_item_unmarks_it() {
        let d = test_dir("marks");
        let mut a = app(&d); // "..", sub, alpha.txt, beta.txt, bravo.txt
        let shift = |k| Input::Key(k, Modifiers::SHIFT);
        let marks = |a: &UncmdApp| a.panels[0].rows.iter().map(|r| if r.marked { 'x' } else { '-' }).collect::<String>();
        a.panels[0].cursor = 1;
        feed(&mut a, vec![shift(Key::ArrowDown), shift(Key::ArrowDown)]);
        assert_eq!(marks(&a), "-xx--");
        // Over the same items again: unmarked, up and down, and with Insert.
        a.panels[0].cursor = 1;
        feed(&mut a, vec![shift(Key::ArrowDown)]);
        assert_eq!(marks(&a), "--x--");
        feed(&mut a, vec![shift(Key::ArrowUp)]);
        assert_eq!(marks(&a), "-----");
        a.panels[0].cursor = 2;
        feed(&mut a, vec![key(Key::Insert)]);
        a.panels[0].cursor = 2;
        feed(&mut a, vec![key(Key::Insert)]);
        assert_eq!((marks(&a).as_str(), a.panels[0].cursor), ("-----", 3));
        // Several rows at once follow the item under the cursor.
        a.panels[0].rows[3].marked = true;
        a.panels[0].cursor = 1;
        feed(&mut a, vec![shift(Key::End)]);
        assert_eq!(marks(&a), "-xxxx");
        feed(&mut a, vec![shift(Key::Home)]);
        assert_eq!(marks(&a), "-----");
        feed(&mut a, vec![shift(Key::End)]); // from ".."
        assert_eq!(marks(&a), "-xxxx");
        feed(&mut a, vec![key(Key::Home), shift(Key::End)]);
        assert_eq!(marks(&a), "-----");
        // Held at the end of the list, the last item flips only once...
        let held = |k, m| (0..5).map(|_| Input::Repeat(k, m)).collect::<Vec<_>>();
        a.panels[0].cursor = 3;
        feed(&mut a, vec![shift(Key::ArrowDown)]);
        feed(&mut a, held(Key::ArrowDown, Modifiers::SHIFT));
        assert_eq!(marks(&a), "---xx");
        feed(&mut a, vec![shift(Key::ArrowDown)]); // ...until pressed again
        assert_eq!(marks(&a), "---x-");
        a.panels[0].cursor = 3;
        feed(&mut a, vec![key(Key::Insert)]);
        feed(&mut a, held(Key::Insert, Modifiers::NONE));
        assert_eq!(marks(&a), "----x");
    }

    #[test]
    fn held_keys_are_captured_as_repeats() {
        use eframe::App as _;
        let d = test_dir("held");
        let mut a = app(&d);
        let ctx = egui::Context::default();
        let down = || key_event(Key::ArrowDown, Modifiers::SHIFT);
        let up = egui::Event::Key { key: Key::ArrowDown, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::SHIFT };
        let mut raw = test_raw_input(&[]);
        raw.events = vec![down(), down(), up, down()];
        a.raw_input_hook(&ctx, &mut raw);
        let repeats: Vec<bool> = a.inputs.iter().map(|i| matches!(i, Input::Repeat(..))).collect();
        assert_eq!(repeats, [false, true, false]);
    }

    #[test]
    fn enter_closes_fresh_command_output() {
        let d = test_dir("cmdout");
        let mut a = app(&d);
        let finished = |id| CommandRun { id, command: "dir".into(), rx: None, output: Some(Ok((Some(0), String::new()))), fresh: true };
        let sub = a.panels[0].rows.iter().position(|r| r.entry.name == "sub").unwrap();
        a.panels[0].cursor = sub;
        // Enter right after the command finished: closes its window, stays in the folder.
        a.commands.push(finished(1));
        feed(&mut a, vec![key(Key::Enter)]);
        assert!(a.commands.is_empty());
        assert!(matches!(&a.panels[0].loc, Location::Local(p) if *p == d));
        // After another key the window stays open and Enter opens the folder.
        a.commands.push(finished(2));
        feed(&mut a, vec![key(Key::Home), key(Key::ArrowDown)]);
        a.panels[0].cursor = sub;
        feed(&mut a, vec![key(Key::Enter)]);
        assert_eq!(a.commands.len(), 1);
        assert!(matches!(&a.panels[0].loc, Location::Local(p) if *p == d.join("sub")));
    }

    #[test]
    fn alt_letters_in_dialogs() {
        let d = test_dir("mnemonic");
        let mut a = app(&d);
        let ctx = egui::Context::default();
        a.dialog = Some(Dialog::Options);
        a.settings_page = 1; // Files
        let hidden = a.vis.hidden;
        // The first frame of a new window is an invisible sizing pass.
        let mut out = ctx.run_ui(test_raw_input(&[]), |ui| a.show_dialog(ui.ctx()));
        out.textures_delta.clear();
        let mut raw = test_raw_input(&[]);
        raw.events = vec![key_event(Key::H, Modifiers::ALT), egui::Event::Text("h".into())];
        let mut out = ctx.run_ui(raw, |ui| a.show_dialog(ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(a.vis.hidden, !hidden, "Alt+H: Show hidden files");
        assert!(a.dialog.is_some(), "the dialog stays open");
        // Ctrl+Shift+Tab: the previous page (Display).
        let mut raw = test_raw_input(&[]);
        raw.events = vec![key_event(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT)];
        let mut out = ctx.run_ui(raw, |ui| a.show_dialog(ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(a.settings_page, 0);
        // A radio button: Alt+B selects "Built-in first".
        let mut raw = test_raw_input(&[]);
        raw.events = vec![key_event(Key::B, Modifiers::ALT)];
        let mut out = ctx.run_ui(raw, |ui| a.show_dialog(ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(a.settings.thumbnail_source, SourceOrder::BuiltinFirst);
    }

    #[test]
    fn left_right_select_the_command_line() {
        let d = test_dir("cmdsel");
        let mut a = app(&d);
        a.cmdline = "echo hello".into();
        a.perform(Action::Cursor(CursorMove::Left, false), &egui::Context::default());
        let ctx = egui::Context::default();
        let mut selected = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(test_raw_input(&[]), |ui| {
                let ctx = ui.ctx().clone();
                a.command_line_ui(ui, &ctx);
                let id = egui::Id::unique("uncmd-cmdline");
                selected = egui::TextEdit::load_state(&ctx, id)
                    .and_then(|s| s.cursor.char_range())
                    .map(|r| (r.primary.index.0.min(r.secondary.index.0), r.primary.index.0.max(r.secondary.index.0)));
            });
            out.textures_delta.clear();
        }
        assert_eq!(selected, Some((0, 10)), "the whole line is selected");
        // Typing replaces it.
        let mut raw = test_raw_input(&[]);
        raw.events = vec![egui::Event::Text("dir".into())];
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx().clone();
            a.command_line_ui(ui, &ctx);
        });
        out.textures_delta.clear();
        assert_eq!(a.cmdline, "dir");
    }

    #[cfg(windows)]
    #[test]
    fn enter_on_folder_shortcut_goes_there() {
        let d = test_dir("lnk");
        let lnk = d.join("to sub.lnk");
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.Save()",
            lnk.display(),
            d.join("sub").display()
        );
        let ok = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).status();
        if !ok.is_ok_and(|s| s.success()) || !lnk.exists() {
            eprintln!("skipped: could not create a shortcut");
            return;
        }
        // (Compared canonically: TEMP may be an 8.3 short path, like RUNNER~1.)
        let same = |a: &std::path::Path, b: &std::path::Path| std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok();
        let target = crate::winshell::shortcut_target(&lnk).expect("the shortcut's target");
        assert!(same(&target, &d.join("sub")), "{target:?}");
        let mut a = app(&d);
        a.refresh_all();
        let i = a.panels[0].rows.iter().position(|r| r.entry.name == "to sub.lnk").unwrap();
        assert!(matches!(a.panels[0].open_row(i, a.vis, false), Opened::Nothing));
        assert!(matches!(&a.panels[0].loc, Location::Local(p) if same(p, &d.join("sub"))));
        // A shortcut to a file is still opened as a file (by the system).
        assert_eq!(crate::winshell::shortcut_target(&d.join("alpha.txt")), None);
    }

    #[test]
    fn enter_opens_documents_ctrl_pgdn_browses_them() {
        let d = test_dir("xlsx");
        // A minimal zip file named like an Excel workbook.
        let doc = d.join("Budget.xlsx");
        std::fs::write(&doc, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let mut a = app(&d);
        a.refresh_all();
        let i = a.panels[0].rows.iter().position(|r| r.entry.name == "Budget.xlsx").unwrap();
        assert!(matches!(a.panels[0].open_row(i, a.vis, false), Opened::LocalFile(p) if p == doc));
        assert!(matches!(&a.panels[0].loc, Location::Local(p) if *p == d));
        a.panels[0].open_row(i, a.vis, true);
        assert!(matches!(a.panels[0].loc, Location::Archive { .. }), "{:?}", a.panels[0].loc.display());
    }
    fn alt(k: Key) -> Input {
        Input::Key(k, Modifiers::ALT)
    }
    fn ctrl(k: Key) -> Input {
        Input::Key(k, Modifiers::COMMAND)
    }
    fn text(s: &str) -> Input {
        Input::Text(s.into())
    }

    #[test]
    fn tab_switches_panel() {
        let d = test_dir("tab");
        let mut a = app(&d);
        feed(&mut a, vec![key(Key::Tab)]);
        assert_eq!(a.active, 1);
        feed(&mut a, vec![key(Key::Tab)]);
        assert_eq!(a.active, 0);
    }

    #[test]
    fn alt_letters_open_quick_search() {
        let d = test_dir("quick");
        let mut a = app(&d);
        // Windows delivers Alt+B as a key event plus a "b" text event.
        feed(&mut a, vec![alt(Key::B), text("b"), alt(Key::R), text("r")]);
        let p = &a.panels[0];
        assert_eq!(p.quick.as_deref(), Some("br"));
        assert_eq!(p.cursor_name().as_deref(), Some("bravo.txt"));
        assert!(a.cmdline.is_empty(), "search letters must not reach the command line");

        // While open, plain letters extend it; non-matching ones are rejected.
        feed(&mut a, vec![key(Key::Z), text("z")]);
        assert_eq!(a.panels[0].quick.as_deref(), Some("br"));
        feed(&mut a, vec![key(Key::Backspace)]);
        assert_eq!(a.panels[0].quick.as_deref(), Some("b"));
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("beta.txt"));
        feed(&mut a, vec![key(Key::Escape)]);
        assert!(a.panels[0].quick.is_none());
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("beta.txt"), "cursor stays");
    }

    #[test]
    fn quick_search_hides_other_items() {
        let d = test_dir("quick-filter");
        let mut a = app(&d);
        let names = |a: &UncmdApp| a.panels[0].rows.iter().map(|r| r.entry.name.clone()).collect::<Vec<_>>();
        let all = names(&a);
        feed(&mut a, vec![alt(Key::B), text("b")]);
        assert_eq!(names(&a), ["beta.txt", "bravo.txt"], "only the matching items");
        // Moving and marking stay in the filtered list.
        feed(&mut a, vec![key(Key::ArrowDown), key(Key::Insert)]);
        assert_eq!(a.panels[0].quick.as_deref(), Some("b"), "still open");
        assert_eq!(names(&a), ["beta.txt", "bravo.txt"]);
        feed(&mut a, vec![key(Key::Escape)]);
        assert!(a.panels[0].quick.is_none());
        assert_eq!(names(&a), all, "everything back");
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("bravo.txt"), "cursor stays on its item");
        let marked: Vec<String> = a.panels[0].rows.iter().filter(|r| r.marked).map(|r| r.entry.name.clone()).collect();
        assert_eq!(marked, ["bravo.txt"], "marks made while filtered are kept");
        // Backspace to empty closes it too; the option off only jumps.
        feed(&mut a, vec![alt(Key::A), text("a"), key(Key::Backspace)]);
        assert!(a.panels[0].quick.is_none());
        assert_eq!(names(&a), all);
        a.settings.quick_filter = false;
        feed(&mut a, vec![alt(Key::B), text("b")]);
        assert_eq!(names(&a), all, "option off: nothing hidden");
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("beta.txt"));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Shift+F5 / Shift+F6: the whole name to edit, then copy / rename to it.
    #[test]
    fn copy_and_rename_under_a_new_name() {
        let d = test_dir("copy-as");
        let mut a = app(&d);
        let ctx = egui::Context::default();
        let shift = Modifiers { shift: true, ..Default::default() };
        let wait_for = |p: &std::path::Path| {
            let start = std::time::Instant::now();
            while !p.exists() && start.elapsed() < std::time::Duration::from_secs(5) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            p.exists()
        };
        a.panels[0].set_cursor_by_name("alpha.txt");
        feed(&mut a, vec![Input::Key(Key::F5, shift)]);
        match &mut a.dialog {
            Some(Dialog::Input { text, title, .. }) => {
                assert_eq!((title.as_str(), text.as_str()), ("Copy", "alpha.txt"), "the whole name");
                *text = "alpha copy.txt".into();
            }
            _ => panic!("Shift+F5 opens the name box"),
        }
        let dialog = a.dialog.take().unwrap();
        a.confirm_dialog(dialog, &ctx);
        assert!(wait_for(&d.join("alpha copy.txt")), "copied");
        assert!(d.join("alpha.txt").exists(), "the original stays");

        // Shift+F6 to a relative path: moved into the subfolder.
        a.panels[0].set_cursor_by_name("beta.txt");
        feed(&mut a, vec![Input::Key(Key::F6, shift)]);
        match &mut a.dialog {
            Some(Dialog::Input { text, title, .. }) => {
                assert_eq!((title.as_str(), text.as_str()), ("Rename", "beta.txt"));
                *text = format!("sub{}gamma.txt", std::path::MAIN_SEPARATOR);
            }
            _ => panic!("Shift+F6 opens the name box"),
        }
        let dialog = a.dialog.take().unwrap();
        a.confirm_dialog(dialog, &ctx);
        assert!(wait_for(&d.join("sub").join("gamma.txt")), "renamed into sub");
        let start = std::time::Instant::now();
        while d.join("beta.txt").exists() && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!d.join("beta.txt").exists());
        std::thread::sleep(std::time::Duration::from_millis(200)); // let the jobs finish
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn name_patterns() {
        let p = std::path::Path::new("dir/report.md");
        assert_eq!(with_name_pattern("*.txt", p), "report.txt");
        assert_eq!(with_name_pattern("notes.*", p), "notes.md");
        assert_eq!(with_name_pattern("*_old.*", p), "report_old.md");
        assert_eq!(with_name_pattern("copy of *", p), "copy of report.md");
        assert_eq!(with_name_pattern("sub/*.bak", p), "sub/report.bak");
        assert_eq!(with_name_pattern("plain.txt", p), "plain.txt");
        // No extension: "name.*" drops the dot.
        assert_eq!(with_name_pattern("other.*", std::path::Path::new("Makefile")), "other");
        assert_eq!(with_name_pattern("*.txt", std::path::Path::new(".gitignore")), ".gitignore.txt");
    }

    #[test]
    fn alt_period_searches_extensions() {
        let d = test_dir("quick-ext");
        for f in ["alpha.txt", "beta.md", "gamma.rs", "zeta.mdx"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let mut a = app(&d);
        feed(&mut a, vec![alt(Key::Period), text("."), alt(Key::M), text("m")]);
        assert_eq!(a.panels[0].quick.as_deref(), Some(".m"));
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("beta.md"));
        feed(&mut a, vec![key(Key::D), text("d"), key(Key::X), text("x")]);
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("zeta.mdx"));
        feed(&mut a, vec![key(Key::Escape), alt(Key::Period), text("."), alt(Key::R), text("r")]);
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("gamma.rs"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn space_counts_folder_size() {
        let d = test_dir("dirsize");
        std::fs::create_dir_all(d.join("sub").join("deeper")).unwrap();
        std::fs::write(d.join("sub").join("a.bin"), vec![1u8; 3000]).unwrap();
        std::fs::write(d.join("sub").join("deeper").join("b.bin"), vec![1u8; 500]).unwrap();
        let mut a = app(&d);
        let sub = d.join("sub");
        let wait = |a: &UncmdApp, dir: &std::path::Path| {
            let start = std::time::Instant::now();
            while !a.dir_sizes.get(dir).is_some_and(|s| s.done) && start.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            a.dir_sizes.get(dir).expect("counted")
        };
        // Items: .., sub, alpha.txt, beta.txt, bravo.txt. Space on "sub" marks it and counts it.
        feed(&mut a, vec![key(Key::Home), key(Key::ArrowDown), key(Key::Space), text(" ")]);
        assert!(a.panels[0].rows[1].marked, "Space still marks");
        let s = wait(&a, &sub);
        assert_eq!((s.total, s.files, s.dirs), (3500, 2, 1));
        assert_eq!(crate::dirsizes::size_text(&s), format_size(3500), "shown instead of <DIR>");
        // The marked total includes the counted folder.
        let summary = a.panels[0].summary(&a.dir_sizes);
        assert!(summary.starts_with(&format!("1 of 4 item(s) marked, {} of ", format_size(3500))), "{summary}");

        // Alt+Shift+Enter counts all folders; Refresh forgets the sizes.
        std::fs::create_dir_all(d.join("zzz")).unwrap();
        std::fs::write(d.join("zzz").join("c.bin"), vec![1u8; 70]).unwrap();
        a.refresh_all();
        feed(&mut a, vec![Input::Key(Key::Enter, Modifiers::ALT | Modifiers::SHIFT)]);
        assert_eq!(wait(&a, &d.join("zzz")).total, 70);
        feed(&mut a, vec![ctrl(Key::R)]);
        assert!(a.dir_sizes.get(&sub).is_none());
        while a.dir_sizes.busy() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn typing_goes_to_command_line() {
        let d = test_dir("cmd");
        let mut a = app(&d);
        // Space with an empty command line marks the file instead.
        feed(&mut a, vec![key(Key::Home), key(Key::ArrowDown), key(Key::Space), text(" ")]);
        assert!(a.cmdline.is_empty());
        assert_eq!(a.panels[0].rows.iter().filter(|r| r.marked).count(), 1);

        feed(&mut a, vec![key(Key::D), text("d"), key(Key::I), text("i"), key(Key::Space), text(" "), key(Key::R), text("r")]);
        assert_eq!(a.cmdline, "di r");
        assert_eq!(a.panels[0].rows.iter().filter(|r| r.marked).count(), 1, "space typed, nothing marked");
        feed(&mut a, vec![key(Key::Backspace)]);
        assert_eq!(a.cmdline, "di ");
        feed(&mut a, vec![key(Key::Escape)]);
        assert!(a.cmdline.is_empty());

        // Backspace with an empty command line goes to the parent folder.
        a.panels[0].navigate(&d.join("sub"), Visibility::default(), None);
        feed(&mut a, vec![key(Key::Backspace)]);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.as_path()));
    }

    #[test]
    fn cd_and_insert_name() {
        let d = test_dir("cd");
        let mut a = app(&d);
        a.cmdline = "cd sub".into();
        feed(&mut a, vec![key(Key::Enter)]);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("sub").as_path()));
        assert!(a.cmdline.is_empty());
        assert_eq!(a.settings.commands.last().map(String::as_str), Some("cd sub"));

        a.panels[0].navigate(&d, Visibility::default(), Some("alpha.txt"));
        a.cmdline = "type".into();
        feed(&mut a, vec![Input::Key(Key::Enter, Modifiers::COMMAND)]);
        assert_eq!(a.cmdline, "type alpha.txt ");
        // Ctrl+Shift+Enter: the full path (quoted if it has spaces).
        feed(&mut a, vec![Input::Key(Key::Enter, Modifiers::COMMAND | Modifiers::SHIFT)]);
        assert!(a.cmdline.ends_with(" "), "Ctrl+Shift+Enter inserted something");
        let before = a.cmdline.clone();
        feed(&mut a, vec![Input::Key(Key::Enter, Modifiers { alt: true, ..Modifiers::COMMAND })]);
        assert_eq!(a.cmdline, before, "Ctrl+Alt+Enter does nothing now");
        assert_eq!(a.cmdline, format!("type alpha.txt {} ", quote_arg(&d.join("alpha.txt").display().to_string())));
    }

    #[test]
    fn arrows_focus_command_line() {
        let d = test_dir("arrows");
        let mut a = app(&d);
        feed(&mut a, vec![key(Key::ArrowLeft)]);
        assert!(a.cmd_focus);
        a.cmd_focus = false;
        feed(&mut a, vec![key(Key::ArrowRight)]);
        assert!(a.cmd_focus);
    }

    #[test]
    fn tabs_restored_at_start() {
        let d = test_dir("restore");
        std::fs::create_dir_all(d.join("other")).unwrap();
        let mut s = Settings::default();
        s.panels[0].tabs = vec![d.clone(), d.join("sub"), d.join("gone").join("deeper")];
        s.panels[0].current_tab = 1;
        s.panels[1].dir = Some(d.join("sub"));
        s.active = 1;

        // No arguments: everything comes back as it was.
        let a = UncmdApp::with_settings(s.clone(), &[]);
        assert_eq!(a.tab_count(0), 3);
        assert_eq!(a.current_tab[0], 1);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("sub").as_path()));
        assert_eq!(a.bg_tabs[0][1].loc.local_dir(), Some(d.as_path()), "missing folder -> nearest parent");
        assert_eq!((a.tab_count(1), a.panels[1].loc.local_dir()), (1, Some(d.join("sub").as_path())));
        assert_eq!(a.active, 1);

        // A folder that already has a tab selects it; a new one opens a tab
        // next to the current one; the saved tabs stay.
        let a = UncmdApp::with_settings(s.clone(), &[d.clone(), d.join("other")]);
        assert_eq!((a.tab_count(0), a.current_tab[0]), (3, 0));
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.as_path()));
        assert_eq!(a.tab_count(1), 1, "a single tab just shows the given folder");
        assert_eq!(a.panels[1].loc.local_dir(), Some(d.join("other").as_path()));
        let a = UncmdApp::with_settings(s, &[d.join("other")]);
        assert_eq!((a.tab_count(0), a.current_tab[0]), (4, 2));
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("other").as_path()));

        // Saving and loading the settings text round-trips the tabs.
        let mut a = UncmdApp::with_settings(Settings::default(), &[d.clone(), d.clone()]);
        a.perform(Action::NewTab, &egui::Context::default());
        let vis = a.vis;
        a.panels[0].navigate(&d.join("sub"), vis, None);
        a.capture_state();
        let back = Settings::parse(&a.settings.to_text());
        assert_eq!(back.panels[0].tabs, vec![d.clone(), d.join("sub")]);
        assert_eq!(back.panels[0].current_tab, 1);
    }

    #[test]
    fn tabs_open_switch_close() {
        let d = test_dir("tabs");
        let mut a = app(&d);
        feed(&mut a, vec![ctrl(Key::T)]);
        assert_eq!((a.tab_count(0), a.current_tab[0]), (2, 1));
        a.panels[0].navigate(&d.join("sub"), Visibility::default(), None);
        assert_eq!(a.tab_labels(0), [d.file_name().unwrap().to_string_lossy().into_owned(), "sub".to_owned()]);

        feed(&mut a, vec![Input::Key(Key::Tab, Modifiers::COMMAND)]); // Ctrl+Tab: next (wraps)
        assert_eq!(a.current_tab[0], 0);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.as_path()));
        feed(&mut a, vec![Input::Key(Key::Tab, Modifiers { shift: true, ..Modifiers::COMMAND })]);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("sub").as_path()));

        feed(&mut a, vec![ctrl(Key::W)]);
        assert_eq!(a.tab_count(0), 1);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.as_path()));
        feed(&mut a, vec![ctrl(Key::W)]); // the last tab stays
        assert_eq!(a.tab_count(0), 1);
        assert_eq!(a.tab_count(1), 1, "other side untouched");
    }

    #[test]
    fn feed_to_listbox() {
        let d = test_dir("feed");
        std::fs::write(d.join("sub").join("deep.log"), "x").unwrap();
        let hit = |p: PathBuf| uncmd_core::search::Hit { is_dir: p.is_dir(), path: p, size: 0, modified: None, group: None };
        let hits = vec![hit(d.join("alpha.txt")), hit(d.join("sub").join("deep.log")), hit(d.join("sub"))];
        let crate::find::FindAction::Feed { title, base, paths } =
            crate::find::feed_action("*", &d.display().to_string(), &hits)
        else {
            panic!("not a feed")
        };
        assert_eq!(base, d, "names relative to the search folder");
        let mut a = app(&d);
        let vis = a.vis;
        a.panels[0].go(Location::List { title: title.clone(), paths: Arc::new(paths), base }, vis, None);
        let names: Vec<String> = a.panels[0].rows.iter().map(|r| r.entry.name.clone()).collect();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(names, ["..", "sub", "alpha.txt", &format!("sub{sep}deep.log")]);
        assert_eq!(a.panels[0].loc.display(), title);
        assert!(a.panels[0].loc.is_local_files());

        // Files there work like local ones: rename offers the file name only.
        a.panels[0].cursor = 3;
        a.rename_dialog(false);
        assert!(matches!(&a.dialog, Some(Dialog::Input { text, .. }) if text == "deep.log"));
        a.dialog = None;
        // Copy to the other panel's folder is offered.
        a.transfer_dialog(false);
        assert!(matches!(&a.dialog, Some(Dialog::Input { .. })));
        a.dialog = None;
        // Items deleted elsewhere drop out on refresh; Backspace returns to the folder.
        std::fs::remove_file(d.join("alpha.txt")).unwrap();
        a.panels[0].refresh(vis);
        assert_eq!(a.panels[0].rows.len(), 3);
        feed(&mut a, vec![key(Key::Backspace)]);
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.as_path()));
    }

    #[test]
    fn hotkey_help() {
        let d = test_dir("help");
        let mut a = app(&d);
        feed(&mut a, vec![key(Key::F1)]);
        assert!(matches!(a.dialog, Some(Dialog::Help { .. })), "F1 opens the list");
        let ctx = egui::Context::default();
        dialog_frame(&mut a, &ctx, &[]);
        // Every shortcut that keymap knows is listed (spot checks), and
        // typing filters by key or by word.
        let all: Vec<&str> = filter_hotkeys("").iter().flat_map(|(_, r)| r.iter().map(|(k, _)| *k)).collect();
        for k in ["Alt+F1 / Alt+F2", "Ctrl+Shift+F1 / Ctrl+F2", "Alt+Shift+Enter", "Alt+F7", "F1", "Ctrl+D"] {
            assert!(all.contains(&k), "{k} missing");
        }
        let thumbs = filter_hotkeys("thumbnail");
        assert!(thumbs.iter().all(|(_, rows)| rows.iter().all(|(k, w)| (k.to_string() + w).to_lowercase().contains("thumbnail"))));
        assert!(!thumbs.is_empty());
        assert_eq!(filter_hotkeys("tabs").len(), 1, "a topic name matches its whole topic");
        assert_eq!(filter_hotkeys("tabs")[0].1.len(), 3);
        dialog_frame(&mut a, &ctx, &[Key::Escape]);
        assert!(a.dialog.is_none());
    }

    #[test]
    fn history_picker() {
        let d = test_dir("hist");
        let mut a = app(&d);
        a.settings.commands = vec!["git status".into(), "dir /b".into(), "git log".into()];
        assert_eq!(filter_history(&a.settings.commands, ""), [2, 1, 0], "newest first");
        assert_eq!(filter_history(&a.settings.commands, "GIT"), [2, 0]);
        feed(&mut a, vec![Input::Key(Key::F8, Modifiers::ALT)]);
        assert!(matches!(a.dialog, Some(Dialog::History { .. })));
        let ctx = egui::Context::default();
        dialog_frame(&mut a, &ctx, &[]);
        dialog_frame(&mut a, &ctx, &[Key::ArrowDown]); // "dir /b"
        dialog_frame(&mut a, &ctx, &[Key::Enter]);
        assert!(a.dialog.is_none());
        assert_eq!(a.cmdline, "dir /b");
        assert!(a.cmd_focus, "the command line gets the focus for editing");
    }

    #[test]
    fn favorites_ranking() {
        let mut favs: Vec<Favorite> =
            ["C:\\work\\src-docs", "/home/me/docs", "/srv/projects/uncmd", "C:\\Users\\me\\Documents\\"].map(Favorite::new).into();
        assert_eq!(favs[3].display_name(), "Documents");
        // "doc": names starting with it first (stored order), then names containing it.
        assert_eq!(filter_favorites(&favs, "doc"), [1, 3, 0]);
        // "me" is inside the name "Documents" (rank 1) but only in the path of /home/me/docs (rank 2).
        assert_eq!(filter_favorites(&favs, "me"), [3, 1]);
        assert_eq!(filter_favorites(&favs, "UNC"), [2]);
        assert_eq!(filter_favorites(&favs, ""), [0, 1, 2, 3]);
        assert!(filter_favorites(&favs, "zzz").is_empty());
        // A display name is matched like the folder name.
        favs[2].name = "Commander".into();
        assert_eq!(filter_favorites(&favs, "comm"), [2]);
        assert_eq!(filter_favorites(&favs, "uncmd"), [2], "the path still matches");
    }

    #[test]
    fn favorites_jump() {
        let d = test_dir("fav");
        let mut a = app(&d);
        a.settings.favorites = vec![Favorite::new("/nowhere/else"), Favorite::new(d.join("sub").display().to_string())];
        feed(&mut a, vec![ctrl(Key::D)]);
        assert!(matches!(a.dialog, Some(Dialog::Favorites { .. })));
        a.favorites_filter = "SUB".into(); // case-insensitive filter
        assert_eq!(filter_favorites(&a.settings.favorites, &a.favorites_filter), [1]);
        let dialog = a.dialog.take().unwrap();
        a.confirm_dialog(dialog, &egui::Context::default());
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("sub").as_path()));
    }

    /// Run one real egui frame of the dialog with the given key presses.
    fn dialog_frame(a: &mut UncmdApp, ctx: &egui::Context, keys: &[Key]) {
        let keys: Vec<(Key, Modifiers)> = keys.iter().map(|&k| (k, Modifiers::NONE)).collect();
        dialog_frame_mods(a, ctx, &keys);
    }

    fn key_event(k: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers }
    }

    fn test_raw_input(keys: &[(Key, Modifiers)]) -> egui::RawInput {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
            ..Default::default()
        };
        raw.events = keys.iter().map(|&(k, m)| key_event(k, m)).collect();
        raw
    }

    fn dialog_frame_mods(a: &mut UncmdApp, ctx: &egui::Context, keys: &[(Key, Modifiers)]) {
        let raw = test_raw_input(keys);
        let mut out = ctx.run_ui(raw, |ui| {
            // Other focusable widgets, like the real window has (toolbar, panels).
            for l in ["toolbar 1", "toolbar 2", "row 1", "row 2"] {
                let _ = ui.button(l);
            }
            a.show_dialog(ui.ctx());
        });
        out.textures_delta.clear(); // no renderer in tests
    }

    /// One real egui frame of the Find window with the given key presses.
    fn find_frame(a: &mut UncmdApp, ctx: &egui::Context, keys: &[Key]) {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
            ..Default::default()
        };
        for &k in keys {
            raw.events.push(egui::Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers: Modifiers::NONE });
        }
        let mut out = ctx.run_ui(raw, |ui| a.show_find(ui.ctx()));
        out.textures_delta.clear();
    }

    #[test]
    fn find_text_selected_and_alt_s() {
        let d = test_dir("findsel");
        let mut a = app(&d);
        let ctx = egui::Context::default();
        let frame = |a: &mut UncmdApp, events: Vec<egui::Event>| {
            let mut raw = test_raw_input(&[]);
            raw.events = events;
            let mut out = ctx.run_ui(raw, |ui| a.show_find(ui.ctx()));
            out.textures_delta.clear();
        };
        let names = |a: &UncmdApp| a.find.as_ref().unwrap().names().to_owned();
        feed(&mut a, vec![Input::Key(Key::F7, Modifiers::ALT)]);
        frame(&mut a, vec![]);
        frame(&mut a, vec![]);
        // "*" is selected: typing replaces it.
        frame(&mut a, vec![egui::Event::Text("alp".into())]);
        assert_eq!(names(&a), "alp");
        // Alt+S starts the search; its "s" is not typed into the field.
        frame(&mut a, vec![key_event(Key::S, Modifiers::ALT), egui::Event::Text("s".into())]);
        assert_eq!(names(&a), "alp");
        let start = std::time::Instant::now();
        while a.find.as_ref().unwrap().hit_count_for_test() == 0 && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(a.find.as_ref().unwrap().hit_count_for_test(), 1, "alpha.txt");
        frame(&mut a, vec![]);
        // Alt+L: "Feed to listbox", the found item fills the active panel.
        frame(&mut a, vec![key_event(Key::L, Modifiers::ALT), egui::Event::Text("l".into())]);
        assert!(a.find.is_none());
        let p = &a.panels[a.active];
        assert!(matches!(p.loc, Location::List { .. }));
        assert!(p.rows.iter().any(|r| r.entry.name == "alpha.txt"));
        // Next time the last text is offered, selected again.
        feed(&mut a, vec![Input::Key(Key::F7, Modifiers::ALT)]);
        assert_eq!(names(&a), "alp");
        frame(&mut a, vec![]);
        frame(&mut a, vec![]);
        frame(&mut a, vec![egui::Event::Text("b".into())]);
        assert_eq!(names(&a), "b");
        // Alt+T: "Find text" on, its field focused; typing goes there and
        // replaces the old text the next time.
        let text = |a: &UncmdApp| {
            let (on, t) = a.find.as_ref().unwrap().text_search_for_test();
            (on, t.to_owned())
        };
        frame(&mut a, vec![key_event(Key::T, Modifiers::ALT), egui::Event::Text("t".into())]);
        frame(&mut a, vec![]);
        frame(&mut a, vec![egui::Event::Text("hello".into())]);
        assert_eq!(text(&a), (true, "hello".to_owned()));
        assert_eq!(names(&a), "b");
        frame(&mut a, vec![key_event(Key::T, Modifiers::ALT)]);
        assert!(!text(&a).0, "Alt+T again switches it off");
        frame(&mut a, vec![key_event(Key::T, Modifiers::ALT)]);
        frame(&mut a, vec![]);
        frame(&mut a, vec![egui::Event::Text("x".into())]);
        assert_eq!(text(&a), (true, "x".to_owned()), "old text selected, replaced");
        // Alt+F: back to "Search for", its text selected.
        frame(&mut a, vec![key_event(Key::F, Modifiers::ALT), egui::Event::Text("f".into())]);
        frame(&mut a, vec![]);
        frame(&mut a, vec![egui::Event::Text("*.log".into())]);
        assert_eq!(names(&a), "*.log");
        assert_eq!(text(&a).1, "x");
    }

    #[test]
    fn find_results_scroll_with_keys() {
        let d = test_dir("findscroll");
        for i in 0..80 {
            std::fs::write(d.join(format!("f{i:03}.txt")), "x").unwrap();
        }
        let mut a = app(&d);
        feed(&mut a, vec![Input::Key(Key::F7, Modifiers::ALT)]);
        let ctx = egui::Context::default();
        find_frame(&mut a, &ctx, &[]);
        find_frame(&mut a, &ctx, &[Key::Enter]);
        let start = std::time::Instant::now();
        while a.find.as_ref().unwrap().hit_count_for_test() < 84 && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        find_frame(&mut a, &ctx, &[]);
        // Holding Down: one key press per frame; the selection stays in view.
        find_frame(&mut a, &ctx, &[Key::ArrowDown]); // into the results
        for n in 1..=70 {
            find_frame(&mut a, &ctx, &[Key::ArrowDown]);
            find_frame(&mut a, &ctx, &[]); // the scroll position as drawn
            let (sel, visible) = a.find.as_ref().unwrap().selection_visible_for_test();
            assert_eq!(sel, n);
            assert!(visible, "result {sel} scrolled out of view");
        }
        // PgUp jumps back a page, Home-like Up presses keep it visible too.
        find_frame(&mut a, &ctx, &[Key::PageUp]);
        find_frame(&mut a, &ctx, &[]);
        let (sel, visible) = a.find.as_ref().unwrap().selection_visible_for_test();
        assert!(sel < 70 && visible, "{sel}");
    }

    #[test]
    fn find_files_keyboard_flow() {
        let d = test_dir("find");
        std::fs::write(d.join("sub").join("target-file.log"), "needle").unwrap();
        let mut a = app(&d);
        feed(&mut a, vec![Input::Key(Key::F7, Modifiers::ALT)]);
        assert!(a.find.is_some(), "Alt+F7 opens Find Files");
        assert!(a.panels[0].loc.local_dir() == Some(d.as_path()));
        let ctx = egui::Context::default();
        find_frame(&mut a, &ctx, &[]);
        find_frame(&mut a, &ctx, &[Key::Enter]); // search for "*" in the panel folder
        let start = std::time::Instant::now();
        while a.find.as_ref().unwrap().hit_count_for_test() < 5 && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // alpha, beta, bravo, sub, sub/target-file.log (sorted walk: files of d, then sub)
        assert_eq!(a.find.as_ref().unwrap().hit_count_for_test(), 5);
        find_frame(&mut a, &ctx, &[Key::ArrowDown]); // enter the results (first row)
        for _ in 0..4 {
            find_frame(&mut a, &ctx, &[Key::ArrowDown]);
        }
        find_frame(&mut a, &ctx, &[Key::Enter]);
        assert!(a.find.is_none(), "Enter on a result closes the window");
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("sub").as_path()));
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("target-file.log"));
    }

    #[test]
    fn favorites_keyboard_in_real_frames() {
        let d = test_dir("favkeys");
        for n in ["one", "two", "three"] {
            std::fs::create_dir_all(d.join(n)).unwrap();
        }
        let mut a = app(&d);
        a.settings.favorites = ["one", "two", "three"].iter().map(|n| Favorite::new(d.join(n).display().to_string())).collect();
        feed(&mut a, vec![ctrl(Key::D)]);
        let ctx = egui::Context::default();
        dialog_frame(&mut a, &ctx, &[]); // opens and focuses the filter
        dialog_frame(&mut a, &ctx, &[Key::ArrowDown]);
        assert_eq!(a.favorites_sel, 1, "Down moves the selection");
        dialog_frame(&mut a, &ctx, &[Key::ArrowDown]);
        dialog_frame(&mut a, &ctx, &[Key::ArrowDown]); // stays at the end
        assert_eq!(a.favorites_sel, 2);
        dialog_frame(&mut a, &ctx, &[Key::ArrowUp]);
        assert_eq!(a.favorites_sel, 1, "Up moves back");
        dialog_frame(&mut a, &ctx, &[Key::Enter]);
        assert!(a.dialog.is_none(), "Enter closes the dialog");
        assert_eq!(a.panels[0].loc.local_dir(), Some(d.join("two").as_path()), "Enter jumps to the selected folder");
    }

    #[test]
    fn favorites_open_over_the_active_panel() {
        let d = test_dir("favplace");
        let mut a = app(&d);
        let ctx = egui::Context::default();
        a.panel_rects = [
            egui::Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(400.0, 760.0)),
            egui::Rect::from_min_max(egui::pos2(400.0, 40.0), egui::pos2(1200.0, 760.0)),
        ];
        for side in [0, 1] {
            a.active = side;
            feed(&mut a, vec![ctrl(Key::D)]);
            for _ in 0..3 {
                dialog_frame(&mut a, &ctx, &[]);
            }
            let r = ctx.memory(|m| m.area_rect(egui::Id::unique("favorites"))).expect("favorites window shown");
            assert!(a.panel_rects[side].x_range().contains(r.center().x), "side {side}: {r:?} not over the panel");
            dialog_frame(&mut a, &ctx, &[Key::Escape]);
            assert!(a.dialog.is_none());
        }
    }

    #[test]
    fn favorites_rename_move_delete() {
        let d = test_dir("favedit");
        let mut a = app(&d);
        let path = |n: &str| d.join(n).display().to_string();
        a.settings.favorites = ["one", "two", "three"].iter().map(|n| Favorite::new(path(n))).collect();
        let order = |a: &UncmdApp| a.settings.favorites.iter().map(|f| f.display_name().to_owned()).collect::<Vec<_>>();
        let set_rename = |a: &mut UncmdApp, text: &str| match &mut a.dialog {
            Some(Dialog::Favorites { rename: Some(t), .. }) => *t = text.to_owned(),
            _ => panic!("not renaming"),
        };
        feed(&mut a, vec![ctrl(Key::D)]);
        let ctx = egui::Context::default();
        let none = Modifiers::NONE;
        dialog_frame(&mut a, &ctx, &[]);
        dialog_frame(&mut a, &ctx, &[Key::ArrowDown]); // "two"
        let editing = |a: &UncmdApp| matches!(a.dialog, Some(Dialog::Favorites { editing: true, .. }));
        assert!(!editing(&a), "the edit buttons are hidden at first");

        // F2: rename. Enter keeps the name and does not leave the dialog.
        dialog_frame(&mut a, &ctx, &[Key::F2]);
        assert!(editing(&a), "an editing key shows the edit buttons");
        assert!(matches!(&a.dialog, Some(Dialog::Favorites { rename: Some(t), .. }) if t == "two"), "prefilled");
        dialog_frame(&mut a, &ctx, &[]);
        set_rename(&mut a, "  My work ");
        dialog_frame(&mut a, &ctx, &[Key::Enter]);
        assert!(matches!(a.dialog, Some(Dialog::Favorites { rename: None, .. })), "still open");
        assert_eq!(a.settings.favorites[1], Favorite { target: path("two"), name: "My work".into() }, "the path is unchanged");
        // Esc cancels a rename (and keeps the dialog open).
        dialog_frame(&mut a, &ctx, &[Key::F2]);
        set_rename(&mut a, "Other");
        dialog_frame(&mut a, &ctx, &[Key::Escape]);
        assert!(a.dialog.is_some());
        assert_eq!(a.settings.favorites[1].name, "My work");

        // Ctrl+↑ / Ctrl+↓ move the selected favorite; the selection follows it.
        dialog_frame_mods(&mut a, &ctx, &[(Key::ArrowUp, Modifiers::COMMAND)]);
        assert_eq!(order(&a), ["My work", "one", "three"]);
        assert_eq!(a.favorites_sel, 0);
        dialog_frame_mods(&mut a, &ctx, &[(Key::ArrowUp, Modifiers::COMMAND)]); // already first
        assert_eq!(order(&a), ["My work", "one", "three"]);
        for _ in 0..3 {
            dialog_frame_mods(&mut a, &ctx, &[(Key::ArrowDown, Modifiers::COMMAND)]);
        }
        assert_eq!(order(&a), ["one", "three", "My work"]);
        assert_eq!(a.favorites_sel, 2);

        // An empty name goes back to the folder name.
        dialog_frame_mods(&mut a, &ctx, &[(Key::F2, none)]);
        set_rename(&mut a, "");
        dialog_frame(&mut a, &ctx, &[Key::Enter]);
        assert_eq!(order(&a), ["one", "three", "two"]);
        assert!(a.settings.favorites[2].name.is_empty());

        // Shift+Del deletes the selected favorite.
        dialog_frame_mods(&mut a, &ctx, &[(Key::Delete, Modifiers::SHIFT)]);
        assert_eq!(order(&a), ["one", "three"]);
        assert_eq!(a.favorites_sel, 1);
        dialog_frame(&mut a, &ctx, &[Key::Escape]);
        assert!(a.dialog.is_none());

        // Ins (in a freshly opened list) adds the panel's folder and shows the edit buttons.
        feed(&mut a, vec![ctrl(Key::D)]);
        dialog_frame(&mut a, &ctx, &[]);
        assert!(!editing(&a));
        dialog_frame(&mut a, &ctx, &[Key::Insert]);
        assert!(editing(&a));
        assert_eq!(a.settings.favorites.last().map(|f| f.target.clone()), Some(d.display().to_string()));
        assert_eq!(a.settings.favorites.len(), 3);
        dialog_frame(&mut a, &ctx, &[Key::Insert]); // already there: not twice
        assert_eq!(a.settings.favorites.len(), 3);
        dialog_frame(&mut a, &ctx, &[Key::Escape]);

        // Names survive saving.
        a.settings.favorites[0].name = "First".into();
        assert_eq!(Settings::parse(&a.settings.to_text()).favorites, a.settings.favorites);
    }

    /// A small 24-bit BMP (no image library needed in the app's tests).
    fn write_bmp(path: &std::path::Path, w: u32, h: u32) {
        let row = (w * 3).div_ceil(4) * 4;
        let size = 54 + row * h;
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        for v in [size, 0, 54, 40, w, h] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        for v in [0u32, row * h, 2835, 2835, 0, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for _ in 0..h {
            for x in 0..w {
                b.extend_from_slice(&[0, (x * 255 / w) as u8, 200]); // B, G, R
            }
            b.resize(b.len() + (row - w * 3) as usize, 0);
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn thumbnail_grid() {
        let d = test_dir("grid");
        write_bmp(&d.join("pic.bmp"), 60, 30);
        let mut a = app(&d);
        // Ctrl+Shift+F1 / Ctrl+F2 switch the view of the active panel.
        feed(&mut a, vec![Input::Key(Key::F1, Modifiers::COMMAND | Modifiers::SHIFT)]);
        assert_eq!(a.panels[0].view, PanelView::Thumbnails);
        assert_eq!(a.panels[1].view, PanelView::Details);

        // Items: .., sub, alpha.txt, beta.txt, bravo.txt, pic.bmp
        let ctx = egui::Context::default();
        let roots = a.roots.clone();
        let mut thumbs = ThumbService::default();
        let mut icons = IconCache::default();
        let mut frame = |a: &mut UncmdApp, thumbs: &mut ThumbService| {
            let mut raw = test_raw_input(&[]);
            raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 600.0)));
            let mut out = ctx.run_ui(raw, |ui| {
                thumbs.begin_frame(ui.ctx());
                let mut opts = RenderOpts { icons: &mut icons, thumbs, thumb_size: 96.0, online: OnlineFiles::Ask, sizes: &DirSizes::default(), show_icons: true, shell_menu: false };
                a.panels[0].render(ui, true, &roots, &mut opts);
            });
            out.textures_delta.clear();
        };
        frame(&mut a, &mut thumbs);
        let start = std::time::Instant::now();
        while thumbs.ready_count() == 0 && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            frame(&mut a, &mut thumbs);
        }
        assert!(thumbs.ready_count() >= 1, "the picture's thumbnail was made in the background");

        // 300 points wide: two columns of 108. ↑/↓ move a row, ←/→ one item.
        let mv = |a: &mut UncmdApp, k: Key| feed(a, vec![key(k)]);
        assert_eq!(a.panels[0].cursor, 0);
        mv(&mut a, Key::ArrowDown);
        assert_eq!(a.panels[0].cursor, 2);
        mv(&mut a, Key::ArrowRight);
        assert_eq!(a.panels[0].cursor, 3);
        assert!(!a.cmd_focus, "in the grid ←/→ move the cursor");
        mv(&mut a, Key::ArrowDown);
        assert_eq!(a.panels[0].cursor, 5);
        mv(&mut a, Key::ArrowDown);
        assert_eq!(a.panels[0].cursor, 5, "already in the last row");
        mv(&mut a, Key::ArrowUp);
        mv(&mut a, Key::ArrowLeft);
        assert_eq!(a.panels[0].cursor, 2);
        assert_eq!(a.panels[0].cursor_name().as_deref(), Some("alpha.txt"));

        feed(&mut a, vec![Input::Key(Key::F2, Modifiers::COMMAND)]);
        assert_eq!(a.panels[0].view, PanelView::Details);
        mv(&mut a, Key::ArrowRight);
        assert!(a.cmd_focus, "in the details view → goes to the command line");
        // The view is saved per side.
        a.panels[1].view = PanelView::Thumbnails;
        a.capture_state();
        let back = Settings::parse(&a.settings.to_text());
        assert_eq!([back.panels[0].view, back.panels[1].view], [PanelView::Details, PanelView::Thumbnails]);
    }

    /// Online (cloud-only) files get no thumbnail until downloading is allowed.
    #[cfg(windows)]
    #[test]
    fn online_files_are_not_downloaded() {
        let d = test_dir("online");
        let pic = d.join(format!("cloud-{}.bmp", std::process::id()));
        write_bmp(&pic, 40, 40);
        // The offline attribute is what older cloud providers set (and counts
        // as "online" like OneDrive's recall-on-access placeholders).
        let ok = std::process::Command::new("attrib").arg("+O").arg(&pic).status().unwrap().success();
        assert!(ok);
        let mut a = app(&d);
        a.panels[0].view = PanelView::Thumbnails;
        let entry = a.panels[0].rows.iter().find(|r| r.entry.path == pic).unwrap().entry.clone();
        assert!(entry.online, "offline attribute -> online file");

        let ctx = egui::Context::default();
        let roots = a.roots.clone();
        let mut thumbs = ThumbService::default();
        let mut icons = IconCache::default();
        let mut frame = |a: &mut UncmdApp, thumbs: &mut ThumbService| {
            let raw = test_raw_input(&[]);
            let mut out = ctx.run_ui(raw, |ui| {
                thumbs.begin_frame(ui.ctx());
                let mut opts = RenderOpts { icons: &mut icons, thumbs, thumb_size: 96.0, online: OnlineFiles::Ask, sizes: &DirSizes::default(), show_icons: true, shell_menu: false };
                a.panels[0].render(ui, true, &roots, &mut opts);
            });
            out.textures_delta.clear();
        };
        for _ in 0..40 {
            frame(&mut a, &mut thumbs);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert_eq!(thumbs.ready_count(), 0, "not read: only a cached thumbnail would do, and there is none");
        // The ☁ button sets this: now it is read like a local file.
        a.panels[0].fetch_online = true;
        let start = std::time::Instant::now();
        while thumbs.ready_count() == 0 && start.elapsed() < std::time::Duration::from_secs(10) {
            frame(&mut a, &mut thumbs);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert_eq!(thumbs.ready_count(), 1);
        // Another folder: asked again.
        let vis = a.vis;
        a.panels[0].navigate(&d.join("sub"), vis, None);
        assert!(!a.panels[0].fetch_online);
    }

    #[test]
    fn drive_dropdown() {
        let d = test_dir("drives");
        let mut a = app(&d);
        a.active = 1;
        feed(&mut a, vec![Input::Key(Key::F1, Modifiers::ALT)]);
        assert_eq!(a.active, 0, "Alt+F1 = left panel");
        assert!(a.panels[0].drive_menu.is_some() && a.panels[1].drive_menu.is_none());
        let roots = a.roots.clone();
        let cur = a.panels[0].current_root(&roots).expect("the temp folder is on a listed root");
        assert_ne!(roots[cur].0, "~", "a drive is preferred over the home entry");

        let ctx = egui::Context::default();
        let frame = |a: &mut UncmdApp, events: Vec<egui::Event>| {
            let mut raw = test_raw_input(&[]);
            raw.events = events;
            let mut nav = None;
            let mut icons = IconCache::default();
            let mut thumbs = ThumbService::default();
            let mut out = ctx.run_ui(raw, |ui| {
                let mut opts =
                    RenderOpts { icons: &mut icons, thumbs: &mut thumbs, thumb_size: 96.0, online: OnlineFiles::Ask, sizes: &DirSizes::default(), show_icons: false, shell_menu: false };
                nav = a.panels[0].render(ui, true, &roots, &mut opts).navigate;
            });
            out.textures_delta.clear();
            nav
        };
        assert_eq!(frame(&mut a, vec![]), None);
        assert!(a.panels[0].drive_menu.is_some(), "stays open");
        assert_eq!(frame(&mut a, vec![key_event(Key::Escape, Modifiers::NONE)]), None);
        assert!(a.panels[0].drive_menu.is_none(), "Esc closes");

        // Enter picks the selected entry (the current drive at first).
        a.panels[0].open_drive_menu(&roots);
        assert_eq!(frame(&mut a, vec![key_event(Key::Enter, Modifiers::NONE)]), Some(roots[cur].1.clone()));
        // The other panel shows a folder on that drive: go to that folder.
        a.panels[1].navigate(&d.join("sub"), Visibility::default(), None);
        assert_eq!(a.folder_on_drive(1, cur), Some(d.join("sub")));
        a.panels[1].navigate(&roots[cur].1, Visibility::default(), None);
        assert_eq!(a.folder_on_drive(1, cur), Some(roots[cur].1.clone()));
        // Typing the first letter of an entry picks it (the first entry
        // with that letter; "/" on Linux and macOS can't be typed).
        let typable = roots.iter().position(|(l, _)| l.chars().next().is_some_and(char::is_alphanumeric));
        if let Some(k) = typable {
            let letter = roots[k].0.chars().next().unwrap().to_lowercase().to_string();
            let first = roots.iter().position(|(l, _)| l.to_lowercase().starts_with(&letter)).unwrap();
            a.panels[0].open_drive_menu(&roots);
            assert_eq!(frame(&mut a, vec![egui::Event::Text(letter)]), Some(roots[first].1.clone()));
            assert!(a.panels[0].drive_menu.is_none());
        }

        feed(&mut a, vec![Input::Key(Key::F2, Modifiers::ALT)]);
        assert_eq!(a.active, 1, "Alt+F2 = right panel");
        assert!(a.panels[1].drive_menu.is_some());
    }
}

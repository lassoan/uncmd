use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Align, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use uncmd_core::archive::{self, ArchiveEntry};
use uncmd_core::listing::{self, Entry, SortKey, Visibility};
use uncmd_core::remote::{self, Protocol, RemoteFs};
use uncmd_core::settings::{OnlineFiles, PanelView};
use uncmd_core::system::{volume_info, DriveKind, VolumeInfo};
use uncmd_core::util::{format_bytes_exact, format_size, format_size_precise};

use crate::actions::{Action, CursorMove, CONTEXT_MENU};
use crate::icons::IconCache;
use crate::dirsizes::{size_details, size_text, DirSizes};
use crate::thumbs::ThumbService;

/// The folder a Windows shortcut (.lnk) points to, if it points to one.
fn shortcut_to_folder(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        crate::winshell::shortcut_target(path).filter(|t| t.is_dir())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// What a panel shows.
#[derive(Clone)]
pub enum Location {
    Local(PathBuf),
    /// Inside an archive file; `inner` is the folder within it ("" = root).
    Archive { file: PathBuf, inner: String, index: Arc<Vec<ArchiveEntry>> },
    /// On a server; `path` is a '/'-separated remote folder.
    Remote { fs: Arc<dyn RemoteFs>, path: String },
    /// A list of local files and folders from anywhere ("Feed to listbox"
    /// in Find Files). Names are shown relative to `base`; going up returns
    /// to `base`. File operations work as in a local folder.
    List { title: String, paths: Arc<Vec<PathBuf>>, base: PathBuf },
}

impl Location {
    pub fn display(&self) -> String {
        match self {
            Location::Local(d) => d.display().to_string(),
            Location::Archive { file, inner, .. } => {
                let sep = std::path::MAIN_SEPARATOR;
                if inner.is_empty() {
                    format!("{}{sep}", file.display())
                } else {
                    format!("{}{sep}{}", file.display(), inner.replace('/', &sep.to_string()))
                }
            }
            Location::Remote { fs, path } => {
                let info = remote::ConnectionInfo { path: path.clone(), ..fs.info().clone() };
                info.url()
            }
            Location::List { title, .. } => title.clone(),
        }
    }

    pub fn local_dir(&self) -> Option<&Path> {
        match self {
            Location::Local(d) => Some(d),
            _ => None,
        }
    }

    /// Where commands typed in the command line run: the local folder, or
    /// the search folder of a found-files list.
    pub fn command_dir(&self) -> Option<PathBuf> {
        match self {
            Location::Local(d) | Location::List { base: d, .. } => Some(d.clone()),
            _ => None,
        }
    }

    /// Whether the rows are real local files (a folder, or a found list):
    /// file operations, sizes and thumbnails work on them.
    pub fn is_local_files(&self) -> bool {
        matches!(self, Location::Local(_) | Location::List { .. })
    }

    /// The nearest local folder (archives: the folder containing the file).
    pub fn local_anchor(&self) -> Option<PathBuf> {
        match self {
            Location::Local(d) => Some(d.clone()),
            Location::Archive { file, .. } => file.parent().map(Path::to_path_buf),
            Location::Remote { .. } => None,
            Location::List { base, .. } => Some(base.clone()),
        }
    }

    fn has_parent(&self) -> bool {
        match self {
            Location::Local(d) => d.parent().is_some(),
            Location::Archive { .. } | Location::List { .. } => true,
            Location::Remote { path, .. } => remote::parent(path).is_some(),
        }
    }
}

/// What opening a row means; navigation is handled by the panel itself.
pub enum Opened {
    Nothing,
    LocalFile(PathBuf),
    ArchiveMember { archive: PathBuf, member: String },
    RemoteFile { fs: Arc<dyn RemoteFs>, path: String },
}

#[derive(Clone)]
pub struct Row {
    pub entry: Entry,
    /// The ".." entry.
    pub parent: bool,
    pub marked: bool,
}

/// One side of the commander: a listing with a cursor and marks.
pub struct Panel {
    pub loc: Location,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub error: Option<String>,
    pub focus_path: bool,
    pub sort: SortKey,
    pub ascending: bool,
    path_text: String,
    anchor: usize,
    /// The key being handled is auto-repeating (held down).
    pub key_repeat: bool,
    /// The last marking key could not move on (end of the list): while it is
    /// held, the item there is not flipped again and again.
    mark_stuck: bool,
    scroll_to_cursor: bool,
    dir_mtime: Option<SystemTime>,
    page_rows: usize,
    /// Alt+letters quick search: the text typed so far, while the box is open.
    pub quick: Option<String>,
    /// Quick search hides the rows that don't match (Settings).
    pub quick_filter: bool,
    /// While the quick search hides rows: all rows, in order (`rows` then
    /// holds only the matching ones).
    all_rows: Option<Vec<Row>>,
    /// The cursor was moved with the keyboard: don't highlight the row under
    /// the mouse pointer until the mouse moves.
    hover_suppressed: bool,
    /// Column widths (Name, Ext, Size, Date) of the last frame.
    col_widths: Option<[f32; 4]>,
    /// The drive dropdown left of the path bar, while open (Alt+F1 / Alt+F2).
    pub drive_menu: Option<DriveMenu>,
    /// Details (rows) or thumbnails (grid).
    pub view: PanelView,
    /// Grid columns in the last frame (↑/↓ move by this many items).
    grid_cols: usize,
    /// Grid scroll position in the last frame.
    grid_offset: f32,
    /// "Ask" mode: the user allowed downloading this folder's online files
    /// for thumbnails (until the panel shows another folder).
    pub fetch_online: bool,
    /// Label and space of the shown folder's volume (right of the drive button).
    volume: VolumeStatus,
}

/// The volume info shown next to the drive button, read in a thread (a
/// network drive can take a while to answer) and refreshed now and then.
#[derive(Default)]
struct VolumeStatus {
    /// The volume's root (Windows) or the folder (elsewhere) it was read for.
    key: Option<PathBuf>,
    info: Option<VolumeInfo>,
    read_at: Option<Instant>,
    pending: Option<std::sync::mpsc::Receiver<VolumeInfo>>,
}

impl VolumeStatus {
    const REFRESH: Duration = Duration::from_secs(5);

    /// The info for the volume holding `dir` (None: not read yet), starting
    /// a read when the volume changed or the last read is old.
    fn get(&mut self, ctx: &egui::Context, dir: Option<&Path>) -> Option<&VolumeInfo> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(info) => {
                    self.info = Some(info);
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(dir) = dir else {
            *self = Self::default();
            return None;
        };
        // Windows: the drive (or share) root, which also has the label.
        let key = if cfg!(windows) { dir.ancestors().last().unwrap_or(dir) } else { dir }.to_path_buf();
        let changed = self.key.as_ref() != Some(&key);
        if changed {
            self.info = None;
            self.pending = None;
        }
        let stale = self.read_at.is_none_or(|t| t.elapsed() > Self::REFRESH);
        if self.pending.is_none() && (changed || stale) {
            let (tx, rx) = std::sync::mpsc::channel();
            let (path, ctx) = (key.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(volume_info(&path));
                ctx.request_repaint();
            });
            self.pending = Some(rx);
            self.read_at = Some(Instant::now());
            self.key = Some(key);
        }
        self.info.as_ref()
    }
}

/// The volume's label, or the kind of drive when it has none.
fn volume_name(info: &VolumeInfo) -> String {
    if !info.label.is_empty() {
        return info.label.clone();
    }
    match info.kind {
        DriveKind::Removable => "Removable drive",
        DriveKind::Network => "Network drive",
        DriveKind::Optical => "CD/DVD drive",
        DriveKind::Ram => "RAM disk",
        _ if cfg!(windows) => "Local disk",
        _ => "",
    }
    .to_owned()
}

/// Rows matching a quick search text, in order: names starting with it; a
/// text starting with "." matches extensions (".tx" finds "notes.txt"),
/// else names starting with it (".gitignore").
fn quick_hits(rows: &[Row], text: &str) -> Vec<usize> {
    let pick = |f: &dyn Fn(&Row) -> bool| -> Vec<usize> {
        rows.iter().enumerate().filter(|(_, r)| !r.parent && f(r)).map(|(i, _)| i).collect()
    };
    let by_name = || pick(&|r: &Row| r.entry.name.to_lowercase().starts_with(text));
    match text.strip_prefix('.') {
        Some(ext) => {
            let hits = pick(&|r: &Row| {
                let e = r.entry.extension();
                !e.is_empty() && e.to_lowercase().starts_with(ext)
            });
            if hits.is_empty() {
                by_name()
            } else {
                hits
            }
        }
        None => by_name(),
    }
}

/// State of an open drive dropdown.
pub struct DriveMenu {
    sel: usize,
    /// Volume label and space of each root, read when the menu opens.
    info: Vec<VolumeInfo>,
}

/// Per-frame rendering options and shared resources.
pub struct RenderOpts<'a> {
    pub icons: &'a mut IconCache,
    pub thumbs: &'a mut ThumbService,
    /// Thumbnail edge length in points (grid view).
    pub thumb_size: f32,
    /// Whether thumbnails may download online (cloud) files.
    pub online: OnlineFiles,
    /// Folder sizes counted so far (shown instead of <DIR>).
    pub sizes: &'a DirSizes,
    pub show_icons: bool,
    /// Right-click asks the app for the system (Explorer) menu.
    pub shell_menu: bool,
}

/// What happened in a panel this frame (handled by the app).
#[derive(Default)]
pub struct PanelOutput {
    /// Text typed into the path bar (a path or a server URL).
    pub path_entered: Option<String>,
    pub navigate: Option<PathBuf>,
    /// A root picked in the drive dropdown (index into the roots); `navigate`
    /// holds its path.
    pub drive: Option<usize>,
    pub open: Option<usize>,
    pub drag: Option<Vec<PathBuf>>,
    pub menu: Option<Action>,
    /// Right-click with the system menu enabled: show it for these files.
    pub shell_menu: Option<Vec<PathBuf>>,
    pub path_has_focus: bool,
}

impl Panel {
    pub fn new(dir: PathBuf, vis: Visibility, sort: SortKey, ascending: bool) -> Self {
        Self::at(Location::Local(dir), vis, sort, ascending)
    }

    /// A panel showing `loc` (e.g. a new tab cloned from another panel).
    pub fn at(loc: Location, vis: Visibility, sort: SortKey, ascending: bool) -> Self {
        let mut p = Panel {
            path_text: loc.display(),
            loc: loc.clone(),
            rows: Vec::new(),
            cursor: 0,
            error: None,
            focus_path: false,
            sort,
            ascending,
            anchor: 0,
            key_repeat: false,
            mark_stuck: false,
            scroll_to_cursor: true,
            dir_mtime: None,
            page_rows: 20,
            quick: None,
            quick_filter: true,
            all_rows: None,
            hover_suppressed: false,
            col_widths: None,
            drive_menu: None,
            view: PanelView::Details,
            grid_cols: 1,
            grid_offset: 0.0,
            fetch_online: false,
            volume: VolumeStatus::default(),
        };
        p.go(loc, vis, None);
        p
    }

    /// Short name for a tab: the folder name (or drive / host).
    pub fn tab_label(&self) -> String {
        let label = match &self.loc {
            Location::Local(d) => d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.display().to_string()),
            Location::Archive { file, inner, .. } => {
                if inner.is_empty() {
                    file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                } else {
                    remote::file_name(inner).to_owned()
                }
            }
            Location::Remote { fs, path } => match remote::parent(path) {
                Some(_) => remote::file_name(path).to_owned(),
                None => fs.info().host.clone(),
            },
            Location::List { .. } => "Found files".to_owned(),
        };
        if label.chars().count() > 24 {
            format!("{}…", label.chars().take(23).collect::<String>())
        } else {
            label
        }
    }

    /// How this location is stored as a favorite (and re-opened via the path bar).
    pub fn favorite_text(&self) -> String {
        match &self.loc {
            Location::Local(d) => d.display().to_string(),
            Location::Archive { file, .. } => file.display().to_string(),
            Location::Remote { .. } => self.loc.display(),
            Location::List { base, .. } => base.display().to_string(),
        }
    }

    // ---- loading and navigation ----

    /// Show `loc`; on failure keep the old listing and set `error`.
    /// `focus` = name to put the cursor on.
    pub fn go(&mut self, loc: Location, vis: Visibility, focus: Option<&str>) {
        let moved = loc.display() != self.loc.display();
        match self.load(loc, vis) {
            Ok(()) => {
                if moved {
                    self.fetch_online = false; // approval is per folder
                }
                self.cursor = focus.and_then(|n| self.index_of(n)).unwrap_or(0);
                self.anchor = self.cursor;
                self.quick = None;
            }
            Err(e) => self.error = Some(e),
        }
        self.path_text = self.loc.display();
    }

    pub fn navigate(&mut self, dir: &Path, vis: Visibility, focus: Option<&str>) {
        self.go(Location::Local(dir.to_path_buf()), vis, focus);
    }

    /// Open an archive file as a folder.
    pub fn open_archive(&mut self, file: &Path, vis: Visibility) {
        match archive::read_index(file) {
            Ok(index) => self.go(
                Location::Archive { file: file.to_path_buf(), inner: String::new(), index: Arc::new(index) },
                vis,
                None,
            ),
            Err(e) => self.error = Some(format!("{}: {e}", file.display())),
        }
    }

    fn load(&mut self, loc: Location, vis: Visibility) -> Result<(), String> {
        let mut entries = match &loc {
            Location::Local(dir) => listing::list_dir(dir, vis).map_err(|e| format!("{}: {e}", dir.display()))?,
            Location::Archive { index, inner, .. } => archive::children(index, inner),
            Location::Remote { fs, path } => fs.list(path).map_err(|e| format!("{path}: {e}"))?,
            // Read again each time: deleted or moved items drop out.
            Location::List { paths, base, .. } => paths
                .iter()
                .filter_map(|p| {
                    let name = p.strip_prefix(base).ok().filter(|r| !r.as_os_str().is_empty()).unwrap_or(p);
                    listing::entry_at(p, name.display().to_string())
                })
                .collect(),
        };
        entries.retain(|e| vis.shows(e));
        listing::sort_entries(&mut entries, self.sort, self.ascending);
        self.dir_mtime = loc.local_dir().and_then(|d| fs::metadata(d).and_then(|m| m.modified()).ok());
        self.all_rows = None;
        self.rows.clear();
        if loc.has_parent() {
            self.rows.push(Row {
                entry: Entry {
                    name: "..".to_owned(),
                    path: PathBuf::new(),
                    is_dir: true,
                    is_symlink: false,
                    hidden: false,
                    system: false,
                    online: false,
                    size: 0,
                    modified: None,
                },
                parent: true,
                marked: false,
            });
        }
        self.rows.extend(entries.into_iter().map(|entry| Row { entry, parent: false, marked: false }));
        self.loc = loc;
        self.error = None;
        self.scroll_to_cursor = true;
        Ok(())
    }

    /// Go to the parent folder (leaving an archive at its root).
    pub fn go_up(&mut self, vis: Visibility) {
        let target = match &self.loc {
            Location::Local(d) => d.parent().map(|p| {
                (Location::Local(p.to_path_buf()), d.file_name().map(|n| n.to_string_lossy().into_owned()))
            }),
            Location::Archive { file, inner, index } => {
                if inner.is_empty() {
                    file.parent().map(|p| {
                        (Location::Local(p.to_path_buf()), file.file_name().map(|n| n.to_string_lossy().into_owned()))
                    })
                } else {
                    let (up, name) = match inner.rfind('/') {
                        Some(i) => (inner[..i].to_owned(), inner[i + 1..].to_owned()),
                        None => (String::new(), inner.clone()),
                    };
                    Some((Location::Archive { file: file.clone(), inner: up, index: index.clone() }, Some(name)))
                }
            }
            Location::Remote { fs, path } => remote::parent(path).map(|p| {
                (Location::Remote { fs: fs.clone(), path: p }, Some(remote::file_name(path).to_owned()))
            }),
            Location::List { base, .. } => Some((Location::Local(base.clone()), None)),
        };
        if let Some((loc, focus)) = target {
            self.go(loc, vis, focus.as_deref());
        }
    }

    /// Enter the row: folders and archives are navigated into; files are
    /// returned for the app to open. Zip-based documents (.xlsx, .docx, .jar…)
    /// are opened as files unless `inside` (Ctrl+PgDn) asks to browse them.
    pub fn open_row(&mut self, i: usize, vis: Visibility, inside: bool) -> Opened {
        let Some(r) = self.rows.get(i) else { return Opened::Nothing };
        if r.parent {
            self.go_up(vis);
            return Opened::Nothing;
        }
        let e = r.entry.clone();
        match self.loc.clone() {
            Location::Local(_) | Location::List { .. } => {
                if e.is_dir {
                    self.navigate(&e.path, vis, None);
                } else if let Some(dir) = shortcut_to_folder(&e.path) {
                    // A Windows shortcut (.lnk) to a folder: go there.
                    self.navigate(&dir, vis, None);
                } else if archive::is_plain_archive(&e.path) || (inside && archive::kind_of(&e.path).is_some()) {
                    self.open_archive(&e.path, vis);
                } else {
                    return Opened::LocalFile(e.path);
                }
            }
            Location::Archive { file, index, .. } => {
                let member = e.path.to_string_lossy().into_owned();
                if e.is_dir {
                    self.go(Location::Archive { file, inner: member, index }, vis, None);
                } else {
                    return Opened::ArchiveMember { archive: file, member };
                }
            }
            Location::Remote { fs, .. } => {
                let path = e.path.to_string_lossy().into_owned();
                if e.is_dir {
                    self.go(Location::Remote { fs, path }, vis, None);
                } else {
                    return Opened::RemoteFile { fs, path };
                }
            }
        }
        Opened::Nothing
    }

    /// Reload, keeping the cursor and marks by name.
    pub fn refresh(&mut self, vis: Visibility) {
        self.unfilter();
        self.refresh_all_rows(vis);
        self.refilter();
    }

    fn refresh_all_rows(&mut self, vis: Visibility) {
        let cursor_name = self.rows.get(self.cursor).map(|r| r.entry.name.clone());
        let old_cursor = self.cursor;
        let marked: HashSet<String> = self.rows.iter().filter(|r| r.marked).map(|r| r.entry.name.clone()).collect();
        let mut loc = self.loc.clone();
        if let Location::Archive { file, index, .. } = &mut loc {
            match archive::read_index(file) {
                Ok(i) => *index = Arc::new(i),
                Err(_) => {
                    // Archive gone or unreadable: back to its folder.
                    if let Some(dir) = file.parent().map(Path::to_path_buf) {
                        self.navigate(&dir, vis, None);
                    }
                    return;
                }
            }
        }
        if let Err(e) = self.load(loc, vis) {
            // A local folder may be gone: go to the nearest existing ancestor.
            if let Location::Local(dir) = &self.loc {
                if let Some(up) = dir.ancestors().skip(1).find(|a| a.is_dir()).map(Path::to_path_buf) {
                    self.navigate(&up, vis, None);
                    return;
                }
            }
            self.error = Some(e);
            return;
        }
        for r in &mut self.rows {
            r.marked = marked.contains(&r.entry.name);
        }
        self.cursor = cursor_name
            .and_then(|n| self.index_of(&n))
            .unwrap_or(old_cursor.min(self.rows.len().saturating_sub(1)));
        self.path_text = self.loc.display();
    }

    /// Has the (local) folder changed on disk since it was loaded?
    pub fn changed_on_disk(&self) -> bool {
        match &self.loc {
            Location::Local(d) => fs::metadata(d).and_then(|m| m.modified()).ok() != self.dir_mtime,
            _ => false,
        }
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.rows.iter().position(|r| !r.parent && r.entry.name == name)
    }

    pub fn set_cursor_by_name(&mut self, name: &str) {
        if let Some(i) = self.index_of(name) {
            self.cursor = i;
            self.scroll_to_cursor = true;
        }
    }

    fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.ascending = !self.ascending;
        } else {
            self.sort = key;
            self.ascending = true;
        }
        self.unfilter();
        let cursor_name = self.rows.get(self.cursor).map(|r| r.entry.name.clone());
        let start = usize::from(self.rows.first().is_some_and(|r| r.parent));
        let (sort, asc) = (self.sort, self.ascending);
        self.rows[start..].sort_by(|a, b| listing::compare(&a.entry, &b.entry, sort, asc));
        if let Some(n) = cursor_name {
            self.set_cursor_by_name(&n);
        }
        self.refilter();
    }

    // ---- cursor and marks ----

    /// Scroll the cursor into view on the next frame (e.g. after a view change).
    pub fn reveal_cursor(&mut self) {
        self.scroll_to_cursor = true;
    }

    pub fn cursor_entry(&self) -> Option<&Row> {
        self.rows.get(self.cursor)
    }

    pub fn move_cursor(&mut self, mv: CursorMove, select: bool) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let page = self.page_rows.max(1);
        let cur = self.cursor;
        // In the grid, ↑/↓ go a whole row; the last row may be partly filled.
        let step = if self.view == PanelView::Thumbnails { self.grid_cols.max(1) } else { 1 };
        let new = match mv {
            CursorMove::Up => cur.checked_sub(step).unwrap_or(cur),
            CursorMove::Down if cur + step <= last => cur + step,
            CursorMove::Down if step > 1 => {
                // Below is the partly filled last row: go to its last item, if
                // it is in a lower row at all.
                if cur / step < last / step { last } else { cur }
            }
            CursorMove::Down => cur,
            CursorMove::Left => cur.saturating_sub(1),
            CursorMove::Right => (cur + 1).min(last),
            CursorMove::PageUp => cur.saturating_sub(page),
            CursorMove::PageDown => (cur + page).min(last),
            CursorMove::Home => 0,
            CursorMove::End => last,
        };
        if select && !(self.key_repeat && self.mark_stuck && new == cur) {
            // Mark the rows passed over (Shift+Down marks the current row and
            // moves), or unmark them if the current row is already marked.
            let inclusive = matches!(mv, CursorMove::Home | CursorMove::End) || new == cur;
            let (lo, hi) = if new >= cur { (cur, new) } else { (new, cur) };
            // (".." can't be marked: the row after it decides.)
            let first = if self.rows[cur].parent { (cur + 1).min(hi) } else { cur };
            let on = !self.rows[first].marked;
            for i in lo..=hi {
                if inclusive || i != new {
                    self.set_mark(i, on);
                }
            }
        }
        self.mark_stuck = select && new == cur;
        self.cursor = new;
        self.anchor = new;
        self.scroll_to_cursor = true;
        self.hover_suppressed = true;
    }

    fn set_mark(&mut self, i: usize, on: bool) {
        if let Some(r) = self.rows.get_mut(i) {
            if !r.parent {
                r.marked = on;
            }
        }
    }

    /// Space (or Insert, with `advance`: also go to the next item).
    pub fn toggle_mark(&mut self, advance: bool) {
        let i = self.cursor;
        if advance && self.key_repeat && self.mark_stuck {
            return;
        }
        if let Some(r) = self.rows.get(i) {
            let on = !r.marked;
            self.set_mark(i, on);
        }
        if advance {
            self.move_cursor(CursorMove::Right, false); // the next item, in both views
            self.mark_stuck = self.cursor == i;
        }
    }

    pub fn mark_all(&mut self, on: bool) {
        for r in self.rows.iter_mut().filter(|r| !r.parent) {
            r.marked = on;
        }
    }

    pub fn invert_marks(&mut self) {
        for r in self.rows.iter_mut().filter(|r| !r.parent) {
            r.marked = !r.marked;
        }
    }

    fn click(&mut self, i: usize, m: egui::Modifiers) {
        if m.command {
            if let Some(r) = self.rows.get(i) {
                let on = !r.marked;
                self.set_mark(i, on);
            }
        } else if m.shift {
            let (lo, hi) = if i >= self.anchor { (self.anchor, i) } else { (i, self.anchor) };
            // Shift+click on a marked item unmarks the range.
            let on = self.rows.get(i).is_some_and(|r| r.parent || !r.marked);
            for k in lo..=hi {
                self.set_mark(k, on);
            }
        }
        self.cursor = i;
        if !m.shift {
            self.anchor = i;
        }
    }

    /// Items an operation applies to: the marked ones, else the cursor row.
    /// Local: file paths; archive: member paths; remote: remote paths.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let marked: Vec<PathBuf> = self.rows.iter().filter(|r| r.marked).map(|r| r.entry.path.clone()).collect();
        if !marked.is_empty() {
            return marked;
        }
        match self.rows.get(self.cursor) {
            Some(r) if !r.parent => vec![r.entry.path.clone()],
            _ => Vec::new(),
        }
    }

    /// `selected_paths` as strings (for archive members and remote paths).
    pub fn selected_strings(&self) -> Vec<String> {
        self.selected_paths().iter().map(|p| p.to_string_lossy().into_owned()).collect()
    }

    fn drag_paths(&self, i: usize) -> Vec<PathBuf> {
        if !self.loc.is_local_files() {
            return Vec::new(); // only real files can be dragged to other apps
        }
        match self.rows.get(i) {
            Some(r) if r.marked => self.selected_paths(),
            Some(r) if !r.parent => vec![r.entry.path.clone()],
            _ => Vec::new(),
        }
    }

    /// Quick search: add `ch` and jump to the first name starting with the
    /// text (or, when it starts with ".", the first such extension).
    /// Characters that match nothing are rejected (returns false).
    pub fn quick_push(&mut self, ch: char) -> bool {
        let mut text = self.quick.clone().unwrap_or_default();
        text.extend(ch.to_lowercase());
        let all = self.all_rows.as_ref().unwrap_or(&self.rows);
        if quick_hits(all, &text).is_empty() {
            self.quick.get_or_insert_with(String::new); // keep the box open
            return false;
        }
        self.quick = Some(text);
        self.show_quick_hits();
        true
    }

    /// Quick search: remove the last character (closes when empty).
    pub fn quick_backspace(&mut self) {
        let Some(mut text) = self.quick.clone() else { return };
        text.pop();
        if text.is_empty() {
            self.quick_close();
        } else {
            self.quick = Some(text);
            self.show_quick_hits();
        }
    }

    /// Close the quick search box; hidden rows come back, the cursor stays
    /// on its item.
    pub fn quick_close(&mut self) {
        self.quick = None;
        self.unfilter();
    }

    /// Rows are hidden by the quick search filter now.
    pub fn quick_filtering(&self) -> bool {
        self.all_rows.is_some()
    }

    /// After the quick search text changed: hide the other rows (filter on)
    /// or jump to the first match.
    fn show_quick_hits(&mut self) {
        if self.quick_filter {
            self.refilter();
            self.jump(0);
        } else if let Some(i) = self.quick.as_deref().and_then(|t| quick_hits(&self.rows, t).first().copied()) {
            self.jump(i);
        }
    }

    /// Show only the rows matching the quick search text (when the filter is
    /// on and the box is open), from all rows.
    fn refilter(&mut self) {
        self.unfilter();
        let Some(text) = self.quick.clone().filter(|t| !t.is_empty() && self.quick_filter) else { return };
        let hits = quick_hits(&self.rows, &text);
        if hits.is_empty() {
            return;
        }
        let cursor_name = self.rows.get(self.cursor).map(|r| r.entry.name.clone());
        let shown: Vec<Row> = hits.iter().map(|&i| self.rows[i].clone()).collect();
        self.all_rows = Some(std::mem::replace(&mut self.rows, shown));
        self.cursor = cursor_name.and_then(|n| self.index_of(&n)).unwrap_or(0);
        self.anchor = self.cursor;
        self.scroll_to_cursor = true;
    }

    /// Bring back the rows hidden by the quick search filter, with the marks
    /// made meanwhile; the cursor stays on its item.
    fn unfilter(&mut self) {
        let Some(mut all) = self.all_rows.take() else { return };
        let marks: HashMap<String, bool> = self.rows.iter().map(|r| (r.entry.name.clone(), r.marked)).collect();
        for r in all.iter_mut().filter(|r| !r.parent) {
            if let Some(&m) = marks.get(&r.entry.name) {
                r.marked = m;
            }
        }
        let cursor_name = self.rows.get(self.cursor).map(|r| r.entry.name.clone());
        self.rows = all;
        self.cursor = cursor_name.and_then(|n| self.index_of(&n)).unwrap_or(0);
        self.anchor = self.cursor;
        self.scroll_to_cursor = true;
    }

    fn jump(&mut self, i: usize) {
        let i = i.min(self.rows.len().saturating_sub(1));
        self.cursor = i;
        self.anchor = i;
        self.scroll_to_cursor = true;
        self.hover_suppressed = true;
    }

    /// Name under the cursor (for inserting into the command line).
    pub fn cursor_name(&self) -> Option<String> {
        self.rows.get(self.cursor).filter(|r| !r.parent).map(|r| r.entry.name.clone())
    }

    /// Full path of the item under the cursor (for the command line): a local
    /// path, "archive/member" inside archives, the remote path on servers.
    pub fn cursor_full_path(&self) -> Option<String> {
        let r = self.rows.get(self.cursor).filter(|r| !r.parent)?;
        Some(match &self.loc {
            Location::Local(_) | Location::List { .. } => r.entry.path.display().to_string(),
            Location::Archive { file, .. } => {
                let sep = std::path::MAIN_SEPARATOR.to_string();
                format!("{}{sep}{}", file.display(), r.entry.path.to_string_lossy().replace('/', &sep))
            }
            Location::Remote { .. } => r.entry.path.to_string_lossy().into_owned(),
        })
    }

    /// The line under the list: counts and sizes, of the marked items when
    /// there are any. Folders whose size was counted (Space) are included.
    pub fn summary(&self, sizes: &DirSizes) -> String {
        let local_loc = self.loc.is_local_files();
        // (total, stored locally, still counting) of one item.
        let size_of = |r: &Row| -> (u64, u64, bool) {
            if r.entry.is_dir {
                match sizes.get(&r.entry.path).filter(|_| local_loc) {
                    Some(s) => (s.total, s.local, !s.done),
                    None => (0, 0, false),
                }
            } else if r.entry.online {
                (r.entry.size, 0, false)
            } else {
                (r.entry.size, r.entry.size, false)
            }
        };
        let sum = |rows: &mut dyn Iterator<Item = &Row>| {
            rows.map(size_of).fold((0u64, 0u64, false), |(t, l, c), (t2, l2, c2)| (t + t2, l + l2, c || c2))
        };
        let size_text = |(total, local, counting): (u64, u64, bool)| {
            let mut s = format_size(total);
            if local != total {
                s += &format!(" ({} local)", format_size(local));
            }
            if counting {
                s += "…";
            }
            s
        };
        let items = || self.rows.iter().filter(|r| !r.parent);
        let n_files = items().filter(|r| !r.entry.is_dir).count();
        let n_dirs = items().filter(|r| r.entry.is_dir).count();
        let all = sum(&mut items());
        let marked = items().filter(|r| r.marked).count();
        if marked == 0 {
            format!("{n_files} file(s), {n_dirs} folder(s), {}", size_text(all))
        } else {
            let marked_size = sum(&mut items().filter(|r| r.marked));
            format!("{marked} of {} item(s) marked, {} of {}", n_files + n_dirs, size_text(marked_size), size_text(all))
        }
    }

    // ---- drive dropdown ----

    /// The root holding the current folder: the longest matching drive or
    /// mount point; the home entry ("~") only when nothing else matches.
    pub fn current_root(&self, roots: &[(String, PathBuf)]) -> Option<usize> {
        let dir = self.loc.local_anchor()?;
        let key = |p: &Path| {
            let s = p.to_string_lossy().into_owned();
            if cfg!(windows) {
                s.to_lowercase().replace('/', "\\")
            } else {
                s
            }
        };
        let d = key(&dir);
        let best = |home: bool| {
            roots
                .iter()
                .enumerate()
                .filter(|(_, (l, p))| (l == "~") == home && Path::new(&d).starts_with(key(p)))
                .max_by_key(|(_, (_, p))| p.as_os_str().len())
                .map(|(i, _)| i)
        };
        best(false).or_else(|| best(true))
    }

    /// Open the drive dropdown with the current drive selected.
    pub fn open_drive_menu(&mut self, roots: &[(String, PathBuf)]) {
        let sel = self.current_root(roots).unwrap_or(0);
        let info = roots.iter().map(|(_, p)| volume_info(p)).collect();
        self.drive_menu = Some(DriveMenu { sel, info });
    }

    /// The open dropdown below `button`: ↑/↓ + Enter, or the drive letter,
    /// or a click picks a root; Esc or a click elsewhere closes it.
    fn drive_popup(&mut self, ui: &mut egui::Ui, button: &egui::Response, roots: &[(String, PathBuf)], out: &mut PanelOutput) {
        let Some(menu) = &mut self.drive_menu else { return };
        if roots.is_empty() {
            self.drive_menu = None;
            return;
        }
        use egui::{Key, Modifiers};
        let (up, down, home, end, enter, esc, typed) = ui.input_mut(|i| {
            let typed: String = i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }).collect();
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Home),
                i.consume_key(Modifiers::NONE, Key::End),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
                typed,
            )
        });
        let last = roots.len() - 1;
        if down {
            menu.sel = (menu.sel + 1).min(last);
        }
        if up {
            menu.sel = menu.sel.saturating_sub(1);
        }
        if home {
            menu.sel = 0;
        }
        if end {
            menu.sel = last;
        }
        let mut pick = enter.then_some(menu.sel);
        // Typing a drive letter picks that drive right away.
        if let Some(ch) = typed.chars().next().filter(|c| c.is_alphanumeric()) {
            let ch = ch.to_lowercase().to_string();
            if let Some(i) = roots.iter().position(|(l, _)| l.to_lowercase().starts_with(&ch)) {
                pick = Some(i);
            }
        }

        let area = egui::Area::new(button.id.with("drives"))
            .order(egui::Order::Foreground)
            .fixed_pos(button.rect.left_bottom() + egui::vec2(0.0, 2.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(300.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (k, (label, path)) in roots.iter().enumerate() {
                        let info = menu.info.get(k).cloned().unwrap_or_default();
                        let selected = k == menu.sel;
                        let v = ui.visuals();
                        let (fg, weak, fill) = if selected {
                            let c = v.selection.stroke.color;
                            (c, c.gamma_multiply(0.8), v.selection.bg_fill)
                        } else {
                            (v.strong_text_color(), v.weak_text_color(), egui::Color32::TRANSPARENT)
                        };
                        let name = if label == "~" { "Home folder".to_owned() } else { volume_name(&info) };
                        let space = match (info.free, info.total) {
                            (Some(f), Some(t)) if t > 0 => format!("{} free of {}", format_size_precise(f), format_size_precise(t)),
                            _ => String::new(),
                        };
                        let r = egui::Frame::new()
                            .fill(fill)
                            .corner_radius(3.0)
                            .inner_margin(egui::Margin::symmetric(6, 3))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.add(egui::Label::new(RichText::new(format!("{label:<3}")).monospace().color(fg)).selectable(false));
                                    ui.add(egui::Label::new(RichText::new(name).color(fg)).selectable(false).truncate());
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        ui.add(egui::Label::new(RichText::new(space).small().color(weak)).selectable(false));
                                    });
                                });
                            })
                            .response
                            .interact(Sense::click())
                            .on_hover_text(path.display().to_string());
                        if r.clicked() {
                            pick = Some(k);
                        }
                    }
                });
            });

        let clicked_elsewhere = ui.input(|i| i.pointer.any_pressed())
            && !area.response.contains_pointer()
            && !button.contains_pointer();
        if let Some(k) = pick {
            out.navigate = Some(roots[k].1.clone());
            out.drive = Some(k);
            self.drive_menu = None;
        } else if esc || clicked_elsewhere {
            self.drive_menu = None;
        }
    }

    // ---- rendering ----

    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        active: bool,
        roots: &[(String, PathBuf)],
        opts: &mut RenderOpts<'_>,
    ) -> PanelOutput {
        let mut out = PanelOutput::default();
        let stroke = if active { ui.visuals().selection.stroke } else { ui.visuals().widgets.noninteractive.bg_stroke };
        egui::Frame::group(ui.style()).stroke(stroke).show(ui, |ui| {
            ui.set_min_size(ui.available_size());

            // "Ask" mode: online files here that would need a download for
            // their thumbnails get a button at the end of the path row.
            let online_count = if self.view == PanelView::Thumbnails
                && opts.online == OnlineFiles::Ask
                && !self.fetch_online
                && self.loc.is_local_files()
            {
                self.rows.iter().filter(|r| r.entry.online && opts.thumbs.supports(&r.entry)).count()
            } else {
                0
            };
            let mut fetch_clicked = false;
            let (drive_btn, resp) = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let label = match (&self.loc, self.current_root(roots)) {
                        (Location::Remote { .. }, _) => "🌐".to_owned(),
                        (_, Some(i)) => roots[i].0.clone(),
                        _ => "…".to_owned(),
                    };
                    // "C:" plus a drawn ▾ (no font glyph needed).
                    let btn = ui
                        .add(egui::Button::new(RichText::new(format!("{label}   ")).monospace()).selected(self.drive_menu.is_some()))
                        .on_hover_text(if cfg!(windows) { "Drives (Alt+F1 left, Alt+F2 right)" } else { "Places (Alt+F1 left, Alt+F2 right)" });
                    let c = btn.rect.right_center() - egui::vec2(9.0, -1.0);
                    let color = ui.visuals().widgets.style(&btn).fg_stroke.color;
                    ui.painter().add(egui::Shape::convex_polygon(
                        vec![c + egui::vec2(-4.0, -2.5), c + egui::vec2(4.0, -2.5), c + egui::vec2(0.0, 2.5)],
                        color,
                        egui::Stroke::NONE,
                    ));
                    // The volume's label and space: "[Data] 120 GB free of 1 TB".
                    let anchor = self.loc.local_anchor();
                    if let Some(info) = self.volume.get(ui.ctx(), anchor.as_deref()) {
                        let name = volume_name(info);
                        let mut text = if name.is_empty() { String::new() } else { format!("[{name}] ") };
                        let mut hover = String::new();
                        if let (Some(f), Some(t)) = (info.free, info.total) {
                            if t > 0 {
                                text += &format!("{} free of {}", format_size_precise(f), format_size_precise(t));
                                hover = format!(
                                    "Free: {} bytes\nTotal: {} bytes ({}% free)",
                                    format_bytes_exact(f),
                                    format_bytes_exact(t),
                                    f * 100 / t
                                );
                            }
                        }
                        let text = text.trim_end().to_owned();
                        if !text.is_empty() {
                            let size = egui::TextStyle::Monospace.resolve(ui.style()).size; // as the path box
                            let r = ui.add(egui::Label::new(RichText::new(text).size(size).weak()).selectable(false));
                            if !hover.is_empty() {
                                r.on_hover_text(hover);
                            }
                        }
                    }
                    let fetch_w = 32.0;
                    let path_w = ui.available_width() - if online_count > 0 { fetch_w + 4.0 } else { 0.0 };
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.path_text).desired_width(path_w).font(egui::TextStyle::Monospace),
                    );
                    if online_count > 0 {
                        // Cloud with a down arrow: download this folder's online files.
                        let b = ui
                            .add(egui::Button::new("").min_size(egui::vec2(fetch_w, ui.spacing().interact_size.y)))
                            .on_hover_text(format!(
                                "{online_count} file(s) here are online only (not downloaded).\n\
                                 Click to download them to show their thumbnails."
                            ));
                        let fg = ui.visuals().widgets.style(&b).fg_stroke.color;
                        crate::icons::paint_cloud(ui.painter(), b.rect.center(), 20.0, fg, Some(ui.visuals().panel_fill));
                        if b.clicked() {
                            fetch_clicked = true;
                        }
                    }
                    (btn, resp)
                })
                .inner;
            if fetch_clicked {
                self.fetch_online = true;
            }
            if drive_btn.clicked() {
                if self.drive_menu.is_some() {
                    self.drive_menu = None;
                } else {
                    self.open_drive_menu(roots);
                }
            }
            self.drive_popup(ui, &drive_btn, roots, &mut out);
            if std::mem::take(&mut self.focus_path) {
                resp.request_focus();
            }
            out.path_has_focus = resp.has_focus();
            if resp.lost_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    out.path_entered = Some(self.path_text.trim().to_owned());
                }
                self.path_text = self.loc.display();
            }

            match &self.loc {
                Location::Remote { fs, .. } if fs.info().protocol == Protocol::Ftp => {
                    ui.colored_label(ui.visuals().warn_fg_color, "⚠ FTP is unencrypted (password and files are sent in clear text)");
                }
                Location::Archive { .. } => {
                    ui.weak("Archive (read-only): F5 extracts, Backspace at the top leaves it");
                }
                _ => {}
            }
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }

            // The table's height is without its header row (the grid has
            // none); below it, room for the summary line or the (framed)
            // quick search box, which is a row tall.
            let line_h = ui.text_style_height(&egui::TextStyle::Body) + 4.0 + ui.spacing().item_spacing.y;
            let (header_h, footer_h) = (line_h, line_h);
            let table_h = (ui.available_height() - header_h - footer_h).max(60.0);
            match self.view {
                // In its own area: the column dividers reach the bottom of
                // the area, and would go through the summary line otherwise.
                PanelView::Details => {
                    let size = egui::vec2(ui.available_width(), header_h + table_h);
                    ui.allocate_ui(size, |ui| self.table(ui, active, table_h, &mut out, opts));
                }
                PanelView::Thumbnails => self.grid(ui, active, table_h + header_h, &mut out, opts),
            }
            match &self.quick {
                Some(text) if active => {
                    // One line as tall as the summary it replaces. The magnifier
                    // and the cursor are drawn (an emoji glyph sits off-center).
                    let (fg, bg) = (ui.visuals().selection.stroke.color, ui.visuals().selection.bg_fill);
                    let font = egui::TextStyle::Monospace.resolve(ui.style());
                    let galley = ui.painter().layout_no_wrap(text.clone(), font, fg);
                    let h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
                    let (pad, icon_w) = (6.0, h);
                    let w = (pad + icon_w + galley.size().x + 3.0 + pad).min(ui.available_width());
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
                    let painter = ui.painter().with_clip_rect(rect);
                    painter.rect_filled(rect, 3.0, bg);
                    let stroke = egui::Stroke::new(1.5, fg);
                    let r = h * 0.2;
                    let c = egui::pos2(rect.left() + pad + r + 1.0, rect.center().y - r * 0.35);
                    painter.circle_stroke(c, r, stroke);
                    let d = egui::vec2(r, r) * std::f32::consts::FRAC_1_SQRT_2;
                    painter.line_segment([c + d, c + d * 2.3], egui::Stroke::new(2.0, fg));
                    let text_pos = egui::pos2(rect.left() + pad + icon_w, rect.center().y - galley.size().y / 2.0);
                    let cursor_x = text_pos.x + galley.size().x + 1.5;
                    painter.galley(text_pos, galley, fg);
                    // A blinking caret like a text field's (a steady line looks
                    // like a letter): shown right after each keystroke, then on
                    // and off; none if blinking is switched off in the style.
                    let cursor = ui.visuals().text_cursor.clone();
                    if cursor.blink {
                        let now = ui.input(|i| i.time);
                        let id = ui.scope_id().with("uncmd-quick-caret");
                        let since = match ui.data(|d| d.get_temp::<(String, f64)>(id)) {
                            Some((t, since)) if t == *text => since,
                            _ => {
                                ui.data_mut(|d| d.insert_temp(id, (text.clone(), now)));
                                now
                            }
                        };
                        let (on, off) = (cursor.on_duration as f64, cursor.off_duration as f64);
                        let phase = (now - since) % (on + off);
                        if phase < on {
                            painter.line_segment(
                                [egui::pos2(cursor_x, rect.top() + 4.0), egui::pos2(cursor_x, rect.bottom() - 4.0)],
                                egui::Stroke::new(1.0, fg),
                            );
                        }
                        let next = if phase < on { on - phase } else { on + off - phase };
                        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(next));
                    }
                }
                _ => {
                    ui.add(egui::Label::new(self.summary(opts.sizes)).truncate());
                }
            }
        });
        out
    }

    fn table(&mut self, ui: &mut egui::Ui, active: bool, height: f32, out: &mut PanelOutput, opts: &mut RenderOpts<'_>) {
        let local = self.loc.is_local_files();
        let shell_menu = opts.shell_menu && local;
        let show_icons = opts.show_icons;
        let icons = &mut *opts.icons;
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        self.page_rows = ((height / row_h) as usize).saturating_sub(2).max(1);
        let marked_color = ui.visuals().error_fg_color;
        let dir_color = ui.visuals().strong_text_color();
        let hidden_color = ui.visuals().weak_text_color();

        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.hover_suppressed = false; // the mouse moved: hover highlight is back
        }
        // The columns always fit in the panel: a column can only grow into
        // the free space (shrink another one first), and when the panel gets
        // narrower they shrink, Name first. (Nothing is drawn outside the
        // panel even when it is too narrow for all columns.)
        let clip = ui.clip_rect();
        ui.shrink_clip_rect(ui.max_rect());
        let avail = ui.available_rect_before_wrap().width() - ui.spacing().scroll.allocated_width();
        let ranges = fit_columns(self.col_widths, avail, ui.spacing().item_spacing.x);
        let mut builder = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(Align::Center))
            .column(Column::remainder().range(ranges[0]).clip(true))
            .column(Column::initial(COLUMNS[1].1).range(ranges[1]).clip(true))
            .column(Column::initial(COLUMNS[2].1).range(ranges[2]).clip(true))
            .column(Column::initial(COLUMNS[3].1).range(ranges[3]).clip(true))
            .min_scrolled_height(0.0)
            .max_scroll_height(height)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_cursor) {
            builder = builder.scroll_to_row(self.cursor, None);
        }

        let no_hover = self.hover_suppressed;
        let sizes = opts.sizes;
        let (sort, asc, cursor) = (self.sort, self.ascending, self.cursor);
        let rows = &self.rows;
        let mut sort_click = None;
        let mut widths = None;
        let mut clicked = None;
        let mut double_clicked = None;
        let mut drag_started = None;
        let mut right_clicked = None;
        let mut menu = None;

        builder
            .header(row_h, |mut header| {
                for (key, label) in
                    [(SortKey::Name, "Name"), (SortKey::Ext, "Ext"), (SortKey::Size, "Size"), (SortKey::Modified, "Date")]
                {
                    header.col(|ui| {
                        let text = if key == sort {
                            format!("{label} {}", if asc { "▲" } else { "▼" })
                        } else {
                            label.to_owned()
                        };
                        // The whole header cell is clickable, not just its text.
                        let cell = ui.max_rect();
                        let r = ui.interact(cell, ui.scope_id().with(("sort", label)), Sense::click());
                        if r.hovered() {
                            ui.painter().rect_filled(cell, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                        }
                        ui.add(egui::Label::new(RichText::new(text).strong()).selectable(false).sense(Sense::hover()));
                        if r.clicked() {
                            sort_click = Some(key);
                        }
                    });
                }
            })
            .body(|body| {
                if let Ok(w) = <[f32; 4]>::try_from(body.widths()) {
                    widths = Some(w);
                }
                body.rows(row_h, rows.len(), |mut row| {
                    let i = row.index();
                    let r = &rows[i];
                    row.set_selected(active && i == cursor);
                    if no_hover {
                        row.set_hovered(false);
                    }
                    let color = if r.marked {
                        Some(marked_color)
                    } else if r.entry.hidden || r.entry.system {
                        Some(hidden_color)
                    } else if r.entry.is_dir {
                        Some(dir_color)
                    } else {
                        None
                    };
                    let text = |s: String| {
                        let t = RichText::new(s);
                        match color {
                            Some(c) => t.color(c),
                            None => t,
                        }
                    };
                    let cell = |ui: &mut egui::Ui, t: RichText| {
                        ui.add(egui::Label::new(t).selectable(false).truncate());
                    };

                    let e = &r.entry;
                    let dir_size = if local && e.is_dir && !r.parent { sizes.get(&e.path) } else { None };
                    row.col(|ui| {
                        if show_icons {
                            icons.show(ui, e, r.parent, local);
                        }
                        let name = if r.parent {
                            "[..]".to_owned()
                        } else if e.is_dir {
                            format!("[{}]", e.name)
                        } else {
                            e.stem().to_owned()
                        };
                        cell(ui, text(name));
                    });
                    row.col(|ui| cell(ui, text(e.extension().to_owned())));
                    row.col(|ui| {
                        let size = if r.parent {
                            "UP".to_owned()
                        } else if e.is_dir {
                            // Counted with Space / Alt+Shift+Enter: the size instead of <DIR>.
                            match dir_size {
                                Some(s) => size_text(&s),
                                None => "<DIR>".to_owned(),
                            }
                        } else {
                            format_size(e.size)
                        };
                        cell(ui, text(size));
                    });
                    row.col(|ui| cell(ui, text(e.modified.map(format_time).unwrap_or_default())));

                    let resp = row.response();
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    if resp.double_clicked() {
                        double_clicked = Some(i);
                    }
                    if resp.drag_started() {
                        drag_started = Some(i);
                    }
                    if resp.secondary_clicked() {
                        right_clicked = Some(i);
                    }
                    if !r.parent && !e.is_dir {
                        let online = if e.online { "\nOnline only (not downloaded)" } else { "" };
                        resp.clone().on_hover_text(format!("{} bytes{online}", format_bytes_exact(e.size)));
                    } else if let Some(s) = &dir_size {
                        resp.clone().on_hover_text(size_details(s));
                    }
                    if !(shell_menu && !r.parent) {
                        resp.context_menu(|ui| {
                            for &(label, action) in CONTEXT_MENU {
                                if ui.button(label).clicked() {
                                    menu = Some(action);
                                }
                            }
                        });
                    }
                });
            });

        if widths.is_some() {
            self.col_widths = widths;
        }
        ui.set_clip_rect(clip);
        if let Some(k) = sort_click {
            self.set_sort(k);
        }
        let ev = ItemEvents { clicked, double_clicked, drag_started, right_clicked, menu };
        self.apply_item_events(ui, ev, shell_menu, out);
    }

    /// Mouse actions on items, the same for rows and grid cells.
    fn apply_item_events(&mut self, ui: &egui::Ui, ev: ItemEvents, shell_menu: bool, out: &mut PanelOutput) {
        let mods = ui.input(|i| i.modifiers);
        if let Some(i) = ev.right_clicked {
            self.cursor = i;
            if shell_menu && !self.rows[i].parent {
                // The marked items if the clicked one is marked, else just it.
                let paths = if self.rows[i].marked { self.selected_paths() } else { vec![self.rows[i].entry.path.clone()] };
                out.shell_menu = Some(paths);
            }
        }
        if let Some(i) = ev.clicked {
            self.click(i, mods);
        }
        if let Some(i) = ev.double_clicked {
            out.open = Some(i);
        }
        if let Some(i) = ev.drag_started {
            let paths = self.drag_paths(i);
            if !paths.is_empty() {
                out.drag = Some(paths);
            }
        }
        out.menu = ev.menu;
    }

    /// The thumbnail grid: a picture (content thumbnail, else a large icon)
    /// with the name below, for each item.
    fn grid(&mut self, ui: &mut egui::Ui, active: bool, height: f32, out: &mut PanelOutput, opts: &mut RenderOpts<'_>) {
        let local = self.loc.is_local_files();
        let shell_menu = opts.shell_menu && local;
        let thumb = opts.thumb_size.round().max(32.0);
        let px = (thumb * ui.ctx().pixels_per_point()).round() as u32;
        let line_h = ui.text_style_height(&egui::TextStyle::Body);
        let gap = 6.0;
        let cell = egui::vec2(thumb + 2.0 * gap, thumb + 2.0 * line_h + 3.0 * gap);
        let width = ui.available_width();
        let cols = ((width / cell.x) as usize).max(1);
        // Spread the spare width over the columns so the grid fills the panel.
        let cell = egui::vec2((width / cols as f32).floor().max(cell.x.min(width)), cell.y);
        let n = self.rows.len();
        let grid_rows = n.div_ceil(cols);
        let visible_rows = ((height / cell.y) as usize).max(1);
        self.grid_cols = cols;
        self.page_rows = visible_rows * cols;

        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.hover_suppressed = false;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("grid")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_cursor) && n > 0 {
            // Keep the cursor's row in view.
            let top = (self.cursor / cols) as f32 * cell.y;
            let off = if top < self.grid_offset {
                top
            } else if top + cell.y > self.grid_offset + height {
                top + cell.y - height
            } else {
                self.grid_offset
            };
            scroll = scroll.vertical_scroll_offset(off.max(0.0));
        }

        let v = ui.visuals().clone();
        let (cursor, no_hover) = (self.cursor, self.hover_suppressed);
        let rows = &self.rows;
        let icons = &mut *opts.icons;
        let thumbs = &mut *opts.thumbs;
        let sizes = opts.sizes;
        let show_icons = opts.show_icons;
        // May thumbnails read (download) online files?
        let download = match opts.online {
            OnlineFiles::Always => true,
            OnlineFiles::Ask => self.fetch_online,
            OnlineFiles::Never => false,
        };
        let mut ev = ItemEvents::default();
        let output = scroll.show_rows(ui, cell.y, grid_rows, |ui, range| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            for grid_row in range {
                ui.horizontal(|ui| {
                    let first = grid_row * cols;
                    for (i, r) in rows.iter().enumerate().skip(first).take(cols) {
                        let e = &r.entry;
                        let (rect, resp) = ui.allocate_exact_size(cell, Sense::click_and_drag());
                        let selected = active && i == cursor;
                        let hovered = resp.hovered() && !no_hover;
                        let p = ui.painter();
                        let inner = rect.shrink(2.0);
                        if selected {
                            p.rect_filled(inner, 4.0, v.selection.bg_fill);
                        } else if hovered {
                            p.rect_filled(inner, 4.0, v.widgets.hovered.weak_bg_fill);
                        }
                        if r.marked {
                            p.rect_stroke(inner, 4.0, egui::Stroke::new(2.0, v.error_fg_color), egui::StrokeKind::Inside);
                        }
                        // The picture, centered in a square at the top.
                        let pic = egui::Rect::from_center_size(
                            egui::pos2(rect.center().x, rect.top() + gap + thumb / 2.0),
                            egui::vec2(thumb, thumb),
                        );
                        let content = if local && !r.parent { thumbs.content(ui.ctx(), e, px, download) } else { None };
                        if let Some(tex) = content {
                            let size = tex.size_vec2();
                            let scale = (thumb / size.x).min(thumb / size.y);
                            let img = egui::Rect::from_center_size(pic.center(), size * scale);
                            let faded = e.hidden || e.system;
                            let tint = if faded { egui::Color32::from_white_alpha(110) } else { egui::Color32::WHITE };
                            egui::Image::new((tex.id(), img.size())).tint(tint).paint_at(ui, img);
                            ui.painter().rect_stroke(img, 0.0, egui::Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color), egui::StrokeKind::Outside);
                        } else if show_icons || r.parent || e.is_dir {
                            // A large icon, about half the picture size.
                            let icon_side = (thumb * 0.5).round().max(16.0);
                            let icon = egui::Rect::from_center_size(pic.center(), egui::vec2(icon_side, icon_side));
                            #[cfg(windows)]
                            let system = if local && !r.parent {
                                thumbs.icon(ui.ctx(), e, (icon_side * ui.ctx().pixels_per_point()) as u32)
                            } else {
                                None
                            };
                            #[cfg(not(windows))]
                            let system: Option<egui::TextureHandle> = None;
                            icons.paint_large(ui, icon, e, r.parent, system);
                        }
                        if e.online {
                            // Online-only file: a small cloud on the picture's corner.
                            let c = pic.right_bottom() - egui::vec2(11.0, 8.0);
                            ui.painter().circle_filled(c, 10.0, v.extreme_bg_color.gamma_multiply(0.85));
                            crate::icons::paint_cloud(ui.painter(), c, 15.0, egui::Color32::from_rgb(110, 170, 240), None);
                        }
                        // The name: up to two centered lines.
                        let color = if r.marked {
                            v.error_fg_color
                        } else if selected {
                            v.selection.stroke.color
                        } else if e.hidden || e.system {
                            v.weak_text_color()
                        } else if e.is_dir {
                            v.strong_text_color()
                        } else {
                            v.text_color()
                        };
                        let name = if r.parent { "..".to_owned() } else { e.name.clone() };
                        let mut job = egui::text::LayoutJob::simple(
                            name,
                            egui::TextStyle::Body.resolve(ui.style()),
                            color,
                            cell.x - 2.0 * gap,
                        );
                        job.wrap.max_rows = 2;
                        job.wrap.break_anywhere = true;
                        job.halign = Align::Center;
                        let galley = ui.painter().layout_job(job);
                        let text_pos = egui::pos2(rect.center().x, pic.bottom() + gap);
                        ui.painter().galley(text_pos, galley, color);

                        if resp.clicked() {
                            ev.clicked = Some(i);
                        }
                        if resp.double_clicked() {
                            ev.double_clicked = Some(i);
                        }
                        if resp.drag_started() {
                            ev.drag_started = Some(i);
                        }
                        if resp.secondary_clicked() {
                            ev.right_clicked = Some(i);
                        }
                        let tip = if r.parent {
                            String::new()
                        } else if e.is_dir {
                            match sizes.get(&e.path).filter(|_| local) {
                                Some(s) => format!("{}\n{}", e.name, size_details(&s)),
                                None => e.name.clone(),
                            }
                        } else {
                            let date = e.modified.map(format_time).unwrap_or_default();
                            format!("{}\n{} · {date}", e.name, format_size(e.size))
                        };
                        let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
                        if !(shell_menu && !r.parent) {
                            resp.context_menu(|ui| {
                                for &(label, action) in CONTEXT_MENU {
                                    if ui.button(label).clicked() {
                                        ev.menu = Some(action);
                                    }
                                }
                            });
                        }
                    }
                });
            }
        });
        self.grid_offset = output.state.clamped_offset().y;
        self.apply_item_events(ui, ev, shell_menu, out);
    }
}

#[derive(Default)]
struct ItemEvents {
    clicked: Option<usize>,
    double_clicked: Option<usize>,
    drag_started: Option<usize>,
    right_clicked: Option<usize>,
    menu: Option<Action>,
}

fn format_time(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string()
}

/// Name, Ext, Size, Date: the smallest and the initial width (Name takes
/// the rest of the panel at first).
const COLUMNS: [(f32, f32); 4] = [(120.0, 0.0), (30.0, 55.0), (50.0, 125.0), (60.0, 125.0)];

/// Allowed width of each column so that all fit into `avail`: last frame's
/// widths, shrunk if the panel got narrower (Name first, then Date, Size,
/// Ext, down to their smallest widths), and each may grow by the free space.
fn fit_columns(prev: Option<[f32; 4]>, avail: f32, spacing: f32) -> [egui::Rangef; 4] {
    let room = avail - 3.0 * spacing - 1.0; // (1: rounding)
    let fixed: f32 = COLUMNS[1..].iter().map(|c| c.1).sum();
    let mut w = prev.unwrap_or([room - fixed, COLUMNS[1].1, COLUMNS[2].1, COLUMNS[3].1]);
    for (x, (min, _)) in w.iter_mut().zip(COLUMNS) {
        *x = x.max(min);
    }
    let mut excess = w.iter().sum::<f32>() - room;
    for i in [0, 3, 2, 1] {
        let cut = (w[i] - COLUMNS[i].0).min(excess).max(0.0);
        w[i] -= cut;
        excess -= cut;
    }
    let slack = (room - w.iter().sum::<f32>()).max(0.0);
    std::array::from_fn(|i| egui::Rangef::new(COLUMNS[i].0, w[i] + slack))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fit_in_the_panel() {
        let max = |r: [egui::Rangef; 4]| r.map(|r| r.max);
        // 700 wide: room for 675 besides the spacing. A column can grow
        // only by the free space (70 here).
        assert_eq!(max(fit_columns(Some([300.0, 55.0, 125.0, 125.0]), 700.0, 8.0)), [370.0, 125.0, 195.0, 195.0]);
        // A column widened too far (or a narrower panel): Name shrinks first...
        assert_eq!(max(fit_columns(Some([300.0, 55.0, 600.0, 125.0]), 700.0, 8.0)), [120.0, 55.0, 440.0, 60.0]);
        // ...then Date, Size and Ext, down to their smallest widths.
        assert_eq!(max(fit_columns(Some([300.0, 300.0, 300.0, 300.0]), 400.0, 8.0)), [120.0, 145.0, 50.0, 60.0]);
        // Too narrow even for that: the smallest widths.
        assert_eq!(max(fit_columns(Some([300.0; 4]), 100.0, 8.0)), [120.0, 30.0, 50.0, 60.0]);
        // At first Name takes the rest.
        assert_eq!(max(fit_columns(None, 700.0, 8.0)), [370.0, 55.0, 125.0, 125.0]);
    }
}

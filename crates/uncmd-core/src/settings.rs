//! Persistent settings in a small "key=value" text file in the user's config
//! folder, or next to the program (portable use). Unknown keys are ignored, so
//! older/newer versions coexist.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::listing::SortKey;
use crate::remote::ConnectionInfo;
pub use crate::thumbnail::SourceOrder;

/// How a panel shows its files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelView {
    /// Rows with name, extension, size and date.
    #[default]
    Details,
    /// A grid of pictures: image/video content where possible, else large icons.
    Thumbnails,
}

/// The color theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorTheme {
    /// Dark gray (egui's dark look).
    #[default]
    Dark,
    /// As dark, slightly blue.
    DarkBlue,
    /// Blue panels with cyan text, like classic text-mode file managers.
    ClassicBlue,
}

/// Whether thumbnails may download online files (cloud placeholders).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnlineFiles {
    /// Only thumbnails the system already has cached.
    Never,
    /// Like `Never`, with a button to download the folder's online files.
    #[default]
    Ask,
    /// Read (and so download) them like local files.
    Always,
}

/// Thumbnail edge length choices (pixels at 100% scale).
pub const THUMBNAIL_SIZES: &[u32] = &[64, 96, 128, 192, 256];

#[derive(Clone, Debug, PartialEq)]
pub struct PanelSettings {
    pub view: PanelView,
    /// Folder of the visible tab.
    pub dir: Option<PathBuf>,
    pub sort: SortKey,
    pub ascending: bool,
    /// Folders of all tabs (empty = just `dir`).
    pub tabs: Vec<PathBuf>,
    /// Index of the visible tab in `tabs`.
    pub current_tab: usize,
}

impl Default for PanelSettings {
    fn default() -> Self {
        PanelSettings {
            view: PanelView::Details,
            dir: None,
            sort: SortKey::Name,
            ascending: true,
            tabs: Vec::new(),
            current_tab: 0,
        }
    }
}

/// A favorite location with an optional display name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Favorite {
    /// Local folder, archive file or server URL (as typed into the path bar).
    pub target: String,
    /// Display name; empty = the last component of `target`.
    pub name: String,
}

impl Favorite {
    pub fn new(target: impl Into<String>) -> Self {
        Favorite { target: target.into(), name: String::new() }
    }

    /// The custom name, or the last path component ("C:\\Users\\me\\Projects" -> "Projects").
    pub fn display_name(&self) -> &str {
        if !self.name.is_empty() {
            return &self.name;
        }
        let t = self.target.trim_end_matches(['/', '\\']);
        match t.rsplit(['/', '\\']).next() {
            Some(n) if !n.is_empty() => n,
            _ => &self.target,
        }
    }
}

/// A user-defined button on the toolbar (Settings → Toolbar buttons).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolButton {
    /// Text on the button (may be empty when it has an icon).
    pub label: String,
    /// Program to start: a path or a name found on PATH ("notepad.exe").
    pub command: String,
    /// Its arguments; see `command::expand_params` for %P, %N, %F, %S.
    pub params: String,
    /// Working folder; empty = the active panel's folder.
    pub start_dir: String,
    /// Icon file (.exe, .dll, .ico…); empty = the program's own icon.
    pub icon: String,
    /// Hover text; empty = the command line.
    pub tooltip: String,
}

/// The settings file in use (None: not decided yet).
static SETTINGS_PATH: std::sync::Mutex<Option<Option<PathBuf>>> = std::sync::Mutex::new(None);

/// An absolute path (maybe quoted) relative to `base`, e.g. `tools\x.exe` or
/// `..\bin\x.exe`: for paths inside `base` or its parent folder, which travel
/// with it. None: not an absolute path, or elsewhere (e.g. `C:\Windows`, better
/// kept absolute).
fn relative_path(value: &str, base: &Path) -> Option<String> {
    use std::path::Component;
    let p = Path::new(value.trim().trim_matches('"'));
    if !p.is_absolute() {
        return None;
    }
    let key = |c: &Component| {
        let s = c.as_os_str().to_string_lossy().into_owned();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    let (a, b): (Vec<Component>, Vec<Component>) = (p.components().collect(), base.components().collect());
    let common = a.iter().zip(&b).take_while(|(x, y)| key(x) == key(y)).count();
    // At most one level up from `base`, and more in common than the drive / root.
    if common + 1 < b.len() || common < 2 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..b.len() {
        rel.push("..");
    }
    for c in &a[common..] {
        rel.push(c.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some(rel.to_string_lossy().into_owned())
}

/// Written as "version=" in the settings file (2: hidden and system files shown by default).
const SETTINGS_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub panels: [PanelSettings; 2],
    pub active: usize,
    pub show_hidden: bool,
    /// Windows: show files with the system attribute.
    pub show_system: bool,
    /// Recently used servers, most recent first (no passwords).
    pub connections: Vec<ConnectionInfo>,
    /// Favorite locations, in the user's order.
    pub favorites: Vec<Favorite>,
    /// Windows: right-click shows the Explorer context menu.
    pub shell_context_menu: bool,
    /// Show file type icons in the panels.
    pub show_icons: bool,
    /// Command line history, oldest first.
    pub commands: Vec<String>,
    /// F3 / F4 programs ("" = system default); see `command::with_file`.
    pub viewer_command: String,
    pub editor_command: String,
    /// Thumbnail edge length in the grid view (one of THUMBNAIL_SIZES).
    pub thumbnail_size: u32,
    /// Ask the system's thumbnailers or uncmd's decoders first.
    pub thumbnail_source: SourceOrder,
    /// Downloading online (cloud) files for thumbnails and Find.
    pub online_files: OnlineFiles,
    pub theme: ColorTheme,
    /// User-defined toolbar buttons, in order.
    pub buttons: Vec<ToolButton>,
    /// The Alt+letters quick search hides the items that don't match.
    pub quick_filter: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            panels: Default::default(),
            active: 0,
            show_hidden: true,
            show_system: true,
            connections: Vec::new(),
            favorites: Vec::new(),
            shell_context_menu: true,
            show_icons: true,
            commands: Vec::new(),
            viewer_command: String::new(),
            editor_command: String::new(),
            thumbnail_size: 128,
            thumbnail_source: SourceOrder::SystemFirst,
            online_files: OnlineFiles::Ask,
            theme: ColorTheme::Dark,
            buttons: Vec::new(),
            quick_filter: true,
        }
    }
}

/// Command lines kept in the history.
pub const MAX_COMMANDS: usize = 50;

const MAX_CONNECTIONS: usize = 20;

impl Settings {
    /// The file named by UNCMD_CONFIG, if set. Portable use: `settings.conf`
    /// next to the program, if there is one. Otherwise `<config dir>/uncmd/settings.conf`. (Decided at start, and
    /// changed by `make_portable`.)
    pub fn default_path() -> Option<PathBuf> {
        let mut path = SETTINGS_PATH.lock().unwrap_or_else(|e| e.into_inner());
        path.get_or_insert_with(|| {
            // UNCMD_CONFIG: a settings file of its own (tests, demos).
            let env = std::env::var_os("UNCMD_CONFIG").filter(|v| !v.is_empty()).map(PathBuf::from);
            env.or_else(|| Self::portable_path().filter(|p| p.is_file()))
                .or_else(|| crate::system::config_dir().map(|d| d.join("uncmd").join("settings.conf")))
        })
        .clone()
    }

    /// Where the settings file of portable use is: next to the program.
    pub fn portable_path() -> Option<PathBuf> {
        std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("settings.conf")))
    }

    /// Whether the settings file in use is the one next to the program.
    pub fn is_portable() -> bool {
        Self::portable_path().is_some_and(|p| Self::default_path() == Some(p))
    }

    /// Switch to portable use: save these settings next to the program (the
    /// shared file stays as it is) and use that file from now on. Toolbar
    /// button paths in its folder (or one level up) become relative to it.
    pub fn make_portable(&mut self) -> io::Result<PathBuf> {
        let path = Self::portable_path().ok_or_else(|| io::Error::other("cannot find the program's folder"))?;
        let base = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut copy = self.clone();
        for b in &mut copy.buttons {
            for value in [&mut b.command, &mut b.start_dir, &mut b.icon] {
                if let Some(rel) = relative_path(value, &base) {
                    *value = rel;
                }
            }
        }
        copy.save_to(&path)?;
        *self = copy;
        *SETTINGS_PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(path.clone()));
        Ok(path)
    }

    /// The folder of the settings file: relative paths in the settings
    /// (toolbar buttons) are relative to it.
    pub fn base_dir() -> Option<PathBuf> {
        Self::default_path().and_then(|p| p.parent().map(Path::to_path_buf))
    }

    /// Load from the default location; defaults if missing or unreadable.
    pub fn load() -> Settings {
        Self::default_path().and_then(|p| Self::load_from(&p).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::default_path().ok_or_else(|| io::Error::other("no config folder"))?;
        self.save_to(&path)
    }

    pub fn load_from(path: &Path) -> io::Result<Settings> {
        Ok(Self::parse(&fs::read_to_string(path)?))
    }

    /// Write atomically (temp file + rename) so a crash cannot truncate it.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("conf.tmp");
        fs::write(&tmp, self.to_text())?;
        fs::rename(&tmp, path)
    }

    pub fn remember_connection(&mut self, info: &ConnectionInfo) {
        self.connections.retain(|c| !(c.protocol == info.protocol && c.host == info.host && c.port == info.port && c.user == info.user));
        self.connections.insert(0, info.clone());
        self.connections.truncate(MAX_CONNECTIONS);
    }

    pub fn to_text(&self) -> String {
        let mut s = String::from("# uncmd settings\n");
        for (i, p) in self.panels.iter().enumerate() {
            if let Some(dir) = &p.dir {
                s += &format!("panel{i}.dir={}\n", dir.display());
            }
            s += &format!("panel{i}.sort={}\n", sort_name(p.sort));
            s += &format!("panel{i}.ascending={}\n", p.ascending);
            if p.view == PanelView::Thumbnails {
                s += &format!("panel{i}.view=thumbnails\n");
            }
            for t in &p.tabs {
                s += &format!("panel{i}.tab={}\n", t.display());
            }
            s += &format!("panel{i}.current_tab={}\n", p.current_tab);
        }
        s += &format!("shell_context_menu={}\n", self.shell_context_menu);
        s += &format!("show_icons={}\n", self.show_icons);
        s += &format!("quick_filter={}\n", self.quick_filter);
        for c in &self.commands {
            s += &format!("command={c}\n");
        }
        // "favorite.name" names the favorite just before it (older versions ignore it).
        for f in &self.favorites {
            s += &format!("favorite={}\n", f.target);
            if !f.name.is_empty() {
                s += &format!("favorite.name={}\n", f.name);
            }
        }
        s += &format!("version={SETTINGS_VERSION}\n");
        s += &format!("active={}\n", self.active);
        s += &format!("show_hidden={}\n", self.show_hidden);
        s += &format!("show_system={}\n", self.show_system);
        s += &format!("viewer={}\n", self.viewer_command);
        s += &format!("editor={}\n", self.editor_command);
        s += &format!("thumbnail_size={}\n", self.thumbnail_size);
        let source = match self.thumbnail_source {
            SourceOrder::SystemFirst => "system",
            SourceOrder::BuiltinFirst => "builtin",
        };
        s += &format!("thumbnails_from={source}\n");
        let online = match self.online_files {
            OnlineFiles::Never => "never",
            OnlineFiles::Ask => "ask",
            OnlineFiles::Always => "always",
        };
        s += &format!("online_files={online}\n");
        let theme = match self.theme {
            ColorTheme::Dark => "dark",
            ColorTheme::DarkBlue => "dark-blue",
            ColorTheme::ClassicBlue => "classic-blue",
        };
        s += &format!("theme={theme}\n");
        for c in &self.connections {
            s += &format!("connection={}\n", c.url());
        }
        // "button=" starts a button; the "button.*" lines after it fill it in.
        for b in &self.buttons {
            s += &format!("button={}\n", b.command);
            for (key, value) in [
                ("label", &b.label),
                ("params", &b.params),
                ("dir", &b.start_dir),
                ("icon", &b.icon),
                ("tooltip", &b.tooltip),
            ] {
                if !value.is_empty() {
                    s += &format!("button.{key}={value}\n");
                }
            }
        }
        s
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let mut version = 1;
        // Editors on Windows may save a byte order mark.
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            match key {
                "version" => version = value.parse().unwrap_or(1),
                "active" => s.active = value.parse::<usize>().unwrap_or(0).min(1),
                "show_hidden" => s.show_hidden = value == "true",
                "show_system" => s.show_system = value == "true",
                "viewer" => s.viewer_command = value.to_owned(),
                "editor" => s.editor_command = value.to_owned(),
                "theme" => {
                    s.theme = match value {
                        "dark-blue" => ColorTheme::DarkBlue,
                        "classic-blue" => ColorTheme::ClassicBlue,
                        _ => ColorTheme::Dark,
                    }
                }
                "online_files" => {
                    s.online_files = match value {
                        "never" => OnlineFiles::Never,
                        "always" => OnlineFiles::Always,
                        _ => OnlineFiles::Ask,
                    }
                }
                "thumbnails_from" => {
                    s.thumbnail_source = if value == "builtin" { SourceOrder::BuiltinFirst } else { SourceOrder::SystemFirst }
                }
                "thumbnail_size" => {
                    if let Some(&n) = value.parse::<u32>().ok().as_ref().filter(|n| THUMBNAIL_SIZES.contains(n)) {
                        s.thumbnail_size = n;
                    }
                }
                "shell_context_menu" => s.shell_context_menu = value != "false",
                "show_icons" => s.show_icons = value != "false",
                "quick_filter" => s.quick_filter = value != "false",
                "command" if !value.is_empty() => s.commands.push(value.to_owned()),
                "favorite" if !value.is_empty() => s.favorites.push(Favorite::new(value)),
                "button" => s.buttons.push(ToolButton { command: value.to_owned(), ..Default::default() }),
                "button.label" | "button.params" | "button.dir" | "button.icon" | "button.tooltip" => {
                    if let Some(b) = s.buttons.last_mut() {
                        let field = match key {
                            "button.label" => &mut b.label,
                            "button.params" => &mut b.params,
                            "button.dir" => &mut b.start_dir,
                            "button.icon" => &mut b.icon,
                            _ => &mut b.tooltip,
                        };
                        *field = value.to_owned();
                    }
                }
                "favorite.name" => {
                    if let Some(f) = s.favorites.last_mut() {
                        f.name = value.to_owned();
                    }
                }
                "connection" => {
                    if let Some(c) = ConnectionInfo::parse(value) {
                        if s.connections.len() < MAX_CONNECTIONS {
                            s.connections.push(c);
                        }
                    }
                }
                _ => {
                    let Some((panel, field)) = key.split_once('.') else { continue };
                    let idx = match panel {
                        "panel0" => 0,
                        "panel1" => 1,
                        _ => continue,
                    };
                    let p = &mut s.panels[idx];
                    match field {
                        "dir" if !value.is_empty() => p.dir = Some(PathBuf::from(value)),
                        "sort" => p.sort = parse_sort(value).unwrap_or(SortKey::Name),
                        "ascending" => p.ascending = value != "false",
                        "view" => p.view = if value == "thumbnails" { PanelView::Thumbnails } else { PanelView::Details },
                        "tab" if !value.is_empty() => p.tabs.push(PathBuf::from(value)),
                        "current_tab" => p.current_tab = value.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
        }
        if version < 2 {
            // Version 2 shows hidden and system files by default; older files
            // stored the old default (off), not a choice.
            s.show_hidden = true;
            s.show_system = true;
        }
        s
    }
}

fn sort_name(k: SortKey) -> &'static str {
    match k {
        SortKey::Name => "name",
        SortKey::Ext => "ext",
        SortKey::Size => "size",
        SortKey::Modified => "date",
    }
}

fn parse_sort(s: &str) -> Option<SortKey> {
    Some(match s {
        "name" => SortKey::Name,
        "ext" => SortKey::Ext,
        "size" => SortKey::Size,
        "date" => SortKey::Modified,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Protocol;

    #[test]
    fn relative_paths() {
        let (base, inside, beside, other, far) = if cfg!(windows) {
            ("C:\\apps\\uncmd", "C:\\apps\\uncmd\\tools\\x.exe", "\"C:\\apps\\bin\\y.exe\"", "D:\\z.exe", "C:\\Windows\\notepad.exe")
        } else {
            ("/opt/uncmd", "/opt/uncmd/tools/x", "\"/opt/bin/y\"", "/z", "/usr/bin/vi")
        };
        assert_eq!(relative_path(far, Path::new(base)), None, "a system program stays absolute");
        let base = Path::new(base);
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(relative_path(inside, base), Some(format!("tools{sep}x{}", if cfg!(windows) { ".exe" } else { "" })));
        assert_eq!(relative_path(beside, base), Some(format!("..{sep}bin{sep}y{}", if cfg!(windows) { ".exe" } else { "" })));
        assert_eq!(relative_path(other, base), None, "another drive / only the root in common");
        assert_eq!(relative_path("notepad.exe", base), None, "a program on the PATH");
        assert_eq!(relative_path("", base), None);
    }

    /// Files from before version 2 stored hidden/system off as the default.
    #[test]
    fn hidden_files_shown_by_default() {
        let d = Settings::default();
        assert!(d.show_hidden && d.show_system);
        let old = Settings::parse("show_hidden=false
show_system=false
");
        assert!(old.show_hidden && old.show_system, "old files get the new default");
        let new = Settings::parse("version=2
show_hidden=false
show_system=false
");
        assert!(!new.show_hidden && !new.show_system, "a choice saved by this version stays");
    }

    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.panels[0].dir = Some(PathBuf::from("/tmp/a b"));
        s.thumbnail_size = 192;
        s.thumbnail_source = SourceOrder::BuiltinFirst;
        s.online_files = OnlineFiles::Never;
        s.theme = ColorTheme::ClassicBlue;
        s.panels[1] = PanelSettings {
            view: PanelView::Thumbnails,
            dir: Some(PathBuf::from("C:\\Users")),
            sort: SortKey::Size,
            ascending: false,
            tabs: vec![PathBuf::from("/x"), PathBuf::from("C:\\Users")],
            current_tab: 1,
        };
        s.shell_context_menu = false;
        s.quick_filter = false;
        s.commands = vec!["dir /b".into(), "git status".into()];
        s.favorites = vec![
            Favorite::new("/home/me/projects"),
            Favorite { target: "sftp://u@h/srv".into(), name: "Web server".into() },
            Favorite::new("C:\\Users\\me\\"),
        ];
        assert_eq!(s.favorites[0].display_name(), "projects");
        assert_eq!(s.favorites[1].display_name(), "Web server");
        assert_eq!(s.favorites[2].display_name(), "me");
        s.active = 1;
        s.show_hidden = false;
        s.show_system = false;
        s.editor_command = "\"C:\\Program Files\\Notepad++\\notepad++.exe\" -n1 %s".into();
        s.buttons = vec![
            ToolButton { label: "Notepad".into(), command: "notepad.exe".into(), params: "%S".into(), ..Default::default() },
            ToolButton {
                label: "Shell".into(),
                command: "C:\\Program Files\\PowerShell\\7\\pwsh.exe".into(),
                start_dir: "%P".into(),
                icon: "C:\\icons\\ps.ico".into(),
                tooltip: "PowerShell here".into(),
                ..Default::default()
            },
        ];
        s.remember_connection(&ConnectionInfo {
            protocol: Protocol::Sftp,
            host: "h".into(),
            port: 2222,
            user: "u".into(),
            path: "/x".into(),
        });
        let parsed = Settings::parse(&s.to_text());
        assert_eq!(parsed, s);

        let dir = std::env::temp_dir().join(format!("uncmd-settings-{}", std::process::id()));
        let path = dir.join("settings.conf");
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), s);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tolerant_parsing() {
        let s = Settings::parse("garbage\nactive=7\npanel0.sort=bogus\nunknown=1\nconnection=http://nope\n");
        assert_eq!(s.active, 1);
        assert_eq!(s.panels[0].sort, SortKey::Name);
        assert!(s.connections.is_empty());
        assert!(s.shell_context_menu && s.show_icons, "new options default to on");
    }

    #[test]
    fn connection_history_dedups() {
        let mut s = Settings::default();
        let a = ConnectionInfo::parse("sftp://u@a").unwrap();
        let b = ConnectionInfo::parse("ftp://b").unwrap();
        s.remember_connection(&a);
        s.remember_connection(&b);
        s.remember_connection(&ConnectionInfo { path: "/other".into(), ..a.clone() });
        assert_eq!(s.connections.len(), 2);
        assert_eq!(s.connections[0].path, "/other");
    }
}

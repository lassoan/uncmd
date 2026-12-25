use eframe::egui::{Key, Modifiers};
use uncmd_core::settings::PanelView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorMove {
    Up,
    Down,
    /// Previous / next item: sideways in the thumbnail grid. In the details
    /// view plain Left/Right go to the command line instead.
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// Everything the user can trigger from keyboard, menus and buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Cursor(CursorMove, bool),
    Open,
    /// Ctrl+PgDn: like Open, but also browses zip-based documents (.docx, .jar…).
    OpenInside,
    Up,
    Root,
    SwitchPanel,
    ToggleMark,
    ToggleMarkDown,
    MarkAll,
    UnmarkAll,
    InvertMarks,
    View,
    Edit,
    Copy,
    Move,
    Rename,
    /// Shift+F5: copy the item under the cursor under a new name.
    CopyAs,
    MkDir,
    Delete,
    DeletePermanent,
    Refresh,
    ToggleHidden,
    SwapPanels,
    OtherPanelHere,
    FocusPath,
    CopyPath,
    Pack,
    Unpack,
    Connect,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Favorites,
    /// Alt+F7: the Find Files window.
    Find,
    /// Alt+F8: pick a command from the command line history.
    History,
    /// Alt+F1 / Alt+F2: open the drive dropdown of the left / right panel.
    Drives(usize),
    /// Ctrl+F2 details, Ctrl+Shift+F1 thumbnails (active panel).
    SetView(PanelView),
    /// Toolbar: switch the active panel between details and thumbnails.
    ToggleView,
    /// Alt+Shift+Enter: count the size of every folder in the active panel.
    FolderSizes,
    /// F1: the list of keyboard shortcuts.
    Help,
    Options,
    /// Ctrl+E, Left/Right: put the keyboard focus in the command line.
    FocusCommandLine,
    /// Ctrl+Enter: append the name under the cursor to the command line.
    InsertName,
    /// Ctrl+Shift+Enter: append the full path under the cursor to the command line.
    InsertPath,
    Quit,
}

/// Global keyboard shortcuts (Total Commander style where it makes sense).
pub fn keymap(key: Key, m: Modifiers) -> Option<Action> {
    use Action::*;
    let plain = !m.command && !m.alt;
    let cursor = |mv| Some(Cursor(mv, m.shift));
    match key {
        Key::ArrowUp if plain => cursor(CursorMove::Up),
        Key::ArrowDown if plain => cursor(CursorMove::Down),
        Key::ArrowLeft if plain => cursor(CursorMove::Left),
        Key::ArrowRight if plain => cursor(CursorMove::Right),
        Key::F1 if m.command && m.shift => Some(SetView(PanelView::Thumbnails)),
        Key::F2 if m.command && !m.shift => Some(SetView(PanelView::Details)),
        Key::PageUp if m.command => Some(Up),
        Key::PageUp if plain => cursor(CursorMove::PageUp),
        Key::PageDown if m.command => Some(OpenInside),
        Key::PageDown if plain => cursor(CursorMove::PageDown),
        Key::Home if plain => cursor(CursorMove::Home),
        Key::End if plain => cursor(CursorMove::End),
        Key::Enter if m.alt && m.shift && !m.command => Some(FolderSizes),
        Key::Enter if m.command && m.shift && !m.alt => Some(InsertPath),
        Key::Enter if m.command && !m.alt && !m.shift => Some(InsertName),
        Key::Enter if plain => Some(Open),
        Key::Backspace if plain => Some(Up),
        Key::Backslash if m.command => Some(Root),
        Key::Tab if m.command && m.shift => Some(PrevTab),
        Key::Tab if m.command => Some(NextTab),
        Key::Tab => Some(SwitchPanel),
        Key::Space if plain => Some(ToggleMark),
        Key::Insert if plain => Some(ToggleMarkDown),
        Key::Escape => Some(UnmarkAll),
        Key::F1 if m.alt => Some(Drives(0)),
        Key::F2 if m.alt => Some(Drives(1)),
        Key::F1 if plain && !m.shift => Some(Help),
        Key::F2 => Some(Rename),
        Key::F3 => Some(View),
        Key::F4 => Some(Edit),
        Key::F5 if m.alt => Some(Pack),
        Key::F9 if m.alt => Some(Unpack),
        Key::F5 if m.shift => Some(CopyAs),
        Key::F5 => Some(Copy),
        Key::F6 if m.shift => Some(Rename),
        Key::F6 => Some(Move),
        Key::F7 if m.alt => Some(Find),
        Key::F8 if m.alt => Some(History),
        Key::F7 => Some(MkDir),
        Key::F8 | Key::Delete if m.shift => Some(DeletePermanent),
        Key::F8 | Key::Delete => Some(Delete),
        Key::A if m.command && m.shift => Some(UnmarkAll),
        Key::A if m.command => Some(MarkAll),
        Key::C if m.command && m.shift => Some(CopyPath),
        Key::D if m.command => Some(Favorites),
        Key::E if m.command => Some(FocusCommandLine),
        Key::F if m.command => Some(Connect),
        Key::T if m.command => Some(NewTab),
        Key::W if m.command => Some(CloseTab),
        Key::H if m.command => Some(ToggleHidden),
        Key::I if m.command => Some(InvertMarks),
        Key::L if m.command => Some(FocusPath),
        Key::O if m.command => Some(OtherPanelHere),
        Key::Q if m.command => Some(Quit),
        Key::R if m.command => Some(Refresh),
        Key::U if m.command => Some(SwapPanels),
        _ => None,
    }
}

/// The F1 list: every keyboard shortcut, by topic (keep in sync with `keymap`
/// and the dialogs). On macOS Ctrl means Cmd.
pub const HOTKEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Moving around",
        &[
            ("↑ ↓  PgUp PgDn  Home End", "Move the cursor (with Shift: mark / unmark while moving)"),
            ("← →", "Thumbnail view: previous / next item. Details view: edit the command line, all of it selected"),
            ("Enter", "Open the folder, archive (zip, tar) or file (with the system's default program)"),
            ("Ctrl+PgDn", "Open; also browses zip-based documents (.docx, .xlsx, .jar, .epub…) like an archive"),
            ("Backspace, Ctrl+PgUp", "Go to the parent folder"),
            ("Ctrl+\\", "Go to the root folder"),
            ("Tab", "Switch to the other panel"),
            ("Alt+F1 / Alt+F2", "Drive list of the left / right panel (↑/↓ + Enter, or the drive letter)"),
            ("Ctrl+L", "Edit the path"),
            ("Alt+letters", "Quick search: only the names starting with the letters are shown (Settings can switch this off: jump to the first one); ↑/↓, Ins, Ctrl+A work in them, Esc shows all again"),
            ("Alt+.", "Quick search in the extensions (Alt+. then t, x finds *.txt)"),
            ("Ctrl+D", "Favorites: type to filter, ↑/↓, Enter goes; Ins adds this folder, F2 renames, Ctrl+↑/↓ reorders, Shift+Del removes"),
        ],
    ),
    (
        "Tabs",
        &[
            ("Ctrl+T", "New tab"),
            ("Ctrl+W", "Close tab"),
            ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous tab"),
        ],
    ),
    (
        "Marking and sizes",
        &[
            ("Space", "Mark / unmark; on a folder also count its size (shown in the Size column)"),
            ("Insert", "Mark / unmark and move down"),
            ("Ctrl+click / Shift+click", "Mark / unmark an item / a range"),
            ("Alt+Shift+Enter", "Count the size of all folders"),
            ("Ctrl+A", "Mark all"),
            ("Ctrl+Shift+A, Esc", "Unmark all"),
            ("Ctrl+I", "Invert marks"),
        ],
    ),
    (
        "Files",
        &[
            ("F2, Shift+F6", "Rename (or move: type a path), the whole name selected; *.txt, name.* keep a part"),
            ("Shift+F5", "Copy under a new name (or to a path), the whole name selected"),
            ("F3", "View: the built-in viewer (or the viewer set in Settings)"),
            ("F4", "Edit (editor set in Settings, or the system default)"),
            ("F5", "Copy to the other panel"),
            ("F6", "Move to the other panel"),
            ("F7", "New folder (a/b/c creates nested folders)"),
            ("F8, Del", "Move to the trash"),
            ("Shift+F8, Shift+Del", "Delete permanently"),
            ("Alt+F5", "Pack the marked items into a zip file"),
            ("Alt+F9", "Extract the archive under the cursor"),
            ("Ctrl+Shift+C", "Copy the marked paths to the clipboard"),
        ],
    ),
    (
        "Viewer (F3)",
        &[
            ("1 / 2 / 3 / 4", "Text / binary (fixed line length) / hex / image"),
            ("A / S", "Encoding: ANSI (Windows code page) / DOS code page"),
            ("7 / 6", "Encoding: UTF-8 / UTF-16 (\"Unicode\"); more in the Encoding menu"),
            ("W", "Wrap long lines"),
            ("↑ ↓ PgUp PgDn Home End", "Scroll"),
            ("Esc", "Close the viewer"),
        ],
    ),
    (
        "Command line",
        &[
            ("typing", "Goes to the command line"),
            ("Enter / Shift+Enter", "Run it in the active folder / in a terminal window"),
            ("Ctrl+E", "Edit the command line"),
            ("↑ ↓ (in the command line)", "Previous / next command"),
            ("Alt+F8", "Command history list: type to filter, ↑/↓, Enter copies to the command line"),
            ("Ctrl+Enter / Ctrl+Shift+Enter", "Insert the name / full path under the cursor"),
            ("Esc (in the command line)", "Clear it"),
        ],
    ),
    (
        "View",
        &[
            ("Ctrl+Shift+F1 / Ctrl+F2", "Thumbnail view / details view"),
            ("Ctrl+H", "Show / hide hidden files"),
            ("Ctrl+R", "Refresh (also forgets counted folder sizes)"),
            ("Ctrl+U", "Swap the panels"),
            ("Ctrl+O", "Show this folder in the other panel"),
        ],
    ),
    (
        "Tools",
        &[
            ("Alt+F7", "Find files: Enter or Alt+S starts, ↑/↓ into the results, Enter goes to one, Alt+L feeds all to the panel, Alt+F / Alt+T go to the name / text"),
            ("Alt+underlined letter", "In dialogs: press that button, toggle that option or go to that field (underlined while Alt is held)"),
            ("Ctrl+F", "Connect to an SFTP or FTP server"),
            ("F1", "This list"),
            ("Ctrl+Q", "Quit"),
        ],
    ),
];

/// Items of the right-click menu on a file row.
pub const CONTEXT_MENU: &[(&str, Action)] = &[
    ("Open", Action::Open),
    ("Edit", Action::Edit),
    ("Copy to other panel…  F5", Action::Copy),
    ("Move to other panel…  F6", Action::Move),
    ("Rename…  F2", Action::Rename),
    ("Move to trash  F8", Action::Delete),
    ("Delete permanently  Shift+F8", Action::DeletePermanent),
    ("New folder…  F7", Action::MkDir),
    ("Pack to zip…  Alt+F5", Action::Pack),
    ("Extract archive…  Alt+F9", Action::Unpack),
    ("Copy path  Ctrl+Shift+C", Action::CopyPath),
    ("Refresh  Ctrl+R", Action::Refresh),
    ("Details / thumbnails view", Action::ToggleView),
];

/// Function-key bar at the bottom of the window.
pub const FKEY_BAR: &[(&str, Action)] = &[
    ("F2 Rename", Action::Rename),
    ("F3 View", Action::View),
    ("F4 Edit", Action::Edit),
    ("F5 Copy", Action::Copy),
    ("F6 Move", Action::Move),
    ("F7 New folder", Action::MkDir),
    ("F8 Delete", Action::Delete),
];

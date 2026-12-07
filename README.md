# uncmd (uncommander)

A keyboard-driven, two-panel file manager for Windows, Linux and macOS
(x64 and arm64), written in Rust with [egui](https://github.com/emilk/egui).
Every dependency is permissively licensed (MIT / Apache-2.0 / BSD).

## Build and run

Requires a Rust toolchain ([rustup](https://rustup.rs); on Windows also the
MSVC build tools).

```sh
cargo run --release -p uncmd-app -- [LEFT_DIR] [RIGHT_DIR]
cargo test --workspace
```

Linux needs the usual windowing dev packages, e.g. on Debian/Ubuntu:
`libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgl1-mesa-dev`.

## Features

- Two panels with folder-first, natural ("file2 < file10") sorting by name,
  extension, size or date (click the column headers)
- Tabs in each panel, favorite folders, settings and folders remembered between runs
- File icons (the system's icons on Windows), Windows Explorer right-click menu (optional)
- Marking files (Insert, Space, Shift+arrows, Ctrl/Shift+click), Alt+letters quick search and filter (Alt+. for extensions)
- Copy, move, rename, new folder, delete to trash or permanently, all running in
  the background with progress, cancel, and overwrite/skip (all) prompts
- Archives (zip, tar, tar.gz): browse like folders, extract, pack to zip
- SFTP (password or SSH key, known_hosts checking) and FTP servers in a panel
- Command line under the panels, running commands in the active folder
- Built-in viewer (F3): text with a selectable character encoding (UTF-8,
  UTF-16, Windows and DOS code pages, ISO-8859, KOI8, Shift_JIS, GBK, Big5,
  EUC-KR…), binary (fixed line length), hex, and images; each file in its own window
- Your own toolbar buttons (Settings → Toolbar buttons): a program, its
  parameters (%P folder, %T other panel's folder, %F / %N path / name under
  the cursor, %S marked items), start folder, icon and hover text
- Find Files and the larger dialogs (Settings, Connect, Favorites, history,
  shortcuts) are separate windows that can be moved anywhere, also to
  another monitor
- Drag files out to Explorer / Finder / Nautilus / Dolphin, and drop files in
  (on Windows also mail attachments and mails from Outlook)
- Thumbnail view (grid): pictures of images and video frames, large icons for
  other files; new formats (e.g. DICOM, NRRD) plug in as thumbnail providers,
  see [`crates/uncmd-core/src/thumbnail/mod.rs`](crates/uncmd-core/src/thumbnail/mod.rs)
- Drive / volume dropdown with free space, an editable path bar (also takes `sftp://` URLs)
- Auto-refresh when the folder changes on disk

## Keys

| Key | Action |
|---|---|
| Arrows, PgUp/PgDn, Home/End | Move cursor (with Shift: mark while moving) |
| Enter, Ctrl+PgDn / Backspace, Ctrl+PgUp | Open / go to parent folder. Enter opens files with the system's default program, also Office, OpenDocument, .jar, .epub… files in their application; Ctrl+PgDn browses inside them like a zip |
| Ctrl+\ | Go to the root |
| Tab | Switch panel |
| Ctrl+T, Ctrl+W, Ctrl+Tab, Ctrl+Shift+Tab | New tab, close tab, next / previous tab |
| Ctrl+D | Favorites: type part of a name, ↑/↓, Enter to go; Ctrl+D/Ins adds this folder, F2 sets a display name, Ctrl+↑/↓ reorders, Shift+Del removes |
| Alt+F1 / Alt+F2 | Drive dropdown of the left / right panel (left of the path bar): ↑/↓ + Enter, or type the drive letter. A drive the other panel is on opens its folder |
| Insert / Space | Mark and move down / mark; Space on a folder also counts its size (shown in the Size column; cloud folders also show the part stored locally) |
| Alt+Shift+Enter | Count the size of all folders in the panel |
| F1 | List of all keyboard shortcuts (type to filter) |
| Ctrl+A, Ctrl+Shift+A, Ctrl+I, Esc | Mark all, unmark all, invert, unmark all |
| Alt+letters | Quick search box: shows only the items whose names start with the letters (↑/↓, Ins, Ctrl+A work in them; Esc or Backspace to empty shows all again, the cursor stays). Settings can turn the hiding off: it then jumps to the first match. Alt+. searches the extensions (Alt+. t x: *.txt) |
| typing (no Alt) | Goes to the command line: Enter runs it in the active folder, Shift+Enter in a terminal window, Esc clears, `cd` changes the folder |
| Left / Right, Ctrl+E | Edit the command line (Left / Right select all of it, to copy or replace; ↑/↓ there: history); in the thumbnail view Left / Right move the cursor |
| Ctrl+Shift+F1 / Ctrl+F2 | Thumbnail view / details view of the active panel (also the Thumbnails toolbar button) |
| Alt+F8 | Command history list: type to filter, ↑/↓, Enter copies it to the command line |
| Ctrl+Enter / Ctrl+Shift+Enter | Insert the name / full path under the cursor into the command line |
| F2 or Shift+F6 / Shift+F5 | Rename / copy under a new name: the whole name is shown selected; type a new name, or a path (relative to the folder, or absolute) to move / copy it there. `*` stands for the current name or extension: `*.txt` changes the extension, `notes.*` keeps it |
| F3 / F4 | View / edit: F3 opens the built-in viewer (1 text, 2 binary, 3 hex, 4 image; A / S / 7 / 6 ANSI / DOS / UTF-8 / UTF-16, more in its Encoding menu; W wrap; Esc closes) unless a viewer program is set in Settings; F4 the editor set in Settings, or the system's |
| F5 / F6 | Copy / move to the other panel (the target path can be edited) |
| F7 | New folder (`a/b/c` creates nested folders) |
| Alt+F7 | Find files: name wildcards or regex, text (case, whole words, regex, UTF-16, NOT containing), date, size, attributes, duplicates. Enter or Alt+S starts; ↑/↓ into the results (shown with Name, Ext, Size and Date columns like the panels), then Enter goes to one, F3 / F4 view / edit it; "Feed to listbox" (Alt+L) shows all found items in the panel (to copy, delete, … them; Backspace returns) |
| Alt+F5 / Alt+F9 | Pack the selection into a zip / extract the archive under the cursor |
| Ctrl+F | Connect to an SFTP or FTP server |
| F8 or Del / Shift+F8 or Shift+Del | Move to trash / delete permanently |
| Ctrl+R, Ctrl+H | Refresh, show hidden files |
| Ctrl+U, Ctrl+O | Swap panels, show this folder in the other panel |
| Ctrl+L | Edit the path |
| Ctrl+Shift+C | Copy the selected paths to the clipboard |
| Ctrl+Q | Quit |
| Alt+underlined letter | In dialogs and the Find window: press that button, toggle that option or go to that field (the letters are underlined while Alt is held). In Find: Alt+F "Search for", Alt+T "Find text" on/off, Alt+S start, Alt+L feed to listbox |

On macOS, Ctrl means Cmd.

## Layout

| Crate | Purpose |
|---|---|
| [`crates/uncmd-core`](crates/uncmd-core) | No UI: listing and sorting, file operation jobs, OS helpers |
| [`crates/uncmd-dragout`](crates/uncmd-dragout) | Native "drag files out" ([`drag`](https://crates.io/crates/drag) on Windows/macOS, own XDND code on Linux) |
| [`crates/uncmd-app`](crates/uncmd-app) | The eframe/egui application (`uncmd` binary) |
| [`spikes/dragout`](spikes/dragout) | Minimal drag-out test app with a per-platform results table |

## Platform notes

- **Linux:** dragging files out uses X11 drag-and-drop (XDND). On Wayland the
  app runs through XWayland; set `UNCMD_NATIVE_WAYLAND=1` to opt out (dragging
  files out is then not available).
- **Windows:** while you drag files out, the app waits until the drop
  finishes. Right-click shows the Explorer menu (Options can switch to uncmd's
  own menu); "Rename" in it opens uncmd's rename dialog.
- **Icon:** [`crates/uncmd-app/assets`](crates/uncmd-app/assets) (regenerate with
  `python make_icon.py`, needs Pillow). On Windows it is embedded into
  `uncmd.exe` at build time (needs the Windows SDK's `rc.exe`), which the
  taskbar and Explorer use.
- **Thumbnails:** images are decoded in-process (PNG, JPEG, GIF, BMP, WebP,
  TIFF, ICO, TGA, PNM, QOI). Videos and other formats (HEIC, PDF, RAW…) use
  the thumbnail handlers installed in Windows; on Linux `ffmpegthumbnailer` or
  `ffmpeg`, on macOS QuickLook, when available. Settings choose whether the
  system's thumbnailers or the built-in decoders are asked first.
- **Online files** (OneDrive, Dropbox, iCloud… files on demand) are marked with
  a cloud. Thumbnails never download them unless allowed (Settings: never /
  ask / always). In "ask" mode a ☁ button at the end of the path bar downloads
  the folder's online files for their thumbnails.
- **Settings** (toolbar ⚙; pages Display, Files, Programs, Toolbar, Settings file; Ctrl+Tab switches pages): hidden and system files (both shown by default, faded; system files get an orange badge), icons, thumbnail size and source, online files (also used by Find: a text search skips files stored only in the cloud unless allowed, and in "ask" mode offers to download and search them), viewer and editor commands (`%s` = file path), Explorer menu, toolbar buttons. They live in `%APPDATA%\uncmd\settings.conf`,
  `~/Library/Application Support/uncmd/settings.conf` or
  `~/.config/uncmd/settings.conf`. Passwords are never stored.
- **Demo files for testing and screenshots:** `cargo run -p uncmd-core --example demo_fs`
  creates a realistic developer's home folder (projects with git folders, downloads,
  pictures…) in the temp folder and prints how to start uncmd on it with its own
  settings file (`UNCMD_CONFIG`), leaving yours untouched.
- **Colors** (Settings → Display): dark gray (default), dark blue, or classic blue.
- **Portable use:** Settings → Settings file → *Make portable* copies the settings
  next to the uncmd program; or put a `settings.conf` (it may be empty) there
  yourself. uncmd then uses and saves that file instead. Relative paths in toolbar
  buttons (command, start folder, icon) are relative to the settings file's
  folder, so tools can travel with uncmd (e.g. `tools\hello.cmd`).

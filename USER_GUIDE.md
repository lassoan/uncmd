uncmd user guide
================

uncmd (uncommander) is a keyboard-driven, two-panel file manager for
Windows, Linux and macOS.

Contents

1. Starting uncmd
2. The window
3. Keyboard shortcuts
4. Working with files
5. Settings
6. Portable use
7. Platform notes


1. Starting uncmd
-----------------

    uncmd [LEFT_FOLDER] [RIGHT_FOLDER]

- LEFT_FOLDER, RIGHT_FOLDER: folders to show in the left and right panel.
  Both are optional. A folder that is already open in a tab selects that
  tab; otherwise it opens in a new tab, so the saved tabs are kept.
- Without folders, uncmd shows the tabs and folders of the last session.
  A folder that no longer exists (or a drive that is not attached) is
  replaced by its nearest existing parent folder.

Environment variables:

- UNCMD_CONFIG=path: use this settings file instead of the usual one
  (see "Settings" below). Handy for testing or for separate profiles.
- UNCMD_MNEMONICS=always: always underline the Alt+letter shortcuts in
  dialogs, not only while Alt is held.
- UNCMD_NATIVE_WAYLAND=1 (Linux): run as a native Wayland app instead of
  through XWayland. Dragging files out to other apps is then not available.


2. The window
-------------

- Toolbar: your own program buttons (see "Settings"), Thumbnails, Settings
  and Help.
- Two panels, each with tabs, a drive / volume dropdown (with the volume
  name, free space and total size next to it), an editable path bar and
  the file list. Click a column header (Name, Ext, Size, Date) to sort by
  it; click again to reverse the order. Folders are always listed first,
  and names with numbers sort naturally (file2 before file10). Long numbers
  such as dates compare digit by digit, so 202606-x, 20260822-y, 202612-z
  stay in date order.
- Command line under the panels: commands run in the active panel's folder.
- Function key bar at the bottom: click a key instead of pressing it.

Hidden and system files are shown faded; system files also get a small
orange badge. Files stored only online (OneDrive, Dropbox, iCloud...) are
marked with a cloud.


3. Keyboard shortcuts
---------------------

On macOS, Ctrl means Cmd. F1 shows all shortcuts in the app (type to filter
the list).

Moving around

- Arrows, PgUp / PgDn, Home / End: move the cursor (with Shift: mark or
  unmark the items while moving).
- Enter or Ctrl+PgDn: open the folder or archive under the cursor. Enter
  opens files with the system's default program.
- Ctrl+PgDn on an Office, OpenDocument, .jar, .epub... file: browse inside
  it like a zip archive.
- Backspace or Ctrl+PgUp: go to the parent folder.
- `Ctrl+\`: go to the root of the drive.
- Tab: switch to the other panel.
- Ctrl+L: edit the path in the path bar.
- Ctrl+R: refresh. (Panels also refresh by themselves when the folder
  changes on disk.)
- Ctrl+U: swap the panels.
- Ctrl+O: show this folder in the other panel.

Tabs, drives and favorites

- Ctrl+T / Ctrl+W: new tab / close tab.
- Ctrl+Tab / Ctrl+Shift+Tab: next / previous tab.
- Alt+F1 / Alt+F2: drive dropdown of the left / right panel. Use Up / Down
  and Enter, or type the drive letter. Picking the drive that the other
  panel is on opens the other panel's folder.
- Ctrl+D: favorite folders. Type part of a name, Up / Down, Enter to go.
  In the list: Ctrl+D or Insert adds the current folder, F2 sets a display
  name, Ctrl+Up / Ctrl+Down reorders, Shift+Del removes.

Marking items

Marking an item that is already marked unmarks it. When several items are
passed at once (Shift+PgDn, Shift+End...), the item under the cursor decides
whether all of them are marked or unmarked; with Shift+click, the clicked one.

- Insert: mark / unmark the item and move down.
- Shift+arrows, PgUp / PgDn, Home / End: mark / unmark while moving.
- Space: mark / unmark the item. On a folder it also counts the folder's
  size (shown in the Size column; for cloud folders also the part stored
  locally).
- Ctrl+click / Shift+click: mark / unmark single items / a range.
- Ctrl+A: mark all. Ctrl+Shift+A or Esc: unmark all. Ctrl+I: invert.
- Alt+Shift+Enter: count the size of all folders in the panel.

Quick search

- Alt+letters: opens the quick search box and shows only the items whose
  names start with the typed letters. Up / Down, Insert and Ctrl+A work on
  the matches. Esc, or Backspace until the box is empty, shows all items
  again (the cursor stays where it is).
- Alt+. (period): search the extensions instead (Alt+. t x finds `*.txt`).
- Settings -> Files can turn the hiding off: quick search then just jumps
  to the first match.

File operations

- F2 or Shift+F6: rename. Shift+F5: copy under a new name.
  The whole name is selected; type a new name, or a path (relative to the
  folder, or absolute) to move or copy the item there.
  An asterisk stands for the current name or extension: `*.txt` changes the
  extension to .txt, `notes.*` keeps the current extension.
- F3: view the file in the built-in viewer (or in the viewer program set in
  Settings).
- F4: edit the file in the editor set in Settings, or the system's editor.
- F5 / F6: copy / move the marked items (or the one under the cursor) to the
  other panel. The target path can be edited first.
- F7: new folder (`a/b/c` creates nested folders).
- F8 or Del: move to the trash (recycle bin).
- Shift+F8 or Shift+Del: delete permanently.
- Alt+F5: pack the marked items into a zip file.
- Alt+F9: extract the archive under the cursor.
- Ctrl+Shift+C: copy the paths of the marked items to the clipboard.

Copying, moving and deleting run in the background with a progress bar and
can be cancelled. When a file already exists you can overwrite or skip it,
or all of them.

Views

- Ctrl+Shift+F1: thumbnail view (pictures, video frames, large icons) of the
  active panel. Also the Thumbnails toolbar button.
- Ctrl+F2: details view.
- Ctrl+H: show or hide hidden files.

Command line

- Typing letters (without Alt) goes to the command line.
- Enter: run the command in the active folder. Shift+Enter: run it in a
  terminal window. "cd folder" changes the panel's folder. Esc clears it.
- Ctrl+E or Left / Right: edit the command line (Left / Right select all of
  it, to copy or replace). In the thumbnail view Left / Right move the
  cursor instead.
- Up / Down in the command line: command history.
- Alt+F8: command history list (type to filter, Enter copies the command to
  the command line).
- Ctrl+Enter / Ctrl+Shift+Enter: insert the name / full path of the item
  under the cursor into the command line.

Other

- Alt+F7: find files (see below).
- Ctrl+F: connect to an SFTP or FTP server.
- F1: list of all keyboard shortcuts.
- Ctrl+Q: quit.
- In dialogs and the Find window, Alt+underlined letter presses that button,
  toggles that option or goes to that field. The letters are underlined
  while Alt is held.


4. Working with files
---------------------

Built-in viewer (F3)

Shows text, binary (fixed line length), hex and images, each file in its own
window. Keys in the viewer:

- 1 / 2 / 3 / 4: text / binary / hex / image.
- A / S / 7 / 6: ANSI / DOS / UTF-8 / UTF-16 encoding. More encodings
  (ISO-8859, KOI8, Shift_JIS, GBK, Big5, EUC-KR...) are in its Encoding
  menu.
- W: wrap long lines.
- Esc: close.

Find files (Alt+F7)

Search by name (wildcards or regular expression), by text in the files
(case sensitive, whole words, regular expression, UTF-16, or files NOT
containing the text), by date, size and attributes, or find duplicate
files. Enter or Alt+S starts the search. Press Down to move into the
results, then Enter goes to the file, F3 / F4 view / edit it.
"Feed to listbox" (Alt+L) shows all found items in the panel, where you can
copy, delete... them; Backspace returns to the folder.

Archives

zip, tar and tar.gz files open like folders (Enter). Alt+F9 extracts them,
Alt+F5 packs items into a zip.

Servers (Ctrl+F)

Connect to SFTP (password or SSH key; the server's key is checked against
known_hosts) or FTP servers; the server's files appear in the panel. You
can also type an sftp:// address into the path bar. Passwords are never
saved.

Drag and drop

- Drag files from a panel into other apps (Explorer, Finder, Nautilus,
  Dolphin, mail programs...) to copy them there.
- Drop files from other apps onto a panel to copy them into its folder. On
  Windows this also works for mails and attachments dragged from Outlook.

Right-click menu

On Windows, right-click shows the Explorer menu of the items (Settings can
switch to uncmd's own menu). "Rename" in it opens uncmd's rename dialog.

Thumbnails

Images (PNG, JPEG, GIF, BMP, WebP, TIFF, ICO, TGA, PNM, QOI) are decoded by
uncmd itself. Videos and other formats (HEIC, PDF, RAW...) use the system's
thumbnail makers: the thumbnail handlers installed in Windows,
ffmpegthumbnailer or ffmpeg on Linux, QuickLook on macOS, when available.

Files stored only online are not downloaded for thumbnails unless allowed
(Settings -> Display -> Online files: never / ask / always). In "ask" mode a
cloud button at the end of the path bar downloads the folder's online files.
Find uses the same setting: a text search skips files stored only online
unless allowed, and in "ask" mode offers to download and search them.


5. Settings
-----------

Open Settings with the gear button in the toolbar. Changes apply at once and
are saved. Ctrl+Tab / Ctrl+Shift+Tab switch between the pages:

- Display: colors (dark gray, dark blue or classic blue), file icons,
  thumbnail size, which thumbnail source is asked first (the system's or the
  built-in one), online files.
- Files: show hidden files, show system files (both on by default), whether
  quick search hides the items that don't match, the Explorer right-click
  menu (Windows).
- Programs: the viewer (F3) and editor (F4) programs. %s in the command
  stands for the file's path.
- Toolbar: your own toolbar buttons. Each runs a program with parameters:
  - %P: the active panel's folder
  - %T: the other panel's folder
  - %F: the full path of the item under the cursor
  - %N: the name of the item under the cursor
  - %S: the marked items
  A button can also have a start folder, an icon and a hover text.
- Settings file: where the settings are stored, and the "Make portable"
  button (see below).

The settings file is

- Windows: %APPDATA%\uncmd\settings.conf
- macOS: ~/Library/Application Support/uncmd/settings.conf
- Linux: ~/.config/uncmd/settings.conf

unless UNCMD_CONFIG names another file, or uncmd is portable.


6. Portable use
---------------

If a file named settings.conf is next to the uncmd program, uncmd uses that
file (and saves to it) instead of the one in your user profile. The file may
be empty at first. Settings -> Settings file -> "Make portable" creates it
for you, copying your current settings.

Relative paths in toolbar buttons (program, start folder, icon) are relative
to the settings file's folder, so tools can travel with uncmd on a USB
drive, for example tools\hello.cmd. "Make portable" makes the paths of tools
stored in or near the uncmd folder relative; paths elsewhere (such as
C:\Windows\notepad.exe) stay as they are.


7. Platform notes
-----------------

Windows

- SmartScreen may warn the first time you start uncmd.exe, because it is
  not signed: choose "More info", then "Run anyway".
- While you drag files out to another app, uncmd waits until the drop
  finishes.

macOS

- The app is not notarized. The first time, macOS refuses to open it: open
  System Settings -> Privacy & Security and choose "Open Anyway", or run
  "xattr -d com.apple.quarantine uncmd" in Terminal in its folder.

Linux

- Dragging files out uses X11 drag and drop. On Wayland desktops uncmd runs
  through XWayland; set UNCMD_NATIVE_WAYLAND=1 to run it as a native Wayland
  app (dragging files out is then not available).
- For video thumbnails install ffmpegthumbnailer or ffmpeg.

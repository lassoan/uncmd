# dragout spike

Can an egui (eframe 0.37) app drag files **out** to the OS file manager on every desktop OS,
using only permissively licensed dependencies?

The drag code lives in [`crates/uncmd-dragout`](../../crates/uncmd-dragout) (shared with the app).

- Windows / macOS: [`drag`](https://crates.io/crates/drag) crate (MIT/Apache) with the eframe window handle.
- Linux: `drag` only works with a GTK window, so `x11.rs` is a minimal XDND v5 drag
  source on its own [`x11rb`](https://crates.io/crates/x11rb) connection (MIT/Apache). On Wayland
  sessions the app runs through XWayland (`UNCMD_NATIVE_WAYLAND=1` disables that).

## Run

```sh
cargo run -p dragout -- <folder>
```

Select one or more entries (Ctrl/Cmd, Shift), drag them onto a file-manager window or the desktop.
The status line (and stderr on Linux) shows the result. A drop must create a copy of each item.

Linux build deps: none beyond a C toolchain (x11rb is pure Rust; eframe needs the usual
`libxkbcommon`/GL dev packages on some distros).

## Results

| OS / session | Target | 1 file | 3 files | Folder | Notes |
|---|---|---|---|---|---|
| Windows 11 | Explorer | | | | |
| Windows 11 | Desktop | | | | |
| macOS | Finder | | | | |
| Linux X11 (GNOME) | Nautilus | | | | |
| Linux X11 (KDE) | Dolphin | | | | |
| Linux Wayland (GNOME) | Nautilus | | | | via XWayland |
| Linux Wayland (KDE) | Dolphin | | | | via XWayland |
| WSL2 / WSLg | Nautilus | | | | first quick check |

Release binary size: Windows ___ / macOS ___ / Linux ___

## Known limitations (fine for a spike)

- Linux: no drag cursor or preview image, no Esc to cancel, `XdndProxy` (some desktop icon
  windows) not followed, copy action only.
- Windows: `DoDragDrop` blocks inside the egui frame; egui may see the button as still held
  until the next mouse event.

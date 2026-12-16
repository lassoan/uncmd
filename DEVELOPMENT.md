# Developing uncmd

uncmd is written in Rust with [egui](https://github.com/emilk/egui) / eframe.
Every dependency must be permissively licensed (MIT / Apache-2.0 / BSD).

## Build and run

Requires a Rust toolchain ([rustup](https://rustup.rs); on Windows also the
MSVC build tools).

```sh
cargo run --release -p uncmd-app -- [LEFT_DIR] [RIGHT_DIR]
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Linux needs the usual windowing dev packages, e.g. on Debian/Ubuntu:
`libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgl1-mesa-dev`.

Code that only builds on some platforms (`#[cfg(windows)]` and so on) is
checked by CI on all of them; on Windows, WSL is a quick way to run clippy and
the tests for Linux before pushing.

### Demo files for testing and screenshots

```sh
cargo run -p uncmd-core --example demo_fs -- [folder]
```

creates a realistic developer's home folder (projects with git folders,
downloads, pictures…) in the temp folder (or `folder`) and prints how to start
uncmd on it with its own settings file (`UNCMD_CONFIG`), leaving your real
files and settings untouched.

### Environment variables for debugging

- `UNCMD_CONFIG`: settings file to use.
- `UNCMD_DEBUG_KEYS`: log key events.
- `UNCMD_MNEMONICS=always`: always underline the Alt+letter shortcuts.

## Layout

| Crate | Purpose |
|---|---|
| [`crates/uncmd-core`](crates/uncmd-core) | No UI: listing and sorting, file operation jobs, archives, SFTP/FTP, settings, thumbnails, OS helpers |
| [`crates/uncmd-dragout`](crates/uncmd-dragout) | Native "drag files out" ([`drag`](https://crates.io/crates/drag) on Windows/macOS, own XDND code on Linux) |
| [`crates/uncmd-app`](crates/uncmd-app) | The eframe/egui application (`uncmd` binary) |
| [`spikes/dragout`](spikes/dragout) | Minimal drag-out test app with a per-platform results table |

- **Thumbnail providers:** new formats (e.g. DICOM, NRRD) plug in as thumbnail
  providers, see [`crates/uncmd-core/src/thumbnail/mod.rs`](crates/uncmd-core/src/thumbnail/mod.rs).
- **Icon:** [`crates/uncmd-app/assets`](crates/uncmd-app/assets) (regenerate with
  `python make_icon.py`, needs Pillow). On Windows it is embedded into
  `uncmd.exe` at build time (needs the Windows SDK's `rc.exe`), which the
  taskbar and Explorer use.
- **Settings file:** a simple `key=value` text file with a `version=` line
  ([`settings.rs`](crates/uncmd-core/src/settings.rs)).

## User documentation

[USER_GUIDE.md](USER_GUIDE.md) is also shipped in the release packages as
`USER_GUIDE.txt`, so keep it readable as plain text: ASCII only, lines up to
80 characters, no tables or images.

## CI and releases

- [`.github/workflows/ci.yml`](.github/workflows/ci.yml): tests, clippy and a
  release build on Windows, Linux and macOS (x64 and arm64) for pull requests
  and pushes to `main`.
- [`.github/workflows/release.yml`](.github/workflows/release.yml): pushing a
  `vX.Y.Z` tag builds all six platforms and attaches
  `uncmd-vX.Y.Z-<platform>.zip` / `.tar.gz` (the program, `USER_GUIDE.txt`,
  `LICENSE.txt`) to the GitHub release of that tag.

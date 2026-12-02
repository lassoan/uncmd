//! Start a native "drag files out" operation from an application window, so
//! files can be dropped into Explorer, Finder, Nautilus, Dolphin, etc.
//!
//! - Windows / macOS: the `drag` crate (OLE DoDragDrop / NSDraggingSession).
//!   On Windows the call blocks until the drop finishes.
//! - Linux: our own XDND source on a separate X11 connection, running on a
//!   background thread (see `x11.rs`). Requires X11 or XWayland.

use std::path::PathBuf;

use raw_window_handle::HasWindowHandle;

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod native;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod png;
/// Linux XDND implementation. Public so tools/tests can run a blocking drag
/// with [`x11::run`]; applications should use [`start_file_drag`].
#[cfg(target_os = "linux")]
pub mod x11;

/// Start dragging `paths` (must be absolute) out of `window`.
///
/// Call this while the mouse button is held (e.g. when the UI reports a drag
/// start). `on_done` receives a human-readable outcome when the drag ends.
pub fn start_file_drag<W: HasWindowHandle>(
    window: &W,
    paths: Vec<PathBuf>,
    on_done: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("nothing to drag".to_owned());
    }
    if let Some(p) = paths.iter().find(|p| !p.is_absolute()) {
        return Err(format!("path is not absolute: {}", p.display()));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    return native::start(window, paths, on_done);

    #[cfg(target_os = "linux")]
    return x11::start(window, paths, on_done);

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (window, on_done);
        Err("dragging files out is not implemented on this platform".to_owned())
    }
}

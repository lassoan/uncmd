//! Linux test tool for uncmd's XDND drag source.
//!
//! - `xdnd-target`            : open a drop target window; print dropped URIs.
//! - `xdnd-target --selftest` : drive real drags with XTEST (fake mouse and
//!   keyboard) from a source window into a target window and check the
//!   results: copy drop, Shift = move, Esc = cancel. Needs an X server
//!   (X11 or XWayland) with the XTEST extension.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() {
    let selftest = std::env::args().any(|a| a == "--selftest");
    let code = if selftest {
        linux::selftest()
    } else {
        linux::interactive()
    };
    std::process::exit(code);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("xdnd-target only works on Linux (X11/XWayland)");
    std::process::exit(2);
}

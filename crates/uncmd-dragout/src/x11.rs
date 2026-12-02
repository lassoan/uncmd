//! Minimal XDND (v5) drag source on its own X11 connection.
//!
//! winit keeps the implicit pointer grab from the button press, so instead of
//! grabbing we poll the pointer (`QueryPointer`) until button 1 is released,
//! find the XdndAware window under it (following `XdndProxy`), and talk XDND
//! to it. We own `XdndSelection` with an invisible window and serve
//! `text/uri-list`.
//!
//! While dragging, a small override-redirect window follows the pointer as a
//! drag icon. Esc cancels; holding Shift requests a move instead of a copy.
//!
//! Spec: https://freedesktop.org/wiki/Specifications/XDND/

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux,
    EventMask, KeyButMask, Keycode, PropMode, SelectionNotifyEvent, SelectionRequestEvent,
    StackMode, Window, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

type Res<T> = Result<T, Box<dyn Error>>;

const XDND_VERSION: u32 = 5;
const POLL: Duration = Duration::from_millis(10);
const STATUS_TIMEOUT: Duration = Duration::from_millis(500);
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const ICON_SIZE: u16 = 24;
const ICON_OFFSET: i16 = 16;
const XK_ESCAPE: u32 = 0xff1b;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        XdndAware,
        XdndProxy,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        XdndActionMove,
        TARGETS,
        TEXT_URI_LIST: b"text/uri-list",
    }
}

pub fn start<W: HasWindowHandle>(
    window: &W,
    paths: Vec<PathBuf>,
    on_done: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let own = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as Window,
        RawWindowHandle::Xcb(h) => h.window.get(),
        other => return Err(format!("not an X11 window ({other:?}); XDND needs X11/XWayland")),
    };
    std::thread::Builder::new()
        .name("uncmd-xdnd".to_owned())
        .spawn(move || {
            let n = paths.len();
            on_done(match run(&paths, own) {
                Ok(outcome) => format!("{n} item(s): {outcome}"),
                Err(e) => format!("X11 drag error: {e}"),
            });
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Run a complete drag of `paths` on the calling thread, starting now.
/// Button 1 must currently be held; returns when it is released or Esc is
/// pressed. `own` is a window to never treat as a drop target (0 = none).
/// Public for tests and tools; apps should use [`crate::start_file_drag`].
pub fn run(paths: &[PathBuf], own: Window) -> Res<String> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let icon_pixel = if screen.root_depth >= 24 { 0x5A96E6 } else { screen.white_pixel };
    let border_pixel = screen.black_pixel;
    let atoms = Atoms::new(&conn)?.reply()?;

    let src = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        src,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    conn.set_selection_owner(src, atoms.XdndSelection, CURRENT_TIME)?;

    // Drag icon: a small square following the pointer.
    let icon = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        icon,
        root,
        -100,
        -100,
        ICON_SIZE,
        ICON_SIZE,
        2,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(icon_pixel)
            .border_pixel(border_pixel),
    )?;

    let escape = escape_keycode(&conn).unwrap_or(None);
    conn.flush()?;

    let mut d = Drag {
        conn,
        atoms,
        root,
        src,
        own,
        icon,
        icon_mapped: false,
        escape,
        uri_list: uri_list(paths).into_bytes(),
        target: None,
        accepted: false,
        accepted_action: NONE,
        awaiting_status: None,
        finished: false,
        finished_action: NONE,
    };
    let outcome = d.track();
    let _ = d.conn.destroy_window(d.icon);
    let _ = d.conn.destroy_window(d.src);
    let _ = d.conn.flush();
    outcome
}

/// Keycode that produces the Escape keysym, if any.
fn escape_keycode(conn: &RustConnection) -> Res<Option<Keycode>> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    let per = usize::from(map.keysyms_per_keycode.max(1));
    Ok(map
        .keysyms
        .chunks(per)
        .position(|syms| syms.contains(&XK_ESCAPE))
        .map(|i| min + i as u8))
}

/// A drop target: `window` is the XdndAware window under the pointer,
/// `proxy` is where messages are sent (== window unless XdndProxy is set).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Target {
    window: Window,
    proxy: Window,
    version: u32,
}

struct Drag {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    src: Window,
    own: Window,
    icon: Window,
    icon_mapped: bool,
    escape: Option<Keycode>,
    uri_list: Vec<u8>,
    target: Option<Target>,
    accepted: bool,
    accepted_action: Atom,
    awaiting_status: Option<Instant>,
    finished: bool,
    finished_action: Atom,
}

impl Drag {
    fn track(&mut self) -> Res<String> {
        let mut last_sent: Option<((i16, i16), Atom)> = None;
        let mut last_icon_pos = None;
        loop {
            self.pump_events()?;

            if self.escape_pressed()? {
                if let Some(t) = self.target {
                    self.send(t, self.atoms.XdndLeave, [self.src, 0, 0, 0, 0])?;
                    self.conn.flush()?;
                }
                return Ok("cancelled (Esc)".to_owned());
            }

            let p = self.conn.query_pointer(self.root)?.reply()?;
            let mask = u16::from(p.mask);
            let shift = mask & u16::from(KeyButMask::SHIFT) != 0;
            let action = if shift { self.atoms.XdndActionMove } else { self.atoms.XdndActionCopy };
            let pos = (p.root_x, p.root_y);

            if last_icon_pos != Some(pos) {
                self.move_icon(pos)?;
                last_icon_pos = Some(pos);
            }

            if mask & u16::from(KeyButMask::BUTTON1) == 0 {
                // Make sure the target saw the final position/action.
                if let Some(t) = self.target {
                    if last_sent != Some((pos, action)) {
                        self.send_position(t, pos, action)?;
                    }
                }
                return self.release(action);
            }

            let new_target = self.find_target(pos)?;
            if new_target != self.target {
                if let Some(t) = self.target {
                    self.send(t, self.atoms.XdndLeave, [self.src, 0, 0, 0, 0])?;
                }
                self.target = new_target;
                self.accepted = false;
                self.accepted_action = NONE;
                self.awaiting_status = None;
                last_sent = None;
                if let Some(t) = self.target {
                    let data = [self.src, t.version << 24, self.atoms.TEXT_URI_LIST, 0, 0];
                    self.send(t, self.atoms.XdndEnter, data)?;
                }
            }

            // Status replies can be lost (e.g. target crashed); don't wait forever.
            if self.awaiting_status.is_some_and(|t| t.elapsed() > STATUS_TIMEOUT) {
                self.awaiting_status = None;
            }
            if let Some(t) = self.target {
                if last_sent != Some((pos, action)) && self.awaiting_status.is_none() {
                    self.send_position(t, pos, action)?;
                    last_sent = Some((pos, action));
                }
            }
            self.conn.flush()?;
            std::thread::sleep(POLL);
        }
    }

    fn send_position(&mut self, t: Target, pos: (i16, i16), action: Atom) -> Res<()> {
        let xy = (u32::from(pos.0 as u16) << 16) | u32::from(pos.1 as u16);
        self.send(t, self.atoms.XdndPosition, [self.src, 0, xy, CURRENT_TIME, action])?;
        self.awaiting_status = Some(Instant::now());
        Ok(())
    }

    fn move_icon(&mut self, (x, y): (i16, i16)) -> Res<()> {
        let aux = ConfigureWindowAux::new()
            .x(i32::from(x) + i32::from(ICON_OFFSET))
            .y(i32::from(y) + i32::from(ICON_OFFSET))
            .stack_mode(StackMode::ABOVE);
        self.conn.configure_window(self.icon, &aux)?;
        if !self.icon_mapped {
            self.conn.map_window(self.icon)?;
            self.icon_mapped = true;
        }
        Ok(())
    }

    fn escape_pressed(&self) -> Res<bool> {
        let Some(kc) = self.escape else { return Ok(false) };
        let keys = self.conn.query_keymap()?.reply()?.keys;
        Ok(keys[usize::from(kc / 8)] & (1 << (kc % 8)) != 0)
    }

    fn release(&mut self, action: Atom) -> Res<String> {
        // Let a pending XdndStatus arrive so `accepted` is current.
        let t0 = Instant::now();
        while self.awaiting_status.is_some() && t0.elapsed() < STATUS_TIMEOUT {
            self.pump_events()?;
            std::thread::sleep(POLL);
        }
        let _ = self.conn.unmap_window(self.icon);
        let Some(t) = self.target else {
            self.conn.flush()?;
            return Ok("released over no XDND-aware window".to_owned());
        };
        let w = t.window;
        if !self.accepted {
            self.send(t, self.atoms.XdndLeave, [self.src, 0, 0, 0, 0])?;
            self.conn.flush()?;
            return Ok(format!("window 0x{w:x} did not accept the drop"));
        }
        self.send(t, self.atoms.XdndDrop, [self.src, 0, CURRENT_TIME, 0, 0])?;
        self.conn.flush()?;
        // Keep serving the selection until the target says it is done.
        let t0 = Instant::now();
        while !self.finished && t0.elapsed() < FINISH_TIMEOUT {
            self.pump_events()?;
            std::thread::sleep(POLL);
        }
        let requested = self.action_name(action);
        let performed = if self.finished_action != NONE {
            self.finished_action
        } else {
            self.accepted_action
        };
        Ok(if self.finished {
            format!(
                "dropped on window 0x{w:x}, requested {requested}, target did {} (XdndFinished received)",
                self.action_name(performed)
            )
        } else {
            format!("dropped on window 0x{w:x}, requested {requested}, but no XdndFinished within {FINISH_TIMEOUT:?}")
        })
    }

    fn action_name(&self, a: Atom) -> &'static str {
        if a == self.atoms.XdndActionCopy {
            "copy"
        } else if a == self.atoms.XdndActionMove {
            "move"
        } else if a == NONE {
            "unknown action"
        } else {
            "other action"
        }
    }

    /// Descend from the root to the deepest window under the pointer that is
    /// XdndAware (directly or via XdndProxy).
    fn find_target(&self, (x, y): (i16, i16)) -> Res<Option<Target>> {
        let mut w = self.root;
        loop {
            let child = self.conn.translate_coordinates(self.root, w, x, y)?.reply()?.child;
            if child == NONE || child == self.own || child == self.icon {
                return Ok(None);
            }
            w = child;
            let proxy = self.proxy_of(w)?.unwrap_or(w);
            if let Some(v) = self.xdnd_version(proxy)? {
                return Ok(Some(Target { window: w, proxy, version: v.min(XDND_VERSION) }));
            }
        }
    }

    /// Valid XdndProxy of `w`: the proxy must point to itself (spec).
    fn proxy_of(&self, w: Window) -> Res<Option<Window>> {
        let Some(p) = self.window_prop(w, self.atoms.XdndProxy)? else { return Ok(None) };
        Ok((self.window_prop(p, self.atoms.XdndProxy)? == Some(p)).then_some(p))
    }

    fn window_prop(&self, w: Window, prop: Atom) -> Res<Option<Window>> {
        // The proxy window may be gone: treat errors as "no property".
        let Ok(cookie) = self.conn.get_property(false, w, prop, AtomEnum::WINDOW, 0, 1) else {
            return Ok(None);
        };
        let Ok(reply) = cookie.reply() else { return Ok(None) };
        Ok(reply.value32().and_then(|mut it| it.next()).filter(|&p| p != NONE))
    }

    fn xdnd_version(&self, w: Window) -> Res<Option<u32>> {
        let Ok(reply) = self
            .conn
            .get_property(false, w, self.atoms.XdndAware, AtomEnum::ATOM, 0, 1)?
            .reply()
        else {
            return Ok(None);
        };
        if reply.type_ == NONE {
            return Ok(None);
        }
        Ok(reply.value32().and_then(|mut it| it.next()))
    }

    fn pump_events(&mut self) -> Res<()> {
        while let Some(ev) = self.conn.poll_for_event()? {
            match ev {
                Event::ClientMessage(cm) if cm.type_ == self.atoms.XdndStatus => {
                    let d = cm.data.as_data32();
                    if Some(d[0]) == self.target.map(|t| t.window) {
                        self.accepted = d[1] & 1 != 0;
                        self.accepted_action = if self.accepted { d[4] } else { NONE };
                        self.awaiting_status = None;
                    }
                }
                Event::ClientMessage(cm) if cm.type_ == self.atoms.XdndFinished => {
                    let d = cm.data.as_data32();
                    self.finished = true;
                    // v5: data[1] bit 0 = success, data[2] = performed action.
                    if d[1] & 1 != 0 {
                        self.finished_action = d[2];
                    }
                }
                Event::SelectionRequest(req) => self.serve(&req)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn serve(&self, req: &SelectionRequestEvent) -> Res<()> {
        // Obsolete clients pass property None: use the target atom instead.
        let prop = if req.property == NONE { req.target } else { req.property };
        let property = if req.selection != self.atoms.XdndSelection {
            NONE
        } else if req.target == self.atoms.TEXT_URI_LIST {
            self.conn.change_property8(
                PropMode::REPLACE,
                req.requestor,
                prop,
                self.atoms.TEXT_URI_LIST,
                &self.uri_list,
            )?;
            prop
        } else if req.target == self.atoms.TARGETS {
            self.conn.change_property32(
                PropMode::REPLACE,
                req.requestor,
                prop,
                AtomEnum::ATOM,
                &[self.atoms.TARGETS, self.atoms.TEXT_URI_LIST],
            )?;
            prop
        } else {
            NONE
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property,
        };
        self.conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Send an XDND client message. Per spec, with a proxy the message goes
    /// to the proxy window but its `window` field names the real target.
    fn send(&self, t: Target, ty: Atom, data: [u32; 5]) -> Res<()> {
        let ev = ClientMessageEvent::new(32, t.window, ty, data);
        self.conn.send_event(false, t.proxy, EventMask::NO_EVENT, ev)?;
        Ok(())
    }
}

fn uri_list(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| file_uri(p) + "\r\n").collect()
}

fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_are_percent_encoded() {
        let list = uri_list(&[PathBuf::from("/tmp/a b/ü.txt"), PathBuf::from("/x")]);
        assert_eq!(list, "file:///tmp/a%20b/%C3%BC.txt\r\nfile:///x\r\n");
    }
}

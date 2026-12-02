use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

type Res<T> = Result<T, Box<dyn Error>>;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        WM_NAME,
        UNCMD_XDND_DATA,
        TEXT_URI_LIST: b"text/uri-list",
    }
}

/// What a target window observed during one drag.
#[derive(Debug, Default, Clone)]
pub struct Observed {
    pub entered: bool,
    pub left: bool,
    /// Action requested in the last XdndPosition.
    pub action: Atom,
    pub uris: Option<String>,
}

fn make_window(conn: &RustConnection, root: Window, (x, y): (i16, i16), (w, h): (u16, u16), title: &str, pixel: u32) -> Res<Window> {
    let win = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        x,
        y,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .background_pixel(pixel)
            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::EXPOSURE | EventMask::PROPERTY_CHANGE),
    )?;
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
    conn.map_window(win)?;
    conn.flush()?;
    Ok(win)
}

/// Run an XDND target window until one drop completes (or `timeout`).
/// Sends `ready` with (window, root x, root y, width, height) once mapped.
fn run_target(ready: mpsc::Sender<(Window, i16, i16, u16, u16)>, timeout: Duration, verbose: bool) -> Res<Observed> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let atoms = Atoms::new(&conn)?.reply()?;
    let win = make_window(&conn, root, (450, 120), (260, 220), "xdnd-target (drop here)", screen.white_pixel)?;
    conn.change_property32(PropMode::REPLACE, win, atoms.XdndAware, AtomEnum::ATOM, &[5])?;
    conn.flush()?;
    wait_mapped(&conn, win)?;
    let geo = root_geometry(&conn, win, root)?;
    let _ = ready.send((win, geo.0, geo.1, geo.2, geo.3));

    let mut obs = Observed::default();
    let mut source = NONE;
    let mut drop_action = atoms.XdndActionCopy;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let Some(ev) = conn.poll_for_event()? else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        match ev {
            Event::ClientMessage(cm) => {
                let d = cm.data.as_data32();
                if cm.type_ == atoms.XdndEnter {
                    source = d[0];
                    obs.entered = true;
                    if verbose {
                        println!("enter from 0x{source:x}, version {}", d[1] >> 24);
                    }
                } else if cm.type_ == atoms.XdndPosition {
                    obs.action = d[4];
                    drop_action = d[4];
                    // Accept, with the action the source asked for.
                    let status = ClientMessageEvent::new(32, source, atoms.XdndStatus, [win, 1, 0, 0, d[4]]);
                    conn.send_event(false, source, EventMask::NO_EVENT, status)?;
                    conn.flush()?;
                } else if cm.type_ == atoms.XdndLeave {
                    obs.left = true;
                    if verbose {
                        println!("leave");
                    }
                    return Ok(obs);
                } else if cm.type_ == atoms.XdndDrop {
                    conn.convert_selection(win, atoms.XdndSelection, atoms.TEXT_URI_LIST, atoms.UNCMD_XDND_DATA, d[2])?;
                    conn.flush()?;
                }
            }
            Event::SelectionNotify(sn) if sn.requestor == win => {
                let mut uris = String::new();
                if sn.property != NONE {
                    let reply = conn.get_property(true, win, sn.property, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
                    uris = String::from_utf8_lossy(&reply.value).into_owned();
                }
                if verbose {
                    print!("dropped:\n{uris}");
                }
                let ok = u32::from(!uris.is_empty());
                let fin = ClientMessageEvent::new(32, source, atoms.XdndFinished, [win, ok, drop_action, 0, 0]);
                conn.send_event(false, source, EventMask::NO_EVENT, fin)?;
                conn.flush()?;
                // Round-trip so the server has processed the event before this
                // connection (and window) goes away.
                conn.get_input_focus()?.reply()?;
                obs.uris = Some(uris);
                return Ok(obs);
            }
            _ => {}
        }
    }
    Ok(obs)
}

fn wait_mapped(conn: &RustConnection, win: Window) -> Res<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let attrs = conn.get_window_attributes(win)?.reply()?;
        if attrs.map_state == x11rb::protocol::xproto::MapState::VIEWABLE {
            // Give the compositor a moment to place it.
            std::thread::sleep(Duration::from_millis(300));
            return Ok(());
        }
        while conn.poll_for_event()?.is_some() {}
        std::thread::sleep(Duration::from_millis(20));
    }
    Err("window was not mapped".into())
}

/// (x, y, width, height) of `win` in root coordinates. Some compositors
/// (e.g. WSLg's Weston) park a new window off-screen for a moment, so wait
/// until it is placed on-screen.
fn root_geometry(conn: &RustConnection, win: Window, root: Window) -> Res<(i16, i16, u16, u16)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let g = conn.get_geometry(win)?.reply()?;
        let t = conn.translate_coordinates(win, root, 0, 0)?.reply()?;
        if (t.dst_x >= 0 && t.dst_y >= 0) || Instant::now() > deadline {
            return Ok((t.dst_x, t.dst_y, g.width, g.height));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn interactive() -> i32 {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((w, x, y, ww, hh)) = rx.recv() {
            println!("target window 0x{w:x} at {x},{y} size {ww}x{hh}; drag files here");
        }
    });
    loop {
        match run_target(tx.clone(), Duration::from_secs(3600), true) {
            Ok(_) => {}
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    }
}

// ---------------------------------------------------------------- selftest

struct Xtest {
    conn: RustConnection,
    root: Window,
}

impl Xtest {
    fn motion(&self, x: i16, y: i16) -> Res<()> {
        // type 6 = MotionNotify, detail 0 = absolute
        self.conn.xtest_fake_input(6, 0, CURRENT_TIME, self.root, x, y, 0)?;
        self.conn.flush()?;
        Ok(())
    }
    fn button(&self, press: bool) -> Res<()> {
        self.conn.xtest_fake_input(if press { 4 } else { 5 }, 1, CURRENT_TIME, NONE, 0, 0, 0)?;
        self.conn.flush()?;
        Ok(())
    }
    fn key(&self, keycode: u8, press: bool) -> Res<()> {
        self.conn.xtest_fake_input(if press { 2 } else { 3 }, keycode, CURRENT_TIME, NONE, 0, 0, 0)?;
        self.conn.flush()?;
        Ok(())
    }
    fn keycode(&self, keysym: u32) -> Res<u8> {
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = usize::from(map.keysyms_per_keycode.max(1));
        map.keysyms
            .chunks(per)
            .position(|s| s.contains(&keysym))
            .map(|i| min + i as u8)
            .ok_or_else(|| format!("no keycode for keysym 0x{keysym:x}").into())
    }
    /// Move in small steps so the drag source sees intermediate positions.
    fn glide(&self, from: (i16, i16), to: (i16, i16)) -> Res<()> {
        let steps = 15;
        for i in 1..=steps {
            let x = from.0 + (to.0 - from.0) * i / steps;
            let y = from.1 + (to.1 - from.1) * i / steps;
            self.motion(x, y)?;
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Copy,
    ShiftMove,
    EscCancel,
}

fn one_drag(scenario: Scenario, paths: &[PathBuf]) -> Res<(String, Observed)> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = conn.setup().roots[screen_num].clone();
    let root = screen.root;
    conn.xtest_get_version(2, 2)?.reply().map_err(|e| format!("XTEST not available: {e}"))?;

    let (ready_tx, ready_rx) = mpsc::channel();
    let target = std::thread::spawn(move || run_target(ready_tx, Duration::from_secs(20), false).map_err(|e| e.to_string()));
    let (target_win, ..) = ready_rx.recv_timeout(Duration::from_secs(10))?;

    let source = make_window(&conn, root, (60, 120), (260, 220), "xdnd-source", screen.black_pixel)?;
    wait_mapped(&conn, source)?;
    let (sx, sy, sw, sh) = root_geometry(&conn, source, root)?;
    let (tx, ty, tw, th) = root_geometry(&conn, target_win, root)?;
    if tx < 0 || ty < 0 {
        return Err(format!("target window is off-screen at {tx},{ty}").into());
    }
    let start = (sx + sw as i16 / 2, sy + sh as i16 / 2);
    let end = (tx + tw as i16 / 2, ty + th as i16 / 2);
    println!("  source at {sx},{sy}  target at {tx},{ty}");

    let xt = Xtest { conn, root };
    let shift = xt.keycode(0xffe1)?; // Shift_L
    let escape = xt.keycode(0xff1b)?;

    xt.motion(start.0, start.1)?;
    std::thread::sleep(Duration::from_millis(100));
    xt.button(true)?;
    std::thread::sleep(Duration::from_millis(100));

    let drag_paths = paths.to_vec();
    let drag = std::thread::spawn(move || uncmd_dragout::x11::run(&drag_paths, source).map_err(|e| e.to_string()));
    std::thread::sleep(Duration::from_millis(100));
    xt.glide(start, end)?;
    std::thread::sleep(Duration::from_millis(200));

    match scenario {
        Scenario::Copy => xt.button(false)?,
        Scenario::ShiftMove => {
            xt.key(shift, true)?;
            xt.motion(end.0 + 3, end.1 + 3)?; // a new position so the action update is sent
            std::thread::sleep(Duration::from_millis(200));
            xt.button(false)?;
            std::thread::sleep(Duration::from_millis(100));
            xt.key(shift, false)?;
        }
        Scenario::EscCancel => {
            xt.key(escape, true)?;
            std::thread::sleep(Duration::from_millis(100));
            xt.key(escape, false)?;
            std::thread::sleep(Duration::from_millis(100));
            xt.button(false)?;
        }
    }

    let outcome = drag.join().map_err(|_| "drag thread panicked")??;
    let observed = target.join().map_err(|_| "target thread panicked")??;
    let _ = xt.conn.destroy_window(source);
    let _ = xt.conn.flush();
    Ok((outcome, observed))
}

pub fn selftest() -> i32 {
    let dir = std::env::temp_dir().join("uncmd xdnd selftest");
    let _ = std::fs::create_dir_all(&dir);
    let paths = vec![dir.join("a b.txt"), dir.join("ü.bin")];
    for p in &paths {
        let _ = std::fs::write(p, "x");
    }
    let expected: String = paths
        .iter()
        .map(|p| {
            let mut s = String::from("file://");
            for &b in p.to_string_lossy().as_bytes() {
                if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                    s.push(b as char);
                } else {
                    s.push_str(&format!("%{b:02X}"));
                }
            }
            s + "\r\n"
        })
        .collect();

    let mut failures = 0;
    for (name, scenario) in [
        ("copy drop", Scenario::Copy),
        ("shift = move", Scenario::ShiftMove),
        ("esc cancels", Scenario::EscCancel),
    ] {
        println!("[{name}]");
        let result = one_drag(scenario, &paths);
        let verdict = match &result {
            Err(e) => Err(format!("error: {e}")),
            Ok((outcome, obs)) => {
                println!("  outcome: {outcome}");
                println!("  target saw: entered={} left={} uris={:?}", obs.entered, obs.left, obs.uris);
                match scenario {
                    Scenario::Copy if obs.uris.as_deref() == Some(expected.as_str()) && outcome.contains("did copy") => Ok(()),
                    Scenario::ShiftMove if obs.uris.as_deref() == Some(expected.as_str()) && outcome.contains("did move") => Ok(()),
                    Scenario::EscCancel if outcome.contains("cancelled") && obs.uris.is_none() && obs.left => Ok(()),
                    _ => Err("unexpected result".to_owned()),
                }
            }
        };
        match verdict {
            Ok(()) => println!("  PASS"),
            Err(e) => {
                println!("  FAIL: {e}");
                failures += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    println!("{} passed, {failures} failed", 3 - failures);
    i32::from(failures > 0)
}

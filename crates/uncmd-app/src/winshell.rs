//! Windows shell integration: the Explorer right-click menu and system file
//! icons.

use std::cell::RefCell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, SHBindToParent, SHGetFileInfoW, SHParseDisplayName,
    CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, GCS_VERBW,
    SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, GetCursorPos, GetIconInfo,
    RegisterClassW, SetForegroundWindow, TrackPopupMenuEx, HICON, HWND_MESSAGE, ICONINFO, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
    WM_MENUSELECT, WNDCLASSW, WS_OVERLAPPED,
};

/// Not exported by the `windows` crate (ShObjIdl.h: 0x00004000).
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

// ----------------------------------------------------------- shortcuts --

/// The target path of a .lnk shortcut file (None: not a shortcut, or it
/// points to something without a file system path, e.g. a Control Panel item).
pub fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH};
    if !lnk.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let name = wide(lnk.as_os_str());
        file.Load(PCWSTR(name.as_ptr()), STGM_READ).ok()?;
        // No Resolve(): it can search the disk or show UI for broken links.
        let mut buf = [0u16; 32768];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        let raw = String::from_utf16_lossy(&buf[..len]);
        // SLGP_RAWPATH keeps environment variables (%USERPROFILE%…): expand them.
        Some(PathBuf::from(expand_env(&raw)))
    }
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out += &rest[..start];
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => match std::env::var(&after[..end]) {
                Ok(v) if end > 0 => {
                    out += &v;
                    rest = &after[end + 1..];
                }
                _ => {
                    out += &rest[start..start + 1 + end];
                    rest = &after[end..];
                }
            },
            None => {
                out += &rest[start..];
                rest = "";
            }
        }
    }
    out + rest
}

// ---------------------------------------------------------------- menu --

/// What the user picked in the shell menu that uncmd should handle itself.
pub enum MenuResult {
    /// Nothing chosen, or the shell handled the command.
    Done,
    /// "Rename": uncmd shows its own rename dialog.
    Rename,
}

thread_local! {
    /// The menu being shown, so the helper window can forward owner-drawn
    /// and submenu messages ("Open with", "Send to") to it.
    static ACTIVE_MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
    static HELPER: RefCell<Option<HWND>> = const { RefCell::new(None) };
}

unsafe extern "system" fn helper_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR | WM_MENUSELECT) {
        let menu = ACTIVE_MENU.with(|m| m.borrow().clone());
        if let Some(menu) = menu {
            if let Ok(cm3) = menu.cast::<IContextMenu3>() {
                let mut result = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)).is_ok() {
                    return result;
                }
            } else if let Ok(cm2) = menu.cast::<IContextMenu2>() {
                if cm2.HandleMenuMsg(msg, wparam, lparam).is_ok() {
                    return LRESULT(0);
                }
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// A message-only window that owns the popup menu and forwards its messages.
fn helper_window() -> windows::core::Result<HWND> {
    if let Some(h) = HELPER.with(|h| *h.borrow()) {
        return Ok(h);
    }
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = windows::core::w!("uncmd-shell-menu");
        let wc = WNDCLASSW { lpfnWndProc: Some(helper_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            windows::core::w!(""),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )?;
        HELPER.with(|h| *h.borrow_mut() = Some(hwnd));
        Ok(hwnd)
    }
}

/// Absolute item ID lists for `paths`; freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for p in &self.0 {
            unsafe { CoTaskMemFree(Some(*p as *const c_void)) };
        }
    }
}

/// Show the Explorer context menu for `paths` (all in the same folder) at
/// the mouse position, owned by `owner`. Blocks until the menu closes.
pub fn show_context_menu(owner: HWND, paths: &[PathBuf]) -> Result<MenuResult, String> {
    if paths.is_empty() {
        return Ok(MenuResult::Done);
    }
    unsafe {
        // winit already initialized COM/OLE on this thread; this is a no-op then.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let mut pidls = Pidls(Vec::new());
        for p in paths {
            let w = wide(p.as_os_str());
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None).map_err(|e| format!("{}: {e}", p.display()))?;
            pidls.0.push(pidl);
        }
        // Parent folder of the first item; children are the last IDs of each.
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let folder: IShellFolder = SHBindToParent(pidls.0[0], Some(&mut child)).map_err(|e| e.to_string())?;
        let mut children: Vec<*const ITEMIDLIST> = Vec::new();
        for &p in &pidls.0 {
            let mut c: *mut ITEMIDLIST = std::ptr::null_mut();
            let _: IShellFolder = SHBindToParent(p, Some(&mut c)).map_err(|e| e.to_string())?;
            children.push(c);
        }
        let menu: IContextMenu = folder.GetUIObjectOf(owner, &children, None).map_err(|e| e.to_string())?;

        let hmenu = CreatePopupMenu().map_err(|e| e.to_string())?;
        const FIRST: u32 = 1;
        let result = (|| -> Result<MenuResult, String> {
            menu.QueryContextMenu(hmenu, 0, FIRST, 0x7FFF, CMF_NORMAL).ok().map_err(|e| e.to_string())?;
            let helper = helper_window().map_err(|e| e.to_string())?;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            ACTIVE_MENU.with(|m| *m.borrow_mut() = Some(menu.clone()));
            let _ = SetForegroundWindow(owner);
            let cmd = TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, helper, None);
            ACTIVE_MENU.with(|m| *m.borrow_mut() = None);
            let cmd = cmd.0 as u32;
            if cmd < FIRST {
                return Ok(MenuResult::Done);
            }
            let offset = (cmd - FIRST) as usize;

            // Rename needs an Explorer view; do it ourselves.
            let mut verb = [0u16; 64];
            if menu
                .GetCommandString(offset, GCS_VERBW, None, windows::core::PSTR(verb.as_mut_ptr().cast()), verb.len() as u32)
                .is_ok()
            {
                let len = verb.iter().position(|&c| c == 0).unwrap_or(verb.len());
                if String::from_utf16_lossy(&verb[..len]).eq_ignore_ascii_case("rename") {
                    return Ok(MenuResult::Rename);
                }
            }

            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                hwnd: owner,
                lpVerb: PCSTR(offset as *const u8),
                lpVerbW: PCWSTR(offset as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: pt,
                ..Default::default()
            };
            menu.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO)
                .map_err(|e| e.to_string())?;
            Ok(MenuResult::Done)
        })();
        let _ = DestroyMenu(hmenu);
        result
    }
}

// --------------------------------------------------------------- icons --

/// A small (16x16) system icon as RGBA pixels.
pub struct IconImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The shell's small icon for `path`. With `by_type`, only the extension
/// (or "folder") matters and the disk is not touched.
pub fn file_icon(path: &Path, is_dir: bool, by_type: bool) -> Option<IconImage> {
    unsafe {
        let w = wide(path.as_os_str());
        let mut info = SHFILEINFOW::default();
        let mut flags = SHGFI_ICON | SHGFI_SMALLICON;
        let attrs = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        if by_type {
            flags |= SHGFI_USEFILEATTRIBUTES;
        }
        let ok = SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs.0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let img = icon_to_rgba(info.hIcon);
        let _ = DestroyIcon(info.hIcon);
        img
    }
}

unsafe fn bitmap_bits(dc: windows::Win32::Graphics::Gdi::HDC, bmp: windows::Win32::Graphics::Gdi::HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let lines = GetDIBits(dc, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
    (lines != 0).then_some(buf)
}

unsafe fn icon_to_rgba(icon: HICON) -> Option<IconImage> {
    let mut ii = ICONINFO::default();
    GetIconInfo(icon, &mut ii).ok()?;
    let cleanup = |ii: &ICONINFO| {
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
    };
    if ii.hbmColor.is_invalid() {
        cleanup(&ii);
        return None; // monochrome icon: not worth supporting
    }
    let mut bm = BITMAP::default();
    GetObjectW(HGDIOBJ(ii.hbmColor.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast()));
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let dc = CreateCompatibleDC(None);
    let color = bitmap_bits(dc, ii.hbmColor, w, h);
    let mask = bitmap_bits(dc, ii.hbmMask, w, h);
    let _ = DeleteDC(dc);
    cleanup(&ii);

    let mut px = color?;
    let has_alpha = px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        p.swap(0, 2); // BGRA -> RGBA
        if !has_alpha {
            // Old-style icon: transparency comes from the AND mask (white = transparent).
            let transparent = mask.as_ref().is_some_and(|m| m[i * 4] != 0);
            p[3] = if transparent { 0 } else { 255 };
        }
    }
    Some(IconImage { width: w as usize, height: h as usize, rgba: px })
}

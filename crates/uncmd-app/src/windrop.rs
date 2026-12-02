//! Windows: accepting drops from other apps, also of "virtual" files with no
//! path on disk, such as Outlook mail attachments (or whole mails): their
//! contents are saved to a temporary folder and copied from there.
//!
//! winit's own drop target only accepts real files (CF_HDROP), so the
//! window gets this one instead.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use windows::core::{implement, Ref, HSTRING};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::StgCreateDocfile;
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGC_DEFAULT, STGM_CREATE, STGM_READWRITE, STGM_SHARE_EXCLUSIVE, STGMEDIUM,
    TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, FILEDESCRIPTORW, HDROP};

/// Items dropped on the window.
pub struct Dropped {
    pub paths: Vec<PathBuf>,
    /// Where, in physical pixels of the window's client area.
    pub pos: Option<egui::Pos2>,
    /// The temporary folder holding `paths` (virtual files): delete it after copying.
    pub temp: Option<PathBuf>,
}

pub type Queue = Arc<Mutex<Vec<Dropped>>>;

/// Replace the window's drop target with ours; drops go to the returned queue
/// (and wake up `ctx`).
pub fn register(hwnd: HWND, ctx: egui::Context) -> windows::core::Result<Queue> {
    let queue = Queue::default();
    let target: IDropTarget = DropTarget { hwnd, ctx, queue: queue.clone(), accept: Mutex::new(false) }.into();
    unsafe {
        let _ = RevokeDragDrop(hwnd); // winit's
        RegisterDragDrop(hwnd, &target)?;
    }
    Ok(queue)
}

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: HWND,
    ctx: egui::Context,
    queue: Queue,
    /// The data being dragged has files we can take.
    accept: Mutex<bool>,
}

fn formats() -> (u16, u16) {
    unsafe {
        (
            RegisterClipboardFormatW(&HSTRING::from("FileGroupDescriptorW")) as u16,
            RegisterClipboardFormatW(&HSTRING::from("FileContents")) as u16,
        )
    }
}

fn format(cf: u16, tymed: u32, index: i32) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed }
}

fn has(data: &IDataObject, cf: u16) -> bool {
    unsafe { data.QueryGetData(&format(cf, TYMED_HGLOBAL.0 as u32, -1)).is_ok() }
}

fn effect(accept: bool, allowed: *mut DROPEFFECT) {
    if allowed.is_null() {
        return;
    }
    unsafe {
        *allowed = if accept && (*allowed).0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        allowed: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let accept = data.as_ref().is_some_and(|d| has(d, CF_HDROP.0) || has(d, formats().0));
        *self.accept.lock().unwrap() = accept;
        effect(accept, allowed);
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, _pt: &POINTL, allowed: *mut DROPEFFECT) -> windows::core::Result<()> {
        effect(*self.accept.lock().unwrap(), allowed);
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        *self.accept.lock().unwrap() = false;
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        allowed: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let Some(data) = data.as_ref() else {
            effect(false, allowed);
            return Ok(());
        };
        let mut p = POINT { x: pt.x, y: pt.y };
        let pos = unsafe { ScreenToClient(self.hwnd, &mut p) }.as_bool().then(|| egui::pos2(p.x as f32, p.y as f32));
        let dropped = if has(data, CF_HDROP.0) {
            real_files(data).map(|paths| Dropped { paths, pos, temp: None })
        } else {
            virtual_files(data).map(|(paths, temp)| Dropped { paths, pos, temp: Some(temp) })
        };
        effect(dropped.is_some(), allowed);
        if let Some(d) = dropped.filter(|d| !d.paths.is_empty()) {
            self.queue.lock().unwrap().push(d);
            self.ctx.request_repaint();
        }
        Ok(())
    }
}

/// The paths of dropped real files (CF_HDROP).
fn real_files(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let mut medium = unsafe { data.GetData(&format(CF_HDROP.0, TYMED_HGLOBAL.0 as u32, -1)) }.ok()?;
    let mut paths = Vec::new();
    unsafe {
        let hglobal = medium.u.hGlobal;
        let ptr = GlobalLock(hglobal);
        if !ptr.is_null() {
            let hdrop = HDROP(ptr);
            for i in 0..DragQueryFileW(hdrop, u32::MAX, None) {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let n = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..n])));
            }
            let _ = GlobalUnlock(hglobal);
        }
        ReleaseStgMedium(&mut medium);
    }
    Some(paths)
}

/// The descriptors of dropped virtual files (FileGroupDescriptorW).
fn descriptors(data: &IDataObject, cf: u16) -> Option<Vec<FILEDESCRIPTORW>> {
    let mut medium = unsafe { data.GetData(&format(cf, TYMED_HGLOBAL.0 as u32, -1)) }.ok()?;
    let mut out = Vec::new();
    unsafe {
        let hglobal = medium.u.hGlobal;
        let ptr = GlobalLock(hglobal) as *const u8;
        if !ptr.is_null() {
            let size = GlobalSize(hglobal);
            let count = (ptr as *const u32).read_unaligned() as usize;
            let first = ptr.add(std::mem::size_of::<u32>()) as *const FILEDESCRIPTORW;
            let room = size.saturating_sub(std::mem::size_of::<u32>()) / std::mem::size_of::<FILEDESCRIPTORW>();
            for i in 0..count.min(room) {
                out.push(first.add(i).read_unaligned());
            }
            let _ = GlobalUnlock(hglobal);
        }
        ReleaseStgMedium(&mut medium);
    }
    Some(out)
}

/// Save the dropped virtual files into a new temporary folder; returns the
/// top-level items saved there, and the folder.
fn virtual_files(data: &IDataObject) -> Option<(Vec<PathBuf>, PathBuf)> {
    let (cf_group, cf_contents) = formats();
    let items = descriptors(data, cf_group)?;
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let temp = std::env::temp_dir()
        .join("uncmd-drop")
        .join(format!("{}-{}", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&temp).ok()?;
    let mut top: Vec<PathBuf> = Vec::new();
    for (i, d) in items.iter().enumerate() {
        let fname = d.cFileName; // (packed struct: copy the field)
        let n = fname.iter().position(|&c| c == 0).unwrap_or(fname.len());
        let name = String::from_utf16_lossy(&fname[..n]);
        // A relative path ("folder\file"): no "..", no drive or root.
        let parts: Vec<&str> =
            name.split(['\\', '/']).filter(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains(':')).collect();
        if parts.is_empty() {
            continue;
        }
        let mut dst = temp.clone();
        for p in &parts {
            dst.push(p);
        }
        let is_dir = d.dwFlags & 0x4 != 0 && d.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0; // FD_ATTRIBUTES
        if parts.len() == 1 && !is_dir {
            // Two attachments with the same name: "name (2).ext".
            dst = unique(dst);
        }
        let saved = if is_dir {
            std::fs::create_dir_all(&dst).is_ok()
        } else {
            let size = (d.dwFlags & 0x40 != 0).then(|| (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow)); // FD_FILESIZE
            dst.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok())
                && save_contents(data, cf_contents, i as i32, &dst, size).is_ok()
        };
        let first = temp.join(parts[0]);
        let first = if parts.len() == 1 { dst } else { first };
        if saved && !top.contains(&first) {
            top.push(first);
        }
    }
    Some((top, temp))
}

fn unique(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|k| path.with_file_name(format!("{stem} ({k}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(path)
}

/// Write the contents of virtual file `index` to `dst`.
fn save_contents(data: &IDataObject, cf: u16, index: i32, dst: &Path, size: Option<u64>) -> std::io::Result<()> {
    use std::io::Write;
    let tymed = (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0 | TYMED_ISTORAGE.0) as u32;
    let mut medium: STGMEDIUM =
        unsafe { data.GetData(&format(cf, tymed, index)) }.map_err(|e| std::io::Error::other(e.message()))?;
    let result = (|| unsafe {
        if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let hglobal = medium.u.hGlobal;
            let ptr = GlobalLock(hglobal) as *const u8;
            if ptr.is_null() {
                return Err(std::io::Error::other("no data"));
            }
            // (The memory block may be larger than the file.)
            let len = size.map_or(GlobalSize(hglobal), |s| (s as usize).min(GlobalSize(hglobal)));
            let r = std::fs::write(dst, std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hglobal);
            r
        } else if medium.tymed == TYMED_ISTREAM.0 as u32 {
            let Some(stream) = medium.u.pstm.as_ref() else { return Err(std::io::Error::other("no data")) };
            let mut file = std::io::BufWriter::new(std::fs::File::create(dst)?);
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let mut read = 0u32;
                let hr = stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read));
                if hr.is_err() {
                    return Err(std::io::Error::other(hr.message()));
                }
                if read == 0 {
                    break;
                }
                file.write_all(&buf[..read as usize])?;
            }
            file.flush()
        } else if medium.tymed == TYMED_ISTORAGE.0 as u32 {
            // A structured storage (an Outlook mail: a .msg file).
            let Some(src) = medium.u.pstg.as_ref() else { return Err(std::io::Error::other("no data")) };
            let dst = StgCreateDocfile(&HSTRING::from(dst.as_os_str()), STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, None)
                .map_err(|e| std::io::Error::other(e.message()))?;
            src.CopyTo(None, None, &dst).map_err(|e| std::io::Error::other(e.message()))?;
            dst.Commit(STGC_DEFAULT.0 as u32).map_err(|e| std::io::Error::other(e.message()))
        } else {
            Err(std::io::Error::other("unsupported data"))
        }
    })();
    unsafe { ReleaseStgMedium(&mut medium) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::OleInitialize;
    use windows::Win32::UI::Shell::SHCreateDataObject;

    fn hglobal(bytes: &[u8]) -> HGLOBAL {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
            let p = GlobalLock(h) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            h
        }
    }

    /// Like an Outlook attachment: a descriptor and the contents (as a stream),
    /// no file on disk.
    #[test]
    fn saves_virtual_files() {
        unsafe {
            let _ = OleInitialize(None);
            let data: IDataObject = SHCreateDataObject(None, None, None).unwrap();
            let (cf_group, cf_contents) = formats();

            let mut d = FILEDESCRIPTORW { dwFlags: 0x40, nFileSizeLow: 5, ..Default::default() };
            let name: Vec<u16> = "report.txt".encode_utf16().collect();
            let mut fname = [0u16; 260];
            fname[..name.len()].copy_from_slice(&name);
            d.cFileName = fname;
            let mut group = 1u32.to_le_bytes().to_vec();
            group.extend_from_slice(std::slice::from_raw_parts(
                (&d as *const FILEDESCRIPTORW).cast::<u8>(),
                std::mem::size_of::<FILEDESCRIPTORW>(),
            ));
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: hglobal(&group) },
                pUnkForRelease: Default::default(),
            };
            data.SetData(&format(cf_group, TYMED_HGLOBAL.0 as u32, -1), &medium, true).unwrap();

            let stream = CreateStreamOnHGlobal(hglobal(b"hello"), true).unwrap();
            let medium = STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: windows::Win32::System::Com::STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) },
                pUnkForRelease: Default::default(),
            };
            data.SetData(&format(cf_contents, TYMED_ISTREAM.0 as u32, 0), &medium, true).unwrap();

            let (paths, temp) = virtual_files(&data).expect("read");
            assert_eq!(paths, vec![temp.join("report.txt")]);
            assert_eq!(std::fs::read(&paths[0]).unwrap(), b"hello");
            let _ = std::fs::remove_dir_all(temp);
        }
    }
}

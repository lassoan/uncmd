//! Windows: thumbnails and large icons from the shell (the thumbnail
//! handlers Explorer uses: videos, HEIC, PDF, Office files, … depending on
//! what is installed).

use std::path::Path;

use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY, SIIGBF_THUMBNAILONLY,
};

use super::{Thumbnail, ThumbnailProvider};

/// Any file: Windows decides whether a thumbnail handler is installed for it
/// (it fails quickly when there is none, and the next provider is asked).
pub struct ShellThumbnails;

/// Types that never have a thumbnail handler (skip the call).
const NO_THUMBNAIL: &[&str] = &["txt", "log", "ini", "cfg", "conf", "md", "json", "toml", "yml", "yaml", "lock", "dll", "sys", "tmp"];

impl ThumbnailProvider for ShellThumbnails {
    fn name(&self) -> &str {
        "Windows thumbnail handlers"
    }

    fn handles(&self, ext: &str, _path: &Path) -> bool {
        !NO_THUMBNAIL.contains(&ext)
    }

    fn thumbnail(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String> {
        shell_image(path, max_size, false)
    }

    fn is_system(&self) -> bool {
        true
    }

    fn cached_thumbnail(&self, path: &Path, max_size: u32) -> Option<Result<Thumbnail, String>> {
        // Windows' thumbnail cache only: no handler runs, nothing is read.
        // (Without THUMBNAILONLY Windows answers with the type's icon.)
        Some(shell_image_with(path, max_size, SIIGBF(SIIGBF_INCACHEONLY.0 | SIIGBF_THUMBNAILONLY.0)))
    }
}

/// The shell's picture of `path` at about `size` pixels: its thumbnail
/// (fails if the file type has none), or with `icon_only` its large icon.
pub fn shell_image(path: &Path, size: u32, icon_only: bool) -> Result<Thumbnail, String> {
    shell_image_with(path, size, if icon_only { SIIGBF_ICONONLY } else { SIIGBF_THUMBNAILONLY })
}

fn shell_image_with(path: &Path, size: u32, flags: SIIGBF) -> Result<Thumbnail, String> {
    thread_local! {
        // The shell needs COM on the calling thread (a worker thread here).
        static COM: () = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        };
    }
    COM.with(|_| {});
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).map_err(|e| e.message())?;
        let side = size.clamp(16, 1024) as i32;
        let bmp = factory.GetImage(SIZE { cx: side, cy: side }, flags).map_err(|e| e.message())?;
        let mut bm = BITMAP::default();
        let got = GetObjectW(HGDIOBJ(bmp.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast()));
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut buf = vec![0u8; (w.max(0) * h * 4) as usize];
        let ok = got != 0 && w > 0 && h > 0 && {
            let dc = CreateCompatibleDC(None);
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down rows
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let lines = GetDIBits(dc, bmp, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            lines != 0
        };
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        if !ok {
            return Err("cannot read the shell bitmap".into());
        }
        // BGRA, premultiplied when there is alpha; all-zero alpha means opaque.
        let has_alpha = buf.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        for p in buf.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            if !has_alpha {
                p[3] = 255;
            } else if p[3] != 0 && p[3] != 255 {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Thumbnail::from_rgba(w as u32, h as u32, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_thumbnail_and_icon() {
        let dir = std::env::temp_dir().join(format!("uncmd-shell-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("red.png");
        image::RgbaImage::from_pixel(200, 100, image::Rgba([220, 20, 20, 255])).save(&png).unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, "x").unwrap();

        // Windows has a thumbnail handler for PNG: the content comes back.
        let t = shell_image(&png, 64, false).unwrap();
        assert!(t.width <= 64 && t.height <= 64 && t.width > t.height, "{t:?}");
        let mid = ((t.height / 2 * t.width + t.width / 2) * 4) as usize;
        assert!(t.rgba[mid] > 180 && t.rgba[mid + 1] < 80 && t.rgba[mid + 3] == 255, "red, opaque");
        // Once made, the PNG's thumbnail is in Windows' cache (what is used for
        // online files that must not be downloaded); a fresh file's is not.
        let fresh = dir.join("fresh.png");
        image::RgbaImage::from_pixel(80, 40, image::Rgba([0, 0, 200, 255])).save(&fresh).unwrap();
        assert!(ShellThumbnails.cached_thumbnail(&fresh, 64).unwrap().is_err(), "not cached yet");
        let cached = ShellThumbnails.cached_thumbnail(&png, 64).unwrap();
        assert!(cached.is_ok(), "made above, so in the cache: {cached:?}");
        // A text file has no thumbnail, but an icon.
        assert!(shell_image(&txt, 64, false).is_err());
        let icon = shell_image(&txt, 48, true).unwrap();
        assert!(icon.width >= 16 && icon.rgba.chunks(4).any(|p| p[3] > 0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

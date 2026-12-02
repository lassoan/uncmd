use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The user's home directory.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = "USERPROFILE";
    #[cfg(not(windows))]
    let var = "HOME";
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_dir())
}

/// Per-user configuration folder: %APPDATA% on Windows,
/// ~/Library/Application Support on macOS, $XDG_CONFIG_HOME or ~/.config elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    return std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    return home_dir().map(|h| h.join("Library").join("Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    return std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home_dir().map(|h| h.join(".config")));
}

/// A fresh folder under the temp dir for files opened from archives/servers.
pub fn temp_open_dir() -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir()
        .join("uncmd")
        .join(format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveKind {
    #[default]
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
    Other,
}

/// What the drive selector shows for a root: volume label, type and space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VolumeInfo {
    pub label: String,
    pub kind: DriveKind,
    pub free: Option<u64>,
    pub total: Option<u64>,
}

/// Volume label, drive type and free/total space of the volume holding `root`.
/// Fields that cannot be read stay empty (e.g. an empty card reader).
pub fn volume_info(root: &Path) -> VolumeInfo {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW};
        let w = HSTRING::from(root.as_os_str());
        let kind = match unsafe { GetDriveTypeW(&w) } {
            2 => DriveKind::Removable,
            3 => DriveKind::Fixed,
            4 => DriveKind::Network,
            5 => DriveKind::Optical,
            6 => DriveKind::Ram,
            _ => DriveKind::Other,
        };
        let mut name = [0u16; 261];
        let label = match unsafe { GetVolumeInformationW(&w, Some(&mut name), None, None, None, None) } {
            Ok(()) => String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]),
            Err(_) => String::new(),
        };
        let (mut free, mut total) = (0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(&w, Some(&mut free), Some(&mut total), None) }.is_ok();
        VolumeInfo { label, kind, free: ok.then_some(free), total: ok.then_some(total) }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(root.as_os_str().as_bytes()) else { return VolumeInfo::default() };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return VolumeInfo::default();
        }
        #[allow(clippy::unnecessary_cast)] // the field types differ between platforms
        let (frsize, bavail, blocks) = (st.f_frsize as u64, st.f_bavail as u64, st.f_blocks as u64);
        VolumeInfo { free: Some(bavail * frsize), total: Some(blocks * frsize), ..Default::default() }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = root;
        VolumeInfo::default()
    }
}

/// Quick-access locations shown above each panel: drives on Windows; root,
/// home and mounted volumes elsewhere. Each item is (label, path).
pub fn roots() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();

    #[cfg(windows)]
    {
        // Skip A:/B: (floppy probing can hang).
        for letter in b'C'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if std::fs::metadata(&root).is_ok() {
                out.push((format!("{}:", letter as char), PathBuf::from(root)));
            }
        }
    }

    #[cfg(not(windows))]
    {
        out.push(("/".to_owned(), PathBuf::from("/")));
    }

    if let Some(home) = home_dir() {
        out.push(("~".to_owned(), home));
    }

    #[cfg(target_os = "macos")]
    push_children(&mut out, Path::new("/Volumes"));

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let user = std::env::var("USER").unwrap_or_default();
        push_children(&mut out, &Path::new("/media").join(&user));
        push_children(&mut out, &Path::new("/run/media").join(&user));
        push_children(&mut out, Path::new("/mnt"));
    }

    out
}

#[cfg(unix)]
fn push_children(out: &mut Vec<(String, PathBuf)>, dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    items.sort();
    out.extend(items);
}

/// Open `path` with the OS default application, or (if `edit`) a text editor.
pub fn open_with_system(path: &Path, edit: bool) -> io::Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new(if edit { "notepad.exe" } else { "explorer.exe" });
        c.arg(path);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        if edit {
            c.arg("-t");
        }
        c.arg(path);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        // Terminal editors ($EDITOR) need a terminal; use the desktop default.
        let _ = edit;
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };

    let mut child = cmd.spawn()?;
    // Reap the child so it does not linger as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

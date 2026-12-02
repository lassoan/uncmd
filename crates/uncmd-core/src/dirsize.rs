//! Size of a folder's content (Space / Alt+Shift+Enter in the panel).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::listing::is_online;

/// What a folder holds, counted recursively.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirSize {
    /// Sum of all file sizes.
    pub total: u64,
    /// The part stored on this computer: online-only (cloud placeholder)
    /// files are not counted here.
    pub local: u64,
    pub files: u64,
    pub dirs: u64,
    /// Files whose content is only in the cloud.
    pub online_files: u64,
    /// Folders that could not be read (no permission, …).
    pub unreadable: u64,
    /// False while still counting (the numbers grow).
    pub done: bool,
}

impl DirSize {
    /// Whether the folder has cloud files not stored locally.
    pub fn has_online(&self) -> bool {
        self.online_files > 0
    }
}

/// Count `dir` recursively. Symbolic links and junctions are not followed
/// (no loops, nothing counted twice). `progress` gets the running numbers
/// a few times per second; the final numbers are returned (`done` set).
pub fn measure(dir: &Path, cancel: &AtomicBool, mut progress: impl FnMut(&DirSize)) -> DirSize {
    let mut size = DirSize::default();
    let mut stack = vec![dir.to_path_buf()];
    let mut last = Instant::now();
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return size;
        }
        let Ok(rd) = std::fs::read_dir(&d) else {
            size.unreadable += 1;
            continue;
        };
        for de in rd.flatten() {
            // Does not follow links; reads no file content (no downloads).
            let Ok(meta) = de.metadata() else { continue };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                size.dirs += 1;
                stack.push(de.path());
            } else {
                size.files += 1;
                size.total += meta.len();
                if is_online(&meta) {
                    size.online_files += 1;
                } else {
                    size.local += meta.len();
                }
            }
        }
        if last.elapsed() > Duration::from_millis(150) {
            progress(&size);
            last = Instant::now();
        }
    }
    size.done = true;
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_recursively() {
        let d = std::env::temp_dir().join(format!("uncmd-dirsize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        std::fs::write(d.join("x.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.join("a").join("y.bin"), vec![0u8; 200]).unwrap();
        std::fs::write(d.join("a").join("b").join("z.bin"), vec![0u8; 30]).unwrap();
        let cloud = d.join("a").join("cloud.bin");
        std::fs::write(&cloud, vec![0u8; 5]).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").arg("+O").arg(&cloud).status().unwrap().success());

        let s = measure(&d, &AtomicBool::new(false), |_| {});
        assert!(s.done);
        assert_eq!((s.total, s.files, s.dirs), (1235, 4, 2));
        if cfg!(windows) {
            assert_eq!((s.local, s.online_files), (1230, 1), "the offline file is not stored locally");
            assert!(s.has_online());
        } else {
            assert_eq!(s.local, 1235);
        }
        // Cancelled: stops early, not done.
        assert!(!measure(&d, &AtomicBool::new(true), |_| {}).done);
        std::fs::remove_dir_all(d).unwrap();
    }
}

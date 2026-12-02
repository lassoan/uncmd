//! Folder sizes counted in the background (Space, Alt+Shift+Enter), shown
//! in the Size column instead of <DIR> while uncmd runs.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use uncmd_core::dirsize::{measure, DirSize};
use uncmd_core::util::format_size;

#[derive(Default)]
struct Shared {
    sizes: Mutex<HashMap<PathBuf, DirSize>>,
    queue: Mutex<VecDeque<PathBuf>>,
    /// Stops the folder being counted now (set by `clear`).
    current_cancel: Mutex<Option<Arc<AtomicBool>>>,
    running: AtomicBool,
}

#[derive(Default)]
pub struct DirSizes {
    shared: Arc<Shared>,
}

impl DirSizes {
    /// Count these folders (in order, one after the other) unless known.
    pub fn request(&self, ctx: &egui::Context, dirs: impl IntoIterator<Item = PathBuf>) {
        {
            let sizes = self.shared.sizes.lock().unwrap();
            let mut q = self.shared.queue.lock().unwrap();
            for d in dirs {
                if !sizes.contains_key(&d) && !q.contains(&d) {
                    q.push_back(d);
                }
            }
        }
        if self.shared.running.swap(true, Ordering::SeqCst) {
            return; // the worker picks the new ones up
        }
        let shared = self.shared.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || loop {
            while let Some(dir) = shared.queue.lock().unwrap().pop_front() {
                let cancel = Arc::new(AtomicBool::new(false));
                *shared.current_cancel.lock().unwrap() = Some(cancel.clone());
                shared.sizes.lock().unwrap().insert(dir.clone(), DirSize::default());
                let size = measure(&dir, &cancel, |partial| {
                    if !cancel.load(Ordering::SeqCst) {
                        shared.sizes.lock().unwrap().insert(dir.clone(), *partial);
                        ctx.request_repaint();
                    }
                });
                if !cancel.load(Ordering::SeqCst) {
                    shared.sizes.lock().unwrap().insert(dir, size);
                    ctx.request_repaint();
                }
            }
            shared.running.store(false, Ordering::SeqCst);
            // A request that came in just now saw "running": continue for it.
            if shared.queue.lock().unwrap().is_empty() || shared.running.swap(true, Ordering::SeqCst) {
                break;
            }
        });
    }

    pub fn get(&self, dir: &Path) -> Option<DirSize> {
        self.shared.sizes.lock().unwrap().get(dir).copied()
    }

    /// Forget all sizes and stop counting (folders changed: Refresh).
    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().clear();
        if let Some(c) = self.shared.current_cancel.lock().unwrap().as_ref() {
            c.store(true, Ordering::SeqCst);
        }
        self.shared.sizes.lock().unwrap().clear();
    }

    /// Whether counting is going on (for tests).
    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }
}

/// Text for the Size column: the total, and for cloud folders also the part
/// stored locally; "…" while counting.
pub fn size_text(s: &DirSize) -> String {
    let mut t = if s.has_online() {
        format!("{} ({} local)", format_size(s.total), format_size(s.local))
    } else {
        format_size(s.total)
    };
    if !s.done {
        t.insert(0, '…');
    }
    t
}

/// Hover text with all the numbers.
pub fn size_details(s: &DirSize) -> String {
    let mut t = format!(
        "{} in {} file(s), {} folder(s)",
        uncmd_core::util::format_bytes_exact(s.total) + " bytes",
        s.files,
        s.dirs
    );
    if s.has_online() {
        t += &format!(
            "\nStored locally: {} ({} bytes)\nOnline only (not downloaded): {} file(s), {}",
            format_size(s.local),
            uncmd_core::util::format_bytes_exact(s.local),
            s.online_files,
            format_size(s.total - s.local)
        );
    }
    if s.unreadable > 0 {
        t += &format!("\n{} folder(s) could not be read", s.unreadable);
    }
    if !s.done {
        t += "\nCounting…";
    }
    t
}

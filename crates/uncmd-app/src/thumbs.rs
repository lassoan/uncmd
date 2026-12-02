//! Thumbnails for the grid view, made on background threads and kept as
//! textures. Only items drawn in the last frames are worked on, newest
//! request first, so scrolling quickly through a big folder stays smooth.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

use eframe::egui;
use uncmd_core::listing::Entry;
use uncmd_core::thumbnail::{SourceOrder, Thumbnail, Thumbnailer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    /// A picture of the content (image, video frame, …).
    Content,
    /// Only a cached picture: the file is online and must not be downloaded.
    Cached,
    /// Windows: the shell's large icon (shared per file type where possible).
    #[allow(dead_code)] // only requested on Windows
    Icon,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    /// The file, or ".ext" / "<folder>" for icons shared by a type.
    id: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
    px: u32,
    kind: Kind,
    /// System or built-in thumbnailers first (a changed setting makes new thumbnails).
    order: SourceOrder,
}

enum Slot {
    Pending,
    Ready { tex: egui::TextureHandle, used: u64 },
    Failed,
}

struct Request {
    key: Key,
    path: PathBuf,
    frame: u64,
}

#[derive(Default)]
struct Queue {
    items: Vec<Request>,
    quit: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    done: Mutex<Vec<(Key, Result<Thumbnail, String>)>>,
    thumbnailer: Thumbnailer,
    ctx: Mutex<Option<egui::Context>>,
}

pub struct ThumbService {
    shared: Arc<Shared>,
    slots: HashMap<Key, Slot>,
    frame: u64,
    workers_started: bool,
    /// Which kind of thumbnailer is asked first (Settings).
    pub order: SourceOrder,
}

/// Textures kept; the least recently drawn are dropped beyond this.
const MAX_TEXTURES: usize = 600;

impl Default for ThumbService {
    fn default() -> Self {
        Self::new(Thumbnailer::with_builtin())
    }
}

impl ThumbService {
    pub fn new(thumbnailer: Thumbnailer) -> Self {
        ThumbService {
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue::default()),
                wake: Condvar::new(),
                done: Mutex::new(Vec::new()),
                thumbnailer,
                ctx: Mutex::new(None),
            }),
            slots: HashMap::new(),
            frame: 0,
            workers_started: false,
            order: SourceOrder::default(),
        }
    }

    /// Call once per frame before drawing: takes finished thumbnails, drops
    /// requests for items no longer on screen, bounds the texture memory.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        let finished = std::mem::take(&mut *self.shared.done.lock().unwrap());
        for (key, result) in finished {
            let slot = match result {
                Ok(t) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba);
                    let tex = ctx.load_texture(format!("thumb:{}", key.id.display()), image, egui::TextureOptions::LINEAR);
                    Slot::Ready { tex, used: self.frame }
                }
                Err(_) => Slot::Failed,
            };
            self.slots.insert(key, slot);
        }
        // Items not drawn in the last two frames have scrolled away.
        let stale = self.frame.saturating_sub(2);
        let mut q = self.shared.queue.lock().unwrap();
        let mut dropped = Vec::new();
        q.items.retain(|r| {
            let keep = r.frame >= stale;
            if !keep {
                dropped.push(r.key.clone());
            }
            keep
        });
        drop(q);
        for k in dropped {
            self.slots.remove(&k);
        }
        let ready = self.slots.values().filter(|s| matches!(s, Slot::Ready { .. })).count();
        if ready > MAX_TEXTURES {
            let mut used: Vec<(u64, Key)> = self
                .slots
                .iter()
                .filter_map(|(k, s)| if let Slot::Ready { used, .. } = s { Some((*used, k.clone())) } else { None })
                .collect();
            used.sort_by_key(|(u, _)| *u);
            for (_, k) in used.into_iter().take(ready - MAX_TEXTURES) {
                self.slots.remove(&k);
            }
        }
    }

    /// Whether `entry` can have a content thumbnail (by name only).
    pub fn supports(&self, entry: &Entry) -> bool {
        !entry.is_dir && self.shared.thumbnailer.supports(&entry.path)
    }

    /// The content thumbnail of a local file at `px` pixels, if ready; else
    /// it is requested (None also when the file has none: draw an icon).
    /// Without `download`, online files only get cached thumbnails.
    pub fn content(&mut self, ctx: &egui::Context, entry: &Entry, px: u32, download: bool) -> Option<egui::TextureHandle> {
        if !self.supports(entry) {
            return None;
        }
        let kind = if entry.online && !download { Kind::Cached } else { Kind::Content };
        let key = Key { id: entry.path.clone(), modified: entry.modified, size: entry.size, px, kind, order: self.order };
        self.get(ctx, key, &entry.path)
    }

    /// Windows: the shell's large icon for `entry` (shared per type, except
    /// for files with their own icons).
    #[cfg(windows)]
    pub fn icon(&mut self, ctx: &egui::Context, entry: &Entry, px: u32) -> Option<egui::TextureHandle> {
        const OWN_ICON: &[&str] = &["exe", "lnk", "ico", "url", "msc", "cpl", "scr", "appref-ms"];
        let ext = entry.extension().to_ascii_lowercase();
        let (id, modified, size) = if entry.is_dir {
            (PathBuf::from("<folder>"), None, 0)
        } else if OWN_ICON.contains(&ext.as_str()) && !entry.online {
            // (An online file's own icon would need its content: use the type's.)
            (entry.path.clone(), entry.modified, entry.size)
        } else {
            (PathBuf::from(format!(".{ext}")), None, 0)
        };
        let key = Key { id, modified, size, px, kind: Kind::Icon, order: SourceOrder::default() };
        self.get(ctx, key, &entry.path)
    }

    fn get(&mut self, ctx: &egui::Context, key: Key, path: &Path) -> Option<egui::TextureHandle> {
        match self.slots.get_mut(&key) {
            Some(Slot::Ready { tex, used }) => {
                *used = self.frame;
                return Some(tex.clone());
            }
            Some(Slot::Failed) => return None,
            Some(Slot::Pending) => {
                // Still wanted: keep it from being dropped as scrolled away.
                let mut q = self.shared.queue.lock().unwrap();
                if let Some(r) = q.items.iter_mut().find(|r| r.key == key) {
                    r.frame = self.frame;
                }
                return None;
            }
            None => {}
        }
        self.start_workers(ctx);
        self.slots.insert(key.clone(), Slot::Pending);
        self.shared.queue.lock().unwrap().items.push(Request { key, path: path.to_path_buf(), frame: self.frame });
        self.shared.wake.notify_one();
        None
    }

    fn start_workers(&mut self, ctx: &egui::Context) {
        *self.shared.ctx.lock().unwrap() = Some(ctx.clone());
        if self.workers_started {
            return;
        }
        self.workers_started = true;
        let n = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1)).clamp(1, 4);
        for i in 0..n {
            let shared = self.shared.clone();
            let _ = std::thread::Builder::new().name(format!("uncmd-thumbs-{i}")).spawn(move || worker(&shared));
        }
    }

    /// Number of content thumbnails ready, not counting icons (for tests).
    #[cfg(test)]
    pub fn ready_count(&self) -> usize {
        self.slots.iter().filter(|(k, s)| k.kind != Kind::Icon && matches!(s, Slot::Ready { .. })).count()
    }
}

impl Drop for ThumbService {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().quit = true;
        self.shared.wake.notify_all();
    }
}

fn worker(shared: &Shared) {
    loop {
        let req = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if q.quit {
                    return;
                }
                // Newest request first: what the user looks at right now.
                if let Some(i) = (0..q.items.len()).max_by_key(|&i| q.items[i].frame) {
                    break q.items.swap_remove(i);
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        let result = match req.key.kind {
            Kind::Content => {
                let mut t = shared.thumbnailer.clone(); // cheap: the providers are shared
                t.order = req.key.order;
                t.generate(&req.path, req.key.px)
            }
            Kind::Cached => {
                let mut t = shared.thumbnailer.clone();
                t.order = req.key.order;
                t.generate_without_download(&req.path, req.key.px)
            }
            #[cfg(windows)]
            Kind::Icon => uncmd_core::thumbnail::shell::shell_image(&req.path, req.key.px, true).map(|t| t.fit(req.key.px)),
            #[cfg(not(windows))]
            Kind::Icon => Err("no system icons".to_owned()),
        };
        shared.done.lock().unwrap().push((req.key, result));
        if let Some(ctx) = shared.ctx.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }
}

//! Background file operations (copy, move, delete) with progress reporting,
//! cancellation and interactive overwrite conflicts.
//!
//! A [`Job`] runs on its own thread. The UI polls [`Job::progress`] each
//! frame; when `progress.conflict` is set, the worker blocks until the UI
//! calls [`Job::resolve`]. Per-item errors are collected in
//! `progress.errors` and do not stop the job.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::remote::RemoteFs;

mod archive;
mod remote;

type Notify = Arc<dyn Fn() + Send + Sync>;

/// Error returned from stream callbacks when the job is cancelled.
fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Counts streamed bytes into the job progress and aborts on cancel. Cheap to
/// create; usable inside callbacks that cannot borrow the `Worker`.
struct ByteSink {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    notify: Notify,
    last: Instant,
}

impl ByteSink {
    fn add(&mut self, n: usize) -> io::Result<()> {
        if self.cancel.load(Relaxed) {
            return Err(cancelled_error());
        }
        self.progress.lock().unwrap().done_bytes += n as u64;
        if self.last.elapsed() >= Duration::from_millis(50) {
            self.last = Instant::now();
            (self.notify)();
        }
        Ok(())
    }
}

/// A `Read` adapter that reports progress and stops on cancel.
struct ProgressReader<R> {
    inner: R,
    sink: ByteSink,
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.sink.add(n)?;
        Ok(n)
    }
}

/// Where copied/moved items go.
#[derive(Clone, Debug)]
pub enum Target {
    /// Put each source inside this folder (created if missing).
    IntoDir(PathBuf),
    /// Copy/move the single source to exactly this path (rename).
    Exact(PathBuf),
}

#[derive(Clone, Debug)]
pub enum Operation {
    Copy { sources: Vec<PathBuf>, target: Target },
    Move { sources: Vec<PathBuf>, target: Target },
    Delete { sources: Vec<PathBuf>, permanent: bool },
    /// Extract archive members `items` (and everything below them; empty = all) into
    /// `dest`, with paths relative to the archive folder `base` ("" = root).
    Extract { archive: PathBuf, items: Vec<String>, base: String, dest: PathBuf },
    /// Create the zip file `archive` from local `sources`.
    Pack { sources: Vec<PathBuf>, archive: PathBuf },
    /// Copy remote `sources` into the local folder `dest` (move if `delete_source`).
    Download { fs: Arc<dyn RemoteFs>, sources: Vec<String>, dest: PathBuf, delete_source: bool },
    /// Copy local `sources` into the remote folder `dest` (move if `delete_source`).
    Upload { fs: Arc<dyn RemoteFs>, sources: Vec<PathBuf>, dest: String, delete_source: bool },
    RemoteDelete { fs: Arc<dyn RemoteFs>, sources: Vec<String> },
}

impl Operation {
    pub fn title(&self) -> String {
        let (verb, n) = match self {
            Operation::Copy { sources, .. } => ("Copy", sources.len()),
            Operation::Move { sources, .. } => ("Move", sources.len()),
            Operation::Delete { sources, permanent: true } => ("Delete", sources.len()),
            Operation::Delete { sources, permanent: false } => ("Move to trash", sources.len()),
            Operation::Extract { items, .. } => ("Extract", items.len()),
            Operation::Pack { sources, .. } => ("Pack", sources.len()),
            Operation::Download { sources, delete_source: false, .. } => ("Download", sources.len()),
            Operation::Download { sources, delete_source: true, .. } => ("Download and delete", sources.len()),
            Operation::Upload { sources, delete_source: false, .. } => ("Upload", sources.len()),
            Operation::Upload { sources, delete_source: true, .. } => ("Upload and delete", sources.len()),
            Operation::RemoteDelete { sources, .. } => ("Delete", sources.len()),
        };
        format!("{verb} {n} item(s)")
    }
}

/// Answer to an overwrite conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Overwrite,
    Skip,
    OverwriteAll,
    SkipAll,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct Conflict {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_modified: Option<SystemTime>,
    pub dst_modified: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Scanning,
    Working,
    Done,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub title: String,
    pub phase: Phase,
    /// 0 when unknown (e.g. moves that are plain renames).
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub current: String,
    pub conflict: Option<Conflict>,
    pub errors: Vec<String>,
}

impl Progress {
    fn new(title: String) -> Self {
        Self {
            title,
            phase: Phase::Scanning,
            total_bytes: 0,
            done_bytes: 0,
            total_items: 0,
            done_items: 0,
            current: String::new(),
            conflict: None,
            errors: Vec::new(),
        }
    }

    /// 0..=1, by bytes when known, else by items.
    pub fn fraction(&self) -> Option<f32> {
        if self.total_bytes > 0 {
            Some((self.done_bytes as f64 / self.total_bytes as f64).min(1.0) as f32)
        } else if self.total_items > 0 {
            Some((self.done_items as f64 / self.total_items as f64).min(1.0) as f32)
        } else {
            None
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Done | Phase::Cancelled)
    }
}

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

/// Handle to a running operation. Dropping it cancels pending conflicts.
pub struct Job {
    pub id: u64,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    resolve_tx: Sender<Resolution>,
    handle: Option<JoinHandle<()>>,
}

impl Job {
    /// Start `op` on a new thread. `notify` is called (throttled) whenever
    /// progress changes, e.g. to request a UI repaint.
    pub fn spawn(op: Operation, notify: impl Fn() + Send + Sync + 'static) -> Job {
        let progress = Arc::new(Mutex::new(Progress::new(op.title())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (resolve_tx, rx) = mpsc::channel();
        let mut worker = Worker {
            progress: progress.clone(),
            cancel: cancel.clone(),
            rx,
            policy: None,
            notify: Arc::new(notify),
            last_notify: Instant::now(),
        };
        let handle = std::thread::Builder::new()
            .name("uncmd-job".to_owned())
            .spawn(move || {
                let result = worker.run(op);
                worker.finish(result);
            })
            .expect("failed to spawn job thread");
        Job {
            id: NEXT_JOB_ID.fetch_add(1, Relaxed),
            progress,
            cancel,
            resolve_tx,
            handle: Some(handle),
        }
    }

    /// Snapshot of the current progress.
    pub fn progress(&self) -> Progress {
        self.progress.lock().unwrap().clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    /// Answer the pending conflict.
    pub fn resolve(&self, r: Resolution) {
        let _ = self.resolve_tx.send(r);
    }

    /// Block until the job finishes; returns the final progress.
    pub fn wait(mut self) -> Progress {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.progress()
    }
}

struct Cancelled;
type Step = Result<(), Cancelled>;

enum CopyErr {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for CopyErr {
    fn from(e: io::Error) -> Self {
        CopyErr::Io(e)
    }
}

struct Worker {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Resolution>,
    /// Some(true) = overwrite all, Some(false) = skip all.
    policy: Option<bool>,
    notify: Notify,
    last_notify: Instant,
}

impl Worker {
    // ---- progress helpers ----

    fn update(&mut self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap());
        self.ping(false);
    }

    fn ping(&mut self, force: bool) {
        if force || self.last_notify.elapsed() >= Duration::from_millis(50) {
            self.last_notify = Instant::now();
            (self.notify)();
        }
    }

    fn check_cancel(&self) -> Step {
        if self.cancel.load(Relaxed) {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    fn error(&mut self, msg: String) {
        self.update(|p| p.errors.push(msg));
        self.ping(true);
    }

    fn set_current(&mut self, path: &Path) {
        let s = path.display().to_string();
        self.update(|p| p.current = s);
    }

    fn item_done(&mut self) {
        self.update(|p| p.done_items += 1);
    }

    fn add_bytes(&mut self, n: u64) {
        self.update(|p| p.done_bytes += n);
    }

    fn finish(&mut self, result: Step) {
        self.update(|p| {
            p.conflict = None;
            p.current.clear();
            p.phase = if result.is_ok() { Phase::Done } else { Phase::Cancelled };
        });
        self.ping(true);
    }

    // ---- dispatch ----

    fn run(&mut self, op: Operation) -> Step {
        match op {
            Operation::Copy { sources, target } => self.transfer(sources, target, false),
            Operation::Move { sources, target } => self.transfer(sources, target, true),
            Operation::Delete { sources, permanent } => self.delete(sources, permanent),
            Operation::Extract { archive, items, base, dest } => self.extract(&archive, &items, &base, &dest),
            Operation::Pack { sources, archive } => self.pack(sources, &archive),
            Operation::Download { fs, sources, dest, delete_source } => {
                self.download(fs, sources, &dest, delete_source)
            }
            Operation::Upload { fs, sources, dest, delete_source } => self.upload(fs, sources, &dest, delete_source),
            Operation::RemoteDelete { fs, sources } => self.remote_delete(fs, sources),
        }
    }

    fn byte_sink(&self) -> ByteSink {
        ByteSink {
            progress: self.progress.clone(),
            cancel: self.cancel.clone(),
            notify: self.notify.clone(),
            last: Instant::now(),
        }
    }

    fn set_totals(&mut self, items: u64, bytes: u64) {
        self.update(|p| {
            p.total_items = items;
            p.total_bytes = bytes;
            p.phase = Phase::Working;
        });
    }

    /// Write the local file `dst` from a streamed source (archive member,
    /// remote file). Asks before overwriting. Ok(true) if written.
    fn write_local(
        &mut self,
        label: &Path,
        dst: &Path,
        size: u64,
        modified: Option<SystemTime>,
        fill: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>,
    ) -> Result<bool, Cancelled> {
        self.check_cancel()?;
        self.set_current(label);
        if let Ok(dm) = fs::symlink_metadata(dst) {
            if dm.is_dir() {
                self.error(format!("{}: a folder with this name already exists", dst.display()));
                self.add_bytes(size);
                self.item_done();
                return Ok(false);
            }
            let ask = ConflictInfo::new(label, dst, size, modified, Some(&dm));
            if !self.ask(ask)? {
                self.add_bytes(size);
                self.item_done();
                return Ok(false);
            }
            clear_readonly(dst);
        }
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let before = self.progress.lock().unwrap().done_bytes;
        let mut sink = self.byte_sink();
        let result = File::create(dst).and_then(|mut out| {
            fill(&mut |chunk: &[u8]| {
                out.write_all(chunk)?;
                sink.add(chunk.len())
            })?;
            out.flush()?;
            if let Some(t) = modified {
                let _ = out.set_modified(t);
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                self.item_done();
                Ok(true)
            }
            Err(e) => {
                let _ = fs::remove_file(dst);
                if self.cancel.load(Relaxed) {
                    return Err(Cancelled);
                }
                self.error(format!("{} -> {}: {e}", label.display(), dst.display()));
                let copied = self.progress.lock().unwrap().done_bytes - before;
                self.add_bytes(size.saturating_sub(copied));
                self.item_done();
                Ok(false)
            }
        }
    }

    // ---- copy / move ----

    fn transfer(&mut self, sources: Vec<PathBuf>, target: Target, is_move: bool) -> Step {
        if let Target::IntoDir(dir) = &target {
            if let Err(e) = fs::create_dir_all(dir) {
                self.error(format!("Cannot create {}: {e}", dir.display()));
                return Ok(());
            }
        }

        let mut pairs = Vec::new();
        for src in sources {
            let dst = match &target {
                Target::IntoDir(dir) => match src.file_name() {
                    Some(name) => dir.join(name),
                    None => {
                        self.error(format!("{}: cannot copy a root folder", src.display()));
                        continue;
                    }
                },
                Target::Exact(p) => p.clone(),
            };
            let same = same_file(&src, &dst);
            // Moving "a.txt" to "A.txt" on a case-insensitive file system is a rename.
            let case_rename = same && is_move && src != dst;
            if same && !case_rename {
                self.error(format!("{}: source and destination are the same", src.display()));
                continue;
            }
            if src.is_dir() && !case_rename && is_inside(&dst, &src) {
                self.error(format!("{}: cannot copy or move a folder into itself", src.display()));
                continue;
            }
            pairs.push((src, dst, case_rename));
        }

        if is_move {
            let n = pairs.len() as u64;
            self.update(|p| {
                p.total_items = n;
                p.phase = Phase::Working;
            });
        } else {
            let (mut items, mut bytes) = (0, 0);
            for (src, _, _) in &pairs {
                self.scan(src, &mut items, &mut bytes)?;
            }
            self.update(|p| {
                p.total_items = items;
                p.total_bytes = bytes;
                p.phase = Phase::Working;
            });
        }

        for (src, dst, case_rename) in pairs {
            self.check_cancel()?;
            if case_rename {
                self.set_current(&src);
                if let Err(e) = fs::rename(&src, &dst) {
                    self.error(format!("{} -> {}: {e}", src.display(), dst.display()));
                }
                self.item_done();
            } else if is_move {
                self.move_item(&src, &dst, 0)?;
            } else {
                self.copy_item(&src, &dst)?;
            }
        }
        Ok(())
    }

    /// Count items and bytes below `path` (symlinks are not followed).
    fn scan(&mut self, path: &Path, items: &mut u64, bytes: &mut u64) -> Step {
        self.check_cancel()?;
        let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
        *items += 1;
        if meta.is_dir() {
            if items.is_multiple_of(256) {
                self.set_current(path);
            }
            if let Ok(rd) = fs::read_dir(path) {
                for e in rd.flatten() {
                    self.scan(&e.path(), items, bytes)?;
                }
            }
        } else if meta.is_file() {
            *bytes += meta.len();
        } else if let Ok(m) = fs::metadata(path) {
            // Symlink: on Windows it is copied by content.
            if cfg!(windows) && m.is_file() {
                *bytes += m.len();
            }
        }
        Ok(())
    }

    fn copy_item(&mut self, src: &Path, dst: &Path) -> Step {
        self.check_cancel()?;
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("{}: {e}", src.display()));
                return Ok(());
            }
        };
        self.set_current(src);

        #[cfg(unix)]
        if meta.file_type().is_symlink() {
            self.copy_symlink(src, dst, &meta, false)?;
            return Ok(());
        }
        // Windows: follow symlinks and copy the content.
        let meta = if meta.file_type().is_symlink() {
            match fs::metadata(src) {
                Ok(m) => m,
                Err(e) => {
                    self.error(format!("{}: {e}", src.display()));
                    return Ok(());
                }
            }
        } else {
            meta
        };

        if meta.is_dir() {
            self.copy_dir(src, dst, &meta)
        } else {
            self.copy_file(src, dst, &meta, false).map(|_| ())
        }
    }

    fn copy_dir(&mut self, src: &Path, dst: &Path, meta: &fs::Metadata) -> Step {
        match fs::symlink_metadata(dst) {
            Ok(m) if m.is_dir() => {} // merge into the existing folder
            Ok(_) => {
                self.error(format!("{}: a file with this name already exists", dst.display()));
                return Ok(());
            }
            Err(_) => {
                if let Err(e) = fs::create_dir(dst) {
                    self.error(format!("Cannot create {}: {e}", dst.display()));
                    return Ok(());
                }
            }
        }
        self.item_done();
        for child in sorted_children(src, |msg| self.error(msg)) {
            let name = child.file_name().expect("read_dir entries have names").to_owned();
            self.copy_item(&child, &dst.join(name))?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        Ok(())
    }

    /// Returns Ok(true) if the file was copied.
    fn copy_file(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &fs::Metadata,
        confirmed: bool,
    ) -> Result<bool, Cancelled> {
        if !confirmed && fs::symlink_metadata(dst).is_ok() && !self.ask_overwrite(src, dst, meta)? {
            self.add_bytes(meta.len());
            self.item_done();
            return Ok(false);
        }
        let before = self.progress.lock().unwrap().done_bytes;
        match self.copy_file_data(src, dst, meta) {
            Ok(()) => {
                self.item_done();
                Ok(true)
            }
            Err(CopyErr::Cancelled) => {
                let _ = fs::remove_file(dst);
                Err(Cancelled)
            }
            Err(CopyErr::Io(e)) => {
                let _ = fs::remove_file(dst);
                self.error(format!("{} -> {}: {e}", src.display(), dst.display()));
                // Keep the byte total consistent.
                let copied = self.progress.lock().unwrap().done_bytes - before;
                self.add_bytes(meta.len().saturating_sub(copied));
                self.item_done();
                Ok(false)
            }
        }
    }

    fn copy_file_data(&mut self, src: &Path, dst: &Path, meta: &fs::Metadata) -> Result<(), CopyErr> {
        let mut input = File::open(src)?;
        // A read-only destination cannot be overwritten.
        if let Ok(m) = fs::metadata(dst) {
            let mut perms = m.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(dst, perms);
            }
        }
        let mut output = File::create(dst)?;
        let mut buf = vec![0u8; (meta.len().clamp(8 * 1024, 1024 * 1024)) as usize];
        loop {
            if self.cancel.load(Relaxed) {
                return Err(CopyErr::Cancelled);
            }
            let n = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            output.write_all(&buf[..n])?;
            self.add_bytes(n as u64);
        }
        output.flush()?;
        if let Ok(t) = meta.modified() {
            let _ = output.set_modified(t);
        }
        drop(output);
        let _ = fs::set_permissions(dst, meta.permissions());
        Ok(())
    }

    #[cfg(unix)]
    fn copy_symlink(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &fs::Metadata,
        confirmed: bool,
    ) -> Result<bool, Cancelled> {
        let link = match fs::read_link(src) {
            Ok(l) => l,
            Err(e) => {
                self.error(format!("{}: {e}", src.display()));
                return Ok(false);
            }
        };
        if fs::symlink_metadata(dst).is_ok() {
            if !confirmed && !self.ask_overwrite(src, dst, meta)? {
                self.item_done();
                return Ok(false);
            }
            if let Err(e) = fs::remove_file(dst) {
                self.error(format!("{}: {e}", dst.display()));
                return Ok(false);
            }
        }
        self.item_done();
        match std::os::unix::fs::symlink(&link, dst) {
            Ok(()) => Ok(true),
            Err(e) => {
                self.error(format!("{} -> {}: {e}", src.display(), dst.display()));
                Ok(false)
            }
        }
    }

    /// Move by rename when possible, else copy + delete. `depth` 0 = top-level
    /// source (counts toward `done_items`).
    fn move_item(&mut self, src: &Path, dst: &Path, depth: usize) -> Step {
        self.check_cancel()?;
        self.set_current(src);
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("{}: {e}", src.display()));
                return Ok(());
            }
        };
        let is_dir = meta.is_dir();
        let dst_meta = fs::symlink_metadata(dst).ok();

        if is_dir {
            match &dst_meta {
                Some(m) if !m.is_dir() => {
                    self.error(format!("{}: a file with this name already exists", dst.display()));
                }
                Some(_) => self.move_dir_contents(src, dst, depth)?, // merge
                None => {
                    if fs::rename(src, dst).is_err() {
                        // e.g. across volumes
                        if let Err(e) = fs::create_dir(dst) {
                            self.error(format!("Cannot create {}: {e}", dst.display()));
                        } else {
                            let _ = fs::set_permissions(dst, meta.permissions());
                            self.move_dir_contents(src, dst, depth)?;
                        }
                    }
                }
            }
        } else {
            let mut confirmed = false;
            if let Some(m) = &dst_meta {
                if m.is_dir() {
                    self.error(format!("{}: a folder with this name already exists", dst.display()));
                    if depth == 0 {
                        self.item_done();
                    }
                    return Ok(());
                }
                if !self.ask_overwrite(src, dst, &meta)? {
                    if depth == 0 {
                        self.item_done();
                    }
                    return Ok(());
                }
                confirmed = true;
            }
            if fs::rename(src, dst).is_err() {
                #[cfg(unix)]
                let copied = if meta.file_type().is_symlink() {
                    self.copy_symlink(src, dst, &meta, confirmed)?
                } else {
                    self.copy_file(src, dst, &meta, confirmed)?
                };
                #[cfg(not(unix))]
                let copied = self.copy_file(src, dst, &meta, confirmed)?;
                if copied {
                    if let Err(e) = remove_file_force(src) {
                        self.error(format!("Copied, but cannot remove {}: {e}", src.display()));
                    }
                }
            }
        }
        if depth == 0 {
            self.item_done();
        }
        Ok(())
    }

    fn move_dir_contents(&mut self, src: &Path, dst: &Path, depth: usize) -> Step {
        for child in sorted_children(src, |msg| self.error(msg)) {
            let name = child.file_name().expect("read_dir entries have names").to_owned();
            self.move_item(&child, &dst.join(name), depth + 1)?;
        }
        // Fails (intentionally) if something was skipped and is still inside.
        let _ = fs::remove_dir(src);
        Ok(())
    }

    /// Ask the UI whether to overwrite local `dst` with local `src`. Ok(true) = overwrite.
    fn ask_overwrite(&mut self, src: &Path, dst: &Path, src_meta: &fs::Metadata) -> Result<bool, Cancelled> {
        let dm = fs::metadata(dst).ok();
        let info = ConflictInfo::new(src, dst, src_meta.len(), src_meta.modified().ok(), dm.as_ref());
        self.ask(info)
    }

    /// Ask the UI whether to overwrite. Ok(true) = overwrite.
    fn ask(&mut self, conflict: Conflict) -> Result<bool, Cancelled> {
        if let Some(all) = self.policy {
            return Ok(all);
        }
        while self.rx.try_recv().is_ok() {} // drop stale answers
        self.update(|p| p.conflict = Some(conflict));
        self.ping(true);

        let answer = loop {
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Timeout) if self.cancel.load(Relaxed) => break Resolution::Cancel,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Resolution::Cancel,
            }
        };
        self.update(|p| p.conflict = None);
        match answer {
            Resolution::Overwrite => Ok(true),
            Resolution::Skip => Ok(false),
            Resolution::OverwriteAll => {
                self.policy = Some(true);
                Ok(true)
            }
            Resolution::SkipAll => {
                self.policy = Some(false);
                Ok(false)
            }
            Resolution::Cancel => {
                self.cancel.store(true, Relaxed);
                Err(Cancelled)
            }
        }
    }

    // ---- delete ----

    fn delete(&mut self, sources: Vec<PathBuf>, permanent: bool) -> Step {
        if !permanent {
            let n = sources.len() as u64;
            self.update(|p| {
                p.total_items = n;
                p.phase = Phase::Working;
            });
            for src in sources {
                self.check_cancel()?;
                self.set_current(&src);
                if let Err(e) = trash::delete(&src) {
                    self.error(format!("{}: {e}", src.display()));
                }
                self.item_done();
            }
            return Ok(());
        }

        let (mut items, mut bytes) = (0, 0);
        for src in &sources {
            self.scan(src, &mut items, &mut bytes)?;
        }
        self.update(|p| {
            p.total_items = items;
            p.phase = Phase::Working;
        });
        for src in sources {
            self.delete_item(&src)?;
        }
        Ok(())
    }

    fn delete_item(&mut self, path: &Path) -> Step {
        self.check_cancel()?;
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("{}: {e}", path.display()));
                return Ok(());
            }
        };
        self.set_current(path);
        let result = if meta.file_type().is_symlink() {
            // Windows directory symlinks/junctions need remove_dir.
            fs::remove_file(path).or_else(|_| fs::remove_dir(path))
        } else if meta.is_dir() {
            for child in sorted_children(path, |msg| self.error(msg)) {
                self.delete_item(&child)?;
            }
            fs::remove_dir(path)
        } else {
            remove_file_force(path)
        };
        if let Err(e) = result {
            self.error(format!("{}: {e}", path.display()));
        }
        self.item_done();
        Ok(())
    }
}

/// Children of `dir`, sorted for deterministic order; errors go to `on_error`.
fn sorted_children(dir: &Path, mut on_error: impl FnMut(String)) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(rd) => {
            let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
            v.sort();
            v
        }
        Err(e) => {
            on_error(format!("{}: {e}", dir.display()));
            Vec::new()
        }
    }
}

/// Builds a [`Conflict`] from whatever metadata the caller has.
struct ConflictInfo;

impl ConflictInfo {
    #[allow(clippy::new_ret_no_self)]
    fn new(
        src: &Path,
        dst: &Path,
        src_size: u64,
        src_modified: Option<SystemTime>,
        dst_meta: Option<&fs::Metadata>,
    ) -> Conflict {
        Conflict {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            src_size,
            dst_size: dst_meta.map_or(0, |m| m.len()),
            src_modified,
            dst_modified: dst_meta.and_then(|m| m.modified().ok()),
        }
    }
}

fn clear_readonly(path: &Path) {
    if let Ok(m) = fs::metadata(path) {
        let mut perms = m.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// remove_file that also clears the read-only attribute (needed on Windows).
fn remove_file_force(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut perms = fs::symlink_metadata(path)?.permissions();
            if !perms.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
            fs::remove_file(path)
        }
        other => other,
    }
}

/// Do both paths exist and refer to the same file system object?
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Would `dst` be inside (or equal to) the folder `src`?
fn is_inside(dst: &Path, src: &Path) -> bool {
    let Ok(src) = fs::canonicalize(src) else { return false };
    // dst usually does not exist yet: canonicalize its nearest existing ancestor.
    let mut probe = dst.to_path_buf();
    let mut rest = Vec::new();
    loop {
        if let Ok(c) = fs::canonicalize(&probe) {
            let full = rest.iter().rev().fold(c, |acc: PathBuf, part| acc.join(part));
            return full.starts_with(&src);
        }
        match (probe.file_name().map(|n| n.to_owned()), probe.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                probe = parent.to_path_buf();
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "uncmd-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(op: Operation) -> Progress {
        Job::spawn(op, || {}).wait()
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("sub/deeper")).unwrap();
        fs::write(root.join("a.txt"), "alpha").unwrap();
        fs::write(root.join("sub/b.txt"), "bravo").unwrap();
        fs::write(root.join("sub/deeper/c.bin"), vec![7u8; 300_000]).unwrap();
    }

    #[test]
    fn copy_tree_into_dir() {
        let t = tmp("copy");
        let src = t.join("src");
        tree(&src);
        let p = run(Operation::Copy { sources: vec![src.clone()], target: Target::IntoDir(t.join("dst")) });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.phase, Phase::Done);
        assert_eq!(p.done_bytes, p.total_bytes);
        assert_eq!(p.done_items, p.total_items);
        assert_eq!(fs::read_to_string(t.join("dst/src/sub/b.txt")).unwrap(), "bravo");
        assert_eq!(fs::read(t.join("dst/src/sub/deeper/c.bin")).unwrap().len(), 300_000);
        assert!(src.join("a.txt").exists());
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn move_renames_and_merges() {
        let t = tmp("move");
        fs::write(t.join("a.txt"), "alpha").unwrap();
        let p = run(Operation::Move { sources: vec![t.join("a.txt")], target: Target::Exact(t.join("b.txt")) });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(!t.join("a.txt").exists());
        assert_eq!(fs::read_to_string(t.join("b.txt")).unwrap(), "alpha");

        // Merge a folder into an existing folder of the same name.
        tree(&t.join("src/x"));
        fs::create_dir_all(t.join("dst/x")).unwrap();
        fs::write(t.join("dst/x/keep.txt"), "keep").unwrap();
        let p = run(Operation::Move { sources: vec![t.join("src/x")], target: Target::IntoDir(t.join("dst")) });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(!t.join("src/x").exists());
        assert!(t.join("dst/x/keep.txt").exists());
        assert!(t.join("dst/x/sub/deeper/c.bin").exists());
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn conflict_skip_and_overwrite() {
        let t = tmp("conflict");
        fs::create_dir_all(t.join("dst")).unwrap();
        fs::write(t.join("a.txt"), "new").unwrap();
        fs::write(t.join("dst/a.txt"), "old").unwrap();

        for (answer, expected) in [(Resolution::Skip, "old"), (Resolution::Overwrite, "new")] {
            let job = Job::spawn(
                Operation::Copy { sources: vec![t.join("a.txt")], target: Target::IntoDir(t.join("dst")) },
                || {},
            );
            let start = Instant::now();
            while job.progress().conflict.is_none() {
                assert!(start.elapsed() < Duration::from_secs(5), "no conflict reported");
                std::thread::sleep(Duration::from_millis(5));
            }
            job.resolve(answer);
            let p = job.wait();
            assert!(p.errors.is_empty(), "{:?}", p.errors);
            assert_eq!(fs::read_to_string(t.join("dst/a.txt")).unwrap(), expected);
        }
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn refuses_copy_into_itself() {
        let t = tmp("self");
        tree(&t.join("src"));
        let p = run(Operation::Copy { sources: vec![t.join("src")], target: Target::IntoDir(t.join("src/sub")) });
        assert_eq!(p.errors.len(), 1);
        assert!(!t.join("src/sub/src").exists());
        let p = run(Operation::Copy { sources: vec![t.join("src/a.txt")], target: Target::IntoDir(t.join("src")) });
        assert_eq!(p.errors.len(), 1, "same source and destination");
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn delete_permanently() {
        let t = tmp("delete");
        tree(&t.join("victim"));
        let p = run(Operation::Delete { sources: vec![t.join("victim")], permanent: true });
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(!t.join("victim").exists());
        assert_eq!(p.done_items, p.total_items);
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn cancel_stops_job() {
        let t = tmp("cancel");
        fs::create_dir_all(t.join("dst")).unwrap();
        fs::write(t.join("a.txt"), "new").unwrap();
        fs::write(t.join("dst/a.txt"), "old").unwrap();
        let job = Job::spawn(
            Operation::Copy { sources: vec![t.join("a.txt")], target: Target::IntoDir(t.join("dst")) },
            || {},
        );
        while job.progress().conflict.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        job.cancel();
        assert_eq!(job.wait().phase, Phase::Cancelled);
        fs::remove_dir_all(t).unwrap();
    }
}

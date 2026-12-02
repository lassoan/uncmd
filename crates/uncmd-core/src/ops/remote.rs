//! Download, upload and delete jobs for remote file systems.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use super::{Cancelled, ConflictInfo, ProgressReader, Step, Worker};
use crate::remote::{self, RemoteFs};

impl Worker {
    fn job_fs(&mut self, fs: Arc<dyn RemoteFs>) -> Option<Arc<dyn RemoteFs>> {
        match fs.for_job() {
            Ok(fs) => Some(fs),
            Err(e) => {
                self.error(format!("Cannot open a connection for this job: {e}"));
                None
            }
        }
    }

    /// Count items and bytes below a remote path.
    fn scan_remote(&mut self, fs: &dyn RemoteFs, path: &str, items: &mut u64, bytes: &mut u64) -> Step {
        self.check_cancel()?;
        let Ok(Some(st)) = fs.stat(path) else { return Ok(()) };
        *items += 1;
        if st.is_dir {
            self.set_current(Path::new(path));
            if let Ok(children) = fs.list(path) {
                for c in children {
                    self.scan_remote(fs, &c.path.to_string_lossy(), items, bytes)?;
                }
            }
        } else {
            *bytes += st.size;
        }
        Ok(())
    }

    pub(super) fn download(
        &mut self,
        fs: Arc<dyn RemoteFs>,
        sources: Vec<String>,
        dest: &Path,
        delete_source: bool,
    ) -> Step {
        let Some(fs) = self.job_fs(fs) else { return Ok(()) };
        let (mut items, mut bytes) = (0, 0);
        for s in &sources {
            self.scan_remote(fs.as_ref(), s, &mut items, &mut bytes)?;
        }
        self.set_totals(items, bytes);
        if let Err(e) = fs::create_dir_all(dest) {
            self.error(format!("Cannot create {}: {e}", dest.display()));
            return Ok(());
        }
        for src in sources {
            let dst = dest.join(remote::file_name(&src));
            self.download_item(fs.as_ref(), &src, &dst, delete_source)?;
        }
        Ok(())
    }

    /// Returns Ok(true) if everything below `src` was transferred.
    fn download_item(&mut self, fs: &dyn RemoteFs, src: &str, dst: &Path, delete_source: bool) -> Result<bool, Cancelled> {
        self.check_cancel()?;
        let label = PathBuf::from(src);
        let st = match fs.stat(src) {
            Ok(Some(st)) => st,
            Ok(None) => {
                self.error(format!("{src}: not found"));
                return Ok(false);
            }
            Err(e) => {
                self.error(format!("{src}: {e}"));
                return Ok(false);
            }
        };
        if st.is_dir {
            self.set_current(&label);
            if let Err(e) = fs::create_dir_all(dst) {
                self.error(format!("Cannot create {}: {e}", dst.display()));
                return Ok(false);
            }
            self.item_done();
            let children = match fs.list(src) {
                Ok(c) => c,
                Err(e) => {
                    self.error(format!("{src}: {e}"));
                    return Ok(false);
                }
            };
            let mut all = true;
            for c in children {
                all &= self.download_item(fs, &c.path.to_string_lossy(), &dst.join(&c.name), delete_source)?;
            }
            if all && delete_source {
                if let Err(e) = fs.remove_dir(src) {
                    self.error(format!("Downloaded, but cannot remove {src}: {e}"));
                }
            }
            return Ok(all);
        }
        let written = self.write_local(&label, dst, st.size, st.modified, |sink| fs.read_file(src, sink))?;
        if written && delete_source {
            if let Err(e) = fs.remove_file(src) {
                self.error(format!("Downloaded, but cannot remove {src}: {e}"));
            }
        }
        Ok(written)
    }

    pub(super) fn upload(&mut self, fs: Arc<dyn RemoteFs>, sources: Vec<PathBuf>, dest: &str, delete_source: bool) -> Step {
        let Some(fs) = self.job_fs(fs) else { return Ok(()) };
        let (mut items, mut bytes) = (0, 0);
        for s in &sources {
            self.scan(s, &mut items, &mut bytes)?;
        }
        self.set_totals(items, bytes);
        for src in sources {
            let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            self.upload_item(fs.as_ref(), &src, &remote::join(dest, &name), delete_source)?;
        }
        Ok(())
    }

    fn upload_item(&mut self, fs: &dyn RemoteFs, src: &Path, dst: &str, delete_source: bool) -> Result<bool, Cancelled> {
        self.check_cancel()?;
        self.set_current(src);
        let meta = match fs::metadata(src) {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("{}: {e}", src.display()));
                return Ok(false);
            }
        };
        let existing = match fs.stat(dst) {
            Ok(s) => s,
            Err(e) => {
                self.error(format!("{dst}: {e}"));
                return Ok(false);
            }
        };

        if meta.is_dir() {
            match existing {
                Some(st) if !st.is_dir => {
                    self.error(format!("{dst}: a file with this name already exists"));
                    return Ok(false);
                }
                Some(_) => {}
                None => {
                    if let Err(e) = fs.mkdir(dst) {
                        self.error(format!("Cannot create {dst}: {e}"));
                        return Ok(false);
                    }
                }
            }
            self.item_done();
            let mut children: Vec<PathBuf> = match fs::read_dir(src) {
                Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
                Err(e) => {
                    self.error(format!("{}: {e}", src.display()));
                    return Ok(false);
                }
            };
            children.sort();
            let mut all = true;
            for c in children {
                let name = c.file_name().unwrap_or_default().to_string_lossy().into_owned();
                all &= self.upload_item(fs, &c, &remote::join(dst, &name), delete_source)?;
            }
            if all && delete_source {
                if let Err(e) = fs::remove_dir(src) {
                    self.error(format!("Uploaded, but cannot remove {}: {e}", src.display()));
                }
            }
            return Ok(all);
        }

        if let Some(st) = existing {
            if st.is_dir {
                self.error(format!("{dst}: a folder with this name already exists"));
                self.add_bytes(meta.len());
                self.item_done();
                return Ok(false);
            }
            let mut conflict = ConflictInfo::new(src, Path::new(dst), meta.len(), meta.modified().ok(), None);
            conflict.dst_size = st.size;
            conflict.dst_modified = st.modified;
            if !self.ask(conflict)? {
                self.add_bytes(meta.len());
                self.item_done();
                return Ok(false);
            }
        }

        let before = self.progress.lock().unwrap().done_bytes;
        let result = File::open(src).and_then(|f| {
            let mut reader = ProgressReader { inner: BufReader::new(f), sink: self.byte_sink() };
            fs.write_file(dst, &mut reader)
        });
        match result {
            Ok(()) => {
                self.item_done();
                if delete_source {
                    if let Err(e) = super::remove_file_force(src) {
                        self.error(format!("Uploaded, but cannot remove {}: {e}", src.display()));
                    }
                }
                Ok(true)
            }
            Err(e) => {
                if self.cancel.load(Relaxed) {
                    let _ = fs.remove_file(dst);
                    return Err(Cancelled);
                }
                self.error(format!("{} -> {dst}: {e}", src.display()));
                let copied = self.progress.lock().unwrap().done_bytes - before;
                self.add_bytes(meta.len().saturating_sub(copied));
                self.item_done();
                Ok(false)
            }
        }
    }

    pub(super) fn remote_delete(&mut self, fs: Arc<dyn RemoteFs>, sources: Vec<String>) -> Step {
        let Some(fs) = self.job_fs(fs) else { return Ok(()) };
        let (mut items, mut bytes) = (0, 0);
        for s in &sources {
            self.scan_remote(fs.as_ref(), s, &mut items, &mut bytes)?;
        }
        self.set_totals(items, 0);
        for s in sources {
            self.remote_delete_item(fs.as_ref(), &s)?;
        }
        Ok(())
    }

    fn remote_delete_item(&mut self, fs: &dyn RemoteFs, path: &str) -> Step {
        self.check_cancel()?;
        self.set_current(Path::new(path));
        let result = match fs.stat(path) {
            Ok(Some(st)) if st.is_dir => {
                match fs.list(path) {
                    Ok(children) => {
                        for c in children {
                            self.remote_delete_item(fs, &c.path.to_string_lossy())?;
                        }
                    }
                    Err(e) => self.error(format!("{path}: {e}")),
                }
                fs.remove_dir(path)
            }
            Ok(Some(_)) => fs.remove_file(path),
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            self.error(format!("{path}: {e}"));
        }
        self.item_done();
        Ok(())
    }
}

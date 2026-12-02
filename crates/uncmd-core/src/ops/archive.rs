//! Extract and pack jobs.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use zip::write::SimpleFileOptions;

use super::{Cancelled, ConflictInfo, ProgressReader, Step, Worker};
use crate::archive::{self as ar, Kind};

impl Worker {
    pub(super) fn extract(&mut self, archive: &Path, items: &[String], base: &str, dest: &Path) -> Step {
        let Some(kind) = ar::kind_of(archive) else {
            self.error(format!("{}: not a supported archive", archive.display()));
            return Ok(());
        };
        let index = match ar::read_index(archive) {
            Ok(i) => i,
            Err(e) => {
                self.error(format!("{}: {e}", archive.display()));
                return Ok(());
            }
        };
        let all = items.is_empty();
        let selected: Vec<_> = index.iter().filter(|e| all || ar::is_selected(&e.path, items)).collect();
        let bytes = selected.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
        self.set_totals(selected.len() as u64, bytes);

        let prefix = if base.is_empty() { String::new() } else { format!("{base}/") };
        // Map a member to its destination, or None (with an error) if unsafe.
        let target = |w: &mut Worker, member: &str| -> Option<PathBuf> {
            let rel = member.strip_prefix(prefix.as_str()).unwrap_or(member);
            match ar::safe_relative_path(rel) {
                Some(rel) => Some(dest.join(rel)),
                None => {
                    w.error(format!("{member}: unsafe path in archive, skipped"));
                    None
                }
            }
        };
        let label = |member: &str| archive.join(member);

        match kind {
            Kind::Zip => {
                let file = match File::open(archive) {
                    Ok(f) => f,
                    Err(e) => {
                        self.error(format!("{}: {e}", archive.display()));
                        return Ok(());
                    }
                };
                let mut zip = match zip::ZipArchive::new(BufReader::new(file)) {
                    Ok(z) => z,
                    Err(e) => {
                        self.error(format!("{}: {e}", archive.display()));
                        return Ok(());
                    }
                };
                for i in 0..zip.len() {
                    self.check_cancel()?;
                    let mut f = match zip.by_index(i) {
                        Ok(f) => f,
                        Err(e) => {
                            self.error(format!("{}: entry {i}: {e}", archive.display()));
                            continue;
                        }
                    };
                    let member = ar::normalize(&f.name().map(|n| n.into_owned()).unwrap_or_default());
                    if member.is_empty() || !(all || ar::is_selected(&member, items)) {
                        continue;
                    }
                    let Some(dst) = target(self, &member) else { continue };
                    if f.is_dir() {
                        if let Err(e) = fs::create_dir_all(&dst) {
                            self.error(format!("Cannot create {}: {e}", dst.display()));
                        }
                        self.item_done();
                        continue;
                    }
                    let (size, modified) = (f.size(), f.last_modified().and_then(ar::from_zip_time));
                    self.write_local(&label(&member), &dst, size, modified, |sink| copy_to_sink(&mut f, sink))?;
                }
            }
            Kind::Tar | Kind::TarGz => {
                let mut tar = match ar::open_tar(archive, kind) {
                    Ok(t) => t,
                    Err(e) => {
                        self.error(format!("{}: {e}", archive.display()));
                        return Ok(());
                    }
                };
                let entries = match tar.entries() {
                    Ok(e) => e,
                    Err(e) => {
                        self.error(format!("{}: {e}", archive.display()));
                        return Ok(());
                    }
                };
                for e in entries {
                    self.check_cancel()?;
                    let mut e = match e {
                        Ok(e) => e,
                        Err(err) => {
                            self.error(format!("{}: {err}", archive.display()));
                            break; // a broken tar stream cannot be resynchronized
                        }
                    };
                    let member = ar::normalize(&e.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
                    if member.is_empty() || !(all || ar::is_selected(&member, items)) {
                        continue;
                    }
                    let Some(dst) = target(self, &member) else { continue };
                    let ty = e.header().entry_type();
                    if ty.is_dir() {
                        if let Err(err) = fs::create_dir_all(&dst) {
                            self.error(format!("Cannot create {}: {err}", dst.display()));
                        }
                        self.item_done();
                        continue;
                    }
                    if !ty.is_file() {
                        self.error(format!("{member}: links and special files are not extracted"));
                        self.item_done();
                        continue;
                    }
                    let size = e.header().size().unwrap_or(0);
                    let modified = e.header().mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s));
                    self.write_local(&label(&member), &dst, size, modified, |sink| copy_to_sink(&mut e, sink))?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn pack(&mut self, sources: Vec<PathBuf>, archive: &Path) -> Step {
        let (mut items, mut bytes) = (0, 0);
        for src in &sources {
            self.scan(src, &mut items, &mut bytes)?;
        }
        self.set_totals(items, bytes);

        if let Ok(m) = fs::metadata(archive) {
            let conflict = ConflictInfo::new(archive, archive, bytes, None, Some(&m));
            if m.is_dir() || !self.ask(conflict)? {
                if m.is_dir() {
                    self.error(format!("{}: a folder with this name already exists", archive.display()));
                }
                return Ok(());
            }
        }
        let file = match File::create(archive) {
            Ok(f) => f,
            Err(e) => {
                self.error(format!("Cannot create {}: {e}", archive.display()));
                return Ok(());
            }
        };
        let mut zip = zip::ZipWriter::new(BufWriter::new(file));
        let mut result = Ok(());
        for src in &sources {
            let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            result = self.pack_item(&mut zip, src, name, archive);
            if result.is_err() {
                break;
            }
        }
        let finished = zip.finish().map_err(io::Error::other).and_then(|mut w| w.flush());
        if result.is_err() {
            let _ = fs::remove_file(archive);
            return result;
        }
        if let Err(e) = finished {
            self.error(format!("{}: {e}", archive.display()));
        }
        Ok(())
    }

    fn pack_item(
        &mut self,
        zip: &mut zip::ZipWriter<BufWriter<File>>,
        path: &Path,
        name: String,
        archive: &Path,
    ) -> Step {
        self.check_cancel()?;
        if path == archive {
            return Ok(()); // don't pack the archive into itself
        }
        self.set_current(path);
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.error(format!("{}: {e}", path.display()));
                return Ok(());
            }
        };
        let mut opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        if let Some(t) = meta.modified().ok().and_then(ar::to_zip_time) {
            opts = opts.last_modified_time(t);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            opts = opts.unix_permissions(meta.permissions().mode());
        }

        if meta.is_dir() {
            if let Err(e) = zip.add_directory(format!("{name}/"), opts) {
                self.error(format!("{}: {e}", path.display()));
            }
            self.item_done();
            let children = match fs::read_dir(path) {
                Ok(rd) => {
                    let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
                    v.sort();
                    v
                }
                Err(e) => {
                    self.error(format!("{}: {e}", path.display()));
                    Vec::new()
                }
            };
            for child in children {
                let child_name = format!("{name}/{}", child.file_name().unwrap_or_default().to_string_lossy());
                self.pack_item(zip, &child, child_name, archive)?;
            }
            return Ok(());
        }

        let opts = opts.large_file(meta.len() >= u64::from(u32::MAX));
        let result = File::open(path).and_then(|f| {
            zip.start_file(name, opts).map_err(io::Error::other)?;
            let mut reader = ProgressReader { inner: BufReader::new(f), sink: self.byte_sink() };
            io::copy(&mut reader, zip).map(|_| ())
        });
        if let Err(e) = result {
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Cancelled);
            }
            self.error(format!("{}: {e}", path.display()));
        }
        self.item_done();
        Ok(())
    }
}

fn copy_to_sink(reader: &mut dyn Read, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted && e.get_ref().is_none() => continue,
            Err(e) => return Err(e),
        };
        sink(&buf[..n])?;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Job, Operation, Phase, Resolution};
    use crate::archive;
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("uncmd-artest-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("sub/deeper")).unwrap();
        fs::write(root.join("a.txt"), "alpha").unwrap();
        fs::write(root.join("sub/b.txt"), "bravo").unwrap();
        fs::write(root.join("sub/deeper/c.bin"), vec![3u8; 200_000]).unwrap();
    }

    #[test]
    fn pack_browse_extract_zip() {
        let t = tmp("zip");
        tree(&t.join("src"));
        let zip = t.join("out.zip");
        let p = Job::spawn(Operation::Pack { sources: vec![t.join("src")], archive: zip.clone() }, || {}).wait();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.done_bytes, p.total_bytes);

        let index = archive::read_index(&zip).unwrap();
        let root: Vec<String> = archive::children(&index, "").into_iter().map(|e| e.name).collect();
        assert_eq!(root, ["src"]);
        let mut sub: Vec<String> = archive::children(&index, "src/sub").into_iter().map(|e| e.name).collect();
        sub.sort();
        assert_eq!(sub, ["b.txt", "deeper"]);

        // Extract one folder, relative to "src".
        let out = t.join("out");
        let p = Job::spawn(
            Operation::Extract { archive: zip.clone(), items: vec!["src/sub".into()], base: "src".into(), dest: out.clone() },
            || {},
        )
        .wait();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(fs::read_to_string(out.join("sub/b.txt")).unwrap(), "bravo");
        assert_eq!(fs::read(out.join("sub/deeper/c.bin")).unwrap().len(), 200_000);
        assert!(!out.join("a.txt").exists());
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn extract_tar_gz_with_conflict() {
        let t = tmp("targz");
        tree(&t.join("src"));
        let tgz = t.join("x.tar.gz");
        {
            let f = fs::File::create(&tgz).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            b.append_dir_all("src", t.join("src")).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let index = archive::read_index(&tgz).unwrap();
        assert!(index.iter().any(|e| e.path == "src/sub/deeper/c.bin" && e.size == 200_000));

        let out = t.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("a.txt"), "old").unwrap();
        let job = Job::spawn(
            Operation::Extract { archive: tgz, items: vec!["src/a.txt".into(), "src/sub".into()], base: "src".into(), dest: out.clone() },
            || {},
        );
        let start = Instant::now();
        while job.progress().conflict.is_none() {
            assert!(start.elapsed() < Duration::from_secs(5), "no conflict");
            std::thread::sleep(Duration::from_millis(5));
        }
        job.resolve(Resolution::Overwrite);
        let p = job.wait();
        assert_eq!(p.phase, Phase::Done);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read_to_string(out.join("sub/b.txt")).unwrap(), "bravo");
        fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn zip_slip_is_blocked() {
        let t = tmp("slip");
        let zip_path = t.join("evil.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("../escaped.txt", o).unwrap();
            std::io::Write::write_all(&mut w, b"x").unwrap();
            w.start_file("fine.txt", o).unwrap();
            std::io::Write::write_all(&mut w, b"ok").unwrap();
            w.finish().unwrap();
        }
        let out = t.join("out");
        let p = Job::spawn(
            Operation::Extract {
                archive: zip_path,
                items: vec!["../escaped.txt".into(), "fine.txt".into()],
                base: String::new(),
                dest: out.clone(),
            },
            || {},
        )
        .wait();
        assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
        assert!(!t.join("escaped.txt").exists());
        assert_eq!(fs::read_to_string(out.join("fine.txt")).unwrap(), "ok");
        fs::remove_dir_all(t).unwrap();
    }
}

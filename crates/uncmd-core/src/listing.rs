use std::cmp::Ordering;
use std::fs;
use std::io;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;
use std::time::SystemTime;

/// One directory entry. Symlinks are described by their target (size, is_dir)
/// when the target exists.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub hidden: bool,
    /// Windows system attribute (protected OS files).
    pub system: bool,
    /// Cloud placeholder (OneDrive, Dropbox, iCloud, … files on demand): the
    /// content is not on this computer; reading it downloads the file.
    pub online: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Entry {
    /// Extension of a file (without the dot); empty for folders and dotfiles.
    pub fn extension(&self) -> &str {
        if self.is_dir {
            ""
        } else {
            split_ext(&self.name).1
        }
    }

    /// Name without the extension (folders: full name).
    pub fn stem(&self) -> &str {
        if self.is_dir {
            &self.name
        } else {
            split_ext(&self.name).0
        }
    }
}

/// Split "archive.tar.gz" into ("archive.tar", "gz"). A leading dot does not
/// start an extension (".bashrc" has none).
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// Which special entries to show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Visibility {
    pub hidden: bool,
    pub system: bool,
}

impl Visibility {
    pub fn shows(&self, e: &Entry) -> bool {
        (self.hidden || !e.hidden) && (self.system || !e.system)
    }
}

/// List `dir`. Unreadable entries are skipped; an unreadable directory is an error.
pub fn list_dir(dir: &Path, vis: Visibility) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for de in fs::read_dir(dir)? {
        let Ok(de) = de else { continue };
        let path = de.path();
        let name = de.file_name().to_string_lossy().into_owned();
        // DirEntry::metadata does not follow symlinks.
        let Ok(lmeta) = de.metadata() else { continue };
        let (hidden, system) = (is_hidden(&name, &lmeta), is_system(&lmeta));
        if (hidden && !vis.hidden) || (system && !vis.system) {
            continue;
        }
        let is_symlink = lmeta.file_type().is_symlink();
        let meta = if is_symlink {
            fs::metadata(&path).unwrap_or_else(|_| lmeta.clone())
        } else {
            lmeta
        };
        out.push(Entry {
            name,
            path,
            is_dir: meta.is_dir(),
            is_symlink,
            hidden,
            system,
            online: !meta.is_dir() && is_online(&meta),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified().ok(),
        });
    }
    Ok(out)
}

/// The entry for one path (e.g. a search result), shown as `name`.
/// None if it no longer exists.
pub fn entry_at(path: &Path, name: String) -> Option<Entry> {
    let lmeta = fs::symlink_metadata(path).ok()?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let is_symlink = lmeta.file_type().is_symlink();
    let (hidden, system) = (is_hidden(&file_name, &lmeta), is_system(&lmeta));
    let meta = if is_symlink { fs::metadata(path).unwrap_or_else(|_| lmeta.clone()) } else { lmeta };
    Some(Entry {
        name,
        path: path.to_path_buf(),
        is_dir: meta.is_dir(),
        is_symlink,
        hidden,
        system,
        online: !meta.is_dir() && is_online(&meta),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified: meta.modified().ok(),
    })
}

#[cfg(windows)]
fn is_hidden(_name: &str, meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(windows)]
fn is_system(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    meta.file_attributes() & FILE_ATTRIBUTE_SYSTEM != 0
}

#[cfg(not(windows))]
fn is_system(_meta: &fs::Metadata) -> bool {
    false
}

/// Whether the file's content is only in the cloud (reading it downloads it).
#[cfg(windows)]
pub fn is_online(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // Files on demand (OneDrive, Dropbox, Google Drive, … via the Cloud Files
    // API) have "recall on data access"; older providers use "offline".
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

/// Whether the file's content is only in the cloud (iCloud Drive and File
/// Provider "dataless" files).
#[cfg(target_os = "macos")]
pub fn is_online(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    meta.st_flags() & SF_DATALESS != 0
}

/// Linux has no common marker for cloud placeholders.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_online(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _meta: &fs::Metadata) -> bool {
    name.starts_with('.')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Ext,
    Size,
    Modified,
}

/// Folders always come first; within each group sort by `key`, ties by name.
pub fn compare(a: &Entry, b: &Entry, key: SortKey, ascending: bool) -> Ordering {
    if a.is_dir != b.is_dir {
        return b.is_dir.cmp(&a.is_dir);
    }
    let by_name = || natural_cmp(&a.name, &b.name);
    let ord = match key {
        SortKey::Name => by_name(),
        SortKey::Ext => natural_cmp(a.extension(), b.extension()).then_with(by_name),
        SortKey::Size if a.is_dir => by_name(),
        SortKey::Size => a.size.cmp(&b.size).then_with(by_name),
        SortKey::Modified => a.modified.cmp(&b.modified).then_with(by_name),
    };
    if ascending {
        ord
    } else {
        ord.reverse()
    }
}

pub fn sort_entries(entries: &mut [Entry], key: SortKey, ascending: bool) {
    entries.sort_by(|a, b| compare(a, b, key, ascending));
}

/// Case-insensitive "natural" order: digit runs compare by value, so
/// "file2" < "file10". Long runs on both sides (dates, timestamps) compare
/// digit by digit, so "202606-x" < "20260822-y" < "202612-z".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (na, nb) = (take_digits(&mut ai), take_digits(&mut bi));
                let ord = if na.len() >= DATE_DIGITS && nb.len() >= DATE_DIGITS {
                    na.cmp(&nb)
                } else {
                    let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                    ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// Digit runs at least this long on both sides are compared digit by digit
/// (YYYYMM, YYYYMMDD, timestamps), not by value.
const DATE_DIGITS: usize = 6;

fn take_digits(it: &mut Peekable<Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        s.push(c);
        it.next();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "File2", "file1", "a", "file02b"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "file1", "File2", "file02b", "file10"]);
    }

    #[test]
    fn date_names_stay_in_date_order() {
        let mut v = vec!["202612-Boston", "20260822-SlicerRetreat", "202601-LasPalmas", "202611-CHOP", "2025", "20261201"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["2025", "202601-LasPalmas", "20260822-SlicerRetreat", "202611-CHOP", "202612-Boston", "20261201"]);
    }

    #[test]
    fn extensions() {
        assert_eq!(split_ext("archive.tar.gz"), ("archive.tar", "gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("noext"), ("noext", ""));
        assert_eq!(split_ext("trailing."), ("trailing.", ""));
    }

    #[test]
    fn hidden_and_system_visibility() {
        let dir = std::env::temp_dir().join(format!("uncmd-vis-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plain.txt"), "").unwrap();
        // ".dot" is hidden on Unix; on Windows hidden/system are attributes.
        fs::write(dir.join(".dot"), "").unwrap();
        #[cfg(windows)]
        {
            fs::write(dir.join("hid.txt"), "").unwrap();
            fs::write(dir.join("sys.txt"), "").unwrap();
            let attrib = |flag: &str, f: &str| {
                let ok = std::process::Command::new("attrib").arg(flag).arg(dir.join(f)).status().unwrap().success();
                assert!(ok, "attrib {flag} {f}");
            };
            attrib("+h", "hid.txt");
            attrib("+s", "sys.txt");
        }
        let names = |vis: Visibility| {
            let mut v: Vec<String> = list_dir(&dir, vis).unwrap().into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        let all = Visibility { hidden: true, system: true };
        if cfg!(windows) {
            assert_eq!(names(Visibility::default()), [".dot", "plain.txt"]);
            assert_eq!(names(Visibility { hidden: true, system: false }), [".dot", "hid.txt", "plain.txt"]);
            assert_eq!(names(Visibility { hidden: false, system: true }), [".dot", "plain.txt", "sys.txt"]);
            assert_eq!(names(all), [".dot", "hid.txt", "plain.txt", "sys.txt"]);
            let sys = list_dir(&dir, all).unwrap().into_iter().find(|e| e.name == "sys.txt").unwrap();
            assert!(sys.system && !sys.hidden);
            #[cfg(windows)]
            for f in ["hid.txt", "sys.txt"] {
                let _ = std::process::Command::new("attrib").args(["-h", "-s"]).arg(dir.join(f)).status();
            }
        } else {
            assert_eq!(names(Visibility::default()), ["plain.txt"]);
            assert_eq!(names(all), [".dot", "plain.txt"]);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folders_first() {
        let e = |name: &str, is_dir: bool, size: u64| Entry {
            name: name.into(),
            path: name.into(),
            is_dir,
            is_symlink: false,
            hidden: false,
            system: false,
            online: false,
            size,
            modified: None,
        };
        let mut v = vec![e("b.txt", false, 5), e("zdir", true, 0), e("a.txt", false, 9)];
        sort_entries(&mut v, SortKey::Size, true);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zdir", "b.txt", "a.txt"]);
    }
}

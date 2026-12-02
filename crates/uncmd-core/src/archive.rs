//! Read-only access to archives (zip, tar, tar.gz) so panels can browse them
//! like folders. Extraction and packing run as jobs (see `ops`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::listing::Entry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Zip,
    Tar,
    TarGz,
}

/// Documents and packages that are zip files inside (Office, OpenDocument,
/// e-books, Java, Android). Enter opens them with their application; they can
/// still be browsed (Ctrl+PgDn) or extracted.
const ZIP_DOCUMENTS: &[&str] = &[
    ".docx", ".docm", ".dotx", ".xlsx", ".xlsm", ".xltx", ".pptx", ".pptm", ".potx", ".vsdx", ".odt", ".ods",
    ".odp", ".odg", ".epub", ".jar", ".war", ".apk", ".aab", ".nupkg", ".vsix", ".xpi", ".whl", ".3mf",
];

/// A real archive (zip, tar, tar.gz): Enter browses it like a folder.
/// Zip-based documents (see `ZIP_DOCUMENTS`) are not.
pub fn is_plain_archive(path: &Path) -> bool {
    kind_of(path).is_some() && !is_zip_document(path)
}

fn is_zip_document(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    ZIP_DOCUMENTS.iter().any(|e| name.ends_with(e))
}

/// Archive format from the file name, if it is one we can open (browse or
/// extract), including zip-based documents.
pub fn kind_of(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if name.ends_with(".zip") || is_zip_document(path) {
        Some(Kind::Zip)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(Kind::TarGz)
    } else if name.ends_with(".tar") {
        Some(Kind::Tar)
    } else {
        None
    }
}

/// One item inside an archive. `path` is normalized: '/'-separated, no
/// leading "./" or "/", no trailing '/'.
#[derive(Clone, Debug)]
pub struct ArchiveEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Normalize an archive member name.
pub fn normalize(name: &str) -> String {
    let s = name.replace('\\', "/");
    let mut s = s.as_str();
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else {
            break;
        }
    }
    s.trim_end_matches('/').to_owned()
}

/// Convert a normalized member path to a relative file system path, refusing
/// anything that could escape the destination ("..", absolute, drive prefixes).
pub fn safe_relative_path(member: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in member.split('/').filter(|p| !p.is_empty() && *p != ".") {
        let comp = Path::new(part).components().collect::<Vec<_>>();
        match comp.as_slice() {
            [Component::Normal(n)] if !part.contains(':') => out.push(n),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// List all members, adding folders that are only implied by member paths.
pub fn read_index(path: &Path) -> io::Result<Vec<ArchiveEntry>> {
    let kind = kind_of(path).ok_or_else(|| io::Error::other("not a supported archive"))?;
    let mut entries = Vec::new();
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            for i in 0..zip.len() {
                let f = zip.by_index(i).map_err(io::Error::other)?;
                let name = f.name().map_err(io::Error::other)?;
                entries.push(ArchiveEntry {
                    path: normalize(&name),
                    is_dir: f.is_dir(),
                    size: f.size(),
                    modified: f.last_modified().and_then(from_zip_time),
                });
            }
        }
        Kind::Tar | Kind::TarGz => {
            let mut ar = open_tar(path, kind)?;
            for e in ar.entries()? {
                let e = e?;
                let h = e.header();
                entries.push(ArchiveEntry {
                    path: normalize(&e.path()?.to_string_lossy()),
                    is_dir: h.entry_type().is_dir(),
                    size: h.size().unwrap_or(0),
                    modified: h.mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s)),
                });
            }
        }
    }
    entries.retain(|e| !e.path.is_empty());

    // Add implied parent folders.
    let mut known: HashSet<String> = entries.iter().filter(|e| e.is_dir).map(|e| e.path.clone()).collect();
    let mut implied = Vec::new();
    for e in &entries {
        let mut p = e.path.as_str();
        while let Some(i) = p.rfind('/') {
            p = &p[..i];
            if known.insert(p.to_owned()) {
                implied.push(ArchiveEntry { path: p.to_owned(), is_dir: true, size: 0, modified: None });
            }
        }
    }
    entries.extend(implied);
    Ok(entries)
}

/// Direct children of folder `dir` ("" = archive root) as listing entries.
/// `Entry::path` holds the member path (e.g. "docs/readme.txt").
pub fn children(index: &[ArchiveEntry], dir: &str) -> Vec<Entry> {
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let mut seen = HashSet::new();
    index
        .iter()
        .filter_map(|e| {
            let rest = e.path.strip_prefix(&prefix)?;
            if rest.is_empty() || rest.contains('/') || !seen.insert(rest.to_owned()) {
                return None;
            }
            Some(Entry {
                name: rest.to_owned(),
                path: PathBuf::from(&e.path),
                is_dir: e.is_dir,
                is_symlink: false,
                hidden: rest.starts_with('.'),
                system: false,
                online: false,
                size: e.size,
                modified: e.modified,
            })
        })
        .collect()
}

/// Is `member` one of `items` or inside one of them?
pub fn is_selected(member: &str, items: &[String]) -> bool {
    items.iter().any(|it| member == it || member.strip_prefix(it.as_str()).is_some_and(|r| r.starts_with('/')))
}

pub(crate) fn open_tar(path: &Path, kind: Kind) -> io::Result<tar::Archive<Box<dyn Read>>> {
    let file = BufReader::new(File::open(path)?);
    let reader: Box<dyn Read> = match kind {
        Kind::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        _ => Box::new(file),
    };
    Ok(tar::Archive::new(reader))
}

// ---- zip timestamps (stored as local "civil" time; we treat them as UTC) ----

pub(crate) fn from_zip_time(t: zip::DateTime) -> Option<SystemTime> {
    let days = days_from_civil(i64::from(t.year()), u32::from(t.month()), u32::from(t.day()));
    let secs = days * 86_400 + i64::from(t.hour()) * 3600 + i64::from(t.minute()) * 60 + i64::from(t.second());
    u64::try_from(secs).ok().map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

pub(crate) fn to_zip_time(t: SystemTime) -> Option<zip::DateTime> {
    let secs = i64::try_from(t.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    zip::DateTime::from_date_and_time(
        u16::try_from(y).ok()?,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        (rem % 3600 / 60) as u8,
        (rem % 60) as u8,
    )
    .ok()
}

// Howard Hinnant's civil date algorithms.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_are_not_plain_archives() {
        for name in ["a.zip", "a.tar", "a.tar.gz", "A.TGZ"] {
            assert!(is_plain_archive(Path::new(name)), "{name}");
        }
        for name in ["Koltsegvetes.xlsx", "a.DOCX", "a.jar", "a.epub", "a.odt"] {
            assert!(!is_plain_archive(Path::new(name)), "{name}");
            assert_eq!(kind_of(Path::new(name)), Some(Kind::Zip), "{name} can still be browsed");
        }
        assert!(kind_of(Path::new("a.txt")).is_none());
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize("./a/b/"), "a/b");
        assert_eq!(normalize("/abs\\win"), "abs/win");
        assert_eq!(normalize("plain"), "plain");
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert_eq!(safe_relative_path("a/b.txt"), Some(PathBuf::from("a").join("b.txt")));
        assert_eq!(safe_relative_path("a/./b"), Some(PathBuf::from("a").join("b")));
        assert_eq!(safe_relative_path("../evil"), None);
        assert_eq!(safe_relative_path("a/../../evil"), None);
        assert_eq!(safe_relative_path("C:/evil"), None);
        assert_eq!(safe_relative_path(""), None);
    }

    #[test]
    fn selection() {
        let items = vec!["docs".to_owned(), "a.txt".to_owned()];
        assert!(is_selected("docs", &items));
        assert!(is_selected("docs/x/y", &items));
        assert!(!is_selected("docsx", &items));
        assert!(is_selected("a.txt", &items));
    }

    #[test]
    fn civil_roundtrip() {
        for days in [-1000, 0, 3652, 19_000, 30_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000); // 2023-11-14 22:13:20
        let z = to_zip_time(t).unwrap();
        assert_eq!((z.year(), z.month(), z.day(), z.hour(), z.minute()), (2023, 11, 14, 22, 13));
        assert_eq!(from_zip_time(z), Some(t));
    }
}

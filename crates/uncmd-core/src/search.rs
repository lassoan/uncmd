//! Find files (Alt+F7): walk folders on a background thread, filtering by
//! name, text content, date, size and attributes; optionally report
//! duplicate files.

use std::collections::HashMap;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use regex::bytes::Regex as BytesRegex;
use regex::Regex;

use crate::listing::is_online;

/// Three-state attribute filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tri {
    #[default]
    Any,
    Yes,
    No,
}

impl Tri {
    fn accepts(self, value: bool) -> bool {
        match self {
            Tri::Any => true,
            Tri::Yes => value,
            Tri::No => !value,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttrFilter {
    pub hidden: Tri,
    pub system: Tri,
    pub readonly: Tri,
    pub directory: Tri,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeCmp {
    Equal,
    Less,
    Greater,
}

#[derive(Clone, Debug, Default)]
pub struct TextQuery {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub regex: bool,
    /// Also look for the text encoded as UTF-16 (little endian).
    pub utf16: bool,
    /// Report files that do NOT contain the text.
    pub not_containing: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DuplicateMode {
    pub same_name: bool,
    pub same_size: bool,
    pub same_contents: bool,
}

/// What to look for.
#[derive(Clone, Debug, Default)]
pub struct SearchSpec {
    pub roots: Vec<PathBuf>,
    /// Wildcards separated by ';' ("*.pdf;*.doc"); a pattern without
    /// wildcards matches anywhere in the name. Empty = everything.
    pub names: String,
    /// `names` is one regular expression instead of wildcards.
    pub names_regex: bool,
    /// Levels of subfolders to enter; None = unlimited, Some(0) = roots only.
    pub depth: Option<usize>,
    pub text: Option<TextQuery>,
    pub modified_after: Option<SystemTime>,
    pub modified_before: Option<SystemTime>,
    pub size: Option<(SizeCmp, u64)>,
    pub attrs: AttrFilter,
    pub duplicates: Option<DuplicateMode>,
    /// Read the contents of online files (cloud placeholders such as OneDrive
    /// "files on demand"), which downloads them. When false, a text search or
    /// "same contents" comparison skips them and counts them in
    /// `SearchProgress::online_skipped`.
    pub read_online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Duplicate group number (duplicate search only).
    pub group: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct SearchProgress {
    pub hits: Vec<Hit>,
    pub dirs_scanned: u64,
    pub files_scanned: u64,
    pub current: String,
    pub done: bool,
    pub cancelled: bool,
    /// Folders that could not be read (first few).
    pub errors: Vec<String>,
    /// Online files whose contents were not read (see `SearchSpec::read_online`).
    pub online_skipped: u64,
}

pub struct SearchHandle {
    progress: Arc<Mutex<SearchProgress>>,
    cancel: Arc<AtomicBool>,
}

impl SearchHandle {
    pub fn progress(&self) -> SearchProgress {
        self.progress.lock().unwrap().clone()
    }

    /// Cheap check without cloning all hits.
    pub fn snapshot<T>(&self, f: impl FnOnce(&SearchProgress) -> T) -> T {
        f(&self.progress.lock().unwrap())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    /// Block until done (tests).
    pub fn wait(&self) -> SearchProgress {
        while !self.progress.lock().unwrap().done {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.progress()
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Compiled matchers.
struct Matcher {
    names: Vec<Regex>,
    text: Vec<BytesRegex>,
    not_containing: bool,
}

/// "*.pdf" -> ^.*\.pdf$ ; "report" -> report (anywhere). Case-insensitive.
pub fn wildcard_to_regex(pattern: &str) -> String {
    let has_wild = pattern.contains(['*', '?']);
    let mut re = String::from("(?i)");
    if has_wild {
        re.push('^');
    }
    for c in pattern.chars() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    if has_wild {
        re.push('$');
    }
    re
}

/// Bytes regex for `text` encoded as UTF-16LE (literal text only).
fn utf16_regex(text: &str, case_sensitive: bool) -> String {
    let mut re = String::from("(?s-u)");
    let unit = |c: char| -> String {
        let mut buf = [0u16; 2];
        c.encode_utf16(&mut buf)
            .iter()
            .flat_map(|u| u.to_le_bytes())
            .map(|b| format!("\\x{b:02X}"))
            .collect()
    };
    for c in text.chars() {
        let lower: String = c.to_lowercase().collect();
        let upper: String = c.to_uppercase().collect();
        if case_sensitive || lower == upper || lower.chars().count() != 1 || upper.chars().count() != 1 {
            re += &unit(c);
        } else {
            re += &format!("(?:{}|{})", unit(lower.chars().next().unwrap()), unit(upper.chars().next().unwrap()));
        }
    }
    re
}

impl Matcher {
    fn new(spec: &SearchSpec) -> Result<Matcher, String> {
        let names = if spec.names.trim().is_empty() {
            Vec::new()
        } else if spec.names_regex {
            vec![Regex::new(&format!("(?i){}", spec.names)).map_err(|e| format!("Name pattern: {e}"))?]
        } else {
            spec.names
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| Regex::new(&wildcard_to_regex(p)).map_err(|e| format!("Name pattern {p:?}: {e}")))
                .collect::<Result<_, _>>()?
        };
        let mut text = Vec::new();
        let mut not_containing = false;
        if let Some(q) = spec.text.as_ref().filter(|q| !q.text.is_empty()) {
            not_containing = q.not_containing;
            let mut core = if q.regex { q.text.clone() } else { regex::escape(&q.text) };
            if q.whole_words {
                core = format!(r"\b(?:{core})\b");
            }
            let flags = if q.case_sensitive { "" } else { "(?i)" };
            text.push(BytesRegex::new(&format!("{flags}{core}")).map_err(|e| format!("Text pattern: {e}"))?);
            if q.utf16 && !q.regex {
                text.push(BytesRegex::new(&utf16_regex(&q.text, q.case_sensitive)).map_err(|e| e.to_string())?);
            }
        }
        Ok(Matcher { names, text, not_containing })
    }

    fn name_matches(&self, name: &str) -> bool {
        self.names.is_empty() || self.names.iter().any(|r| r.is_match(name))
    }
}

/// Start searching on a background thread. Errors in patterns are reported
/// immediately. `notify` is called (throttled) when progress changes.
pub fn start(spec: SearchSpec, notify: impl Fn() + Send + 'static) -> Result<SearchHandle, String> {
    let matcher = Matcher::new(&spec)?;
    if spec.roots.is_empty() {
        return Err("Enter a folder to search in.".into());
    }
    let progress = Arc::new(Mutex::new(SearchProgress::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = Searcher {
        spec,
        matcher,
        progress: progress.clone(),
        cancel: cancel.clone(),
        notify: Box::new(notify),
        last: Instant::now(),
        collected: Vec::new(),
    };
    std::thread::Builder::new()
        .name("uncmd-search".into())
        .spawn(move || s.run())
        .map_err(|e| e.to_string())?;
    Ok(SearchHandle { progress, cancel })
}

struct Searcher {
    spec: SearchSpec,
    matcher: Matcher,
    progress: Arc<Mutex<SearchProgress>>,
    cancel: Arc<AtomicBool>,
    notify: Box<dyn Fn() + Send>,
    last: Instant,
    /// Duplicate search collects candidates first.
    collected: Vec<Hit>,
}

impl Searcher {
    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }

    fn ping(&mut self, force: bool) {
        if force || self.last.elapsed() > Duration::from_millis(100) {
            self.last = Instant::now();
            (self.notify)();
        }
    }

    fn run(&mut self) {
        for root in self.spec.roots.clone() {
            if self.cancelled() {
                break;
            }
            self.walk(&root, 0);
        }
        if self.spec.duplicates.is_some() && !self.cancelled() {
            let groups = self.duplicate_groups();
            self.progress.lock().unwrap().hits = groups;
        }
        {
            let mut p = self.progress.lock().unwrap();
            p.done = true;
            p.cancelled = self.cancelled();
            p.current.clear();
        }
        self.ping(true);
    }

    fn walk(&mut self, dir: &Path, depth: usize) {
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                let mut p = self.progress.lock().unwrap();
                if p.errors.len() < 20 {
                    p.errors.push(format!("{}: {e}", dir.display()));
                }
                return;
            }
        };
        {
            let mut p = self.progress.lock().unwrap();
            p.dirs_scanned += 1;
            p.current = dir.display().to_string();
        }
        self.ping(false);
        let mut subdirs = Vec::new();
        for e in rd.flatten() {
            if self.cancelled() {
                return;
            }
            let path = e.path();
            let Ok(meta) = e.metadata() else { continue };
            let is_symlink = meta.file_type().is_symlink();
            let meta = if is_symlink { fs::metadata(&path).unwrap_or(meta) } else { meta };
            let is_dir = meta.is_dir();
            if is_dir && !is_symlink && self.spec.depth.is_none_or(|d| depth < d) {
                subdirs.push(path.clone());
            }
            if !is_dir {
                self.progress.lock().unwrap().files_scanned += 1;
            }
            if let Some(hit) = self.check(&path, &meta) {
                if self.spec.duplicates.is_some() {
                    if !hit.is_dir {
                        self.collected.push(hit);
                    }
                } else {
                    self.progress.lock().unwrap().hits.push(hit);
                    self.ping(false);
                }
            }
        }
        subdirs.sort();
        for d in subdirs {
            if self.cancelled() {
                return;
            }
            self.walk(&d, depth + 1);
        }
    }

    /// Does this item pass all filters?
    fn check(&self, path: &Path, meta: &fs::Metadata) -> Option<Hit> {
        let name = path.file_name()?.to_string_lossy();
        if !self.matcher.name_matches(&name) {
            return None;
        }
        let is_dir = meta.is_dir();
        let (hidden, system) = attributes(&name, meta);
        let a = &self.spec.attrs;
        if !(a.hidden.accepts(hidden)
            && a.system.accepts(system)
            && a.readonly.accepts(meta.permissions().readonly())
            && a.directory.accepts(is_dir))
        {
            return None;
        }
        let modified = meta.modified().ok();
        if let Some(after) = self.spec.modified_after {
            if modified.is_none_or(|m| m < after) {
                return None;
            }
        }
        if let Some(before) = self.spec.modified_before {
            if modified.is_none_or(|m| m > before) {
                return None;
            }
        }
        let size = if is_dir { 0 } else { meta.len() };
        if let Some((cmp, limit)) = self.spec.size {
            if is_dir {
                return None;
            }
            let ok = match cmp {
                SizeCmp::Equal => size == limit,
                SizeCmp::Less => size < limit,
                SizeCmp::Greater => size > limit,
            };
            if !ok {
                return None;
            }
        }
        if !self.matcher.text.is_empty() {
            if is_dir {
                return None;
            }
            if !self.spec.read_online && is_online(meta) {
                self.progress.lock().unwrap().online_skipped += 1;
                return None; // contents unknown: neither "containing" nor "not containing"
            }
            let found = self.file_contains(path).unwrap_or(false);
            if found == self.matcher.not_containing {
                return None;
            }
        }
        Some(Hit { path: path.to_path_buf(), is_dir, size, modified, group: None })
    }

    /// Streamed search; chunks overlap so matches across chunk borders are found.
    fn file_contains(&self, path: &Path) -> io::Result<bool> {
        const CHUNK: usize = 1 << 20;
        const OVERLAP: usize = 4096;
        let mut f = File::open(path)?;
        let mut buf = vec![0u8; CHUNK + OVERLAP];
        let mut keep = 0;
        loop {
            if self.cancelled() {
                return Ok(false);
            }
            let n = f.read(&mut buf[keep..])?;
            if n == 0 {
                return Ok(false);
            }
            let data = &buf[..keep + n];
            if self.matcher.text.iter().any(|r| r.is_match(data)) {
                return Ok(true);
            }
            keep = data.len().min(OVERLAP);
            let start = data.len() - keep;
            buf.copy_within(start..start + keep, 0);
        }
    }

    fn duplicate_groups(&mut self) -> Vec<Hit> {
        let mode = self.spec.duplicates.unwrap_or_default();
        let key = |h: &Hit| -> (String, u64) {
            let name = if mode.same_name {
                h.path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
            } else {
                String::new()
            };
            (name, if mode.same_size || mode.same_contents { h.size } else { 0 })
        };
        let mut groups: HashMap<(String, u64), Vec<Hit>> = HashMap::new();
        for h in std::mem::take(&mut self.collected) {
            groups.entry(key(&h)).or_default().push(h);
        }
        let mut candidates: Vec<Vec<Hit>> = groups.into_values().filter(|g| g.len() > 1).collect();
        if mode.same_contents {
            let mut split = Vec::new();
            for g in candidates {
                let mut by_hash: HashMap<u64, Vec<Hit>> = HashMap::new();
                for h in g {
                    if self.cancelled() {
                        return Vec::new();
                    }
                    if !self.spec.read_online && fs::metadata(&h.path).is_ok_and(|m| is_online(&m)) {
                        self.progress.lock().unwrap().online_skipped += 1;
                        continue;
                    }
                    self.progress.lock().unwrap().current = format!("comparing {}", h.path.display());
                    self.ping(false);
                    if let Ok(hash) = hash_file(&h.path) {
                        by_hash.entry(hash).or_default().push(h);
                    }
                }
                split.extend(by_hash.into_values().filter(|g| g.len() > 1));
            }
            candidates = split;
        }
        for g in &mut candidates {
            g.sort_by(|a, b| a.path.cmp(&b.path));
        }
        candidates.sort_by(|a, b| a[0].path.cmp(&b[0].path));
        candidates
            .into_iter()
            .enumerate()
            .flat_map(|(i, g)| g.into_iter().map(move |h| Hit { group: Some(i + 1), ..h }))
            .collect()
    }
}

fn hash_file(path: &Path) -> io::Result<u64> {
    let mut f = File::open(path)?;
    let mut h = DefaultHasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.write(&buf[..n]);
    }
}

#[cfg(windows)]
fn attributes(_name: &str, meta: &fs::Metadata) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    let a = meta.file_attributes();
    (a & 0x2 != 0, a & 0x4 != 0)
}

#[cfg(not(windows))]
fn attributes(name: &str, _meta: &fs::Metadata) -> (bool, bool) {
    (name.starts_with('.'), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> PathBuf {
        let d = std::env::temp_dir().join(format!("uncmd-search-{}-{}", std::process::id(), rand_suffix()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/deep/deeper")).unwrap();
        fs::write(d.join("report.pdf"), "PDF contents Hello").unwrap();
        fs::write(d.join("notes.txt"), "hello world").unwrap();
        fs::write(d.join("a/Report-2.PDF"), "other").unwrap();
        fs::write(d.join("a/deep/data.txt"), "say helloworld").unwrap();
        fs::write(d.join("a/deep/deeper/notes.txt"), "hello world").unwrap();
        let utf16: Vec<u8> = "wide Hello text".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        fs::write(d.join("a/wide.bin"), utf16).unwrap();
        d
    }

    fn rand_suffix() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        N.fetch_add(1, Ordering::Relaxed)
    }

    fn names(spec: SearchSpec) -> Vec<String> {
        let p = start(spec, || {}).unwrap().wait();
        let mut v: Vec<String> = p.hits.iter().map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn wildcards_and_depth() {
        let d = tree();
        let base = SearchSpec { roots: vec![d.clone()], ..Default::default() };
        assert_eq!(names(SearchSpec { names: "*.pdf".into(), ..base.clone() }), ["Report-2.PDF", "report.pdf"]);
        assert_eq!(names(SearchSpec { names: "*.pdf".into(), depth: Some(0), ..base.clone() }), ["report.pdf"]);
        assert_eq!(names(SearchSpec { names: "*.pdf; notes.*".into(), depth: Some(1), ..base.clone() }), [
            "Report-2.PDF",
            "notes.txt",
            "report.pdf"
        ]);
        // No wildcard: substring match, folders included.
        assert_eq!(names(SearchSpec { names: "deep".into(), ..base.clone() }), ["deep", "deeper"]);
        assert_eq!(names(SearchSpec { names: r"^report.*\.pdf$".into(), names_regex: true, ..base.clone() }), [
            "Report-2.PDF",
            "report.pdf"
        ]);
        assert!(start(SearchSpec { names: "(".into(), names_regex: true, ..base }, || {}).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn text_search() {
        let d = tree();
        let q = |text: &str| TextQuery { text: text.into(), ..Default::default() };
        let spec = |t: TextQuery| SearchSpec { roots: vec![d.clone()], text: Some(t), ..Default::default() };
        assert_eq!(names(spec(q("hello"))), ["data.txt", "notes.txt", "notes.txt", "report.pdf"]);
        assert_eq!(names(spec(TextQuery { case_sensitive: true, ..q("Hello") })), ["report.pdf"]);
        assert_eq!(names(spec(TextQuery { whole_words: true, ..q("hello") })), ["notes.txt", "notes.txt", "report.pdf"]);
        assert_eq!(names(spec(TextQuery { regex: true, ..q(r"hello\s?world") })), ["data.txt", "notes.txt", "notes.txt"]);
        assert_eq!(names(spec(TextQuery { utf16: true, ..q("hello text") })), ["wide.bin"]);
        assert_eq!(
            names(SearchSpec { names: "*.txt".into(), ..spec(TextQuery { not_containing: true, ..q("world") }) }),
            Vec::<String>::new()
        );
        assert_eq!(names(SearchSpec { names: "*.pdf".into(), ..spec(TextQuery { not_containing: true, ..q("hello") }) }), [
            "Report-2.PDF"
        ]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn size_date_attrs_duplicates() {
        let d = tree();
        let base = SearchSpec { roots: vec![d.clone()], ..Default::default() };
        assert_eq!(names(SearchSpec { size: Some((SizeCmp::Equal, 11)), ..base.clone() }), ["notes.txt", "notes.txt"]);
        assert_eq!(names(SearchSpec { size: Some((SizeCmp::Less, 6)), ..base.clone() }), ["Report-2.PDF"]);
        let future = SystemTime::now() + Duration::from_secs(3600);
        assert!(names(SearchSpec { modified_after: Some(future), ..base.clone() }).is_empty());
        let dirs = SearchSpec { attrs: AttrFilter { directory: Tri::Yes, ..Default::default() }, ..base.clone() };
        assert_eq!(names(dirs), ["a", "deep", "deeper"]);

        let dup = |m: DuplicateMode| start(SearchSpec { duplicates: Some(m), ..base.clone() }, || {}).unwrap().wait().hits;
        let same = dup(DuplicateMode { same_name: true, same_size: true, same_contents: true });
        assert_eq!(same.len(), 2);
        assert!(same.iter().all(|h| h.group == Some(1) && h.path.ends_with("notes.txt")));
        // Same size only: notes.txt x2 (11 bytes) ... and nothing else has equal sizes.
        assert_eq!(dup(DuplicateMode { same_size: true, ..Default::default() }).len(), 2);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn wildcard_translation() {
        assert_eq!(wildcard_to_regex("*.p?f"), r"(?i)^.*\.p.f$");
        assert_eq!(wildcard_to_regex("a+b"), r"(?i)a\+b");
    }
}

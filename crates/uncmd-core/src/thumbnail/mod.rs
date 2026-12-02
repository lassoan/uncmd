//! Thumbnails for the grid view: small pictures of a file's content.
//!
//! A [`Thumbnailer`] holds a list of [`ThumbnailProvider`]s and asks the ones
//! that handle a file until one succeeds. Providers are either built in
//! (code in uncmd) or "system" ([`ThumbnailProvider::is_system`]); the
//! [`SourceOrder`] setting decides which kind is asked first. Built in:
//!
//! - [`raster::RasterImages`]: PNG, JPEG, GIF, BMP, WebP, TIFF, ICO, … (pure Rust)
//! - `shell::ShellThumbnails` (Windows, system): any file the thumbnail
//!   handlers installed in Windows can show (the ones Explorer uses: images,
//!   videos, HEIC, PDF, … and whatever applications add)
//! - `video_tools::VideoTools` (Linux, macOS, system): videos through
//!   `ffmpegthumbnailer` or `ffmpeg` if installed, or QuickLook on macOS
//!
//! # Adding a format (e.g. DICOM, NRRD)
//!
//! 1. Create `thumbnail/<format>.rs` with a type implementing [`ThumbnailProvider`]:
//!    `handles` says which files it reads (usually by extension), `thumbnail`
//!    decodes the file and returns RGBA pixels (any size: the result is scaled
//!    down to fit). Helpers: [`Thumbnail::from_gray`] for scalar images
//!    (e.g. a middle slice, windowed to 8 bits), [`Thumbnail::from_rgba`].
//! 2. Add `mod <format>;` below and one `t.register(...)` line in
//!    [`Thumbnailer::with_builtin`]. Built-in providers are asked in
//!    registration order; whether they come before or after the system ones
//!    is the user's choice (Settings → Thumbnails from).
//!
//! Providers run on background threads, so they may block on disk I/O, but
//! should return within a few seconds.

use std::path::Path;
use std::sync::Arc;

pub mod raster;
#[cfg(windows)]
pub mod shell;
#[cfg(unix)]
pub mod video_tools;

/// An RGBA8 picture (not premultiplied), row by row from the top.
#[derive(Clone, PartialEq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Thumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thumbnail({}x{})", self.width, self.height)
    }
}

impl Thumbnail {
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        if rgba.len() != width as usize * height as usize * 4 || width == 0 || height == 0 {
            return Err(format!("bad image buffer: {width}x{height}, {} bytes", rgba.len()));
        }
        Ok(Thumbnail { width, height, rgba })
    }

    /// A gray image from 8-bit values (e.g. a windowed medical image slice).
    pub fn from_gray(width: u32, height: u32, gray: &[u8]) -> Result<Self, String> {
        let rgba = gray.iter().flat_map(|&g| [g, g, g, 255]).collect();
        Self::from_rgba(width, height, rgba)
    }

    /// Scale down (never up), keeping the aspect ratio, so that neither side
    /// is larger than `max`.
    pub fn fit(self, max: u32) -> Thumbnail {
        let max = max.max(1);
        if self.width <= max && self.height <= max {
            return self;
        }
        let Some(img) = image::RgbaImage::from_raw(self.width, self.height, self.rgba) else {
            return Thumbnail { width: 1, height: 1, rgba: vec![0; 4] };
        };
        let small = image::DynamicImage::ImageRgba8(img).thumbnail(max, max).into_rgba8();
        Thumbnail { width: small.width(), height: small.height(), rgba: small.into_raw() }
    }
}

/// One source of thumbnails (an image decoder, a system service, a tool…).
pub trait ThumbnailProvider: Send + Sync {
    /// Short name for messages ("images", "Windows shell", "DICOM", …).
    fn name(&self) -> &str;
    /// Whether this provider can try `path`. `ext` is the lower-case
    /// extension without the dot ("" if none). Must be cheap: called for
    /// every file shown in the grid.
    fn handles(&self, ext: &str, path: &Path) -> bool;
    /// A picture of the file, ideally about `max_size` pixels on its longer
    /// side (larger is fine: it is scaled down).
    fn thumbnail(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String>;
    /// Whether this uses the operating system's thumbnailers (Windows
    /// thumbnail handlers, QuickLook, …) rather than code built into uncmd.
    /// The user chooses which kind is asked first.
    fn is_system(&self) -> bool {
        false
    }
    /// A thumbnail made without reading the file's content (e.g. from a
    /// system cache), for online files that must not be downloaded.
    /// `None`: this provider cannot do that (the default).
    fn cached_thumbnail(&self, _path: &Path, _max_size: u32) -> Option<Result<Thumbnail, String>> {
        None
    }
}

/// Which kind of provider is asked first (the other kind is the fallback).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SourceOrder {
    /// The operating system's thumbnailers, then uncmd's decoders.
    #[default]
    SystemFirst,
    /// uncmd's decoders, then the operating system's thumbnailers.
    BuiltinFirst,
}

/// The registered providers, asked in registration order within each kind;
/// `order` decides whether system or built-in providers come first.
#[derive(Clone, Default)]
pub struct Thumbnailer {
    providers: Vec<Arc<dyn ThumbnailProvider>>,
    pub order: SourceOrder,
}

impl Thumbnailer {
    /// No providers (add them with [`register`](Self::register)).
    pub fn new() -> Self {
        Self::default()
    }

    /// Only uncmd's own image decoders (full-size pictures for the viewer).
    pub fn with_raster() -> Self {
        let mut t = Self::new();
        t.register(raster::RasterImages);
        t
    }

    /// The providers that come with uncmd for this platform.
    pub fn with_builtin() -> Self {
        let mut t = Self::new();
        t.register(raster::RasterImages);
        #[cfg(windows)]
        t.register(shell::ShellThumbnails);
        #[cfg(unix)]
        if let Some(v) = video_tools::VideoTools::detect() {
            t.register(v);
        }
        t
    }

    pub fn register(&mut self, provider: impl ThumbnailProvider + 'static) {
        self.providers.push(Arc::new(provider));
    }

    pub fn provider_names(&self) -> Vec<&str> {
        self.providers.iter().map(|p| p.name()).collect()
    }

    /// Whether any provider handles `path` (by name only, no disk access).
    pub fn supports(&self, path: &Path) -> bool {
        let ext = extension(path);
        self.providers.iter().any(|p| p.handles(&ext, path))
    }

    /// The thumbnail of `path`, at most `max_size` pixels on each side.
    pub fn generate(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String> {
        let mut errors = Vec::new();
        for p in self.candidates(path) {
            match p.thumbnail(path, max_size) {
                Ok(t) => return Ok(t.fit(max_size)),
                Err(e) => errors.push(format!("{}: {e}", p.name())),
            }
        }
        Err(if errors.is_empty() { "no thumbnail provider for this file".to_owned() } else { errors.join("; ") })
    }

    /// Like [`generate`](Self::generate), but never reads the file's content
    /// (an online file is not downloaded): only cached thumbnails.
    pub fn generate_without_download(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String> {
        for p in self.candidates(path) {
            if let Some(Ok(t)) = p.cached_thumbnail(path, max_size) {
                return Ok(t.fit(max_size));
            }
        }
        Err("no cached thumbnail".to_owned())
    }

    /// The providers for `path`, system or built-in ones first as set in `order`.
    fn candidates(&self, path: &Path) -> Vec<&Arc<dyn ThumbnailProvider>> {
        let ext = extension(path);
        let mut candidates: Vec<_> = self.providers.iter().filter(|p| p.handles(&ext, path)).collect();
        let system_first = self.order == SourceOrder::SystemFirst;
        candidates.sort_by_key(|p| p.is_system() != system_first); // stable: keeps the order within a kind
        candidates
    }
}

/// Lower-case extension without the dot.
pub fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider like a DICOM/NRRD one would be: claims an extension and
    /// returns a gray ramp.
    struct Ramp;
    impl ThumbnailProvider for Ramp {
        fn name(&self) -> &str {
            "ramp"
        }
        fn handles(&self, ext: &str, _: &Path) -> bool {
            ext == "ramp"
        }
        fn thumbnail(&self, _: &Path, _: u32) -> Result<Thumbnail, String> {
            let gray: Vec<u8> = (0..400u32 * 200).map(|i| (i % 400 * 255 / 399) as u8).collect();
            Thumbnail::from_gray(400, 200, &gray)
        }
    }

    struct Broken;
    impl ThumbnailProvider for Broken {
        fn name(&self) -> &str {
            "broken"
        }
        fn handles(&self, ext: &str, _: &Path) -> bool {
            ext == "ramp" || ext == "bad" || ext == "x"
        }
        fn thumbnail(&self, _: &Path, _: u32) -> Result<Thumbnail, String> {
            Err("cannot read".into())
        }
        fn is_system(&self) -> bool {
            true // like a system thumbnailer without a handler for the file
        }
    }

    /// Fills the picture with one gray level, to tell providers apart.
    struct Flat(&'static str, u8, bool);
    impl ThumbnailProvider for Flat {
        fn name(&self) -> &str {
            self.0
        }
        fn handles(&self, ext: &str, _: &Path) -> bool {
            ext == "x"
        }
        fn thumbnail(&self, _: &Path, _: u32) -> Result<Thumbnail, String> {
            Thumbnail::from_gray(2, 2, &[self.1; 4])
        }
        fn is_system(&self) -> bool {
            self.2
        }
        fn cached_thumbnail(&self, _: &Path, _: u32) -> Option<Result<Thumbnail, String>> {
            self.2.then(|| Thumbnail::from_gray(1, 1, &[99])) // a "system cache" hit
        }
    }

    #[test]
    fn without_download_only_cached_thumbnails() {
        let mut t = Thumbnailer::new();
        t.register(Flat("builtin", 10, false));
        assert!(t.generate_without_download(Path::new("a.x"), 8).is_err(), "built-in decoders read the file");
        t.register(Flat("system", 20, true));
        assert_eq!(t.generate_without_download(Path::new("a.x"), 8).unwrap().rgba[0], 99);
    }

    #[test]
    fn system_or_builtin_first() {
        let mut t = Thumbnailer::new();
        t.register(Flat("builtin", 10, false));
        t.register(Flat("system", 20, true));
        let first_pixel = |t: &Thumbnailer| t.generate(Path::new("a.x"), 8).unwrap().rgba[0];
        assert_eq!(t.order, SourceOrder::SystemFirst, "the default");
        assert_eq!(first_pixel(&t), 20);
        t.order = SourceOrder::BuiltinFirst;
        assert_eq!(first_pixel(&t), 10);
        // A failing first choice (system, by default) falls back to the other kind.
        let mut t = Thumbnailer::new();
        t.register(Flat("builtin", 10, false));
        t.register(Broken);
        assert_eq!(t.generate(Path::new("a.x"), 8).unwrap().rgba[0], 10);
    }

    #[test]
    fn providers_are_asked_in_order_and_results_fit() {
        let mut t = Thumbnailer::new();
        t.register(Broken);
        t.register(Ramp);
        assert!(t.supports(Path::new("x/scan.RAMP")));
        assert!(!t.supports(Path::new("x/notes.txt")));
        // The broken one fails first, the next one is used; 400x200 fits into 100.
        let th = t.generate(Path::new("scan.ramp"), 100).unwrap();
        assert_eq!((th.width, th.height), (100, 50));
        assert_eq!(th.rgba.len(), 100 * 50 * 4);
        let err = t.generate(Path::new("a.bad"), 100).unwrap_err();
        assert!(err.contains("broken: cannot read"), "{err}");
        assert!(t.generate(Path::new("a.txt"), 100).is_err());
    }

    #[test]
    fn raster_images() {
        let dir = std::env::temp_dir().join(format!("uncmd-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("Wide.PNG");
        let img = image::RgbaImage::from_fn(300, 100, |x, _| image::Rgba([(x % 256) as u8, 0, 0, 255]));
        img.save(&png).unwrap();
        let jpg = dir.join("tall.jpg");
        image::RgbImage::from_pixel(50, 200, image::Rgb([0, 200, 0])).save(&jpg).unwrap();
        std::fs::write(dir.join("fake.png"), b"not an image").unwrap();

        let t = Thumbnailer::with_builtin();
        let a = t.generate(&png, 96).unwrap();
        assert_eq!((a.width, a.height), (96, 32));
        let b = t.generate(&jpg, 96).unwrap();
        assert_eq!((b.width, b.height), (24, 96));
        assert!(b.rgba[1] > 150 && b.rgba[3] == 255, "green, opaque");
        let small = t.generate(&jpg, 1000).unwrap();
        assert_eq!((small.width, small.height), (50, 200), "never scaled up");
        assert!(t.generate(&dir.join("fake.png"), 96).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

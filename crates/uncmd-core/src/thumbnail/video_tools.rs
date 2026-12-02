//! Linux / macOS: video thumbnails through external programs, if installed:
//! `ffmpegthumbnailer`, else `ffmpeg`; on macOS QuickLook (`qlmanage`).
//! They are separate programs (not linked), run only when present.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Thumbnail, ThumbnailProvider};

const EXTENSIONS: &[&str] =
    &["mp4", "m4v", "mkv", "avi", "mov", "wmv", "webm", "mpg", "mpeg", "3gp", "ts", "mts", "m2ts", "flv", "vob", "ogv"];

#[derive(Clone, Copy, Debug)]
enum Tool {
    FfmpegThumbnailer,
    Ffmpeg,
    #[allow(dead_code)] // macOS only
    QuickLook,
}

pub struct VideoTools {
    tool: Tool,
    program: PathBuf,
}

impl VideoTools {
    /// The best tool found on this system, if any.
    pub fn detect() -> Option<VideoTools> {
        #[cfg(target_os = "macos")]
        if let Some(program) = find_program("qlmanage") {
            return Some(VideoTools { tool: Tool::QuickLook, program });
        }
        if let Some(program) = find_program("ffmpegthumbnailer") {
            return Some(VideoTools { tool: Tool::FfmpegThumbnailer, program });
        }
        find_program("ffmpeg").map(|program| VideoTools { tool: Tool::Ffmpeg, program })
    }
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

impl ThumbnailProvider for VideoTools {
    fn name(&self) -> &str {
        match self.tool {
            Tool::FfmpegThumbnailer => "ffmpegthumbnailer",
            Tool::Ffmpeg => "ffmpeg",
            Tool::QuickLook => "QuickLook",
        }
    }

    fn handles(&self, ext: &str, _path: &Path) -> bool {
        EXTENSIONS.contains(&ext)
    }

    fn is_system(&self) -> bool {
        true
    }

    fn thumbnail(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String> {
        let dir = crate::system::temp_open_dir().map_err(|e| e.to_string())?;
        let result = self.run(path, max_size, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }
}

impl VideoTools {
    fn run(&self, path: &Path, max_size: u32, dir: &Path) -> Result<Thumbnail, String> {
        let size = max_size.to_string();
        let out = dir.join("thumb.png");
        let mut cmd = Command::new(&self.program);
        match self.tool {
            Tool::FfmpegThumbnailer => {
                cmd.arg("-i").arg(path).arg("-o").arg(&out).args(["-s", &size, "-c", "png"]);
            }
            Tool::Ffmpeg => {
                // A frame a few seconds in (the first is often black), scaled down.
                cmd.args(["-nostdin", "-loglevel", "error", "-ss", "3", "-i"])
                    .arg(path)
                    .args(["-frames:v", "1", "-vf"])
                    .arg(format!("scale={size}:{size}:force_original_aspect_ratio=decrease"))
                    .arg("-y")
                    .arg(&out);
            }
            Tool::QuickLook => {
                cmd.args(["-t", "-s", &size, "-o"]).arg(dir).arg(path);
            }
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".into());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        // QuickLook names its output "<file name>.png".
        let produced = if matches!(self.tool, Tool::QuickLook) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            dir.join(format!("{name}.png"))
        } else {
            out
        };
        let img = image::open(&produced).map_err(|e| format!("no frame: {e}"))?.into_rgba8();
        Thumbnail::from_rgba(img.width(), img.height(), img.into_raw())
    }
}

//! The command line under the panels: `cd` changes the panel's folder;
//! anything else runs through the system shell in the panel's folder.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a command line means.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Change the panel's folder (`cd X`, `cd` = home, `D:` on Windows).
    ChangeDir(PathBuf),
    /// Run through the shell.
    Run(String),
}

/// Interpret a command line typed while the panel shows `cwd`.
pub fn parse(line: &str, cwd: &Path) -> Parsed {
    let t = line.trim();
    #[cfg(windows)]
    {
        // "D:" switches drive.
        let b = t.as_bytes();
        if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            return Parsed::ChangeDir(PathBuf::from(format!("{t}\\")));
        }
    }
    let rest = if t == "cd" || t == "chdir" {
        Some("")
    } else {
        t.strip_prefix("cd ").or_else(|| t.strip_prefix("chdir ")).or_else(|| t.strip_prefix("cd/d "))
    };
    match rest {
        Some(arg) => {
            let arg = arg.trim().trim_start_matches("/d ").trim().trim_matches('"');
            if arg.is_empty() {
                return Parsed::ChangeDir(crate::system::home_dir().unwrap_or_else(|| cwd.to_path_buf()));
            }
            let arg = match arg.strip_prefix('~') {
                Some(r) if r.is_empty() || r.starts_with(['/', '\\']) => match crate::system::home_dir() {
                    Some(h) => h.join(r.trim_start_matches(['/', '\\'])).display().to_string(),
                    None => arg.to_owned(),
                },
                _ => arg.to_owned(),
            };
            let p = PathBuf::from(arg);
            Parsed::ChangeDir(if p.is_absolute() { p } else { normalize(&cwd.join(p)) })
        }
        None => Parsed::Run(t.to_owned()),
    }
}

/// Resolve "." and ".." without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(windows)]
fn shell(cmd: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("cmd");
    // raw_arg keeps the user's quoting intact.
    c.raw_arg("/D /S /C \"").raw_arg(cmd).raw_arg("\"");
    c
}

#[cfg(not(windows))]
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd);
    c
}

/// Build a command line from a user template: `%s` becomes the quoted path;
/// without `%s` the quoted path is appended.
pub fn with_file(template: &str, path: &Path) -> String {
    let p = path.display().to_string();
    #[cfg(windows)]
    let quoted = format!("\"{p}\"");
    #[cfg(not(windows))]
    let quoted = format!("'{}'", p.replace('\'', "'\\''"));
    let t = template.trim();
    if t.contains("%s") {
        // Don't double-quote when the user already wrote "%s".
        t.replace("\"%s\"", &quoted).replace("'%s'", &quoted).replace("%s", &quoted)
    } else {
        format!("{t} {quoted}")
    }
}

/// Start a command line through the shell without waiting for it.
pub fn spawn_detached(line: &str, dir: &Path) -> io::Result<()> {
    let mut c = shell(line);
    c.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = c.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Run `cmd` in `dir` and return its combined output (blocks until it exits).
pub fn run_captured(cmd: &str, dir: &Path) -> io::Result<(Option<i32>, String)> {
    let mut c = shell(cmd);
    c.current_dir(dir).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let out = c.output()?;
    let mut text = decode(&out.stdout);
    let err = decode(&out.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text += &err;
    }
    Ok((out.status.code(), text))
}

/// Program output: UTF-8 when valid, else (Windows) the OEM code page that
/// cmd.exe's built-in commands use for pipes.
fn decode(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let n = unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, None) };
        if n > 0 {
            let mut wide = vec![0u16; n as usize];
            if unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide)) } > 0 {
                return String::from_utf16_lossy(&wide);
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// A path quoted for a command line (the platform's shell rules).
pub fn quote_path(path: &Path) -> String {
    let p = path.display().to_string();
    if cfg!(windows) {
        format!("\"{p}\"")
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

/// What the placeholders in toolbar button parameters stand for.
pub struct Placeholders<'a> {
    /// %P: the active panel's folder.
    pub folder: &'a Path,
    /// %T: the other panel's folder.
    pub other: Option<&'a Path>,
    /// %F full path, %N name of the item under the cursor.
    pub cursor: Option<&'a Path>,
    /// %S: the marked items (or the one under the cursor), full paths.
    pub selected: &'a [PathBuf],
}

/// Replace %P %T %F %N %S (quoted; also when the user already wrote "%F")
/// and %% (a literal %). Unknown placeholders are kept.
pub fn expand_params(params: &str, ph: &Placeholders) -> String {
    let value = |k: char| -> Option<String> {
        Some(match k {
            'P' => quote_path(ph.folder),
            'T' => quote_path(ph.other?),
            'F' => quote_path(ph.cursor?),
            'N' => quote_path(Path::new(ph.cursor?.file_name()?)),
            'S' => ph.selected.iter().map(|p| quote_path(p)).collect::<Vec<_>>().join(" "),
            _ => return None,
        })
    };
    let chars: Vec<char> = params.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '%' && i + 1 < chars.len() {
            let k = chars[i + 1].to_ascii_uppercase();
            if k == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            let known = matches!(k, 'P' | 'T' | 'F' | 'N' | 'S');
            if known {
                // "%F" written with quotes: the value brings its own.
                let open = out.chars().last().filter(|q| *q == '"' || *q == '\'');
                let quoted = open.is_some() && chars.get(i + 2) == open.as_ref();
                if quoted {
                    out.pop();
                }
                out.push_str(&value(k).unwrap_or_default());
                i += if quoted { 3 } else { 2 };
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// The program file a command names: an existing path, or a name looked up
/// on PATH (on Windows also with the PATHEXT extensions). For its icon.
/// A path from the settings, relative to `base` (the settings file's folder)
/// if it is relative. With `must_exist`, only when that file exists there (so
/// "notepad.exe" still means the one on the PATH).
pub fn resolve_relative(path: &str, base: Option<&Path>, must_exist: bool) -> String {
    let trimmed = path.trim().trim_matches('"');
    let p = Path::new(trimmed);
    match base {
        Some(base) if !trimmed.is_empty() && p.is_relative() => {
            let joined = base.join(p);
            if !must_exist || joined.exists() {
                return joined.to_string_lossy().into_owned();
            }
            path.to_owned()
        }
        _ => path.to_owned(),
    }
}

pub fn find_program(command: &str) -> Option<PathBuf> {
    let command = command.trim().trim_matches('"');
    if command.is_empty() {
        return None;
    }
    let p = Path::new(command);
    if p.is_file() || p.is_dir() {
        return Some(p.to_path_buf());
    }
    if p.components().count() > 1 {
        return None;
    }
    let exts: Vec<String> = if cfg!(windows) && p.extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter().map(|e| dir.join(format!("{command}{e}"))).find(|f| f.is_file())
    })
}

/// Start a toolbar button's program with its (expanded) arguments in `dir`,
/// without waiting. Windows: started directly (a console program gets its own
/// console window); if that fails (documents, folders, URLs…) through
/// `start`. Elsewhere through `sh -c`.
pub fn launch(program: &str, args: &str, dir: &Path) -> io::Result<()> {
    let program = program.trim().trim_matches('"');
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new(program);
        c.raw_arg(args).current_dir(dir);
        match c.spawn() {
            Ok(child) => {
                drop(child);
                Ok(())
            }
            Err(_) => {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let line = format!("/C start \"\" {} {args}", quote_path(Path::new(program)));
                Command::new("cmd").raw_arg(line).current_dir(dir).creation_flags(CREATE_NO_WINDOW).spawn().map(|_| ())
            }
        }
    }
    #[cfg(not(windows))]
    {
        let line = format!("{} {args}", quote_path(Path::new(program)));
        Command::new("sh")
            .arg("-c")
            .arg(line)
            .current_dir(dir)
            .stdin(Stdio::null())
            .spawn()
            .map(|_| ())
    }
}

/// Run `cmd` in a new terminal window that stays open afterwards.
pub fn run_in_terminal(cmd: &str, dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let mut c = Command::new("cmd");
        c.raw_arg("/K ").raw_arg(cmd).current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
        c.spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"Terminal\" to do script \"cd {} && {}\"",
            sh_quote(&dir.display().to_string()).replace('\\', "\\\\").replace('"', "\\\""),
            cmd.replace('\\', "\\\\").replace('"', "\\\"")
        );
        Command::new("osascript").arg("-e").arg(script).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let line = format!("{cmd}; exec \"${{SHELL:-sh}}\"");
        let candidates: [(&str, &[&str]); 5] = [
            ("x-terminal-emulator", &["-e", "sh", "-c"]),
            ("gnome-terminal", &["--", "sh", "-c"]),
            ("konsole", &["-e", "sh", "-c"]),
            ("xfce4-terminal", &["-x", "sh", "-c"]),
            ("xterm", &["-e", "sh", "-c"]),
        ];
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no terminal emulator found");
        for (term, args) in candidates {
            match Command::new(term).args(args).arg(&line).current_dir(dir).spawn() {
                Ok(_) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

#[cfg(target_os = "macos")]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_to_settings() {
        let base = std::env::temp_dir().join(format!("uncmd-rel-{}", std::process::id()));
        std::fs::create_dir_all(base.join("tools")).unwrap();
        std::fs::write(base.join("tools").join("t.exe"), b"").unwrap();
        let b = Some(base.as_path());
        let t = base.join("tools").join("t.exe").to_string_lossy().into_owned();
        assert_eq!(resolve_relative("tools/t.exe", b, true), base.join("tools/t.exe").to_string_lossy());
        assert_eq!(resolve_relative("notepad.exe", b, true), "notepad.exe", "not there: the PATH one");
        assert_eq!(resolve_relative("work", b, false), base.join("work").to_string_lossy());
        assert_eq!(resolve_relative(&t, b, true), t, "absolute stays");
        assert_eq!(resolve_relative("", b, false), "");
        assert_eq!(resolve_relative("x", None, false), "x");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn parses_cd() {
        let cwd = std::env::temp_dir().join("x").join("y");
        assert_eq!(parse("cd ..", &cwd), Parsed::ChangeDir(std::env::temp_dir().join("x")));
        assert_eq!(parse(" cd \"sub dir\" ", &cwd), Parsed::ChangeDir(cwd.join("sub dir")));
        assert_eq!(parse("git status", &cwd), Parsed::Run("git status".into()));
        assert!(matches!(parse("cd", &cwd), Parsed::ChangeDir(_)));
        assert_eq!(parse("cdx", &cwd), Parsed::Run("cdx".into()));
        #[cfg(windows)]
        assert_eq!(parse("d:", &cwd), Parsed::ChangeDir(PathBuf::from("d:\\")));
    }

    #[test]
    fn file_templates() {
        let p = Path::new("dir with space").join("a.txt");
        let shown = p.display().to_string();
        let q = if cfg!(windows) { format!("\"{shown}\"") } else { format!("'{shown}'") };
        assert_eq!(with_file("code -r", &p), format!("code -r {q}"));
        assert_eq!(with_file("edit %s --wait", &p), format!("edit {q} --wait"));
        assert_eq!(with_file("edit \"%s\"", &p), format!("edit {q}"), "no double quoting");
    }

    #[test]
    fn button_placeholders() {
        let folder = Path::new("work dir");
        let cursor = folder.join("a b.txt");
        let sel = vec![folder.join("x"), folder.join("y")];
        let ph = Placeholders { folder, other: None, cursor: Some(&cursor), selected: &sel };
        let q = |p: &Path| quote_path(p);
        assert_eq!(expand_params("-n %N", &ph), format!("-n {}", q(Path::new("a b.txt"))));
        assert_eq!(expand_params("\"%F\" 100%%", &ph), format!("{} 100%", q(&cursor)), "no double quoting");
        assert_eq!(expand_params("%s", &ph), format!("{} {}", q(&sel[0]), q(&sel[1])));
        assert_eq!(expand_params("cd %P %T", &ph), format!("cd {} ", q(folder)), "no other panel: empty");
        assert_eq!(expand_params("50%x", &ph), "50%x", "unknown kept");
    }

    #[test]
    fn finds_programs() {
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(find_program(shell).is_some_and(|p| p.is_file()));
        assert!(find_program("surely-not-a-program-uncmd").is_none());
    }

    #[test]
    fn spawns_detached() {
        let dir = std::env::temp_dir().join(format!("uncmd-spawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("made by template.txt");
        let template = if cfg!(windows) { "type nul >" } else { "touch" };
        spawn_detached(&with_file(template, &target), &dir).unwrap();
        let start = std::time::Instant::now();
        while !target.exists() && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(target.exists(), "the command ran with the quoted path");
        // The shell may still be in the folder for a moment.
        for _ in 0..50 {
            if std::fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[test]
    fn runs_in_folder() {
        let dir = std::env::temp_dir().join(format!("uncmd-cmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("marker-ü.txt"), "").unwrap();
        let cmd = if cfg!(windows) { "dir /b && echo done" } else { "ls && echo done" };
        let (code, out) = run_captured(cmd, &dir).unwrap();
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("marker-ü.txt"), "{out}");
        assert!(out.contains("done"), "{out}");
        let (code, _) = run_captured("exit 3", &dir).unwrap();
        assert_eq!(code, Some(3));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

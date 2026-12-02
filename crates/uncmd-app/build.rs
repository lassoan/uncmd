//! Windows: put the icon (and version info) into uncmd.exe. Explorer and the
//! taskbar (also for pinned apps) take the icon from the .exe file, not from
//! the window. Regenerate the icon with `python assets/make_icon.py`.

fn main() {
    println!("cargo:rerun-if-changed=assets/uncmd.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/uncmd.ico");
        res.set("FileDescription", "uncmd (uncommander) file manager");
        res.set("ProductName", "uncmd");
        res.set("InternalName", "uncmd");
        res.set("OriginalFilename", "uncmd.exe");
        if let Err(e) = res.compile() {
            // Builds without the Windows SDK's rc.exe still work, without the icon.
            println!("cargo:warning=uncmd.exe icon not embedded: {e}");
        }
    }
}

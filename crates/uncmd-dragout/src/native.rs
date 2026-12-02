use std::path::PathBuf;

use raw_window_handle::HasWindowHandle;

pub fn start<W: HasWindowHandle>(
    window: &W,
    paths: Vec<PathBuf>,
    on_done: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    let n = paths.len();
    let image = drag::Image::Raw(crate::png::drag_icon());
    drag::start_drag(
        window,
        drag::DragItem::Files(paths),
        image,
        move |result, pos| on_done(format!("{n} item(s): {result:?} at ({}, {})", pos.x, pos.y)),
        drag::Options::default(),
    )
    .map_err(|e| e.to_string())
}

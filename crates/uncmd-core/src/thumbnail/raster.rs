//! Common raster image formats, decoded with the `image` crate (pure Rust).

use std::path::Path;

use image::ImageDecoder;

use super::{Thumbnail, ThumbnailProvider};

pub struct RasterImages;

const EXTENSIONS: &[&str] = &[
    "png", "apng", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "webp", "tif", "tiff", "ico", "tga", "pnm", "pbm",
    "pgm", "ppm", "pam", "qoi",
];

impl ThumbnailProvider for RasterImages {
    fn name(&self) -> &str {
        "images"
    }

    fn handles(&self, ext: &str, _path: &Path) -> bool {
        EXTENSIONS.contains(&ext)
    }

    fn thumbnail(&self, path: &Path, max_size: u32) -> Result<Thumbnail, String> {
        let err = |e: &dyn std::fmt::Display| e.to_string();
        let reader = image::ImageReader::open(path).map_err(|e| err(&e))?.with_guessed_format().map_err(|e| err(&e))?;
        let mut decoder = reader.into_decoder().map_err(|e| err(&e))?;
        // Photos are often stored sideways with an EXIF rotation tag.
        let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let full = image::DynamicImage::from_decoder(decoder).map_err(|e| err(&e))?;
        let mut small = if full.width() > max_size || full.height() > max_size {
            full.thumbnail(max_size, max_size) // (it would also scale small images up)
        } else {
            full
        };
        small.apply_orientation(orientation);
        let rgba = small.into_rgba8();
        Thumbnail::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
    }
}

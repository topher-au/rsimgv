//! Editing pictures: the pixels of a picture being edited, and the operations done to it — turning,
//! mirroring, cropping and resizing. The picture is held as premultiplied RGBA bytes, the same form the
//! resampler and the viewer's canvas use, and is written back to its original file only when the user saves.

use std::path::Path;

use gtk::gdk_pixbuf::{Colorspace, InterpType, Pixbuf};
use gtk::glib;
use gtk::glib::prelude::Cast;

use super::orientation::Orientation;
use super::resample::{self, ResizeFilter};

use crate::storage::atomic_file;

/// A picture being edited, held as premultiplied RGBA bytes with no padding between rows.
#[derive(Clone)]
pub struct Raster {
    pub width: i32,
    pub height: i32,
    pub bytes: glib::Bytes,
}

impl Raster {
    /// The picture of `width` by `height` from premultiplied RGBA `pixels`.
    pub fn from_pixels(width: i32, height: i32, pixels: Vec<u8>) -> Self {
        Self { width, height, bytes: glib::Bytes::from_owned(pixels) }
    }

    /// The picture in the file at `path`, decoded in full.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let pixbuf = Pixbuf::from_file(path).map_err(|err| format!("cannot read the picture: {err}"))?;
        let (width, height) = (pixbuf.width(), pixbuf.height());
        if width < 1 || height < 1 {
            return Err("the picture is empty".to_owned());
        }
        let raw = pixbuf.read_pixel_bytes();
        let raw: &[u8] = raw.as_ref();
        let stride = pixbuf.rowstride().max(0) as usize;
        let alpha = pixbuf.has_alpha();
        let row = width as usize * if alpha { 4 } else { 3 };
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height as usize {
            let start = y.saturating_mul(stride);
            let Some(line) = raw.get(start..start + row) else {
                return Err("the picture has fewer pixels than it should".to_owned());
            };
            if alpha {
                for pixel in line.chunks_exact(4) {
                    let a = u32::from(pixel[3]);
                    pixels.extend_from_slice(&[
                        (u32::from(pixel[0]) * a / 255) as u8,
                        (u32::from(pixel[1]) * a / 255) as u8,
                        (u32::from(pixel[2]) * a / 255) as u8,
                        pixel[3],
                    ]);
                }
            } else {
                for pixel in line.chunks_exact(3) {
                    pixels.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                }
            }
        }
        Ok(Self::from_pixels(width, height, pixels))
    }

    /// The picture as a texture that can be drawn on the canvas.
    pub fn texture(&self) -> gtk::gdk::Texture {
        gtk::gdk::MemoryTexture::new(
            self.width,
            self.height,
            gtk::gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &self.bytes,
            self.width as usize * 4,
        )
        .upcast()
    }

    pub fn pixels(&self) -> &[u8] {
        self.bytes.as_ref()
    }

    /// The picture turned and mirrored as `orientation` says.
    pub fn oriented(&self, orientation: Orientation) -> Self {
        if orientation.is_identity() {
            return self.clone();
        }
        let (width, height) = orientation.oriented_size(self.width, self.height);
        Self::from_pixels(width, height, orientation.apply(self.pixels(), self.width, self.height))
    }

    pub fn rotate_clockwise(&self) -> Self {
        self.oriented(Orientation::default().rotated_clockwise())
    }

    pub fn rotate_counter_clockwise(&self) -> Self {
        self.oriented(Orientation::default().rotated_counter_clockwise())
    }

    pub fn flip_horizontal(&self) -> Self {
        self.oriented(Orientation::default().flipped_horizontally())
    }

    pub fn flip_vertical(&self) -> Self {
        self.oriented(Orientation::default().flipped_vertically())
    }

    /// The part of the picture inside `rect`, clamped to the picture.
    pub fn crop(&self, rect: CropBox) -> Self {
        let rect = rect.clamped((self.width, self.height));
        if rect.x == 0 && rect.y == 0 && rect.width == self.width && rect.height == self.height {
            return self.clone();
        }
        let stride = self.width as usize * 4;
        let row = rect.width as usize * 4;
        let mut pixels = Vec::with_capacity(rect.width as usize * rect.height as usize * 4);
        let source = self.pixels();
        for y in rect.y..rect.y + rect.height {
            let start = y as usize * stride + rect.x as usize * 4;
            pixels.extend_from_slice(&source[start..start + row]);
        }
        Self::from_pixels(rect.width, rect.height, pixels)
    }

    /// The picture resized to `width` by `height` with `filter`.
    pub fn resize(&self, width: i32, height: i32, filter: ResizeFilter) -> Result<Self, String> {
        if width < 1 || height < 1 {
            return Err("the new size must be at least 1 by 1 pixel".to_owned());
        }
        if width == self.width && height == self.height {
            return Ok(self.clone());
        }
        let pixels = resample::resize(self.pixels(), self.width, self.height, width, height, filter)?;
        Ok(Self::from_pixels(width, height, pixels))
    }

    /// Encodes the picture in the format its file name names, ready to write in place of the file.
    pub fn encode(&self, path: &Path) -> Result<Vec<u8>, String> {
        let format = save_format(path).ok_or_else(|| {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
            format!("{name} is not in a picture format that can be edited in place")
        })?;
        let straight = unpremultiplied(self.pixels(), self.width, self.height);
        let bytes = glib::Bytes::from_owned(straight);
        let pixbuf = Pixbuf::from_bytes(&bytes, Colorspace::Rgb, true, 8, self.width, self.height, self.width * 4);
        let pixbuf = if format == "jpeg" { flatten(&pixbuf)? } else { pixbuf };
        let options: Vec<(&str, &str)> = if format == "jpeg" { vec![("quality", "92")] } else { Vec::new() };
        pixbuf
            .save_to_bufferv(format, &options)
            .map_err(|err| format!("cannot write the {format} picture: {err}"))
    }

    /// Writes the picture over the file at `path`, in its own format.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let encoded = self.encode(path)?;
        atomic_file::write(path, &encoded).map_err(|err| format!("cannot write {}: {err}", path.display()))
    }
}

/// The format a picture file is saved in when edited in place, from its extension, or `None` for a
/// format editing does not write.
pub fn save_format(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" | "jpe" => Some("jpeg"),
        "webp" => Some("webp"),
        "tif" | "tiff" => Some("tiff"),
        "bmp" => Some("bmp"),
        _ => None,
    }
}

/// Premultiplied RGBA made straight RGBA, as an encoder expects it.
fn unpremultiplied(pixels: &[u8], width: i32, height: i32) -> Vec<u8> {
    let mut out = pixels[..(width as usize * height as usize * 4).min(pixels.len())].to_vec();
    for pixel in out.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    out
}

/// The picture on a white background, because JPEG has no transparency.
fn flatten(pixbuf: &Pixbuf) -> Result<Pixbuf, String> {
    if !pixbuf.has_alpha() {
        return Ok(pixbuf.clone());
    }
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let flat = Pixbuf::new(Colorspace::Rgb, false, 8, width, height).ok_or_else(|| "cannot make room for the picture".to_owned())?;
    flat.fill(0xffff_ffff);
    pixbuf.composite(&flat, 0, 0, width, height, 0.0, 0.0, 1.0, 1.0, InterpType::Nearest, 255);
    Ok(flat)
}

/// A rectangle of a picture, in its own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropBox {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl CropBox {
    pub fn full(source: (i32, i32)) -> Self {
        Self { x: 0, y: 0, width: source.0.max(1), height: source.1.max(1) }
    }

    /// This rectangle kept inside a `source.0` by `source.1` picture, at least one pixel across.
    pub fn clamped(self, source: (i32, i32)) -> Self {
        let (source_width, source_height) = (source.0.max(1), source.1.max(1));
        let width = self.width.clamp(1, source_width);
        let height = self.height.clamp(1, source_height);
        let x = self.x.clamp(0, source_width - width);
        let y = self.y.clamp(0, source_height - height);
        Self { x, y, width, height }
    }

    pub fn is_full(self, source: (i32, i32)) -> bool {
        self.x == 0 && self.y == 0 && self.width == source.0 && self.height == source.1
    }

    pub fn with_x(self, value: i32, source: (i32, i32)) -> Self {
        Self { x: value, ..self }.clamped(source)
    }

    pub fn with_y(self, value: i32, source: (i32, i32)) -> Self {
        Self { y: value, ..self }.clamped(source)
    }

    /// This rectangle with its width `width`, keeping `ratio` when one is set.
    pub fn with_width(self, width: i32, ratio: Option<f64>, source: (i32, i32)) -> Self {
        let (source_width, source_height) = (source.0.max(1), source.1.max(1));
        let mut width_new = width.clamp(1, source_width);
        let height_new = match ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) {
            Some(ratio) => {
                let mut height = (f64::from(width_new) / ratio).round().max(1.0) as i32;
                if height > source_height {
                    height = source_height;
                    width_new = (f64::from(height) * ratio).round().clamp(1.0, f64::from(source_width)) as i32;
                }
                height
            }
            None => self.height,
        };
        Self { x: self.x, y: self.y, width: width_new, height: height_new }.clamped(source)
    }

    /// This rectangle with its height `height`, keeping `ratio` when one is set.
    pub fn with_height(self, height: i32, ratio: Option<f64>, source: (i32, i32)) -> Self {
        let (source_width, source_height) = (source.0.max(1), source.1.max(1));
        let mut height_new = height.clamp(1, source_height);
        let width_new = match ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) {
            Some(ratio) => {
                let mut width = (f64::from(height_new) * ratio).round().max(1.0) as i32;
                if width > source_width {
                    width = source_width;
                    height_new = (f64::from(width) / ratio).round().clamp(1.0, f64::from(source_height)) as i32;
                }
                width
            }
            None => self.width,
        };
        Self { x: self.x, y: self.y, width: width_new, height: height_new }.clamped(source)
    }

    /// This rectangle made to `ratio` (width divided by height), keeping its centre where it can and fitting
    /// inside the source.
    pub fn with_aspect(self, ratio: Option<f64>, source: (i32, i32)) -> Self {
        let (source_width, source_height) = (source.0.max(1), source.1.max(1));
        let Some(ratio) = ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) else {
            return self.clamped(source);
        };
        let mut width = f64::from(self.width.max(1));
        let mut height = (width / ratio).round().max(1.0);
        if height > f64::from(source_height) {
            height = f64::from(source_height);
            width = (height * ratio).round().max(1.0);
        }
        if width > f64::from(source_width) {
            width = f64::from(source_width);
            height = (width / ratio).round().max(1.0);
        }
        let width = (width.round() as i32).clamp(1, source_width);
        let height = (height.round() as i32).clamp(1, source_height);
        let centre_x = f64::from(self.x) + f64::from(self.width) / 2.0;
        let centre_y = f64::from(self.y) + f64::from(self.height) / 2.0;
        let x = (centre_x - f64::from(width) / 2.0).round() as i32;
        let y = (centre_y - f64::from(height) / 2.0).round() as i32;
        Self { x, y, width, height }.clamped(source)
    }
}

/// Which part of the crop selection a drag holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropHandle {
    /// A drag that starts outside the selection makes a new one from the point it started at.
    New,
    Move,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// The crop selection after dragging `handle` of `start` by `dx` and `dy` pixels of the picture.
/// With a fixed `aspect`, the new selection keeps that width-to-height ratio.
pub fn drag_crop(start: CropBox, handle: CropHandle, origin: (i32, i32), dx: f64, dy: f64, source: (i32, i32), aspect: Option<f64>) -> CropBox {
    let (source_width, source_height) = (source.0.max(1), source.1.max(1));
    let aspect = aspect.filter(|ratio| ratio.is_finite() && *ratio > 0.0);
    if handle == CropHandle::Move {
        return CropBox {
            x: (f64::from(start.x) + dx).round() as i32,
            y: (f64::from(start.y) + dy).round() as i32,
            ..start
        }
        .clamped(source);
    }
    if handle == CropHandle::New {
        let (ox, oy) = (origin.0.clamp(0, source_width - 1), origin.1.clamp(0, source_height - 1));
        let left = if dx >= 0.0 { ox } else { (f64::from(ox) + dx).round() as i32 };
        let top = if dy >= 0.0 { oy } else { (f64::from(oy) + dy).round() as i32 };
        let right = if dx >= 0.0 { (f64::from(ox) + dx).round() as i32 } else { ox };
        let bottom = if dy >= 0.0 { (f64::from(oy) + dy).round() as i32 } else { oy };
        let width = (right - left + 1).clamp(1, source_width);
        let height = (bottom - top + 1).clamp(1, source_height);
        let free = CropBox { x: left, y: top, width, height }.clamped(source);
        if let Some(ratio) = aspect {
            let anchor_left = dx >= 0.0;
            let anchor_top = dy >= 0.0;
            let (right_edge, bottom_edge) = (free.x + free.width, free.y + free.height);
            let max_width = if anchor_left { source_width - free.x } else { right_edge };
            let max_height = if anchor_top { source_height - free.y } else { bottom_edge };
            let (width, height) = fit_aspect(free.width, free.height, ratio, max_width, max_height, dx.abs() < dy.abs());
            let x = if anchor_left { free.x } else { right_edge - width };
            let y = if anchor_top { free.y } else { bottom_edge - height };
            return CropBox { x, y, width, height }.clamped(source);
        }
        return free;
    }

    let left = start.x;
    let top = start.y;
    let right = start.x + start.width;
    let bottom = start.y + start.height;
    let moves_left = matches!(handle, CropHandle::Left | CropHandle::TopLeft | CropHandle::BottomLeft);
    let moves_right = matches!(handle, CropHandle::Right | CropHandle::TopRight | CropHandle::BottomRight);
    let moves_top = matches!(handle, CropHandle::Top | CropHandle::TopLeft | CropHandle::TopRight);
    let moves_bottom = matches!(handle, CropHandle::Bottom | CropHandle::BottomLeft | CropHandle::BottomRight);

    let mut new_left = if moves_left { (f64::from(left) + dx).round() as i32 } else { left }.clamp(0, right - 1);
    let mut new_right = if moves_right { (f64::from(right) + dx).round() as i32 } else { right }.clamp(new_left + 1, source_width);
    let mut new_top = if moves_top { (f64::from(top) + dy).round() as i32 } else { top }.clamp(0, bottom - 1);
    let mut new_bottom = if moves_bottom { (f64::from(bottom) + dy).round() as i32 } else { bottom }.clamp(new_top + 1, source_height);

    if let Some(ratio) = aspect {
        let width = new_right - new_left;
        let height = new_bottom - new_top;
        let corner = (moves_left || moves_right) && (moves_top || moves_bottom);
        let height_driven = if corner {
            (height as f64 - f64::from(start.height)).abs() > (width as f64 - f64::from(start.width)).abs()
        } else {
            moves_top || moves_bottom
        };
        if moves_left || moves_right {
            let max_width = if moves_right { source_width - left } else { right }.max(1);
            let max_height = source_height.max(1);
            let (new_width, new_height) = fit_aspect(width, height, ratio, max_width, max_height, height_driven);
            if moves_right {
                new_left = left;
                new_right = left + new_width;
            } else {
                new_right = right;
                new_left = right - new_width;
            }
            if moves_top || moves_bottom {
                if moves_bottom {
                    new_top = top;
                    new_bottom = top + new_height;
                } else {
                    new_bottom = bottom;
                    new_top = bottom - new_height;
                }
            } else {
                let centre = (new_top + new_bottom) / 2;
                new_top = (centre - new_height / 2).clamp(0, (source_height - new_height).max(0));
                new_bottom = new_top + new_height;
            }
        } else {
            let max_height = if moves_bottom { source_height - top } else { bottom }.max(1);
            let max_width = source_width.max(1);
            let (new_width, new_height) = fit_aspect(width, height, ratio, max_width, max_height, true);
            if moves_bottom {
                new_top = top;
                new_bottom = top + new_height;
            } else {
                new_bottom = bottom;
                new_top = bottom - new_height;
            }
            let centre = (new_left + new_right) / 2;
            new_left = (centre - new_width / 2).clamp(0, (source_width - new_width).max(0));
            new_right = new_left + new_width;
        }
    }

    CropBox { x: new_left, y: new_top, width: (new_right - new_left).max(1), height: (new_bottom - new_top).max(1) }.clamped(source)
}

/// A width and height with `ratio`, made from `width` or `height` — whichever was dragged more — and no larger
/// than `max_width` by `max_height`.
fn fit_aspect(width: i32, height: i32, ratio: f64, max_width: i32, max_height: i32, height_driven: bool) -> (i32, i32) {
    let (max_width, max_height) = (max_width.max(1), max_height.max(1));
    let width = width.max(1);
    let height = height.max(1);
    let (mut width, mut height) = if height_driven {
        let height = height.min(max_height);
        let width = (f64::from(height) * ratio).round().max(1.0) as i32;
        (width, height)
    } else {
        let width = width.min(max_width);
        let height = (f64::from(width) / ratio).round().max(1.0) as i32;
        (width, height)
    };
    if width > max_width {
        width = max_width;
        height = (f64::from(width) / ratio).round().max(1.0) as i32;
    }
    if height > max_height {
        height = max_height;
        width = (f64::from(height) * ratio).round().max(1.0) as i32;
    }
    (width.clamp(1, max_width), height.clamp(1, max_height))
}

/// The labels of the aspect ratios the crop toolbar offers, in order. Index 0 is free, index 1 is the
/// picture's own shape, and the rest are common shapes. `aspect_ratio` gives each one's width-to-height ratio.
pub const ASPECT_LABELS: &[&str] = &[
    "Free",
    "Original shape",
    "1:1 (Square)",
    "16:9 (Horizontal)",
    "3:2 (Horizontal)",
    "4:3 (Horizontal)",
    "5:4 (Horizontal)",
    "21:9 (Horizontal)",
    "9:16 (Vertical)",
    "2:3 (Vertical)",
    "3:4 (Vertical)",
    "4:5 (Vertical)",
    "9:21 (Vertical)",
];

/// The width-to-height ratio of the crop aspect choice at `index` of `ASPECT_LABELS` for a `source` picture,
/// or `None` for a free crop.
pub fn aspect_ratio(index: usize, source: (i32, i32)) -> Option<f64> {
    let (width, height) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
    match index {
        0 => None,
        1 => Some(width / height),
        2 => Some(1.0),
        3 => Some(16.0 / 9.0),
        4 => Some(3.0 / 2.0),
        5 => Some(4.0 / 3.0),
        6 => Some(5.0 / 4.0),
        7 => Some(21.0 / 9.0),
        8 => Some(9.0 / 16.0),
        9 => Some(2.0 / 3.0),
        10 => Some(3.0 / 4.0),
        11 => Some(4.0 / 5.0),
        12 => Some(9.0 / 21.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crop_is_kept_inside_the_picture() {
        let source = (100, 80);
        assert_eq!(CropBox { x: -5, y: 70, width: 30, height: 30 }.clamped(source), CropBox { x: 0, y: 50, width: 30, height: 30 });
        assert_eq!(CropBox { x: 90, y: 0, width: 30, height: 30 }.clamped(source), CropBox { x: 70, y: 0, width: 30, height: 30 });
    }

    #[test]
    fn a_fixed_aspect_ratio_shapes_a_crop() {
        let source = (200, 100);
        let square = CropBox { x: 10, y: 10, width: 80, height: 20 }.with_aspect(Some(1.0), source);
        assert_eq!(square.width, square.height);
        assert!(square.x >= 0 && square.y >= 0 && square.x + square.width <= 200 && square.y + square.height <= 100);
        let wide = CropBox::full(source).with_width(100, Some(2.0), source);
        assert_eq!((wide.width, wide.height), (100, 50));
        let tall = CropBox::full(source).with_height(50, Some(0.5), source);
        assert_eq!((tall.width, tall.height), (25, 50));
    }

    #[test]
    fn dragging_keeps_a_crop_inside_the_picture() {
        let source = (100, 100);
        let start = CropBox { x: 20, y: 20, width: 50, height: 50 };
        assert_eq!(drag_crop(start, CropHandle::Move, (0, 0), 100.0, -100.0, source, None), CropBox { x: 50, y: 0, width: 50, height: 50 });
        let resized = drag_crop(start, CropHandle::Right, (0, 0), 20.0, 0.0, source, None);
        assert_eq!(resized, CropBox { x: 20, y: 20, width: 70, height: 50 });
        let shaped = drag_crop(start, CropHandle::BottomRight, (0, 0), 20.0, 0.0, source, Some(1.0));
        assert_eq!(shaped.width, shaped.height);
        assert_eq!(shaped.x, 20);
        assert_eq!(shaped.y, 20);
    }

    #[test]
    fn aspect_choices_cover_horizontal_and_vertical_shapes() {
        assert_eq!(aspect_ratio(0, (400, 300)), None);
        assert_eq!(aspect_ratio(1, (400, 300)), Some(400.0 / 300.0));
        assert_eq!(aspect_ratio(3, (400, 300)), Some(16.0 / 9.0));
        assert_eq!(aspect_ratio(8, (400, 300)), Some(9.0 / 16.0));
        assert!(ASPECT_LABELS.iter().any(|label| label.contains("Horizontal")));
        assert!(ASPECT_LABELS.iter().any(|label| label.contains("Vertical")));
    }

    #[test]
    fn a_raster_rotates_and_flips_its_pixels() {
        // 2 by 2 opaque pixels: red, green / blue, white.
        let raster = Raster::from_pixels(2, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
        let turned = raster.rotate_clockwise();
        assert_eq!((turned.width, turned.height), (2, 2));
        assert_eq!(&turned.pixels()[..4], &[0, 0, 255, 255], "the bottom left comes to the top left");
        let flipped = raster.flip_horizontal();
        assert_eq!(&flipped.pixels()[..4], &[0, 255, 0, 255], "the top right comes to the top left");
        let cropped = raster.crop(CropBox { x: 1, y: 0, width: 1, height: 2 });
        assert_eq!((cropped.width, cropped.height), (1, 2));
        assert_eq!(&cropped.pixels()[..4], &[0, 255, 0, 255]);
    }
}

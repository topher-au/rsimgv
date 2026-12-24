//! Resampling for the scaling qualities GTK has no filter for: bicubic, and bilinear or bicubic followed by
//! sharpening. The filters are separable convolutions over pictures held as premultiplied RGBA, 8 bits to a
//! channel: area averaging when shrinking (the filter that does not alias), bilinear or bicubic (Catmull-Rom,
//! as OpenCV's INTER_CUBIC) when enlarging, then an unsharp mask if asked for.

/// How the picture is resampled: the filter, and whether the result is sharpened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    pub cubic: bool,
    pub sharpen: bool,
}

/// The filter the image editor's resize tool resamples with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResizeFilter {
    Nearest,
    Bilinear,
    #[default]
    Bicubic,
    Lanczos,
}

impl ResizeFilter {
    pub fn name(self) -> &'static str {
        match self {
            ResizeFilter::Nearest => "nearest",
            ResizeFilter::Bilinear => "bilinear",
            ResizeFilter::Bicubic => "bicubic",
            ResizeFilter::Lanczos => "lanczos",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResizeFilter::Nearest => "Nearest Neighbour",
            ResizeFilter::Bilinear => "Bilinear",
            ResizeFilter::Bicubic => "Bicubic",
            ResizeFilter::Lanczos => "Lanczos",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [ResizeFilter::Nearest, ResizeFilter::Bilinear, ResizeFilter::Bicubic, ResizeFilter::Lanczos]
            .into_iter()
            .find(|filter| filter.name() == name)
    }
}

/// `pixels`, a premultiplied RGBA picture `width` by `height`, resized to `out_width` by `out_height` with `filter`.
/// The result is premultiplied RGBA, one row after another with no padding.
pub fn resize(pixels: &[u8], width: i32, height: i32, out_width: i32, out_height: i32, filter: ResizeFilter) -> Result<Vec<u8>, String> {
    if width < 1 || height < 1 || out_width < 1 || out_height < 1 {
        return Err("the picture and its new size must both be at least 1 by 1 pixel".to_owned());
    }
    let (src_w, src_h) = (width as usize, height as usize);
    let needed = src_w.checked_mul(src_h).and_then(|pixels| pixels.checked_mul(4)).ok_or_else(|| "the picture is too large".to_owned())?;
    if pixels.len() < needed {
        return Err("the picture has fewer pixels than its size says".to_owned());
    }
    let (dst_w, dst_h) = (out_width as usize, out_height as usize);
    if filter == ResizeFilter::Nearest {
        let mut out = vec![0u8; dst_w * dst_h * 4];
        for dy in 0..dst_h {
            let sy = (((dy as f64 + 0.5) * src_h as f64 / dst_h as f64).floor() as usize).min(src_h - 1);
            for dx in 0..dst_w {
                let sx = (((dx as f64 + 0.5) * src_w as f64 / dst_w as f64).floor() as usize).min(src_w - 1);
                let from = (sy * src_w + sx) * 4;
                let to = (dy * dst_w + dx) * 4;
                out[to..to + 4].copy_from_slice(&pixels[from..from + 4]);
            }
        }
        return Ok(out);
    }
    let x_taps = filtered_axis_taps(src_w, dst_w, filter);
    let y_taps = filtered_axis_taps(src_h, dst_h, filter);

    let mut across = vec![0f32; dst_w * src_h * 4];
    for sy in 0..src_h {
        let src_row = &pixels[sy * src_w * 4..(sy + 1) * src_w * 4];
        let dst_row = &mut across[sy * dst_w * 4..(sy + 1) * dst_w * 4];
        for (dx, taps) in x_taps.iter().enumerate() {
            let mut acc = [0f32; 4];
            for &(index, weight) in taps {
                let pixel = &src_row[index * 4..index * 4 + 4];
                for channel in 0..4 {
                    acc[channel] += pixel[channel] as f32 * weight;
                }
            }
            dst_row[dx * 4..dx * 4 + 4].copy_from_slice(&acc);
        }
    }
    let mut resized = vec![0u8; dst_w * dst_h * 4];
    for (dy, taps) in y_taps.iter().enumerate() {
        for dx in 0..dst_w {
            let mut acc = [0f32; 4];
            for &(index, weight) in taps {
                let pixel = &across[(index * dst_w + dx) * 4..(index * dst_w + dx) * 4 + 4];
                for channel in 0..4 {
                    acc[channel] += pixel[channel] * weight;
                }
            }
            for channel in 0..4 {
                resized[(dy * dst_w + dx) * 4 + channel] = acc[channel].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(resized)
}

/// The source pixels each destination pixel along an axis is made from under `filter`, with the filter widened
/// as it shrinks the picture so it does not alias.
fn filtered_axis_taps(src_len: usize, dst_len: usize, filter: ResizeFilter) -> Vec<Vec<(usize, f32)>> {
    let scale = src_len as f64 / dst_len as f64;
    let (support, kernel): (f64, fn(f64) -> f64) = match filter {
        ResizeFilter::Bilinear => (1.0, |x| (1.0 - x.abs()).max(0.0)),
        ResizeFilter::Bicubic => (2.0, cubic_weight),
        ResizeFilter::Lanczos => (3.0, lanczos_weight),
        ResizeFilter::Nearest => (0.0, |_| 0.0),
    };
    let filter_scale = scale.max(1.0);
    let reach = support * filter_scale;
    (0..dst_len)
        .map(|dst| {
            let centre = (dst as f64 + 0.5) * scale - 0.5;
            let first = (centre - reach).floor() as i32;
            let last = (centre + reach).ceil() as i32;
            let mut taps: Vec<(usize, f32)> = Vec::new();
            let mut total = 0.0;
            for index in first..=last {
                let weight = kernel((f64::from(index) - centre) / filter_scale);
                if weight != 0.0 {
                    let clamped = index.clamp(0, src_len as i32 - 1) as usize;
                    taps.push((clamped, weight as f32));
                    total += weight;
                }
            }
            if total.abs() > f64::EPSILON {
                for (_, weight) in &mut taps {
                    *weight = (f64::from(*weight) / total) as f32;
                }
            } else {
                let nearest = centre.round().clamp(0.0, src_len as f64 - 1.0) as usize;
                taps.push((nearest, 1.0));
            }
            taps
        })
        .collect()
}

/// The Lanczos kernel with three lobes.
fn lanczos_weight(distance: f64) -> f64 {
    let distance = distance.abs();
    if distance < 1e-12 {
        return 1.0;
    }
    if distance >= 3.0 {
        return 0.0;
    }
    let pi_x = std::f64::consts::PI * distance;
    (pi_x.sin() / pi_x) * ((pi_x / 3.0).sin() / (pi_x / 3.0))
}

/// How much of the blur an unsharp mask takes away, and how wide that blur is, in pixels.
const SHARPEN_AMOUNT: f32 = 0.6;
const SHARPEN_SIGMA: f32 = 1.0;

/// A picture: premultiplied RGBA, with no padding between rows.
pub struct Picture {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

/// A rectangle of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect { x, y, width, height }
    }
}

/// The part of `picture` inside `area`, resized to `width` by `height` pixels and sharpened if `quality` says so.
/// Shrinking uses area averaging whatever the filter, as it is the one that does not alias.
pub fn resample(picture: &Picture, area: Rect, width: i32, height: i32, quality: Quality) -> Result<Vec<u8>, String> {
    if area.x < 0 || area.y < 0 || area.width < 1 || area.height < 1 || area.x + area.width > picture.width || area.y + area.height > picture.height {
        return Err("the area is outside the picture".to_owned());
    }
    if width < 1 || height < 1 {
        return Err("the size asked for is empty".to_owned());
    }
    let shrinking = (width as f64) < area.width as f64 || (height as f64) < area.height as f64;
    let filter = if shrinking {
        Filter::Area
    } else if quality.cubic {
        Filter::Cubic
    } else {
        Filter::Linear
    };
    let (src_w, src_h) = (area.width as usize, area.height as usize);
    let (dst_w, dst_h) = (width as usize, height as usize);
    let x_taps = axis_taps(src_w, dst_w, filter);
    let y_taps = axis_taps(src_h, dst_h, filter);

    // The horizontal pass, kept unrounded between the passes.
    let stride = picture.width as usize * 4;
    let mut across = vec![0f32; dst_w * src_h * 4];
    for sy in 0..src_h {
        let src_row = &picture.pixels[(area.y as usize + sy) * stride + area.x as usize * 4..][..src_w * 4];
        let dst_row = &mut across[sy * dst_w * 4..(sy + 1) * dst_w * 4];
        for (dx, taps) in x_taps.iter().enumerate() {
            let mut acc = [0f32; 4];
            for &(index, weight) in taps {
                let pixel = &src_row[index * 4..index * 4 + 4];
                for channel in 0..4 {
                    acc[channel] += pixel[channel] as f32 * weight;
                }
            }
            dst_row[dx * 4..dx * 4 + 4].copy_from_slice(&acc);
        }
    }
    // The vertical pass, rounding to bytes.
    let mut resized = vec![0u8; dst_w * dst_h * 4];
    for (dy, taps) in y_taps.iter().enumerate() {
        for dx in 0..dst_w {
            let mut acc = [0f32; 4];
            for &(index, weight) in taps {
                let pixel = &across[(index * dst_w + dx) * 4..(index * dst_w + dx) * 4 + 4];
                for channel in 0..4 {
                    acc[channel] += pixel[channel] * weight;
                }
            }
            for channel in 0..4 {
                resized[(dy * dst_w + dx) * 4 + channel] = acc[channel].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    if quality.sharpen {
        sharpened(&mut resized, dst_w, dst_h);
    }
    Ok(resized)
}

/// Which resampling filter an axis uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    /// Box averaging over the source area each destination pixel covers; enlarging, a point-sampled bilinear.
    Area,
    Linear,
    Cubic,
}

/// The source pixels each destination pixel along an axis is made from, with their weights.
fn axis_taps(src_len: usize, dst_len: usize, filter: Filter) -> Vec<Vec<(usize, f32)>> {
    let scale = src_len as f64 / dst_len as f64;
    (0..dst_len)
        .map(|dst| {
            let mut taps: Vec<(usize, f32)> = Vec::new();
            let mut push = |index: i32, weight: f64| {
                if weight != 0.0 {
                    taps.push((index.clamp(0, src_len as i32 - 1) as usize, weight as f32));
                }
            };
            match filter {
                Filter::Area if scale > 1.0 => {
                    let start = dst as f64 * scale;
                    let end = start + scale;
                    let mut index = start.floor() as i32;
                    while (index as f64) < end {
                        let weight = ((index as f64 + 1.0).min(end) - (index as f64).max(start)) / scale;
                        push(index, weight);
                        index += 1;
                    }
                }
                Filter::Cubic => {
                    let centre = (dst as f64 + 0.5) * scale - 0.5;
                    let first = centre.floor() as i32 - 1;
                    for index in first..first + 4 {
                        push(index, cubic_weight(centre - index as f64));
                    }
                }
                _ => {
                    let centre = (dst as f64 + 0.5) * scale - 0.5;
                    let first = centre.floor() as i32;
                    let fraction = centre - first as f64;
                    push(first, 1.0 - fraction);
                    push(first + 1, fraction);
                }
            }
            taps
        })
        .collect()
}

/// The Catmull-Rom cubic kernel (the one OpenCV's INTER_CUBIC uses): weight of a source pixel `distance` away.
fn cubic_weight(distance: f64) -> f64 {
    const A: f64 = -0.75;
    let distance = distance.abs();
    if distance < 1.0 {
        ((A + 2.0) * distance - (A + 3.0)) * distance * distance + 1.0
    } else if distance < 2.0 {
        A * (distance * distance * distance - 5.0 * distance * distance + 8.0 * distance - 4.0)
    } else {
        0.0
    }
}

/// Applies an unsharp mask to a premultiplied RGBA8 picture in place. The colour channels are held to the
/// (sharpened) alpha channel afterwards, as premultiplied pixels are never brighter than their alpha.
fn sharpened(pixels: &mut [u8], width: usize, height: usize) {
    let blurred = gaussian_blur(pixels, width, height);
    for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let blur = &blurred[index * 4..index * 4 + 4];
        for channel in 0..4 {
            let value = pixel[channel] as f32 * (1.0 + SHARPEN_AMOUNT) - blur[channel] as f32 * SHARPEN_AMOUNT;
            pixel[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
        let alpha = pixel[3];
        for channel in 0..3 {
            pixel[channel] = pixel[channel].min(alpha);
        }
    }
}

/// A Gaussian blur with sigma `SHARPEN_SIGMA`, separable, reflect-101 edges (as OpenCV's default border).
fn gaussian_blur(pixels: &[u8], width: usize, height: usize) -> Vec<u8> {
    let radius = (SHARPEN_SIGMA * 3.0).round() as i32;
    let kernel: Vec<f32> = (-radius..=radius)
        .map(|offset| (-(offset as f32 * offset as f32) / (2.0 * SHARPEN_SIGMA * SHARPEN_SIGMA)).exp())
        .collect();
    let total: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|weight| weight / total).collect();

    let reflect = |index: i32, length: usize| -> usize {
        if length == 1 {
            return 0;
        }
        let period = 2 * length as i32 - 2;
        let folded = index.rem_euclid(period);
        if folded >= length as i32 { (period - folded) as usize } else { folded as usize }
    };
    let mut across = vec![0f32; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0f32; 4];
            for (at, &weight) in kernel.iter().enumerate() {
                let source = &pixels[(y * width + reflect(x as i32 + at as i32 - radius, width)) * 4..][..4];
                for channel in 0..4 {
                    acc[channel] += source[channel] as f32 * weight;
                }
            }
            across[(y * width + x) * 4..(y * width + x) * 4 + 4].copy_from_slice(&acc);
        }
    }
    let mut out = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0f32; 4];
            for (at, &weight) in kernel.iter().enumerate() {
                let source_row = reflect(y as i32 + at as i32 - radius, height) * width;
                let source = &across[(source_row + x) * 4..(source_row + x) * 4 + 4];
                for channel in 0..4 {
                    acc[channel] += source[channel] * weight;
                }
            }
            for channel in 0..4 {
                out[(y * width + x) * 4 + channel] = acc[channel].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture `width` wide and `height` tall that is dark on its left half and light on its right, opaque.
    fn step(width: i32, height: i32) -> Picture {
        let mut pixels = Vec::new();
        for _ in 0..height {
            for x in 0..width {
                let level = if x < width / 2 { 60 } else { 190 };
                pixels.extend_from_slice(&[level, level, level, 255]);
            }
        }
        Picture { width, height, pixels }
    }

    fn row(pixels: &[u8], width: i32) -> Vec<u8> {
        pixels[..width as usize * 4].chunks(4).map(|pixel| pixel[0]).collect()
    }

    fn whole(picture: &Picture) -> Rect {
        Rect::new(0, 0, picture.width, picture.height)
    }

    #[test]
    fn the_result_has_the_size_asked_for() {
        let picture = step(16, 8);
        for (cubic, sharpen) in [(false, false), (false, true), (true, false), (true, true)] {
            let out = resample(&picture, whole(&picture), 48, 24, Quality { cubic, sharpen }).unwrap();
            assert_eq!(out.len(), 48 * 24 * 4, "cubic {cubic}, sharpen {sharpen}");
        }
        let shrunk = resample(&picture, whole(&picture), 4, 2, Quality { cubic: true, sharpen: false }).unwrap();
        assert_eq!(shrunk.len(), 4 * 2 * 4, "shrinking too");
    }

    #[test]
    fn an_area_outside_the_picture_is_an_error() {
        let picture = step(16, 8);
        let quality = Quality { cubic: true, sharpen: false };
        assert!(resample(&picture, Rect::new(10, 0, 8, 8), 8, 8, quality).is_err());
        assert!(resample(&picture, Rect::new(0, 0, 0, 8), 8, 8, quality).is_err());
    }

    #[test]
    fn only_the_area_asked_for_is_resampled() {
        let picture = step(16, 8);
        let right = Rect::new(8, 0, 8, 8);
        let out = resample(&picture, right, 16, 16, Quality { cubic: true, sharpen: false }).unwrap();
        assert!(row(&out, 16).iter().all(|&level| level == 190), "the light half alone");
    }

    #[test]
    fn sharpening_deepens_an_edge() {
        let picture = step(16, 8);
        let plain = resample(&picture, whole(&picture), 64, 32, Quality { cubic: true, sharpen: false }).unwrap();
        let sharp = resample(&picture, whole(&picture), 64, 32, Quality { cubic: true, sharpen: true }).unwrap();
        let (plain, sharp) = (row(&plain, 64), row(&sharp, 64));
        assert!(sharp.iter().min() < plain.iter().min(), "the dark side overshoots darker");
        assert!(sharp.iter().max() > plain.iter().max(), "the light side overshoots lighter");
    }

    #[test]
    fn colour_never_exceeds_alpha() {
        // Half-transparent white beside a clear pixel: sharpening would push the colour past the alpha.
        let mut pixels = Vec::new();
        for x in 0..16 {
            pixels.extend_from_slice(if x < 8 { &[128, 128, 128, 128] } else { &[0, 0, 0, 0] });
        }
        let picture = Picture { width: 16, height: 1, pixels };
        let out = resample(&picture, whole(&picture), 64, 4, Quality { cubic: true, sharpen: true }).unwrap();
        assert!(out.chunks(4).all(|pixel| pixel[0] <= pixel[3] && pixel[1] <= pixel[3] && pixel[2] <= pixel[3]));
    }

    #[test]
    fn bilinear_and_area_values() {
        // Two pixels enlarged to three: the centre is their average.
        let picture = Picture { width: 2, height: 1, pixels: vec![0, 0, 0, 255, 255, 255, 255, 255] };
        let out = resample(&picture, whole(&picture), 3, 1, Quality { cubic: false, sharpen: false }).unwrap();
        assert_eq!(row(&out, 3), vec![0, 128, 255]);
        // Four pixels shrunk to two by area averaging.
        let picture = Picture { width: 4, height: 1, pixels: [0u8, 100, 200, 255].iter().flat_map(|&level| [level, level, level, 255]).collect() };
        let out = resample(&picture, whole(&picture), 2, 1, Quality { cubic: false, sharpen: false }).unwrap();
        assert_eq!(row(&out, 2), vec![50, 228]);
    }
}

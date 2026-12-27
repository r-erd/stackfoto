use image::{DynamicImage, Rgb, RgbImage};

#[derive(Clone, Copy)]
struct Stats {
    low: f32,
    high: f32,
    median: f32,
}

pub fn restore_colors(img: &DynamicImage) -> Option<DynamicImage> {
    let rgb = img.to_rgb8();
    let Some((top, bottom, left, right)) = frame_box(&rgb) else {
        return None;
    };
    let stats = channel_stats(&rgb, top, bottom, left, right);
    let sample = sample_inner(&rgb, top, bottom, left, right);
    let single_tone = is_single_tone(&sample);
    let mut out = if single_tone {
        luminance_stretch(&rgb, top, bottom, left, right)
    } else {
        let evidence = cast_evidence(&sample, stats);
        if evidence < 10.0 {
            let active: Vec<usize> = (0..3)
                .filter(|&c| stats[c].high - stats[c].low >= 8.0 && stats[c].high - stats[c].low < 242.25)
                .collect();
            if active.is_empty() {
                rgb.clone()
            } else {
                let reference = average_stats(&stats, &active);
                luminance_move(&rgb, top, bottom, left, right, reference)
            }
        } else {
            balanced_stretch(&rgb, top, bottom, left, right, stats, 1.5 * evidence.max(8.0))
        }
    };
    recover_saturation(&mut out, top, bottom, left, right);
    (out.as_raw() != rgb.as_raw()).then_some(DynamicImage::ImageRgb8(out))
}

fn frame_box(img: &RgbImage) -> Option<(u32, u32, u32, u32)> {
    let frame = |p: &Rgb<u8>| p.0.iter().all(|&v| v <= 6 || v >= 248);
    let row = |y: u32| {
        (0..img.width()).filter(|&x| frame(img.get_pixel(x, y))).count() as f32
            >= 0.95 * img.width() as f32
    };
    let top = (0..img.height()).find(|&y| !row(y))?;
    let bottom = (top..img.height()).rev().find(|&y| !row(y))? + 1;
    let col = |x: u32| {
        (top..bottom).filter(|&y| frame(img.get_pixel(x, y))).count() as f32
            >= 0.95 * (bottom - top) as f32
    };
    let left = (0..img.width()).find(|&x| !col(x))?;
    let right = (left..img.width()).rev().find(|&x| !col(x))? + 1;
    Some((top, bottom, left, right))
}

fn histograms(img: &RgbImage, top: u32, bottom: u32, left: u32, right: u32) -> [[u64; 256]; 3] {
    let mut hist = [[0u64; 256]; 3];
    for y in top..bottom {
        for x in left..right {
            let p = img.get_pixel(x, y);
            for c in 0..3 {
                hist[c][p[c] as usize] += 1;
            }
        }
    }
    hist
}

fn stats(hist: &[u64; 256]) -> Stats {
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return Stats { low: 0.0, high: 0.0, median: 0.0 };
    }
    let percentile = |q: f64| {
        let want = (total as f64 * q).floor() as u64;
        let mut acc = 0;
        for (i, &n) in hist.iter().enumerate() {
            acc += n;
            if acc > want {
                return i as f32;
            }
        }
        255.0
    };
    Stats {
        low: percentile(0.005),
        high: (percentile(0.995) + 1.0).min(255.0),
        median: percentile(0.5),
    }
}

fn channel_stats(img: &RgbImage, top: u32, bottom: u32, left: u32, right: u32) -> [Stats; 3] {
    let hist = histograms(img, top, bottom, left, right);
    [stats(&hist[0]), stats(&hist[1]), stats(&hist[2])]
}

fn average_stats(stats: &[Stats; 3], active: &[usize]) -> Stats {
    let n = active.len() as f32;
    Stats {
        low: active.iter().map(|&c| stats[c].low).sum::<f32>() / n,
        high: active.iter().map(|&c| stats[c].high).sum::<f32>() / n,
        median: active.iter().map(|&c| stats[c].median).sum::<f32>() / n,
    }
}

fn common_move(s: Stats) -> (f32, f32) {
    if s.median >= 247.35 {
        return (1.0, 0.0);
    }
    let ceiling = (s.median - 0.2 * s.high) / 0.8;
    let black = s.low.min(ceiling.max(0.0));
    let span = s.high - black;
    if span < 8.0 || span >= 242.25 {
        return (1.0, 0.0);
    }
    let full_gain = 255.0 / span;
    let cap = 1.0 + (s.median / 96.0).min(1.0);
    if full_gain <= cap {
        (full_gain, -black * full_gain)
    } else {
        let weight = (cap - 1.0) / (full_gain - 1.0);
        (cap, -weight * full_gain * black)
    }
}

fn affine(v: u8, gain: f32, offset: f32) -> u8 {
    (gain * v as f32 + offset).round().clamp(0.0, 255.0) as u8
}

fn balanced_curves(stats: [Stats; 3], shift_limit: f32) -> [[f32; 2]; 3] {
    let active: Vec<usize> = (0..3)
        .filter(|&c| stats[c].high - stats[c].low >= 8.0 && stats[c].high - stats[c].low < 242.25)
        .collect();
    let mut curves = [[1.0, 0.0]; 3];
    if active.is_empty() {
        return curves;
    }
    let reference = average_stats(&stats, &active);
    let (gain, offset) = common_move(reference);
    let reference_span = reference.high - reference.low;
    let gains: Vec<f32> = active.iter().map(|&c| reference_span / (stats[c].high - stats[c].low)).collect();
    let ceiling = gains.iter().copied().fold(f32::INFINITY, f32::min) * 1.5;
    for (&c, balance) in active.iter().zip(gains) {
        let low = stats[c].low;
        let target = low + (reference.low - low).clamp(-shift_limit, shift_limit);
        let balance = balance.min(ceiling);
        curves[c] = [gain * balance, gain * (target - low * balance) + offset];
    }
    curves
}

fn balanced_stretch(
    img: &RgbImage,
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
    stats: [Stats; 3],
    shift_limit: f32,
) -> RgbImage {
    let curves = balanced_curves(stats, shift_limit);
    let mut out = img.clone();
    for y in top..bottom {
        for x in left..right {
            let p = *img.get_pixel(x, y);
            out.put_pixel(x, y, Rgb(std::array::from_fn(|c| affine(p[c], curves[c][0], curves[c][1]))));
        }
    }
    out
}

fn luminance_stretch(img: &RgbImage, top: u32, bottom: u32, left: u32, right: u32) -> RgbImage {
    let mut hist = [0u64; 256];
    for y in top..bottom {
        for x in left..right {
            let p = img.get_pixel(x, y);
            hist[luma(p) as usize] += 1;
        }
    }
    luminance_move(img, top, bottom, left, right, stats(&hist))
}

fn luminance_move(img: &RgbImage, top: u32, bottom: u32, left: u32, right: u32, s: Stats) -> RgbImage {
    let (gain, offset) = common_move(s);
    let mut out = img.clone();
    if gain == 1.0 && offset == 0.0 {
        return out;
    }
    for y in top..bottom {
        for x in left..right {
            let p = *img.get_pixel(x, y);
            let l = luma(&p);
            let delta = affine(l, gain, offset) as i16 - l as i16;
            out.put_pixel(x, y, Rgb(std::array::from_fn(|c| (p[c] as i16 + delta).clamp(0, 255) as u8)));
        }
    }
    out
}

fn luma(p: &Rgb<u8>) -> u8 {
    ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3) as u8
}

fn sample_inner(img: &RgbImage, top: u32, bottom: u32, left: u32, right: u32) -> Vec<Rgb<u8>> {
    let (w, h) = (right - left, bottom - top);
    let step = (((w as u64 * h as u64) as f64 / 250_000.0).sqrt().ceil() as u32).max(1);
    let mut sample = Vec::new();
    for y in (top..bottom).step_by(step as usize) {
        for x in (left..right).step_by(step as usize) {
            sample.push(*img.get_pixel(x, y));
        }
    }
    sample
}

fn is_single_tone(sample: &[Rgb<u8>]) -> bool {
    if sample.is_empty() {
        return true;
    }
    let ab: Vec<(f32, f32)> = sample.iter().map(|p| rgb_ab(*p)).collect();
    let mean_chroma = ab.iter().map(|&(a, b)| a.hypot(b)).sum::<f32>() / ab.len() as f32;
    if mean_chroma < 3.0 {
        return true;
    }
    let (ma, mb) = ab.iter().fold((0.0, 0.0), |(a, b), &(x, y)| (a + x, b + y));
    let (ma, mb) = (ma / ab.len() as f32, mb / ab.len() as f32);
    let len = ma.hypot(mb);
    let mut across: Vec<f32> = ab.iter().map(|&(a, b)| {
        if len < 1e-6 { a - ma } else { (-(a - ma) * mb + (b - mb) * ma) / len }
    }).collect();
    across.sort_by(|a, b| a.total_cmp(b));
    let trim = across.len() / 20;
    let kept = &across[trim..across.len() - trim];
    if kept.is_empty() {
        return mean_chroma < 3.0;
    }
    let mean = kept.iter().sum::<f32>() / kept.len() as f32;
    let std = (kept.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / kept.len() as f32).sqrt();
    std < 0.55
}

fn cast_evidence(sample: &[Rgb<u8>], stats: [Stats; 3]) -> f32 {
    if sample.is_empty() {
        return 0.0;
    }
    let curves = balanced_curves(stats, f32::INFINITY);
    let mut count = 0usize;
    let mut sum = (0.0, 0.0);
    for &p in sample {
        let balanced = Rgb(std::array::from_fn(|c| affine(p[c], curves[c][0], curves[c][1])));
        let (ba, bb) = rgb_ab(balanced);
        if ba.hypot(bb) < 6.0 {
            let (a, b) = rgb_ab(p);
            sum.0 += a;
            sum.1 += b;
            count += 1;
        }
    }
    if count * 50 < sample.len() {
        return 0.0;
    }
    (sum.0 / count as f32).hypot(sum.1 / count as f32)
}

fn recover_saturation(img: &mut RgbImage, top: u32, bottom: u32, left: u32, right: u32) {
    let sample = sample_inner(img, top, bottom, left, right);
    let mean = sample.iter().map(|&p| {
        let (a, b) = rgb_ab(p);
        a.hypot(b)
    }).sum::<f32>() / sample.len().max(1) as f32;
    let deficit = 1.0 - mean / 10.0;
    if deficit <= 0.0 {
        return;
    }
    let gain = 1.0 + 0.15 * deficit;
    for y in top..bottom {
        for x in left..right {
            let p = *img.get_pixel(x, y);
            let (l, a, b) = rgb_lab(p);
            if a.abs() + b.abs() < 0.01 {
                continue;
            }
            img.put_pixel(x, y, lab_rgb(l, a * gain, b * gain));
        }
    }
}

fn rgb_lab(p: Rgb<u8>) -> (f32, f32, f32) {
    let linear = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (linear(p[0]), linear(p[1]), linear(p[2]));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |v: f32| if v > 0.008856 { v.cbrt() } else { 7.787 * v + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

fn rgb_ab(p: Rgb<u8>) -> (f32, f32) {
    let (_, a, b) = rgb_lab(p);
    (a, b)
}

fn lab_rgb(l: f32, a: f32, b: f32) -> Rgb<u8> {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let inverse = |v: f32| {
        let cube = v.powi(3);
        if cube > 0.008856 { cube } else { (v - 16.0 / 116.0) / 7.787 }
    };
    let (x, y, z) = (0.95047 * inverse(fx), inverse(fy), 1.08883 * inverse(fz));
    let srgb = |v: f32| {
        let v = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.max(0.0).powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    Rgb([
        srgb(3.2406 * x - 1.5372 * y - 0.4986 * z),
        srgb(-0.9689 * x + 1.8758 * y + 0.0415 * z),
        srgb(0.0557 * x - 0.2040 * y + 1.0570 * z),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faded_cast_is_reduced() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(100, 100, |x, y| {
            let v = 70 + ((x + y) % 100) as u8;
            Rgb([(v + 40).min(255), v, v.saturating_sub(20)])
        }));
        let out = restore_colors(&img).unwrap().to_rgb8();
        let cast = |img: &RgbImage| {
            let mut d = [0i64; 3];
            for p in img.pixels() {
                for c in 0..3 { d[c] += p[c] as i64; }
            }
            d[0] - d[1]
        };
        assert!(cast(&out).abs() < cast(&img.to_rgb8()).abs());
    }

    #[test]
    fn monochrome_tone_is_not_neutralized() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(100, 100, |x, y| {
            let v = 50 + ((x + y) % 120) as u8;
            Rgb([v, (v as f32 * 0.8) as u8, (v as f32 * 0.55) as u8])
        }));
        let before = img.to_rgb8();
        let out = restore_colors(&img).unwrap().to_rgb8();
        for (a, b) in before.pixels().zip(out.pixels()) {
            let original_cast = a[0] as i16 - a[2] as i16;
            let output_cast = b[0] as i16 - b[2] as i16;
            assert!(output_cast.abs() >= original_cast.abs() / 2);
        }
    }

    #[test]
    fn dominant_color_scene_keeps_its_hue() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(200, 200, |x, y| {
            if x < 190 {
                let v = 50 + ((x * 2 + y) % 150) as u8;
                Rgb([(v as f32 * 0.35) as u8, v, (v as f32 * 0.3) as u8])
            } else {
                let v = 70 + (y % 120) as u8;
                Rgb([v, v, v])
            }
        }));
        let original = img.to_rgb8();
        let out = restore_colors(&img).unwrap().to_rgb8();
        let mean_green_red = |img: &RgbImage| {
            let (mut r, mut g, mut n) = (0u64, 0u64, 0u64);
            for y in 0..200 {
                for x in 0..190 {
                    let p = img.get_pixel(x, y);
                    r += p[0] as u64;
                    g += p[1] as u64;
                    n += 1;
                }
            }
            (g as f64 - r as f64) / n as f64
        };
        assert!(mean_green_red(&out) >= mean_green_red(&original) * 0.8);
    }

    #[test]
    fn flat_image_has_no_processing_copy() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, Rgb([120, 110, 100])));
        assert!(restore_colors(&img).is_none());
    }
}

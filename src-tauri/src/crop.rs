use image::{DynamicImage, RgbImage};

const WORK_DPI: f64 = 75.0;
const TAIL_WHITE_LEVEL: u32 = 250;
const TAIL_MIN_MM: f64 = 20.0;
const TAIL_GAP_MM: f64 = 8.5;
const BACKGROUND_PRIOR_RGB: [f32; 3] = [202.0, 210.0, 219.0];
const BG_SAMPLE_NEAR_MM: f64 = 3.0;
const BG_SAMPLE_FAR_MM: f64 = 8.0;
const BACKGROUND_PRIOR_TOLERANCE: f32 = 20.0;
const BACKGROUND_FALLBACK_TOLERANCE: f32 = 40.0;
const BACKGROUND_MIN_SAMPLES: usize = 200;
const FOREGROUND_DISTANCE: f32 = 40.0;
const PALE_FOREGROUND_DISTANCE: f32 = 20.0;
const OPEN_KERNEL_MM: f64 = 3.0;
const MIN_PHOTO_MM: f64 = 25.0;
const FULL_WIDTH_SHARE: f64 = 0.95;
const RATIO_TOLERANCE: f64 = 0.02;
const RATIO_MIN_SHORT_MM: f64 = 55.0;
const RATIO_MIN_LONG_MM: f64 = 70.0;
const RATIO_BORDER_INSET_MM: f64 = 1.5;
const RATIO_BORDER_MIN_DISTANCE: f32 = 22.0;
const RATIO_BORDER_MAX_OUTSIDE_DISTANCE: f32 = 30.0;

#[derive(Clone, Copy)]
struct WorkBox {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

struct Hit {
    rect: (u32, u32, u32, u32),
    plausible: bool,
}

struct Scan {
    small: RgbImage,
    distance: Vec<f32>,
    tail_start: u32,
    factor: u32,
    dpi: u32,
    frame_width: u32,
    frame_height: u32,
}

impl Scan {
    fn work_dpi(&self) -> f64 {
        self.dpi as f64 / self.factor as f64
    }
}

#[cfg(test)]
pub fn find_crop(img: &DynamicImage) -> Option<(u32, u32, u32, u32)> {
    find_crop_at_dpi(img, 300)
}

pub fn find_crop_at_dpi(img: &DynamicImage, dpi: u32) -> Option<(u32, u32, u32, u32)> {
    if dpi == 0 || img.width() == 0 || img.height() == 0 {
        return None;
    }
    if is_common_print_size_with_tolerance(
        px_to_mm(img.width(), dpi),
        px_to_mm(img.height(), dpi),
        8.0,
    ) {
        return None;
    }
    let scan = prepare(img, dpi);
    if let Some(rect) = detect(&scan) {
        return full_frame_as_none(rect, scan.frame_width, scan.frame_height);
    }

    for rotation in 1..4 {
        let rotated_small = match rotation {
            1 => image::imageops::rotate90(&scan.small),
            2 => image::imageops::rotate180(&scan.small),
            _ => image::imageops::rotate270(&scan.small),
        };
        let rotated = prepare(
            &DynamicImage::ImageRgb8(rotated_small),
            scan.work_dpi().round() as u32,
        );
        if let Some(rect) = detect(&rotated) {
            let work = unrotate_work(rect, rotation, &scan);
            let rect = to_frame_box(work, &scan);
            return full_frame_as_none(rect, scan.frame_width, scan.frame_height);
        }
    }
    None
}

fn detect(scan: &Scan) -> Option<(u32, u32, u32, u32)> {
    for threshold in [FOREGROUND_DISTANCE, PALE_FOREGROUND_DISTANCE] {
        let Some(hit) = attempt(scan, threshold) else {
            continue;
        };
        if hit.plausible {
            return Some(hit.rect);
        }
    }
    None
}

fn full_frame_as_none(
    rect: (u32, u32, u32, u32),
    frame_width: u32,
    frame_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    (rect != (0, 0, frame_width, frame_height)).then_some(rect)
}

fn prepare(img: &DynamicImage, dpi: u32) -> Scan {
    let factor = ((dpi as f64 / WORK_DPI).round() as u32).max(1);
    let frame_width = img.width();
    let frame_height = img.height();
    let small = img
        .resize_exact(
            (frame_width / factor).max(1),
            (frame_height / factor).max(1),
            image::imageops::FilterType::Triangle,
        )
        .to_rgb8();
    let work_dpi = dpi as f64 / factor as f64;
    let (width, height) = small.dimensions();
    let mut white_rows = Vec::with_capacity(height as usize);
    for y in 0..height {
        let white = (0..width)
            .filter(|&x| {
                let p = small.get_pixel(x, y).0;
                let grey = (299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32 + 500) / 1000;
                grey >= TAIL_WHITE_LEVEL
            })
            .count();
        white_rows.push(white * 100 >= width as usize * 98);
    }
    let tail_start = tail_from(&white_rows, work_dpi);
    let background = background_colour(&small, work_dpi);
    let distance = small
        .pixels()
        .map(|p| rgb_distance(p.0, background))
        .collect();
    Scan {
        small,
        distance,
        tail_start,
        factor,
        dpi,
        frame_width,
        frame_height,
    }
}

fn mm_to_px(mm: f64, dpi: f64) -> u32 {
    (mm * dpi / 25.4).round().max(0.0) as u32
}

fn px_to_mm(px: u32, dpi: u32) -> f64 {
    px as f64 * 25.4 / dpi as f64
}

fn tail_from(white_rows: &[bool], work_dpi: f64) -> u32 {
    let white: Vec<u32> = white_rows
        .iter()
        .enumerate()
        .filter_map(|(i, &white)| white.then_some(i as u32))
        .collect();
    if white.is_empty() {
        return white_rows.len() as u32;
    }
    let max_gap = mm_to_px(TAIL_GAP_MM, work_dpi);
    let min_rows = mm_to_px(TAIL_MIN_MM, work_dpi);
    let mut runs = Vec::new();
    let mut start = white[0];
    let mut previous = white[0];
    let mut count = 1u32;
    for &row in &white[1..] {
        if row - previous - 1 > max_gap {
            runs.push((start, count));
            start = row;
            count = 1;
        } else {
            count += 1;
        }
        previous = row;
    }
    runs.push((start, count));
    runs.iter()
        .rev()
        .find(|(_, count)| *count >= min_rows)
        .map_or(white_rows.len() as u32, |(start, _)| *start)
}

fn rgb_distance(pixel: [u8; 3], background: [f32; 3]) -> f32 {
    (0..3)
        .map(|channel| {
            let delta = pixel[channel] as f32 - background[channel];
            delta * delta
        })
        .sum::<f32>()
        .sqrt()
}

fn background_colour(small: &RgbImage, work_dpi: f64) -> [f32; 3] {
    let near = mm_to_px(BG_SAMPLE_NEAR_MM, work_dpi);
    let far = mm_to_px(BG_SAMPLE_FAR_MM, work_dpi).max(near + 1);
    let width = small.width();
    if width <= 2 * far {
        return BACKGROUND_PRIOR_RGB;
    }
    let mut pixels = Vec::with_capacity((far - near) as usize * small.height() as usize * 2);
    for y in 0..small.height() {
        for x in (near..far).chain(width - far..width - near) {
            pixels.push(small.get_pixel(x, y).0);
        }
    }
    for fallback in [false, true] {
        let chosen: Vec<[u8; 3]> = pixels
            .iter()
            .copied()
            .filter(|pixel| {
                let distance = rgb_distance(*pixel, BACKGROUND_PRIOR_RGB);
                if fallback {
                    distance <= BACKGROUND_FALLBACK_TOLERANCE && pixel[2] >= pixel[0]
                } else {
                    distance <= BACKGROUND_PRIOR_TOLERANCE
                }
            })
            .collect();
        if chosen.len() >= BACKGROUND_MIN_SAMPLES {
            return [
                median_channel(&chosen, 0),
                median_channel(&chosen, 1),
                median_channel(&chosen, 2),
            ];
        }
    }
    BACKGROUND_PRIOR_RGB
}

fn median_channel(pixels: &[[u8; 3]], channel: usize) -> f32 {
    let mut values: Vec<u8> = pixels.iter().map(|pixel| pixel[channel]).collect();
    values.sort_unstable();
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[middle - 1] as f32 + values[middle] as f32) / 2.0
    } else {
        values[middle] as f32
    }
}

fn attempt(scan: &Scan, threshold: f32) -> Option<Hit> {
    let (width, height) = scan.small.dimensions();
    let mut mask: Vec<u8> = scan
        .distance
        .iter()
        .map(|&distance| (distance > threshold) as u8)
        .collect();
    for y in scan.tail_start..height {
        mask[y as usize * width as usize..(y as usize + 1) * width as usize].fill(0);
    }
    let kernel = mm_to_px(OPEN_KERNEL_MM, scan.work_dpi()).max(1);
    let opened = open_mask(mask, width, height, kernel);
    let work = largest_component(opened, width, height)?;
    let rect = to_frame_box(work, scan);
    let minimum = mm_to_px(MIN_PHOTO_MM, scan.dpi as f64);
    if rect.2 < minimum || rect.3 < minimum {
        return None;
    }
    let (width_mm, height_mm) = (px_to_mm(rect.2, scan.dpi), px_to_mm(rect.3, scan.dpi));
    let physical = is_common_print_size_with_tolerance(width_mm, height_mm, 5.0);
    let ratio_only = !physical && is_standard_photo_ratio(width_mm, height_mm);
    let plausible = physical || ratio_only;
    let spans_frame_width = rect.2 as f64 >= FULL_WIDTH_SHARE * scan.frame_width as f64;
    if !plausible && spans_frame_width {
        return None;
    }
    if ratio_only {
        let spans_frame_height = rect.3 as f64 >= FULL_WIDTH_SHARE * scan.frame_height as f64;
        if spans_frame_width
            || spans_frame_height
            || !has_border_witness(scan, work)
        {
            return None;
        }
    }
    Some(Hit { rect, plausible })
}

fn has_border_witness(scan: &Scan, work: WorkBox) -> bool {
    let width = scan.small.width();
    let height = scan.small.height();
    let inset = mm_to_px(RATIO_BORDER_INSET_MM, scan.work_dpi()).max(1);
    let margin_x = (work.w / 10).max(1);
    let margin_y = (work.h / 10).max(1);
    let solid = |mut inside: Vec<f32>, mut outside: Vec<f32>| -> bool {
        if inside.is_empty() || outside.is_empty() {
            return false;
        }
        inside.sort_by(|a, b| a.partial_cmp(b).unwrap());
        outside.sort_by(|a, b| a.partial_cmp(b).unwrap());
        inside[inside.len() / 2] > RATIO_BORDER_MIN_DISTANCE
            && outside[outside.len() / 2] <= RATIO_BORDER_MAX_OUTSIDE_DISTANCE
    };
    let x_start = (work.x + margin_x).min(work.x + work.w - 1);
    let x_end = (work.x + work.w - margin_x).max(x_start + 1).min(work.x + work.w);
    let y_start = (work.y + margin_y).min(work.y + work.h - 1);
    let y_end = (work.y + work.h - margin_y).max(y_start + 1).min(work.y + work.h);
    let distance = |x: u32, y: u32| scan.distance[y as usize * width as usize + x as usize];

    if work.y > 0 {
        let inside_y = (work.y + inset).min(work.y + work.h - 1);
        let outside_y = work.y.saturating_sub(inset);
        let inside = (x_start..x_end).map(|x| distance(x, inside_y)).collect();
        let outside = (x_start..x_end).map(|x| distance(x, outside_y)).collect();
        if !solid(inside, outside) {
            return false;
        }
    }
    let touches_tail = scan.tail_start < height && work.y + work.h >= scan.tail_start;
    if work.y + work.h < height && !touches_tail {
        let inside_y = (work.y + work.h - 1).saturating_sub(inset);
        let outside_y = (work.y + work.h - 1 + inset).min(height - 1);
        let inside = (x_start..x_end).map(|x| distance(x, inside_y)).collect();
        let outside = (x_start..x_end).map(|x| distance(x, outside_y)).collect();
        if !solid(inside, outside) {
            return false;
        }
    }
    if work.x > 0 {
        let inside_x = (work.x + inset).min(work.x + work.w - 1);
        let outside_x = work.x.saturating_sub(inset);
        let inside = (y_start..y_end).map(|y| distance(inside_x, y)).collect();
        let outside = (y_start..y_end).map(|y| distance(outside_x, y)).collect();
        if !solid(inside, outside) {
            return false;
        }
    }
    if work.x + work.w < width {
        let inside_x = (work.x + work.w - 1).saturating_sub(inset);
        let outside_x = (work.x + work.w - 1 + inset).min(width - 1);
        let inside = (y_start..y_end).map(|y| distance(inside_x, y)).collect();
        let outside = (y_start..y_end).map(|y| distance(outside_x, y)).collect();
        if !solid(inside, outside) {
            return false;
        }
    }
    true
}

fn open_mask(mask: Vec<u8>, width: u32, height: u32, kernel: u32) -> Vec<u8> {
    dilate(erode(mask, width, height, kernel), width, height, kernel)
}

fn erode(mask: Vec<u8>, width: u32, height: u32, kernel: u32) -> Vec<u8> {
    let radius = kernel as i32 / 2;
    let mut horizontal = vec![0; mask.len()];
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let keep = (0..kernel as i32).all(|offset| {
                let sample = x + offset - radius;
                sample < 0
                    || sample >= width as i32
                    || mask[y as usize * width as usize + sample as usize] != 0
            });
            horizontal[y as usize * width as usize + x as usize] = keep as u8;
        }
    }
    let mut output = vec![0; mask.len()];
    for y in 0..height as i32 {
        for x in 0..width as usize {
            let keep = (0..kernel as i32).all(|offset| {
                let sample = y + offset - radius;
                sample < 0
                    || sample >= height as i32
                    || horizontal[sample as usize * width as usize + x] != 0
            });
            output[y as usize * width as usize + x] = keep as u8;
        }
    }
    output
}

fn dilate(mask: Vec<u8>, width: u32, height: u32, kernel: u32) -> Vec<u8> {
    let radius = kernel as i32 / 2;
    let mut horizontal = vec![0; mask.len()];
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let grow = (0..kernel as i32).any(|offset| {
                let sample = x + offset - radius;
                sample >= 0
                    && sample < width as i32
                    && mask[y as usize * width as usize + sample as usize] != 0
            });
            horizontal[y as usize * width as usize + x as usize] = grow as u8;
        }
    }
    let mut output = vec![0; mask.len()];
    for y in 0..height as i32 {
        for x in 0..width as usize {
            let grow = (0..kernel as i32).any(|offset| {
                let sample = y + offset - radius;
                sample >= 0
                    && sample < height as i32
                    && horizontal[sample as usize * width as usize + x] != 0
            });
            output[y as usize * width as usize + x] = grow as u8;
        }
    }
    output
}

fn largest_component(mut mask: Vec<u8>, width: u32, height: u32) -> Option<WorkBox> {
    let mut best_area = 0u64;
    let mut best = None;
    let mut stack = Vec::new();
    for start in 0..mask.len() {
        if mask[start] == 0 {
            continue;
        }
        mask[start] = 0;
        stack.push(start);
        let mut area = 0u64;
        let (mut left, mut top) = (width, height);
        let (mut right, mut bottom) = (0u32, 0u32);
        while let Some(index) = stack.pop() {
            area += 1;
            let x = index as u32 % width;
            let y = index as u32 / width;
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
            for dy in -1..=1i32 {
                for dx in -1..=1i32 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                        continue;
                    }
                    let neighbor = ny as usize * width as usize + nx as usize;
                    if mask[neighbor] != 0 {
                        mask[neighbor] = 0;
                        stack.push(neighbor);
                    }
                }
            }
        }
        if area > best_area {
            best_area = area;
            best = Some(WorkBox {
                x: left,
                y: top,
                w: right - left + 1,
                h: bottom - top + 1,
            });
        }
    }
    best
}

fn to_frame_box(work: WorkBox, scan: &Scan) -> (u32, u32, u32, u32) {
    let small_width = scan.small.width();
    let small_height = scan.small.height();
    let x = work.x * scan.factor;
    let y = work.y * scan.factor;
    let right = if work.x + work.w >= small_width {
        scan.frame_width
    } else {
        (work.x + work.w) * scan.factor
    };
    let bottom = if work.y + work.h >= small_height {
        scan.frame_height
    } else {
        (work.y + work.h) * scan.factor
    };
    (x, y, right - x, bottom - y)
}

fn unrotate_work(
    (x, y, width, height): (u32, u32, u32, u32),
    rotation: u32,
    scan: &Scan,
) -> WorkBox {
    let small_width = scan.small.width();
    let small_height = scan.small.height();
    match rotation {
        1 => WorkBox {
            x: y,
            y: small_height - x - width,
            w: height,
            h: width,
        },
        2 => WorkBox {
            x: small_width - x - width,
            y: small_height - y - height,
            w: width,
            h: height,
        },
        _ => WorkBox {
            x: small_width - y - height,
            y: x,
            w: height,
            h: width,
        },
    }
}

fn is_common_print_size_with_tolerance(width_mm: f64, height_mm: f64, tolerance_mm: f64) -> bool {
    let short = width_mm.min(height_mm);
    let long = width_mm.max(height_mm);
    if long - short <= 5.0 {
        return short >= 50.0;
    }
    if long / short >= 2.4 && long >= 230.0 {
        return true;
    }
    const PRINT_SIZES_INCH: [(f64, f64); 15] = [
        (2.0, 3.0),
        (2.5, 3.5),
        (3.0, 5.0),
        (3.5, 5.0),
        (3.5, 5.5),
        (4.0, 5.0),
        (4.0, 6.0),
        (4.0, 6.5),
        (5.0, 7.0),
        (5.0, 8.0),
        (6.0, 8.0),
        (7.0, 10.0),
        (8.0, 10.0),
        (8.0, 12.0),
        (11.0, 14.0),
    ];
    const PRINT_SIZES_MM: [(f64, f64); 10] = [
        (35.0, 45.0),
        (90.0, 130.0),
        (100.0, 130.0),
        (100.0, 150.0),
        (102.0, 137.0),
        (110.0, 150.0),
        (130.0, 180.0),
        (148.0, 210.0),
        (210.0, 297.0),
        (297.0, 420.0),
    ];
    PRINT_SIZES_INCH
        .iter()
        .map(|(s, l)| (s * 25.4, l * 25.4))
        .chain(PRINT_SIZES_MM)
        .any(|(nominal_short, nominal_long)| {
            (short - nominal_short).abs() <= tolerance_mm
                && (long - nominal_long).abs() <= tolerance_mm
        })
}

#[cfg(test)]
fn is_plausible_photo_size(width_mm: f64, height_mm: f64) -> bool {
    is_common_print_size_with_tolerance(width_mm, height_mm, 5.0)
        || is_standard_photo_ratio(width_mm, height_mm)
}

fn is_standard_photo_ratio(width_mm: f64, height_mm: f64) -> bool {
    let short = width_mm.min(height_mm);
    let long = width_mm.max(height_mm);
    if short < RATIO_MIN_SHORT_MM || long < RATIO_MIN_LONG_MM {
        return false;
    }
    // Ratios of common print formats, so scaled or unlisted physical sizes still match.
    const STANDARD_RATIOS: [f64; 15] = [
        5.0 / 4.0,   // 4x5, 8x10, 11x14
        9.0 / 7.0,   // 3.5x4.5 cm
        13.0 / 10.0, // 10x13 cm
        4.0 / 3.0,   // 6x8, 4:3 digital
        15.0 / 11.0, // 11x15 cm
        7.0 / 5.0,   // 5x7, 2.5x3.5
        std::f64::consts::SQRT_2, // A series, 102x137
        10.0 / 7.0,  // 7x10, 3.5x5
        13.0 / 9.0,  // 9x13 cm
        3.0 / 2.0,   // 4x6, 6x9, 8x12
        11.0 / 7.0,  // 3.5x5.5
        8.0 / 5.0,   // 5x8
        13.0 / 8.0,  // 4x6.5
        5.0 / 3.0,   // 3x5
        16.0 / 9.0,  // widescreen
    ];
    let ratio = long / short;
    STANDARD_RATIOS
        .iter()
        .any(|target| (ratio - target).abs() <= target * RATIO_TOLERANCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_print_sizes_and_scaled_ratios_are_plausible() {
        for (w, h) in [
            (101.6, 152.4), // 4x6
            (102.0, 137.0),
            (210.0, 148.0),
            (100.0, 102.0),
            (90.0, 250.0), // panorama
            (50.8, 76.2),  // 2x3 wallet
            (63.5, 88.9),  // 2.5x3.5 wallet
            (88.9, 139.7), // 3.5x5.5
            (110.0, 150.0), // 11x15 cm
            (177.8, 254.0), // 7x10 in
            (210.0, 297.0), // A4
            (297.0, 420.0), // A3
            (60.0, 60.0),   // 60 mm square
            (100.0, 177.8), // 16:9 widescreen
            (12.0 * 25.4, 18.0 * 25.4), // 12x18 in, 3:2 at 2x scale
            (6.0 * 25.4, 9.0 * 25.4), // scaled 3:2
            (90.0, 130.0), // 9x13 cm ratio
            (110.0, 150.0), // 11x15 cm ratio
            (75.0, 120.0), // 5x8 ratio
            (80.0, 100.0), // scaled 4x5 ratio
        ] {
            assert!(is_plausible_photo_size(w, h), "expected {w}x{h} mm to be plausible");
        }
        assert!(!is_plausible_photo_size(30.0, 30.0)); // tiny square below 50 mm floor
        assert!(!is_plausible_photo_size(110.0, 190.0)); // ratio 1.73 matches no standard photo ratio
        assert!(!is_plausible_photo_size(35.0, 55.0)); // below ratio-rule minimum size
    }

    #[test]
    fn already_tight_skip_uses_physical_sizes_not_ratio_alone() {
        assert!(is_common_print_size_with_tolerance(210.0, 297.0, 8.0));
        assert!(is_common_print_size_with_tolerance(101.6, 152.4, 8.0));
        assert!(is_plausible_photo_size(130.0, 195.0));
        assert!(!is_common_print_size_with_tolerance(130.0, 195.0, 8.0));
        assert!(!is_common_print_size_with_tolerance(215.9, 160.0, 8.0));
    }

    #[test]
    fn detector_crops_newly_supported_photo_formats() {
        for (name, w_mm, h_mm) in [
            ("2x3 wallet", 50.8, 76.2),
            ("11x15 cm", 110.0, 150.0),
            ("16:9 10x18 cm", 100.0, 180.0),
            ("scaled 6x9 cm", 60.0, 90.0),
            ("60 mm square", 60.0, 60.0),
            ("A4 portrait", 210.0, 297.0),
            ("A4 landscape", 297.0, 210.0),
        ] {
            let dpi = 75u32;
            let width = mm_to_px(360.0, dpi as f64);
            let height = mm_to_px(460.0, dpi as f64);
            let x0 = (width - mm_to_px(w_mm, dpi as f64)) / 2;
            let y0 = (height - mm_to_px(h_mm, dpi as f64)) / 2;
            let pw = mm_to_px(w_mm, dpi as f64);
            let ph = mm_to_px(h_mm, dpi as f64);
            let mut buf = RgbImage::from_pixel(width, height, image::Rgb([202, 210, 219]));
            for y in y0..(y0 + ph).min(height) {
                for x in x0..(x0 + pw).min(width) {
                    let v = 40 + ((x * 3 + y * 5) % 160) as u8;
                    buf.put_pixel(x, y, image::Rgb([v, v / 2, 255 - v]));
                }
            }
            let img = DynamicImage::ImageRgb8(buf);
            let rect = find_crop_at_dpi(&img, dpi).unwrap_or_else(|| panic!("{name} was not cropped"));
            let (x, y, w, h) = rect;
            assert!((x as i64 - x0 as i64).abs() <= 12, "{name} x={x} expected {x0}");
            assert!((y as i64 - y0 as i64).abs() <= 12, "{name} y={y} expected {y0}");
            assert!((w as i64 - pw as i64).abs() <= 16, "{name} w={w} expected {pw}");
            assert!((h as i64 - ph as i64).abs() <= 16, "{name} h={h} expected {ph}");
        }
    }

    #[test]
    #[ignore] // FFL_CROP_BENCH_LIST lines of "path\t<dpi>", FFL_CROP_BENCH_MODE expect-crop|expect-nocrop
    fn archive_crop_benchmark() {
        let list = std::env::var("FFL_CROP_BENCH_LIST").expect("set FFL_CROP_BENCH_LIST");
        let expect_crop = std::env::var("FFL_CROP_BENCH_MODE").as_deref() == Ok("expect-crop");
        let mut total = 0usize;
        let mut mismatches = Vec::new();
        let mut report = Vec::new();
        for line in std::fs::read_to_string(&list).unwrap().lines().filter(|l| !l.trim().is_empty()) {
            let (path, dpi) = line.split_once('\t').expect("path<TAB>dpi line");
            let dpi: u32 = dpi.parse().unwrap();
            let img = crate::codec::open(std::path::Path::new(path)).unwrap();
            total += 1;
            match find_crop_at_dpi(&img, dpi) {
                Some((x, y, w, h)) => {
                    report.push(format!("{path}\t{x},{y},{w},{h}"));
                    if !expect_crop {
                        mismatches.push(format!("{path} @ {dpi} dpi -> {x},{y} {w}x{h} ({}x{})", img.width(), img.height()));
                    }
                }
                None => {
                    report.push(format!("{path}\tnone"));
                    if expect_crop {
                        mismatches.push(format!("{path} @ {dpi} dpi -> None"));
                    }
                }
            }
        }
        if let Ok(out) = std::env::var("FFL_CROP_BENCH_OUT") {
            std::fs::write(out, report.join("\n") + "\n").unwrap();
        }
        println!("checked {total} cases, mismatches={}", mismatches.len());
        for m in &mismatches {
            println!("mismatch: {m}");
        }
        assert!(mismatches.is_empty(), "{} mismatches out of {total}", mismatches.len());
    }

    #[test]
    fn opening_removes_specks_but_keeps_edge_regions() {
        let solid = vec![1; 25 * 25];
        assert_eq!(
            open_mask(solid, 25, 25, 3)
                .iter()
                .map(|&value| value as u32)
                .sum::<u32>(),
            625
        );
        let mut speck = vec![0; 25 * 25];
        speck[12 * 25 + 12] = 1;
        assert_eq!(open_mask(speck, 25, 25, 3), vec![0; 25 * 25]);
        assert_eq!(open_mask(vec![1], 1, 1, 3), vec![1]);
    }

    #[test]
    #[ignore]
    fn real_world_crop_probe() {
        let path = std::env::var("FFL_CROP_PROBE").expect("set FFL_CROP_PROBE");
        let dpi = std::env::var("FFL_CROP_PROBE_DPI").ok().and_then(|dpi| dpi.parse().ok()).unwrap_or(600);
        let img = image::open(path).unwrap();
        let crop = find_crop_at_dpi(&img, dpi);
        println!("{}x{} -> {:?}", img.width(), img.height(), crop);
        assert!(crop.is_some_and(|rect| rect != (0, 0, img.width(), img.height())));
    }
}

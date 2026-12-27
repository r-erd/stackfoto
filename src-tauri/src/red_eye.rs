use image::{DynamicImage, RgbImage};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug)]
pub struct FaceEyes {
    pub confidence: f32,
    pub eyes: [(f32, f32); 2],
}

struct EyeFix {
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    mask: Vec<bool>,
}

pub fn correct_red_eye(img: &DynamicImage, dpi: u32) -> Option<DynamicImage> {
    let rgb = img.to_rgb8();
    let faces = detect_faces(&rgb);
    correct_at_landmarks(&rgb, &faces, dpi).map(DynamicImage::ImageRgb8)
}

pub fn correct_at_landmarks(img: &RgbImage, faces: &[FaceEyes], dpi: u32) -> Option<RgbImage> {
    let min_iod = 2.0 * dpi as f32 / 25.4;
    let mut fixes = Vec::new();
    for face in faces.iter().filter(|f| f.confidence >= 0.9) {
        let iod = (face.eyes[1].0 - face.eyes[0].0).hypot(face.eyes[1].1 - face.eyes[0].1);
        if iod < min_iod {
            continue;
        }
        for &eye in &face.eyes {
            if let Some(fix) = find_pupil(img, eye, iod) {
                fixes.push(fix);
            }
        }
    }
    if fixes.is_empty() {
        return None;
    }
    let mut out = img.clone();
    for fix in fixes {
        apply_fix(&mut out, &fix);
    }
    (out != *img).then_some(out)
}

fn red(p: &image::Rgb<u8>, min_redness: i16, dominance: f32) -> bool {
    let other = p[1].max(p[2]) as i16;
    p[0] as i16 - other >= min_redness && p[0] >= 90 && p[0] as f32 > dominance * other as f32
}

fn find_pupil(img: &RgbImage, center: (f32, f32), iod: f32) -> Option<EyeFix> {
    let half = (0.25 * iod).round().max(1.0) as i32;
    let (cx, cy) = (center.0.round() as i32, center.1.round() as i32);
    let x0 = (cx - half).max(0) as u32;
    let y0 = (cy - half).max(0) as u32;
    let x1 = (cx + half + 1).max(0).min(img.width() as i32) as u32;
    let y1 = (cy + half + 1).max(0).min(img.height() as i32) as u32;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let pixel = |x: usize, y: usize| img.get_pixel(x0 + x as u32, y0 + y as u32);
    let local = ((cx - x0 as i32) as f32, (cy - y0 as i32) as f32);
    let mut nearest = None;
    let mut nearest_d = f32::INFINITY;
    for y in 0..h {
        for x in 0..w {
            if red(pixel(x, y), 70, 2.0) {
                let d = (x as f32 - local.0).hypot(y as f32 - local.1);
                if d < nearest_d {
                    nearest = Some(y * w + x);
                    nearest_d = d;
                }
            }
        }
    }
    let seed = nearest?;
    if nearest_d > (0.1 * iod).max(1.0) {
        return None;
    }
    let seed_component = component(w, h, seed, |x, y| red(pixel(x, y), 70, 2.0));
    let mut center_sum = (0.0, 0.0);
    let mut count = 0.0;
    for (i, &present) in seed_component.iter().enumerate() {
        if present {
            center_sum.0 += (i % w) as f32;
            center_sum.1 += (i / w) as f32;
            count += 1.0;
        }
    }
    let seed_center = (center_sum.0 / count, center_sum.1 / count);
    let reach = 0.1 * iod;
    let mask = component(w, h, seed, |x, y| {
        let in_reach = (x as f32 - seed_center.0).hypot(y as f32 - seed_center.1) <= reach;
        red(pixel(x, y), 70, 2.0) || (in_reach && red(pixel(x, y), 40, 1.4))
    });
    if reject_pupil(img, x0, y0, w, h, &mask, ((2 * half + 1).pow(2)) as f32) {
        return None;
    }
    Some(EyeFix { x0, y0, width: w as u32, height: h as u32, mask })
}

fn component<F>(w: usize, h: usize, seed: usize, eligible: F) -> Vec<bool>
where
    F: Fn(usize, usize) -> bool,
{
    let mut mask = vec![false; w * h];
    let mut queue = VecDeque::from([seed]);
    mask[seed] = true;
    while let Some(i) = queue.pop_front() {
        let (x, y) = (i % w, i / w);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let (nx, ny) = (nx as usize, ny as usize);
                let ni = ny * w + nx;
                if !mask[ni] && eligible(nx, ny) {
                    mask[ni] = true;
                    queue.push_back(ni);
                }
            }
        }
    }
    mask
}

fn reject_pupil(
    img: &RgbImage,
    x0: u32,
    y0: u32,
    w: usize,
    h: usize,
    mask: &[bool],
    roi_area: f32,
) -> bool {
    let indices: Vec<usize> = mask.iter().enumerate().filter_map(|(i, &v)| v.then_some(i)).collect();
    let area = indices.len();
    if (area as f32) < (0.01 * roi_area).max(4.0) || area as f32 > 0.1 * roi_area {
        return true;
    }
    if indices.iter().any(|&i| i % w == 0 || i % w == w - 1 || i / w == 0 || i / w == h - 1) {
        return true;
    }
    let xs: Vec<usize> = indices.iter().map(|&i| i % w).collect();
    let ys: Vec<usize> = indices.iter().map(|&i| i / w).collect();
    let (min_x, max_x) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
    let (min_y, max_y) = (*ys.iter().min().unwrap(), *ys.iter().max().unwrap());
    let (pw, ph) = (max_x - min_x + 1, max_y - min_y + 1);
    if pw as f32 / ph as f32 > 1.25 || ph as f32 / pw as f32 > 2.0 || area as f32 / ((pw * ph) as f32) < 0.5 {
        return true;
    }
    let radius = (area as f32 / std::f32::consts::PI).sqrt();
    let center = (
        xs.iter().sum::<usize>() as f32 / area as f32,
        ys.iter().sum::<usize>() as f32 / area as f32,
    );
    let inner = (0.5 * radius).round().max(1.0);
    let outer = (2.0 * radius).round().max(2.0);
    let mut ring = Vec::new();
    let redness = |x: usize, y: usize| {
        let p = img.get_pixel(x0 + x as u32, y0 + y as u32);
        p[0] as i16 - p[1].max(p[2]) as i16
    };
    let blob_mean = indices.iter().map(|&i| redness(i % w, i / w) as f32).sum::<f32>() / area as f32;
    for y in 0..h {
        for x in 0..w {
            let d = (x as f32 - center.0).hypot(y as f32 - center.1);
            if d >= inner && d <= outer && !mask[y * w + x] {
                ring.push(redness(x, y) as f32);
            }
        }
    }
    if ring.is_empty() {
        return true;
    }
    ring.sort_by(|a, b| a.total_cmp(b));
    blob_mean - ring[ring.len() / 2] < 20.0
}

fn apply_fix(img: &mut RgbImage, fix: &EyeFix) {
    let (w, h) = (fix.width as usize, fix.height as usize);
    let area = fix.mask.iter().filter(|&&v| v).count();
    let radius = (area as f32 / std::f32::consts::PI).sqrt();
    let grow = (0.1 * radius).round();
    let feather = (0.15 * radius).max(0.5);
    let points: Vec<(f32, f32)> = fix.mask.iter().enumerate().filter_map(|(i, &v)| {
        v.then_some(((i % w) as f32, (i / w) as f32))
    }).collect();
    for y in 0..h {
        for x in 0..w {
            let source = *img.get_pixel(fix.x0 + x as u32, fix.y0 + y as u32);
            if source[1].min(source[2]) >= 200 {
                continue;
            }
            let distance = points.iter().map(|&(px, py)| (x as f32 - px).hypot(y as f32 - py)).fold(f32::INFINITY, f32::min);
            let alpha = if distance <= grow {
                1.0
            } else {
                (1.0 - (distance - grow) / (2.0 * feather)).clamp(0.0, 1.0)
            };
            if alpha == 0.0 {
                continue;
            }
            let neutral = (source[1] as f32 + source[2] as f32) / 2.0;
            let level = (source[0] as f32).min(neutral).min(80.0) * 0.5;
            img.put_pixel(fix.x0 + x as u32, fix.y0 + y as u32, image::Rgb(std::array::from_fn(|c| {
                (source[c] as f32 + alpha * (level - source[c] as f32)).round().clamp(0.0, 255.0) as u8
            })));
        }
    }
}

#[cfg(target_os = "macos")]
fn detect_faces(img: &RgbImage) -> Vec<FaceEyes> {
    use objc2::AnyThread;
    use objc2_foundation::{NSArray, NSData, NSDictionary};
    use objc2_vision::{VNDetectFaceLandmarksRequest, VNImageRequestHandler, VNImageOption, VNRequest};

    let original = (img.width(), img.height());
    let small = DynamicImage::ImageRgb8(img.clone()).thumbnail(1600, 1600).to_rgb8();
    objc2::rc::autoreleasepool(|_| unsafe {
        let mut jpg = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 85);
        if DynamicImage::ImageRgb8(small.clone()).write_with_encoder(enc).is_err() {
            return Vec::new();
        }
        let data = NSData::with_bytes(&jpg);
        let opts: objc2::rc::Retained<NSDictionary<VNImageOption, objc2::runtime::AnyObject>> = NSDictionary::new();
        let handler = VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &data, &opts);
        let req = VNDetectFaceLandmarksRequest::new();
        let reqs: objc2::rc::Retained<NSArray<VNRequest>> = NSArray::from_slice(&[&req]);
        if handler.performRequests_error(&reqs).is_err() {
            return Vec::new();
        }
        let mut faces = Vec::new();
        if let Some(results) = req.results() {
            for face in results.iter() {
                let Some(landmarks) = face.landmarks() else { continue };
                let point = |pupil: Option<objc2::rc::Retained<objc2_vision::VNFaceLandmarkRegion2D>>,
                             eye: Option<objc2::rc::Retained<objc2_vision::VNFaceLandmarkRegion2D>>| {
                    let region = pupil.or(eye)?;
                    let count = region.pointCount();
                    if count == 0 {
                        return None;
                    }
                    let points = std::slice::from_raw_parts(region.normalizedPoints(), count);
                    let (x, y) = points.iter().fold((0.0, 0.0), |(x, y), p| (x + p.x, y + p.y));
                    Some(((x / count as f64) as f32 * original.0 as f32, (1.0 - (y / count as f64) as f32) * original.1 as f32))
                };
                let Some(left) = point(landmarks.leftPupil(), landmarks.leftEye()) else { continue };
                let Some(right) = point(landmarks.rightPupil(), landmarks.rightEye()) else { continue };
                faces.push(FaceEyes { confidence: face.confidence(), eyes: [left, right] });
            }
        }
        faces
    })
}

#[cfg(not(target_os = "macos"))]
fn detect_faces(_img: &RgbImage) -> Vec<FaceEyes> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn corrects_only_compact_red_pupil() {
        let mut img = RgbImage::from_pixel(200, 160, Rgb([150, 120, 120]));
        for y in 0..160 {
            for x in 0..200 {
                if (x as i32 - 100).pow(2) + (y as i32 - 80).pow(2) <= 49 {
                    img.put_pixel(x, y, Rgb([220, 30, 30]));
                }
            }
        }
        let face = FaceEyes { confidence: 0.95, eyes: [(100.0, 80.0), (200.0, 80.0)] };
        let out = correct_at_landmarks(&img, &[face], 600).unwrap();
        assert!(out.get_pixel(100, 80)[0] <= 40);
        assert_eq!(out.get_pixel(20, 20), img.get_pixel(20, 20));
        assert_eq!(out.get_pixel(199, 80), img.get_pixel(199, 80));
    }

    #[test]
    fn ignores_small_faces_and_non_red_eyes() {
        let img = RgbImage::from_pixel(200, 160, Rgb([150, 120, 120]));
        let face = FaceEyes { confidence: 0.95, eyes: [(100.0, 80.0), (105.0, 80.0)] };
        assert!(correct_at_landmarks(&img, &[face], 600).is_none());
    }
}

// Auto-rotation orientation detection:
// Stage 0: fixed feed-convention rotation ("0" | "90" | "180" | "270" degrees CW)
// Stage 1: macOS Vision face voting (VNDetectFaceRectanglesRequest confidence + roll)
// Stage 2: conservative top-vs-bottom luminance fallback, used only with a clear margin
use image::DynamicImage;

#[derive(Clone, Debug, Default)]
pub struct FaceInfo {
    pub conf: f32,
    pub area: f32, // fraction of image area (0..1)
    pub roll_deg: Option<f32>, // CCW angle of the face relative to upright, in degrees
}

#[derive(Clone, Debug, Default)]
pub struct CandidateStats {
    pub deg: u32, // CW rotation applied to produce this candidate
    pub faces: Vec<FaceInfo>,
    pub lum_up: f32, // mean luma of top third minus bottom third (-1..1)
}

pub fn fixed_rotation_cw(mode: &str) -> Option<u32> {
    match mode {
        "0" => Some(0),
        "90" => Some(90),
        "180" => Some(180),
        "270" => Some(270),
        _ => None,
    }
}

pub fn rotate_cw(img: &DynamicImage, deg: u32) -> DynamicImage {
    match deg {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img.clone(),
    }
}

pub fn auto_rotation_cw(img: &DynamicImage, mode: &str) -> u32 {
    if let Some(deg) = fixed_rotation_cw(mode) {
        return deg;
    }
    detect_rotation_cw(img)
}

fn face_score(c: &CandidateStats) -> f32 {
    c.faces
        .iter()
        .filter(|f| f.conf >= 0.5)
        .map(|f| {
            let roll = f.roll_deg.unwrap_or(0.0).to_radians();
            let uprightness = roll.cos().max(0.0);
            f.conf * uprightness * uprightness * (f.area * 40.0).min(1.0)
        })
        .sum()
}

pub fn decide(cands: &[CandidateStats]) -> u32 {
    let get = |deg: u32| cands.iter().find(|c| c.deg == deg);
    let score = |deg: u32| get(deg).map(face_score).unwrap_or(0.0);
    let mut ranked: Vec<(u32, f32)> = [0u32, 90, 180, 270]
        .into_iter()
        .map(|d| (d, score(d)))
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    if ranked[0].1 >= 0.15 && ranked[0].1 > ranked[1].1 * 1.5 {
        return ranked[0].0;
    }

    // Stage 2: brightness top-vs-bottom within each 180°-symmetric pair, plus a
    // small landscape prior. Abstains (0°) when neither pair wins clearly.
    let lum = |deg: u32| get(deg).map(|c| c.lum_up).unwrap_or(0.0);
    let (d_l, l_s) = if lum(0) >= lum(180) { (0, lum(0)) } else { (180, lum(180)) };
    let (d_p, p_s) = if lum(90) >= lum(270) { (90, lum(90)) } else { (270, lum(270)) };
    let sc_l = l_s + 0.05;
    let sc_p = p_s;
    if sc_l - sc_p >= 0.15 {
        return d_l;
    }
    if sc_p - sc_l >= 0.15 {
        return d_p;
    }
    0
}

#[cfg(target_os = "macos")]
pub fn detect_rotation_cw(img: &DynamicImage) -> u32 {
    decide(&vision::analyze(img))
}

#[cfg(not(target_os = "macos"))]
pub fn detect_rotation_cw(_img: &DynamicImage) -> u32 {
    0
}

#[cfg(target_os = "macos")]
mod vision {
    use super::{CandidateStats, FaceInfo};
    use image::{DynamicImage, RgbImage};
    use objc2::AnyThread;
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSNumber};
    use objc2_vision::{VNDetectFaceRectanglesRequest, VNImageRequestHandler, VNImageOption, VNRequest};

    fn luma_up(img: &RgbImage) -> f32 {
        let (w, h) = img.dimensions();
        let th = (h / 3).max(1).min(h);
        let band_mean = |y0: u32, y1: u32| -> f64 {
            let mut lum = 0f64;
            let mut n = 0f64;
            for y in y0..y1 {
                for x in 0..w {
                    let p = img.get_pixel(x, y);
                    lum += (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) as f64 / 1000.0;
                    n += 1.0;
                }
            }
            lum / n.max(1.0) / 255.0
        };
        (band_mean(0, th) - band_mean(h - th, h)) as f32
    }

    fn detect_faces(rot: &RgbImage) -> Vec<FaceInfo> {
        objc2::rc::autoreleasepool(|_| unsafe {
            let mut jpg = Vec::new();
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 80);
            if DynamicImage::ImageRgb8(rot.clone()).write_with_encoder(enc).is_err() {
                return Vec::new();
            }
            let data = NSData::with_bytes(&jpg);
            let opts: objc2::rc::Retained<NSDictionary<VNImageOption, objc2::runtime::AnyObject>> =
                NSDictionary::new();
            let handler = VNImageRequestHandler::initWithData_options(
                VNImageRequestHandler::alloc(),
                &data,
                &opts,
            );
            let req = VNDetectFaceRectanglesRequest::new();
            let reqs: objc2::rc::Retained<NSArray<VNRequest>> = NSArray::from_slice(&[&req]);
            if handler.performRequests_error(&reqs).is_err() {
                return Vec::new();
            }
            let mut faces = Vec::new();
            if let Some(res) = req.results() {
                for f in res.iter() {
                    let bb = f.boundingBox();
                    faces.push(FaceInfo {
                        conf: f.confidence(),
                        area: (bb.size.width * bb.size.height) as f32,
                        roll_deg: f.roll().map(|r: objc2::rc::Retained<NSNumber>| {
                            (r.doubleValue() as f64).to_degrees() as f32
                        }),
                    });
                }
            }
            faces
        })
    }

    pub fn analyze(img: &DynamicImage) -> Vec<CandidateStats> {
        let small = img.thumbnail(800, 800).to_rgb8();
        [0u32, 90, 180, 270]
            .into_iter()
            .map(|deg| {
                let rot = match deg {
                    90 => image::imageops::rotate90(&small),
                    180 => image::imageops::rotate180(&small),
                    270 => image::imageops::rotate270(&small),
                    _ => small.clone(),
                };
                let lum_up = luma_up(&rot);
                let faces = detect_faces(&rot);
                CandidateStats { deg, faces, lum_up }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(deg: u32, faces: Vec<FaceInfo>, lum_up: f32) -> CandidateStats {
        CandidateStats { deg, faces, lum_up }
    }

    fn upright_face(area: f32) -> FaceInfo {
        FaceInfo { conf: 0.9, area, roll_deg: Some(3.0) }
    }

    #[test]
    fn fixed_modes_map_to_degrees() {
        assert_eq!(fixed_rotation_cw("auto"), None);
        assert_eq!(fixed_rotation_cw("270"), Some(270));
        assert_eq!(fixed_rotation_cw("90"), Some(90));
        assert_eq!(fixed_rotation_cw("0"), Some(0));
        let img = DynamicImage::new_rgb8(10, 20);
        assert_eq!(rotate_cw(&img, 90).width(), 20);
        assert_eq!(rotate_cw(&img, 180).height(), 20);
        assert_eq!(rotate_cw(&img, 270).height(), 10);
    }

    #[test]
    fn face_roll_and_rotation_combine() {
        // face tilted CCW by 85° in the raw image -> needs ~90° CW to be upright
        let f = FaceInfo { conf: 0.9, area: 0.08, roll_deg: Some(85.0) };
        let cands = vec![
            cand(0, vec![f], 0.0),
            cand(90, vec![FaceInfo { conf: 0.85, area: 0.08, roll_deg: Some(-5.0) }], 0.0),
            cand(180, vec![], 0.0),
            cand(270, vec![], 0.0),
        ];
        assert_eq!(decide(&cands), 90);
    }

    #[test]
    fn face_tie_abstains_or_falls_back() {
        let cands = vec![
            cand(0, vec![upright_face(0.05)], 0.0),
            cand(90, vec![upright_face(0.05)], 0.0),
            cand(180, vec![], 0.0),
            cand(270, vec![], 0.0),
        ];
        // tied face votes with no luminance signal -> no rotation
        assert_eq!(decide(&cands), 0);
    }

    #[test]
    fn bright_top_picks_upright_within_pair() {
        let cands = vec![
            cand(0, vec![], -0.4),
            cand(90, vec![], -0.05),
            cand(180, vec![], 0.4),
            cand(270, vec![], 0.05),
        ];
        assert_eq!(decide(&cands), 180);
        let sideways = vec![
            cand(0, vec![], 0.1),
            cand(90, vec![], 0.4),
            cand(180, vec![], -0.1),
            cand(270, vec![], -0.4),
        ];
        assert_eq!(decide(&sideways), 90);
        let flat = vec![
            cand(0, vec![], 0.05),
            cand(90, vec![], 0.0),
            cand(180, vec![], -0.05),
            cand(270, vec![], 0.0),
        ];
        assert_eq!(decide(&flat), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore] // set FFL_BENCH_LIST to "path<TAB>expected_deg" lines of real photos
    fn bench_archive_sample() {
        use std::io::BufRead;
        let list = std::env::var("FFL_BENCH_LIST").unwrap_or_else(|_| "/tmp/ffl_samples.txt".into());
        let f = std::fs::File::open(&list).unwrap();
        let (mut total, mut agree, mut decided, mut dec_agree) = (0, 0, 0, 0);
        for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
            let Some((path, gt)) = line.split_once('\t') else { continue };
            let gt: u32 = gt.trim().parse().unwrap();
            let Ok(img) = image::open(path) else { continue };
            let cands = vision::analyze(&img);
            let pred = decide(&cands);
            total += 1;
            if pred == gt { agree += 1; }
            if pred != 0 {
                decided += 1;
                if pred == gt { dec_agree += 1; }
            }
        }
        println!("total={total} agree_with_epson={agree} nonzero_pred={decided} nonzero_agree={dec_agree}");
        assert!(total > 0);
    }
}

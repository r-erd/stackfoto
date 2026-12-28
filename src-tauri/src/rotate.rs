// Auto-rotation orientation detection:
// Stage 0: fixed feed-convention rotation ("0" | "90" | "180" | "270" degrees CW)
// Stage 1: macOS Vision face voting (VNDetectFaceRectanglesRequest confidence + roll)
// Stage 2: conservative top-vs-bottom luminance fallback, used only with a clear margin
// Stage 3: bundled 4-way ONNX image-orientation classifier (via `ort`) for fallen-through photos
use image::DynamicImage;

const STAGE3_MIN_CONFIDENCE: f32 = 0.90;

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
    pub classifier: f32, // Stage 3 confidence in this candidate's CW correction (0..1)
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

/// Stage 1 + Stage 2 decision. `Some(0)` means confidently upright;
/// `None` means both stages abstained (Stage 3 may still decide).
fn decide_base(cands: &[CandidateStats]) -> Option<u32> {
    let get = |deg: u32| cands.iter().find(|c| c.deg == deg);
    let score = |deg: u32| get(deg).map(face_score).unwrap_or(0.0);
    let mut ranked: Vec<(u32, f32)> = [0u32, 90, 180, 270]
        .into_iter()
        .map(|d| (d, score(d)))
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    if ranked[0].1 >= 0.15 && ranked[0].1 > ranked[1].1 * 1.5 {
        return Some(ranked[0].0);
    }

    // Stage 2: brightness top-vs-bottom within each 180°-symmetric pair, plus a
    // small landscape prior. Abstains when neither pair wins clearly.
    let lum = |deg: u32| get(deg).map(|c| c.lum_up).unwrap_or(0.0);
    let (d_l, l_s) = if lum(0) >= lum(180) { (0, lum(0)) } else { (180, lum(180)) };
    let (d_p, p_s) = if lum(90) >= lum(270) { (90, lum(90)) } else { (270, lum(270)) };
    let sc_l = l_s + 0.05;
    let sc_p = p_s;
    if sc_l - sc_p >= 0.15 {
        return Some(d_l);
    }
    if sc_p - sc_l >= 0.15 {
        return Some(d_p);
    }
    None
}

/// Stage 3: 4-way orientation classifier fills in what face/luma voting abstained on.
fn decide_classifier(cands: &[CandidateStats]) -> Option<u32> {
    let get = |deg: u32| cands.iter().find(|c| c.deg == deg);
    let classifier = |deg: u32| get(deg).map(|c| c.classifier).unwrap_or(0.0);
    let mut ranked: Vec<(u32, f32)> = [0u32, 90, 180, 270]
        .into_iter()
        .map(|d| (d, classifier(d)))
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    (ranked[0].1 >= STAGE3_MIN_CONFIDENCE && ranked[0].1 > ranked[1].1 * 1.5)
        .then_some(ranked[0].0)
}

pub fn decide(cands: &[CandidateStats]) -> u32 {
    decide_base(cands)
        .or_else(|| decide_classifier(cands))
        .unwrap_or(0)
}

fn attach_classifier(mut candidates: Vec<CandidateStats>, img: &DynamicImage) -> Vec<CandidateStats> {
    if let Some(probs) = classifier::classify_probs(img) {
        for candidate in &mut candidates {
            candidate.classifier = probs[(candidate.deg / 90) as usize];
        }
    }
    candidates
}

fn decide_lazy(candidates: Vec<CandidateStats>, img: &DynamicImage) -> u32 {
    if let Some(deg) = decide_base(&candidates) {
        return deg;
    }
    decide(&attach_classifier(candidates, img))
}

#[cfg(target_os = "macos")]
pub fn detect_rotation_cw(img: &DynamicImage) -> u32 {
    decide_lazy(vision::analyze(img), img)
}

#[cfg(not(target_os = "macos"))]
pub fn detect_rotation_cw(img: &DynamicImage) -> u32 {
    let candidates = [0u32, 90, 180, 270]
        .into_iter()
        .map(|deg| CandidateStats { deg, ..Default::default() })
        .collect();
    decide_lazy(candidates, img)
}

/// Stage 3 classifier: `tinylens/image-orientation-small` (Apache-2.0, int8 ONNX).
/// The model expects a 224x224 letterboxed RGB image in [0, 1] (pad gray 128)
/// and returns probabilities for classes `[0, 90, 180, 270]`, meaning the input
/// image was rotated clockwise by that many degrees. This module converts those
/// classes to probabilities indexed by the **CW correction** to apply:
/// `[0, 90, 180, 270]` (so model class 90 -> correction 270, class 270 -> 90).
///
/// Compiled on aarch64 only: ort-sys ships no prebuilt ONNX Runtime binaries
/// for x86_64-apple-darwin, so Intel builds use the abstaining stub below.
#[cfg(target_arch = "aarch64")]
mod classifier {
    use super::DynamicImage;
    use image::{imageops::FilterType, Rgb, RgbImage};
    use ort::session::Session;
    use ort::value::Tensor;
    use std::sync::{Mutex, OnceLock};

    const MODEL_BYTES: &[u8] =
        include_bytes!("../models/image-orientation-small-int8.onnx");
    const INPUT_SIZE: u32 = 224;
    const PAD_VALUE: u8 = 128;

    struct Model {
        session: Session,
    }

    static MODEL: OnceLock<Option<Mutex<Model>>> = OnceLock::new();

    fn model() -> Option<&'static Mutex<Model>> {
        MODEL
            .get_or_init(|| {
                let env = ort::init().with_telemetry(false).build().ok()?;
                let session = Session::builder(&env)
                    .ok()?
                    .with_intra_threads(1)
                    .ok()?
                    .commit_from_memory(MODEL_BYTES)
                    .ok()?;
                Some(Mutex::new(Model { session }))
            })
            .as_ref()
    }

    fn letterbox(img: &DynamicImage) -> [f32; 3 * 224 * 224] {
        let (w, h) = (img.width().max(1), img.height().max(1));
        let scale = INPUT_SIZE as f32 / w.max(h) as f32;
        let nw = ((w as f32 * scale).round() as u32).clamp(1, INPUT_SIZE);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, INPUT_SIZE);
        let resized = img
            .resize_exact(nw, nh, FilterType::CatmullRom)
            .to_rgb8();
        let mut canvas = RgbImage::from_pixel(INPUT_SIZE, INPUT_SIZE, Rgb([PAD_VALUE; 3]));
        let ox = (INPUT_SIZE - nw) / 2;
        let oy = (INPUT_SIZE - nh) / 2;
        image::imageops::replace(&mut canvas, &resized, ox as i64, oy as i64);

        let mut input = [0f32; 3 * 224 * 224];
        let plane = (INPUT_SIZE * INPUT_SIZE) as usize;
        for (i, pixel) in canvas.pixels().enumerate() {
            input[i] = pixel[0] as f32 / 255.0;
            input[plane + i] = pixel[1] as f32 / 255.0;
            input[2 * plane + i] = pixel[2] as f32 / 255.0;
        }
        input
    }

    /// Model class = CW rotation that was applied to the photo; correction is 360 - k.
    pub fn correction_probs(model_probs: &[f32]) -> Option<[f32; 4]> {
        if model_probs.len() < 4 {
            return None;
        }
        Some([
            model_probs[0],
            model_probs[3],
            model_probs[2],
            model_probs[1],
        ])
    }

    /// Returns probabilities indexed by the clockwise correction `[0, 90, 180, 270]`.
    pub fn classify_probs(img: &DynamicImage) -> Option<[f32; 4]> {
        let mutex = model()?;
        let input = letterbox(img);
        let tensor = Tensor::from_array(([1usize, 3, 224, 224], input.to_vec())).ok()?;
        let mut model = mutex.lock().ok()?;
        let outputs = model.session.run(ort::inputs![tensor]).ok()?;
        let (_, probs) = outputs[0].try_extract_tensor::<f32>().ok()?;
        correction_probs(probs)
    }
}

/// Stage 3 on non-aarch64 targets: the classifier abstains (Stages 0-2 and
/// manual rotation decide). Keeps `ort` and the 22 MB model out of Intel builds.
#[cfg(not(target_arch = "aarch64"))]
mod classifier {
    use super::DynamicImage;

    pub fn classify_probs(_img: &DynamicImage) -> Option<[f32; 4]> {
        None
    }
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
                CandidateStats { deg, faces, lum_up, ..Default::default() }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(deg: u32, faces: Vec<FaceInfo>, lum_up: f32) -> CandidateStats {
        CandidateStats { deg, faces, lum_up, ..Default::default() }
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

    #[test]
    fn stage3_classifier_is_conservative_fallback() {
        let with_conf = |conf: [f32; 4]| -> Vec<CandidateStats> {
            [0u32, 90, 180, 270]
                .into_iter()
                .map(|deg| CandidateStats {
                    deg,
                    classifier: conf[(deg / 90) as usize],
                    ..Default::default()
                })
                .collect()
        };
        // Faceless flat landscape: classifier fills in the abstention when confident.
        assert_eq!(decide(&with_conf([0.02, 0.02, 0.01, 0.95])), 270);
        assert_eq!(decide(&with_conf([0.02, 0.95, 0.02, 0.01])), 90);
        // Below the confidence floor -> abstain.
        assert_eq!(decide(&with_conf([0.02, 0.02, 0.81, 0.15])), 0);
        // Stage 1/2 clear winners keep priority over the classifier.
        let mut cands = with_conf([0.0, 0.95, 0.0, 0.05]);
        cands[2].lum_up = 0.4;
        cands[0].lum_up = -0.4;
        assert_eq!(decide(&cands), 180);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn bundled_classifier_loads_and_returns_probabilities() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 240, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        }));
        let probs = classifier::classify_probs(&img).expect("bundled model should run");
        assert!(probs.iter().all(|p| p.is_finite() && *p >= 0.0 && *p <= 1.0));
        let sum: f32 = probs.iter().sum();
        assert!((sum - 1.0).abs() < 0.05, "probabilities should sum to ~1, got {sum}");
        let mapped = classifier::correction_probs(&[0.1, 0.2, 0.3, 0.4]).unwrap();
        assert_eq!(mapped, [0.1, 0.4, 0.3, 0.2]);
    }

    #[cfg(target_os = "macos")]
    #[cfg(target_arch = "aarch64")]
    #[test]
    #[ignore] // FFL_STAGE3_BENCH_LIST lines of "path<TAB>expected_cw_deg"
    fn bench_stage3_archive() {
        let list = std::env::var("FFL_STAGE3_BENCH_LIST").expect("set FFL_STAGE3_BENCH_LIST");
        let mut total = 0usize;
        let mut base_decided = 0usize;
        let mut base_correct = 0usize;
        let mut base_abstain = Vec::new();
        for line in std::fs::read_to_string(&list).unwrap().lines() {
            let Some((path, gt)) = line.split_once('\t') else { continue };
            let gt: u32 = gt.trim().parse().unwrap();
            let img = crate::codec::open(std::path::Path::new(path)).unwrap();
            let cands = vision::analyze(&img);
            let base = decide(&cands);
            let probs = classifier::classify_probs(&img).expect("classifier");
            total += 1;
            if base != 0 {
                base_decided += 1;
                if base == gt { base_correct += 1; }
            } else {
                base_abstain.push((path.to_string(), gt, probs));
            }
        }
        println!("total={total} base_decided={base_decided} base_correct={base_correct} base_abstained={}", base_abstain.len());
        for threshold in [0.5f32, 0.7, 0.8, 0.85, 0.9, 0.95, 0.98, 0.99] {
            let mut rotated = 0usize;
            let mut correct = 0usize;
            let mut wrong = 0usize;
            let mut false_upright = 0usize;
            for (_, gt, probs) in &base_abstain {
                let mut ranked: Vec<(u32, f32)> = [0u32, 90, 180, 270]
                    .into_iter()
                    .enumerate()
                    .map(|(i, deg)| (deg, probs[i]))
                    .collect();
                ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                let (pred, conf) = ranked[0];
                if conf >= threshold && pred != 0 {
                    rotated += 1;
                    if pred == *gt { correct += 1; } else { wrong += 1; }
                    if *gt == 0 { false_upright += 1; }
                }
            }
            println!("threshold={threshold:.2} stage3_rotated={rotated} correct={correct} wrong={wrong} false_rotations_of_upright={false_upright}");
        }
        for (path, gt, probs) in &base_abstain {
            let mut ranked: Vec<(u32, f32)> = [0u32, 90, 180, 270]
                .into_iter()
                .enumerate()
                .map(|(i, deg)| (deg, probs[i]))
                .collect();
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            let (pred, conf) = ranked[0];
            if conf >= 0.9 && pred != 0 {
                println!("stage3 path={} gt={} pred={} conf={:.3} probs={:?}", path.rsplit('/').next().unwrap(), gt, pred, conf, probs);
            }
        }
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

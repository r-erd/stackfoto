// Post-scan page processing: software auto-crop, blank-back detection,
// tonal auto-enhance, EXIF date/camera, file date.
use crate::{codec, crop::find_crop_at_dpi, red_eye, restore, rotate};
#[cfg(test)]
use crate::crop::find_crop;
use image::DynamicImage;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone)]
pub struct PageOpts {
    pub auto_crop: bool,
    pub auto_enhance: bool,
    pub advanced_color_restoration: bool,
    pub red_eye: bool,
    pub auto_rotate: bool,
    /// "auto" (face voting + brightness heuristic) or fixed CW degrees ("0"|"90"|"180"|"270")
    pub auto_rotate_mode: String,
    /// "auto" moves blank backs aside, "always" saves every back, "never" omits encoded backs
    pub back_mode: String,
    pub retain_raw: bool,
    pub keep_original: bool,
    pub dpi: u32,
    /// final file format ("jpeg" | "png" | "heic"); the scan itself arrives as raw PNM
    pub format: String,
    pub year: String,
    pub month: String,
    pub topic: String,
    pub camera: String,
}

pub struct ProcessResult {
    pub kept: bool,
    pub note: Option<String>,
    /// where the processed page landed (differs from input when originals are kept)
    pub out_path: Option<std::path::PathBuf>,
    pub crop_warning: Option<CropWarning>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Largest crop inside `crop` matching the batch's common aspect ratio, keeping
/// the current frame's orientation and staying centered on its existing box.
pub fn suggested_ratio_crop(crop: CropRect, expected_ratio: f64) -> Option<CropRect> {
    if !expected_ratio.is_finite()
        || expected_ratio <= 0.0
        || crop.width < 20
        || crop.height < 20
    {
        return None;
    }
    let expected = expected_ratio.max(1.0);
    let target_ratio = if crop.width >= crop.height {
        expected
    } else {
        1.0 / expected
    };
    let current_ratio = crop.width as f64 / crop.height as f64;
    let (width, height) = if current_ratio > target_ratio {
        let width = (crop.height as f64 * target_ratio).round() as u32;
        (width.min(crop.width), crop.height)
    } else if current_ratio < target_ratio {
        let height = (crop.width as f64 / target_ratio).round() as u32;
        (crop.width, height.min(crop.height))
    } else {
        (crop.width, crop.height)
    };
    if width < 20 || height < 20 {
        return None;
    }
    Some(CropRect {
        x: crop.x + (crop.width - width) / 2,
        y: crop.y + (crop.height - height) / 2,
        width,
        height,
    })
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CropWarningReason {
    #[default]
    AspectRatio,
    NoCrop,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct CropWarning {
    pub actual_ratio: f64,
    pub expected_ratio: f64,
    #[serde(default)]
    pub reason: CropWarningReason,
}

impl CropWarning {
    fn no_crop(width: u32, height: u32) -> Self {
        let ratio = width.max(height) as f64 / width.min(height).max(1) as f64;
        Self { actual_ratio: ratio, expected_ratio: ratio, reason: CropWarningReason::NoCrop }
    }
}

#[derive(Default)]
pub struct CropAspects {
    ratios: Mutex<Vec<f64>>,
}

impl CropAspects {
    pub fn observe(&self, width: u32, height: u32) -> Option<CropWarning> {
        if width == 0 || height == 0 {
            return None;
        }
        let ratio = width.max(height) as f64 / width.min(height) as f64;
        let mut ratios = self.ratios.lock().unwrap();
        let warning = if ratios.len() >= 3 {
            let mut sorted = ratios.clone();
            sorted.sort_by(f64::total_cmp);
            let expected_ratio = sorted[sorted.len() / 2];
            ((ratio > expected_ratio * 1.15 || ratio < expected_ratio / 1.15)
                && expected_ratio > 0.0)
                .then_some(CropWarning {
                    actual_ratio: ratio,
                    expected_ratio,
                    reason: CropWarningReason::AspectRatio,
                })
        } else {
            None
        };
        ratios.push(ratio);
        warning
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CropReviewManifest {
    pub warning: CropWarning,
    pub crop: CropRect,
    pub source_width: u32,
    pub source_height: u32,
}

fn rotate_crop(
    (x, y, width, height): (u32, u32, u32, u32),
    degrees: u32,
    source_width: u32,
    source_height: u32,
) -> (u32, u32, u32, u32) {
    match degrees {
        90 => (source_height - y - height, x, height, width),
        180 => (source_width - x - width, source_height - y - height, width, height),
        270 => (y, source_width - x - width, height, width),
        _ => (x, y, width, height),
    }
}

#[derive(Clone, Copy, Default)]
struct ProcessingFlags {
    enhanced: bool,
    restored: bool,
    red_eye: bool,
}

fn finish_raw(path: &Path, is_pnm: bool, retain: bool) -> Option<String> {
    if !is_pnm {
        return None;
    }
    if !retain {
        let _ = fs::remove_file(path);
        return None;
    }
    let dir = path.parent().unwrap_or(Path::new(".")).join(".raw");
    if let Err(e) = fs::create_dir_all(&dir) {
        return Some(format!("raw retention failed: {e}"));
    }
    let dest = dir.join(path.file_name().unwrap());
    match fs::rename(path, &dest) {
        Ok(()) => Some(format!("raw scan retained in {}", dir.display())),
        Err(e) => Some(format!("raw retention failed: {e}")),
    }
}

// 1600px preview cache next to the scans (<session>/.previews/<stem>.jpg) so the
// preview modal never has to re-decode a 47 MP original
pub fn preview_path_for(out: &Path) -> PathBuf {
    let stem = out.file_stem().unwrap().to_string_lossy();
    out.parent()
        .unwrap_or(Path::new("."))
        .join(".previews")
        .join(format!("{stem}.jpg"))
}

pub fn write_preview(img: &DynamicImage, out: &Path) {
    let dest = preview_path_for(out);
    if fs::create_dir_all(dest.parent().unwrap()).is_err() {
        return;
    }
    if let Ok(mut f) = fs::File::create(&dest) {
        let thumb = img.thumbnail(1600, 1600);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 85);
        let _ = thumb.write_with_encoder(enc);
    }
}

#[cfg(test)]
pub fn process_page(path: &Path, is_back: bool, opts: &PageOpts) -> ProcessResult {
    process_page_with_review(path, is_back, opts, None)
}

pub fn process_page_with_review(
    path: &Path,
    is_back: bool,
    opts: &PageOpts,
    aspects: Option<&CropAspects>,
) -> ProcessResult {
    let mut note: Vec<String> = Vec::new();

    let mut img = match codec::open(path) {
        Ok(i) => i,
        Err(e) => {
            return ProcessResult {
                kept: true,
                note: Some(format!("decode failed: {e}")),
                out_path: None,
                crop_warning: None,
            }
        }
    };

    // scans arrive as raw PNM (intermediate, deleted at the end); anything
    // else (tests, robustness) is processed in place
    let is_pnm = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "pnm" | "pbm" | "pgm" | "ppm" | "pam"))
        .unwrap_or(false);
    let ext = codec::extension(&opts.format);
    let plain = path.with_extension(ext);

    // HEIC uses a quality-100 JPEG intermediate to carry our EXIF/XMP into macOS ImageIO.
    let encode = |img: &DynamicImage, flags: ProcessingFlags| -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        match opts.format.as_str() {
            "jpeg" | "heic" | "heif" => {
                let quality = if opts.format == "jpeg" { 90 } else { 100 };
                let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
                img.write_with_encoder(enc).map_err(|e| e.to_string())?;
                patch_jfif_density(&mut bytes, opts.dpi);
                embed_exif(&mut bytes, opts);
                embed_xmp(&mut bytes, is_back, flags, opts);
                if opts.format != "jpeg" {
                    bytes = codec::encode_heic(bytes, 90)?;
                }
            }
            _ => {
                img.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(bytes)
    };

    // Back retention is independent of raw retention. Auto keeps a viewable copy
    // of rejected blank backs in _backs; Never writes no encoded back at all.
    if is_back && (opts.back_mode == "never" || (opts.back_mode != "always" && is_blank(&img))) {
        let auto_blank = opts.back_mode != "always";
        if auto_blank {
            match encode(&img, ProcessingFlags::default()) {
                Ok(bytes) => {
                    if fs::write(&plain, &bytes).is_ok() {
                        set_file_date(&plain, &opts.year, &opts.month);
                        match move_aside(&plain) {
                            Ok(dest) => note.push(format!("blank back moved to {}", dest.display())),
                            Err(e) => note.push(format!("blank back kept (move failed: {e})")),
                        }
                    }
                }
                Err(e) => note.push(format!("blank back encode failed: {e}")),
            }
        }
        if let Some(raw_note) = finish_raw(path, is_pnm, opts.retain_raw) {
            note.push(raw_note);
        }
        return ProcessResult {
            kept: false,
            note: if note.is_empty() { None } else { Some(note.join("; ")) },
            out_path: None,
                crop_warning: None,
        };
    }

    // Feedshot's detector expects the raw ADF orientation, with the white tail below the photo.
    let detected_crop = if opts.auto_crop && !is_back {
        find_crop_at_dpi(&img, opts.dpi)
    } else {
        None
    };
    let mut review_plan = None;
    if opts.auto_crop && !is_back {
        match detected_crop {
            Some((x, y, w, h)) => {
                if let Some(warning) = aspects.and_then(|aspects| aspects.observe(w, h)) {
                    review_plan = Some((
                        Some(img.clone()),
                        CropRect { x, y, width: w, height: h },
                        warning,
                    ));
                }
            }
            None => {
                if let Some(aspects) = aspects {
                    aspects.observe(img.width(), img.height());
                    let crop = CropRect { x: 0, y: 0, width: img.width(), height: img.height() };
                    review_plan = Some((None, crop, CropWarning::no_crop(crop.width, crop.height)));
                }
            }
        }
    }

    if let Some((x, y, w, h)) = detected_crop.filter(|_| opts.auto_crop && !is_back) {
        let (ow, oh) = (img.width(), img.height());
        img = img.crop_imm(x, y, w, h);
        note.push(format!("cropped {ow}x{oh} -> {w}x{h}"));
    }

    // Face voting and the luminance fallback work better without the large white
    // ADF border. Rotate pixels once here; EXIF Orientation stays 1.
    let rotate_deg = if opts.auto_rotate && !is_back {
        rotate::auto_rotation_cw(&img, &opts.auto_rotate_mode)
    } else {
        0
    };
    if rotate_deg != 0 {
        note.push(format!("rotated {rotate_deg}° CW"));
        img = rotate::rotate_cw(&img, rotate_deg);
    }

    let pending_review = review_plan.map(|(source, crop, warning)| {
        if let Some(source) = source {
            let (source_width, source_height) = (source.width(), source.height());
            let (x, y, width, height) = rotate_crop(
                (crop.x, crop.y, crop.width, crop.height),
                rotate_deg,
                source_width,
                source_height,
            );
            (
                rotate::rotate_cw(&source, rotate_deg),
                CropRect { x, y, width, height },
                warning,
            )
        } else {
            (img.clone(), crop, warning)
        }
    });

    let unprocessed = (!is_back && opts.keep_original).then(|| img.clone());
    let (processed, flags) = apply_color_processing(img, is_back, opts);
    img = processed;
    if flags.restored {
        note.push("advanced color restored".into());
    }
    if flags.red_eye {
        note.push("red-eye corrected".into());
    }
    let processing_applied = flags.enhanced || flags.restored || flags.red_eye;

    // Unprocessed-color copy (cropped and rotated) at the plain name.
    // It is encoded before any optional color processing, so retain that image first.
    let keep_orig = opts.keep_original && processing_applied && !is_back;
    if keep_orig {
        match encode(unprocessed.as_ref().unwrap(), ProcessingFlags::default()) {
            Ok(bytes) => {
                if let Err(e) = fs::write(&plain, &bytes) {
                    note.push(format!("unprocessed copy write failed: {e}"));
                } else {
                    set_file_date(&plain, &opts.year, &opts.month);
                }
            }
            Err(e) => note.push(format!("unprocessed copy encode failed: {e}")),
        }
    }

    // processed version: _a suffix when the original is kept (photo sides only)
    let out_path = if keep_orig {
        let stem = plain.file_stem().unwrap().to_string_lossy();
        plain.with_file_name(format!("{stem}_a.{ext}"))
    } else {
        plain.clone()
    };

    let bytes = match encode(&img, flags) {
        Ok(bytes) => bytes,
        Err(e) => {
            return ProcessResult {
                kept: true,
                note: Some(format!("re-encode failed, original kept: {e}")),
                out_path: None,
                crop_warning: None,
            };
        }
    };
    if let Err(e) = fs::write(&out_path, &bytes) {
        return ProcessResult {
            kept: true,
            note: Some(format!("write failed, original kept: {e}")),
            out_path: None,
                crop_warning: None,
        };
    }
    set_file_date(&out_path, &opts.year, &opts.month);
    write_preview(&img, &out_path);

    let mut crop_warning = None;
    if let Some((source, crop, warning)) = pending_review {
        match save_crop_review(
            &plain,
            &out_path,
            keep_orig,
            processing_applied,
            source,
            crop,
            warning,
            opts,
        ) {
            Ok(()) => crop_warning = Some(warning),
            Err(e) => note.push(format!("crop review unavailable: {e}")),
        }
    }

    if let Some(raw_note) = finish_raw(path, is_pnm, opts.retain_raw) {
        note.push(raw_note);
    }

    ProcessResult {
        kept: true,
        note: if note.is_empty() { None } else { Some(note.join("; ")) },
        out_path: Some(out_path),
        crop_warning,
    }
}

fn apply_color_processing(
    mut img: DynamicImage,
    is_back: bool,
    opts: &PageOpts,
) -> (DynamicImage, ProcessingFlags) {
    let mut flags = ProcessingFlags::default();
    if opts.auto_enhance && !is_back {
        if let Some(processed) = enhance(&img) {
            img = processed;
            flags.enhanced = true;
        }
    }
    if opts.advanced_color_restoration && !is_back {
        if let Some(processed) = restore::restore_colors(&img) {
            img = processed;
            flags.restored = true;
        }
    }
    if opts.red_eye && !is_back {
        if let Some(processed) = red_eye::correct_red_eye(&img, opts.dpi) {
            img = processed;
            flags.red_eye = true;
        }
    }
    (img, flags)
}

fn review_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or(Path::new(".")).join(".crop-review")
}

fn review_base_stem(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    stem.strip_suffix("_a").unwrap_or(&stem).to_string()
}

fn review_manifest_path(path: &Path) -> PathBuf {
    review_dir(path).join(format!("{}.json", review_base_stem(path)))
}

pub fn review_source_path(path: &Path) -> PathBuf {
    review_dir(path).join(format!(
        "{}.png",
        path.file_stem().unwrap_or_default().to_string_lossy()
    ))
}

#[allow(clippy::too_many_arguments)]
fn save_crop_review(
    plain: &Path,
    out: &Path,
    keep_original: bool,
    processing_applied: bool,
    source: DynamicImage,
    crop: CropRect,
    warning: CropWarning,
    opts: &PageOpts,
) -> Result<(), String> {
    let dir = review_dir(out);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if keep_original {
        source.save(review_source_path(plain)).map_err(|e| e.to_string())?;
    }
    let processed = if processing_applied {
        apply_color_processing(source, false, opts).0
    } else {
        source
    };
    processed.save(review_source_path(out)).map_err(|e| e.to_string())?;
    let manifest = CropReviewManifest {
        warning,
        crop,
        source_width: processed.width(),
        source_height: processed.height(),
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(review_manifest_path(out), json).map_err(|e| e.to_string())
}

pub fn load_crop_review(path: &Path) -> Result<CropReviewManifest, String> {
    let bytes = fs::read(review_manifest_path(path)).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub fn crop_warning_for(path: &Path) -> Option<CropWarning> {
    load_crop_review(path).ok().map(|review| review.warning)
}

pub fn clear_crop_review(path: &Path) {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
    let original = if let Some(base) = stem.strip_suffix("_a") {
        path.with_file_name(format!("{base}.{ext}"))
    } else {
        path.to_path_buf()
    };
    let enhanced = path.with_file_name(format!(
        "{}_a.{ext}",
        stem.strip_suffix("_a").unwrap_or(&stem)
    ));
    for output in [original, enhanced] {
        let _ = fs::remove_file(review_source_path(&output));
    }
    let _ = fs::remove_file(review_manifest_path(path));
    let dir = review_dir(path);
    if fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none()) {
        let _ = fs::remove_dir(dir);
    }
}

// ---- blank detection ----

pub struct BlankStats {
    pub mean: f64,
    pub dark_frac: f64,
    pub edge_frac: f64,
}

// Tuned on a real FF-680W scan of a Fujifilm-branded photo back
// (mean 249, dark_frac 0.009, edge_frac 0.009 — branding must count as blank).
// Skipped backs are moved to _backs/, never deleted, so false positives
// are recoverable; erring toward skipping is intentional.
pub fn blank_stats(img: &DynamicImage) -> BlankStats {
    let small = img.resize(256, 256, image::imageops::FilterType::Triangle).to_luma8();
    let (w, h) = small.dimensions();
    let n = (w * h) as f64;
    let mut sum = 0f64;
    let mut dark = 0u64;
    let mut edges = 0u64;
    for y in 0..h {
        for x in 0..w {
            let v = small.get_pixel(x, y)[0];
            sum += v as f64;
            if v < 180 {
                dark += 1;
            }
            if x + 1 < w {
                let b = small.get_pixel(x + 1, y)[0] as i32;
                if (v as i32 - b).abs() > 48 {
                    edges += 1;
                }
            }
        }
    }
    BlankStats {
        mean: sum / n,
        dark_frac: dark as f64 / n,
        edge_frac: edges as f64 / n,
    }
}

pub fn is_blank(img: &DynamicImage) -> bool {
    let s = blank_stats(img);
    s.mean > 230.0 && s.dark_frac < 0.02 && s.edge_frac < 0.015
}

fn move_aside(path: &Path) -> std::io::Result<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new(".")).join("_backs");
    fs::create_dir_all(&dir)?;
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    let mut dest = dir.join(&name);
    for i in 2.. {
        if !dest.exists() {
            break;
        }
        let stem = path.file_stem().unwrap().to_string_lossy();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        dest = dir.join(format!("{stem}-{i}.{ext}"));
    }
    fs::rename(path, &dest)?;
    Ok(dest)
}

// ---- software auto-crop ----

// ---- tonal auto-enhance ----

// Lift SANE's crushed midtones with an anchored gamma curve. A shared factor
// preserves each pixel's channel ratios instead of shifting its hue.
pub fn enhance(img: &DynamicImage) -> Option<DynamicImage> {
    let mut rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut hist = [0u64; 256];
    let step = ((w.max(h) / 512).max(1)) as usize;
    let mut total = 0u64;
    for y in (0..h).step_by(step) {
        for x in (0..w).step_by(step) {
            let p = rgb.get_pixel(x, y);
            let l = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as usize;
            hist[l.min(255)] += 1;
            total += 1;
        }
    }
    let lo = percentile(&hist, total, 0.01);
    let hi = percentile(&hist, total, 0.99);
    if hi <= lo + 8 {
        return None;
    }

    let curve: [u8; 256] = std::array::from_fn(|i| {
        let v = i as f32 / 255.0;
        (255.0 * v.powf(0.86)).round() as u8
    });
    let mut changed = false;
    for p in rgb.pixels_mut() {
        let luma = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8;
        let mapped = curve[luma as usize];
        if mapped == luma {
            continue;
        }
        changed = true;
        if luma > 0 {
            let factor = mapped as f32 / luma as f32;
            for c in 0..3 {
                p[c] = (p[c] as f32 * factor).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    changed.then_some(DynamicImage::ImageRgb8(rgb))
}

fn percentile(hist: &[u64; 256], total: u64, q: f64) -> u32 {
    let want = (total as f64 * q) as u64;
    let mut acc = 0u64;
    for (i, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= want {
            return i as u32;
        }
    }
    255
}

// ---- EXIF + XMP + file date ----

// scanimage writes no meaningful JFIF density; patch APP0 so the file
// carries its true dpi (Epson's own files do the same)
fn patch_jfif_density(jpeg: &mut [u8], dpi: u32) {
    // FF D8 FF E0 <len:2> "JFIF\0" <ver:2> <units:1> <xd:2> <yd:2>
    if jpeg.len() < 16 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return;
    }
    if jpeg[2] == 0xFF && jpeg[3] == 0xE0 && &jpeg[6..11] == b"JFIF\0" {
        jpeg[13] = 1; // units = dpi
        jpeg[14..16].copy_from_slice(&(dpi as u16).to_be_bytes());
        jpeg[16..18].copy_from_slice(&(dpi as u16).to_be_bytes());
    }
}

fn embed_exif(jpeg: &mut Vec<u8>, opts: &PageOpts) {
    use exif::{experimental::Writer, Field, In, Tag, Value};

    let mut fields: Vec<Field> = vec![Field {
        tag: Tag::Orientation,
        ifd_num: In::PRIMARY,
        value: Value::Short(vec![1]),
    }];
    let date_str = valid_date(&opts.year, &opts.month);
    if let Some(d) = &date_str {
        fields.push(Field {
            tag: Tag::DateTime,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![d.clone().into_bytes()]),
        });
        fields.push(Field {
            tag: Tag::DateTimeOriginal,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![d.clone().into_bytes()]),
        });
        fields.push(Field {
            tag: Tag::DateTimeDigitized, // exiftool shows this as "Create Date"
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![d.clone().into_bytes()]),
        });
    }
    fields.push(Field {
        tag: Tag::XResolution,
        ifd_num: In::PRIMARY,
        value: Value::Rational(vec![(opts.dpi, 1).into()]),
    });
    fields.push(Field {
        tag: Tag::YResolution,
        ifd_num: In::PRIMARY,
        value: Value::Rational(vec![(opts.dpi, 1).into()]),
    });
    fields.push(Field {
        tag: Tag::ResolutionUnit,
        ifd_num: In::PRIMARY,
        value: Value::Short(vec![2]), // inches
    });
    if !opts.topic.trim().is_empty() {
        fields.push(Field {
            tag: Tag::ImageDescription,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![opts.topic.trim().as_bytes().to_vec()]),
        });
    }
    if !opts.camera.trim().is_empty() {
        fields.push(Field {
            tag: Tag::Model,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![opts.camera.trim().as_bytes().to_vec()]),
        });
    }
    fields.push(Field {
        tag: Tag::Software,
        ifd_num: In::PRIMARY,
        value: Value::Ascii(vec![b"StackFoto".to_vec()]),
    });

    let mut writer = Writer::new();
    for f in &fields {
        writer.push_field(f);
    }
    let mut tiff = Cursor::new(Vec::new());
    if writer.write(&mut tiff, false).is_err() {
        return;
    }
    let tiff = tiff.into_inner();

    let mut app1 = vec![0xFF, 0xE1];
    let len = (2 + 6 + tiff.len()) as u16;
    app1.extend_from_slice(&len.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);

    if jpeg.len() > 2 && jpeg[0] == 0xFF && jpeg[1] == 0xD8 {
        jpeg.splice(2..2, app1);
    }
}

// Mimics the XMP packet Epson FastFoto writes (namespace http://fastfoto.com/1.0/)
fn embed_xmp(jpeg: &mut Vec<u8>, is_back: bool, flags: ProcessingFlags, opts: &PageOpts) {
    let tf = |b: bool| if b { "True" } else { "False" };
    let create_date = match valid_date(&opts.year, &opts.month) {
        // "2021:08:01 12:00:00" -> "2021-08-01T12:00:00"
        Some(d) => format!(" xmp:CreateDate=\"{}T{}\"", &d[..10].replace(':', "-"), &d[11..]),
        None => String::new(),
    };
    let packet = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?> \
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"XMP Core 6.0.0\"> \
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"> \
         <rdf:Description rdf:about=\"\" \
         xmlns:ff=\"http://fastfoto.com/1.0/\" \
         xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" \
         ff:ColorRestoration=\"{}\" ff:Backside=\"{}\" ff:RedEyeCorrection=\"{}\" \
         ff:AutoEnhancement=\"{}\" tiff:Orientation=\"1\"{}/> \
         </rdf:RDF> </x:xmpmeta> <?xpacket end=\"w\"?>",
        tf(flags.restored),
        tf(is_back),
        tf(flags.red_eye),
        tf(flags.enhanced),
        create_date
    );

    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let mut app1 = vec![0xFF, 0xE1];
    let len = (2 + header.len() + packet.len()) as u16;
    app1.extend_from_slice(&len.to_be_bytes());
    app1.extend_from_slice(header);
    app1.extend_from_slice(packet.as_bytes());

    if jpeg.len() > 2 && jpeg[0] == 0xFF && jpeg[1] == 0xD8 {
        jpeg.splice(2..2, app1);
    }
}

fn valid_date(year: &str, month: &str) -> Option<String> {
    let y = year.trim();
    if y.len() != 4 || !y.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let m = month.trim();
    let m = if m.is_empty() { "01".to_string() } else { format!("{:0>2}", m) };
    Some(format!("{y}:{m}:01 12:00:00"))
}

fn set_file_date(path: &Path, year: &str, month: &str) {
    let y: i32 = match year.trim().parse() {
        Ok(v) => v,
        Err(_) => return,
    };
    let m: u32 = month.trim().parse().unwrap_or(1);
    if let Some(d) = chrono::NaiveDate::from_ymd_opt(y, m.clamp(1, 12), 1) {
        let dt = d.and_hms_opt(12, 0, 0).unwrap();
        if let Some(local) = dt.and_local_timezone(chrono::Local).single() {
            let _ = filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(local.timestamp(), 0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn blank_white_is_blank() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 900, Rgb([250, 250, 248])));
        assert!(is_blank(&img));
    }

    #[test]
    fn photo_content_is_not_blank() {
        let mut buf = RgbImage::new(600, 900);
        for (x, y, p) in buf.enumerate_pixels_mut() {
            let v = ((x * 7 + y * 13) % 256) as u8;
            *p = Rgb([v, 255 - v, (x % 200) as u8]);
        }
        assert!(!is_blank(&DynamicImage::ImageRgb8(buf)));
    }

    #[test]
    fn crop_keeps_already_tight_photo_with_flat_sky() {
        let buf = RgbImage::from_fn(800, 600, |x, y| {
            if y < 100 {
                Rgb([240, 245, 248])
            } else {
                let v = 40 + ((x * 3 + y * 5) % 180) as u8;
                Rgb([v, v / 2, 255 - v])
            }
        });
        assert_eq!(find_crop(&DynamicImage::ImageRgb8(buf)), None);
    }

    #[test]
    fn crop_ignores_flat_scanner_bands() {
        let mut buf = RgbImage::from_pixel(1000, 800, Rgb([205, 205, 205]));
        for y in 55..90 {
            for x in 0..1000 {
                buf.put_pixel(x, y, Rgb([245, 245, 245]));
            }
        }
        for y in 150..650 {
            for x in 180..820 {
                buf.put_pixel(x, y, Rgb([242, 242, 242]));
            }
        }
        for y in 162..638 {
            for x in 192..808 {
                let v = 45 + ((x * 3 + y * 5) % 180) as u8;
                buf.put_pixel(x, y, Rgb([v, v / 2, 255 - v]));
            }
        }
        let (x, y, w, h) = find_crop_at_dpi(&DynamicImage::ImageRgb8(buf), 125).unwrap();
        assert!(x >= 175 && x <= 200, "left edge was {x}");
        assert!(y >= 145 && y <= 170, "top edge was {y}");
        assert!(x + w >= 805 && x + w <= 825, "right edge was {}", x + w);
        assert!(y + h >= 635 && y + h <= 655, "bottom edge was {}", y + h);
    }

    #[test]
    fn crop_abstains_when_smooth_sky_makes_the_format_implausible() {
        let mut buf = RgbImage::from_pixel(1000, 800, Rgb([205, 205, 205]));
        for y in 150..650 {
            for x in 180..820 {
                let pixel = if y < 400 {
                    let t = (y - 150) as i32 / 25;
                    Rgb([(205 - t * 2) as u8, (205 + t / 3) as u8, (205 + t) as u8])
                } else {
                    let v = 45 + ((x * 3 + y * 5) % 180) as u8;
                    Rgb([v, v / 2, 255 - v])
                };
                buf.put_pixel(x, y, pixel);
            }
        }
        assert_eq!(find_crop(&DynamicImage::ImageRgb8(buf)), None);
    }

    #[test]
    fn crop_handles_shaded_borders_and_uniform_photo_touching_frame() {
        let mut buf = RgbImage::from_fn(1000, 1200, |x, _| {
            let shade = (x * 12 / 999) as u8;
            Rgb([202 - shade, 210 - shade, 219 - shade])
        });
        for y in 320..1200 {
            for x in 180..820 {
                buf.put_pixel(x, y, Rgb([35, 30, 28]));
            }
        }
        let img = DynamicImage::ImageRgb8(buf);
        let (x, y, w, h) = find_crop_at_dpi(&img, 128).unwrap();
        assert!((175..=190).contains(&x), "left edge was {x}");
        assert!((315..=330).contains(&y), "top edge was {y}");
        assert!((815..=825).contains(&(x + w)), "right edge was {}", x + w);
        assert!((1199..=1200).contains(&(y + h)), "bottom edge was {}", y + h);
    }

    #[test]
    fn crop_preserves_white_sky_in_large_overrun_scan() {
        let mut buf = RgbImage::from_pixel(862, 999, Rgb([250, 250, 248]));
        for y in 545..999 {
            for x in 0..862 {
                buf.put_pixel(x, y, Rgb([205, 211, 215]));
            }
        }
        for y in 590..999 {
            for x in 130..732 {
                let pixel = if y < 710 {
                    Rgb([248, 249, 247])
                } else {
                    let v = 35 + ((x * 3 + y * 5) % 180) as u8;
                    Rgb([v, v / 2, 255 - v])
                };
                buf.put_pixel(x, y, pixel);
            }
        }
        for y in 780..800 {
            for x in 130..732 {
                buf.put_pixel(x, y, Rgb([220, 20, 30]));
            }
        }
        for y in 590..999 {
            for x in 300..320 {
                buf.put_pixel(x, y, Rgb([20, 30, 220]));
            }
        }
        let raw = DynamicImage::ImageRgb8(image::imageops::rotate180(&buf));
        let (x, y, w, h) = find_crop_at_dpi(&raw, 100).unwrap();
        assert!((125..=140).contains(&x), "left edge was {x}");
        assert!(y <= 5, "top edge was {y}");
        assert!((725..=735).contains(&(x + w)), "right edge was {}", x + w);
        assert!((405..=415).contains(&(y + h)), "white sky was cropped to {}", y + h);
    }

    #[test]
    fn crop_rect_follows_photo_rotation() {
        let crop = (130, 590, 602, 409);
        assert_eq!(rotate_crop(crop, 90, 862, 999), (0, 130, 409, 602));
        assert_eq!(rotate_crop(crop, 180, 862, 999), (130, 0, 602, 409));
        assert_eq!(rotate_crop(crop, 270, 862, 999), (590, 130, 409, 602));
    }

    #[test]
    fn crop_aspect_warning_uses_orientation_independent_batch_reference() {
        let aspects = CropAspects::default();
        for _ in 0..3 {
            assert!(aspects.observe(2000, 3000).is_none());
        }
        assert!(aspects.observe(3000, 2000).is_none(), "rotation is not a format change");
        let warning = aspects.observe(2400, 2400).expect("square crop should be flagged");
        assert_eq!(warning.actual_ratio, 1.0);
        assert_eq!(warning.expected_ratio, 1.5);
        assert!(aspects.observe(2100, 3000).is_none(), "similar photo formats stay quiet");
    }

    #[test]
    fn enhance_lifts_midtones_and_preserves_endpoints() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(256, 20, |x, _| {
            let v = x as u8;
            Rgb([v, v, v])
        }));
        let enhanced = enhance(&img).unwrap().to_rgb8();
        assert_eq!(enhanced.get_pixel(0, 0)[0], 0);
        assert_eq!(enhanced.get_pixel(255, 0)[0], 255);
        assert!(enhanced.get_pixel(128, 0)[0] >= 138);
        assert!(enhanced.get_pixel(128, 0)[0] <= 146);
    }

    #[test]
    fn enhance_returns_none_for_a_flat_image() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, Rgb([120, 130, 140])));
        assert!(enhance(&img).is_none());
    }

    #[test]
    fn crop_none_on_uniform_image() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(800, 1200, Rgb([200, 200, 200])));
        assert_eq!(find_crop(&img), None);
    }

    #[test]
    fn jpeg_gets_jfif_exif_xmp_metadata() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_meta_test.jpg");
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 900, Rgb([120, 130, 140])));
        img.save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: false,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: false,
            dpi: 300,
            format: "jpeg".into(),
            year: "1987".into(),
            month: "6".into(),
            topic: "Sizilien".into(),
            camera: "Canon AE-1".into(),
        };
        process_page(&path, false, &opts);
        let bytes = std::fs::read(&path).unwrap();
        let jfif = bytes
            .windows(5)
            .position(|w| w == b"JFIF\0")
            .expect("JFIF APP0 present");
        assert_eq!(bytes[jfif + 7], 1, "JFIF unit = inches");
        assert_eq!(&bytes[jfif + 8..jfif + 10], &300u16.to_be_bytes(), "JFIF X density");
        assert_eq!(&bytes[jfif + 10..jfif + 12], &300u16.to_be_bytes(), "JFIF Y density");
        let hay = String::from_utf8_lossy(&bytes).into_owned();
        assert!(hay.contains("1987:06:01 12:00:00"), "EXIF date present");
        assert!(hay.contains("http://fastfoto.com/1.0/"), "XMP-ff packet present");
        assert!(hay.contains("1987-06-01T12:00:00"), "XMP CreateDate present");
    }

    #[test]
    fn pnm_intermediate_becomes_jpeg_and_is_removed() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_pnm_test.pnm");
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 900, Rgb([120, 130, 140])));
        img.save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: false,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: false,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let result = process_page(&path, false, &opts);
        assert!(result.kept);
        let out = dir.join("ffl_pnm_test.jpg");
        assert_eq!(result.out_path, Some(out.clone()));
        assert!(out.exists(), "final jpeg written");
        assert!(!path.exists(), "pnm intermediate deleted");
        let _ = std::fs::remove_file(&out);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pnm_intermediate_becomes_heic_with_metadata_and_can_be_decoded() {
        let dir = std::env::temp_dir().join(format!("ffl_heic_process_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan_0002.pnm");
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(120, 80, |x, y| {
            Rgb([(x * 2) as u8, (y * 3) as u8, 120])
        }));
        img.save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: false,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: false,
            dpi: 300,
            format: "heic".into(),
            year: "1987".into(),
            month: "6".into(),
            topic: "Sizilien".into(),
            camera: "Canon AE-1".into(),
        };
        let result = process_page(&path, false, &opts);
        assert!(result.kept, "{:?}", result.note);
        let out = dir.join("scan_0002.heic");
        assert_eq!(result.out_path, Some(out.clone()));
        assert!(!path.exists(), "pnm intermediate deleted");
        let decoded = codec::open(&out).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (120, 80));
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("1987:06:01 12:00:00"), "EXIF date present");
        assert!(text.contains("http://fastfoto.com/1.0/"), "XMP-ff packet present");
        assert!(text.contains("1987-06-01T12:00:00"), "XMP CreateDate present");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_original_writes_a_sibling() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_keep_test.jpg");
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 900, |x, y| {
            let v = 60 + ((x / 3 + y / 5) % 160) as u8;
            Rgb([v, v, v])
        }));
        img.save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: true,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let result = process_page(&path, false, &opts);
        assert!(result.kept);
        let a = dir.join("ffl_keep_test_a.jpg");
        assert_eq!(result.out_path, Some(a.clone()));
        assert!(path.exists(), "raw kept at plain name");
        assert!(a.exists(), "processed written as _a");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&a);
    }

    #[test]
    fn fixed_auto_rotate_rotates_photo_pixels_and_leaves_backs() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_autorot_test.pnm");
        let mut buf = RgbImage::new(600, 400);
        for y in 0..400u32 {
            for x in 0..600u32 {
                let v = if y < 50 { 255 } else { 30 };
                *buf.get_pixel_mut(x, y) = Rgb([v, v, v]);
            }
        }
        DynamicImage::ImageRgb8(buf).save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: true,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: true,
            auto_rotate_mode: "90".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let res = process_page(&path, false, &opts);
        let out = res.out_path.unwrap();
        let processed = image::open(&out).unwrap();
        assert_eq!((processed.width(), processed.height()), (400, 600));
        let raw = image::open(path.with_extension("jpg")).unwrap();
        assert_eq!((raw.width(), raw.height()), (400, 600), "plain also upright");
        let bytes = std::fs::read(&out).unwrap();
        let ex = exif::Reader::new().read_from_container(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(
            ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .unwrap()
                .value
                .get_uint(0),
            Some(1)
        );
        assert!(res.note.unwrap().contains("rotated 90° CW"));

        let back_path = dir.join("ffl_autorot_back.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 400, Rgb([120, 130, 140])))
            .save(&back_path)
            .unwrap();
        let res_b = process_page(&back_path, true, &opts);
        let b_img = image::open(res_b.out_path.unwrap()).unwrap();
        assert_eq!((b_img.width(), b_img.height()), (600, 400), "backs not rotated");

        for f in [
            path.with_extension("jpg"),
            dir.join("ffl_autorot_test_a.jpg"),
            dir.join("ffl_autorot_back.jpg"),
            out,
        ] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn keep_original_is_cropped_but_not_color_enhanced() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_crop_orig_test.pnm");
        let mut buf = RgbImage::from_pixel(600, 800, Rgb([202, 210, 219]));
        for y in 120..680u32 {
            for x in 80..520u32 {
                let v = 100 + (((x - 80) + (y - 120) * 2) % 51) as u8;
                *buf.get_pixel_mut(x, y) = Rgb([v, v, v]);
            }
        }
        DynamicImage::ImageRgb8(buf).save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: true,
            auto_enhance: true,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 110,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let res = process_page(&path, false, &opts);
        let a_path = res.out_path.unwrap();
        let plain_path = path.with_extension("jpg");
        let orig = image::open(&plain_path).unwrap();
        let enh = image::open(&a_path).unwrap();
        assert_eq!((orig.width(), orig.height()), (enh.width(), enh.height()), "same crop");
        assert!(orig.width() < 500 && orig.height() < 700, "background margins trimmed");

        let mean = |img: &DynamicImage| -> f64 {
            let g = img.to_luma8();
            g.pixels().map(|p| p[0] as f64).sum::<f64>() / g.len() as f64
        };
        assert!(mean(&enh) > mean(&orig) + 10.0, "enhanced copy lifts midtones");

        let orig_bytes = String::from_utf8_lossy(&std::fs::read(&plain_path).unwrap()).into_owned();
        let enh_bytes = String::from_utf8_lossy(&std::fs::read(&a_path).unwrap()).into_owned();
        assert!(orig_bytes.contains("ff:AutoEnhancement=\"False\""));
        assert!(enh_bytes.contains("ff:AutoEnhancement=\"True\""));

        let _ = std::fs::remove_file(&plain_path);
        let _ = std::fs::remove_file(&a_path);
    }

    #[test]
    #[ignore]
    fn real_world_crop_batch() {
        let input = std::env::var("FFL_CROP_DIR").expect("set FFL_CROP_DIR");
        let output = std::env::var("FFL_CROP_OUT")
            .unwrap_or_else(|_| "/tmp/ffl-crop-regression".into());
        std::fs::create_dir_all(&output).unwrap();
        let mut paths: Vec<PathBuf> = std::fs::read_dir(input)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                p.extension().and_then(|s| s.to_str()) == Some("jpg")
                    && !stem.ends_with("_a")
                    && !stem.ends_with("_b")
            })
            .collect();
        paths.sort();
        assert_eq!(paths.len(), 33, "benchmark batch changed");
        let mut full_window = 0;
        for path in paths {
            let img = image::open(&path).unwrap();
            let stem = path.file_stem().unwrap().to_string_lossy();
            let crop = find_crop_at_dpi(&img, 600);
            if matches!((img.width(), img.height()), (5096, 5906) | (5906, 5096)) {
                full_window += 1;
                let (_, _, w, h) = crop.unwrap_or_else(|| panic!("{stem} still has scanner borders"));
                let (long, short) = (w.max(h), w.min(h));
                assert!((3500..=3700).contains(&long), "{stem} long side was {long}");
                assert!((2350..=2520).contains(&short), "{stem} short side was {short}");
            } else {
                assert!(crop.is_none(), "{stem} was already tightly cropped");
            }
            let (x, y, w, h) = crop.unwrap_or((0, 0, img.width(), img.height()));
            println!("{stem}: {}x{} -> {x},{y} {w}x{h}", img.width(), img.height());
            img.crop_imm(x, y, w, h)
                .thumbnail(900, 900)
                .save(format!("{output}/{stem}_crop.jpg"))
                .unwrap();
        }
        assert_eq!(full_window, 33, "expected all 33 source scans to have scanner borders");
    }

    #[test]
    #[ignore]
    fn real_world_tight_photo_benchmark() {
        fn collect(dir: &Path, paths: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, paths);
                } else {
                    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                    if path.extension().and_then(|s| s.to_str()) == Some("jpg")
                        && !stem.ends_with("_a") && !stem.ends_with("_b")
                    {
                        paths.push(path);
                    }
                }
            }
        }

        let input = std::env::var("FFL_TIGHT_CROP_DIR").expect("set FFL_TIGHT_CROP_DIR");
        let mut paths = Vec::new();
        collect(Path::new(&input), &mut paths);
        paths.sort();
        assert!(!paths.is_empty());
        for path in &paths {
            let img = image::open(path).unwrap();
            assert_eq!(find_crop_at_dpi(&img, 600), None, "{} was already tightly cropped", path.display());
        }
        println!("{} already-cropped photos left untouched", paths.len());
    }

    #[test]
    #[ignore]
    fn reference_processing_batch() {
        let input = std::env::var("FFL_REFERENCE_DIR").expect("set FFL_REFERENCE_DIR");
        let output = std::env::var("FFL_REFERENCE_OUT")
            .unwrap_or_else(|_| "/tmp/ffl-reference-regression".into());
        std::fs::create_dir_all(&output).unwrap();
        let mut paths: Vec<PathBuf> = std::fs::read_dir(input)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                p.extension().and_then(|s| s.to_str()) == Some("jpg")
                    && !stem.ends_with("_a")
                    && !stem.ends_with("_b")
            })
            .collect();
        paths.sort();

        fn stats(img: &DynamicImage) -> (u8, u8, u8, f64) {
            let gray = img.to_luma8();
            let mut hist = [0u64; 256];
            let mut sum = 0.0;
            let mut sum_sq = 0.0;
            for p in gray.pixels() {
                hist[p[0] as usize] += 1;
                sum += p[0] as f64;
                sum_sq += (p[0] as f64).powi(2);
            }
            let total = gray.len() as u64;
            let percentile = |q| {
                let want = (total as f64 * q) as u64;
                let mut acc = 0;
                for (i, &n) in hist.iter().enumerate() {
                    acc += n;
                    if acc >= want {
                        return i as u8;
                    }
                }
                255
            };
            let n = total as f64;
            let stddev = (sum_sq / n - (sum / n).powi(2)).sqrt() / 255.0;
            (percentile(0.01), percentile(0.50), percentile(0.99), stddev)
        }

        assert!(!paths.is_empty());
        for path in paths {
            let img = image::open(&path).unwrap();
            let (x, y, w, h) = find_crop(&img).unwrap_or((0, 0, img.width(), img.height()));
            let cropped = img.crop_imm(x, y, w, h).thumbnail(900, 900);
            let mut enhanced = enhance(&cropped).unwrap_or_else(|| cropped.clone());
            if let Some(restored) = crate::restore::restore_colors(&enhanced) {
                enhanced = restored;
            }
            let red_eye_changed = if let Some(corrected) = crate::red_eye::correct_red_eye(&enhanced, 600) {
                corrected.save(format!("{output}/{}_redeye.jpg", path.file_stem().unwrap().to_string_lossy())).unwrap();
                enhanced = corrected;
                true
            } else {
                false
            };
            let stem = path.file_stem().unwrap().to_string_lossy();
            cropped.save(format!("{output}/{stem}_crop.jpg")).unwrap();
            enhanced.save(format!("{output}/{stem}_enhanced.jpg")).unwrap();
            println!(
                "{}: {}x{} -> {}x{}; plain p1/p50/p99/std={:?}; restored={:?}; red_eye={}",
                stem,
                img.width(),
                img.height(),
                w,
                h,
                stats(&cropped),
                stats(&enhanced),
                red_eye_changed
            );
        }
        let mut montage = RgbImage::from_pixel(1500, 690, Rgb([32, 32, 36]));
        for (i, path) in std::fs::read_dir(&output).unwrap().flatten().map(|e| e.path()).filter(|p| {
            p.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with("_enhanced.jpg"))
        }).enumerate().take(15) {
            let thumb = image::open(path).unwrap().thumbnail(280, 200).to_rgb8();
            let x = (i % 5) as u32 * 300 + 10;
            let y = (i / 5) as u32 * 230 + 10;
            image::imageops::replace(&mut montage, &thumb, x as i64, y as i64);
        }
        montage.save(format!("{output}/montage.jpg")).unwrap();
    }

    #[test]
    fn retained_raw_survives_auto_blank_and_never_back_paths() {
        let dir = std::env::temp_dir().join(format!("ffl_raw_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: false,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "auto".into(),
            retain_raw: true,
            keep_original: false,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let auto = dir.join("auto_0001.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, Rgb([250, 250, 248]))).save(&auto).unwrap();
        let result = process_page(&auto, true, &opts);
        assert!(!result.kept);
        assert!(dir.join(".raw/auto_0001.pnm").exists());
        assert!(dir.join("_backs/auto_0001.jpg").exists());

        let never = dir.join("never_0002.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_fn(100, 100, |x, y| Rgb([x as u8, y as u8, 50]))).save(&never).unwrap();
        let mut never_opts = opts.clone();
        never_opts.back_mode = "never".into();
        let result = process_page(&never, true, &never_opts);
        assert!(!result.kept);
        assert!(!dir.join("never_0002.jpg").exists());
        assert!(dir.join(".raw/never_0002.pnm").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn always_keeps_even_a_blank_encoded_back() {
        let dir = std::env::temp_dir().join(format!("ffl_back_always_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan_0001.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, Rgb([250, 250, 248]))).save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: true,
            auto_enhance: true,
            advanced_color_restoration: true,
            red_eye: true,
            auto_rotate: true,
            auto_rotate_mode: "90".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let result = process_page(&path, true, &opts);
        assert!(result.kept);
        let image = image::open(result.out_path.unwrap()).unwrap();
        assert_eq!((image.width(), image.height()), (100, 100));
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restoration_is_independently_tagged_and_can_create_a_copy() {
        let dir = std::env::temp_dir().join(format!("ffl_restore_meta_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan_0002.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_fn(100, 100, |x, y| {
            let v = 70 + ((x + y) % 100) as u8;
            Rgb([(v + 40).min(255), v, v.saturating_sub(20)])
        })).save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: false,
            advanced_color_restoration: true,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "auto".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let result = process_page(&path, false, &opts);
        let processed = result.out_path.unwrap();
        assert_eq!(processed, dir.join("scan_0002_a.jpg"));
        let plain = String::from_utf8_lossy(&std::fs::read(dir.join("scan_0002.jpg")).unwrap()).into_owned();
        let enhanced = String::from_utf8_lossy(&std::fs::read(&processed).unwrap()).into_owned();
        assert!(plain.contains("ff:ColorRestoration=\"False\""));
        assert!(enhanced.contains("ff:ColorRestoration=\"True\""));
        assert!(enhanced.contains("ff:AutoEnhancement=\"False\""));
        assert!(enhanced.contains("ff:RedEyeCorrection=\"False\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_duplicate_or_false_xmp_when_enhancement_is_noop() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_noop_enh_test.pnm");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, Rgb([120, 130, 140])))
            .save(&path)
            .unwrap();
        let opts = PageOpts {
            auto_crop: false,
            auto_enhance: true,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let res = process_page(&path, false, &opts);
        let plain = path.with_extension("jpg");
        assert_eq!(res.out_path.as_deref(), Some(plain.as_path()));
        assert!(!dir.join("ffl_noop_enh_test_a.jpg").exists());
        let bytes = String::from_utf8_lossy(&std::fs::read(&plain).unwrap()).into_owned();
        assert!(bytes.contains("ff:AutoEnhancement=\"False\""));
        let _ = std::fs::remove_file(&plain);
    }

    #[test]
    fn no_duplicate_a_when_auto_enhance_off() {
        let dir = std::env::temp_dir();
        let path = dir.join("ffl_no_dup_enh_test.pnm");
        let mut buf = RgbImage::new(600, 800);
        for (x, y, p) in buf.enumerate_pixels_mut() {
            let v = (x * 3 + y * 5) as u8 % 150;
            *p = Rgb([v + 50, v + 40, v + 30]);
        }
        DynamicImage::ImageRgb8(buf).save(&path).unwrap();
        let opts = PageOpts {
            auto_crop: true,
            auto_enhance: false,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: false,
            auto_rotate_mode: "auto".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 300,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let res = process_page(&path, false, &opts);
        let plain_path = path.with_extension("jpg");
        assert_eq!(res.out_path.as_deref(), Some(plain_path.as_path()));
        assert!(plain_path.exists());
        assert!(!dir.join("ffl_no_dup_enh_test_a.jpg").exists(), "no duplicate _a file");
        let _ = std::fs::remove_file(&plain_path);
    }
}

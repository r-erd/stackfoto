use base64::Engine;
use image::DynamicImage;
use process::{process_page_with_review, PageOpts};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

mod codec;
mod crop;
mod process;
mod red_eye;
mod restore;
mod rotate;
mod scanner;

pub struct ScanState {
    pub cancel: AtomicBool,
    pub running: Mutex<bool>,
    pub child_pid: Mutex<Option<u32>>,
    pub resume: Mutex<Option<ResumeInfo>>,
    pub device_cache: Mutex<Option<String>>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct ScanSettings {
    pub output_dir: String,
    pub dpi: u32,
    pub color_mode: String, // color / gray / lineart
    pub prefix: String,
    pub format: String, // png / jpeg / heic
    pub both_sides: bool, // ADF Duplex; required to capture the image side when loading face-up
    pub auto_crop: bool,  // software crop against scanner background (hardware --adf-crp proven useless)
    pub deskew: bool,     // --adf-skew (hardware)
    pub auto_enhance: bool,      // anchored midtone lift with hue-preserving shared pixel factors
    pub auto_rotate: bool,       // photo sides only; backs are left as scanned
    pub auto_rotate_mode: String, // "auto" (Vision faces + luminance) or fixed CW deg "90"/"180"/"270"
    pub skip_blank_backs: bool,  // legacy setting; migrated to back_mode on load
    pub back_mode: String,       // auto / always / never
    pub feed_orientation: String, // face-up (physical back first) / face-down (photo first)
    pub retain_raw: bool,        // retain every scanner PNM under <session>/.raw/
    pub red_eye: bool,
    pub advanced_color_restoration: bool,
    pub keep_original: bool,     // with auto_enhance: also save unenhanced copy (cropped/rotated) at plain name
    pub scan_length_mm: u32,     // scan window length along feed (-y mm); < 393.7 mm default max avoids huge travel
    // batch metadata, filled in per batch in the UI
    pub year: String,
    pub month: String,
    pub topic: String,
    pub camera: String,
}

fn default_output_dir() -> String {
    format!("{}/Pictures/FastFoto", std::env::var("HOME").unwrap_or_default())
}

impl Default for ScanSettings {
    fn default() -> Self {
        ScanSettings {
            output_dir: default_output_dir(),
            dpi: 300,
            color_mode: "color".into(),
            prefix: "scan".into(),
            format: "jpeg".into(),
            both_sides: true,
            auto_crop: true,
            deskew: true,
            auto_enhance: true,
            auto_rotate: true,
            auto_rotate_mode: "auto".into(),
            skip_blank_backs: true,
            back_mode: "auto".into(),
            feed_orientation: "face-up".into(),
            retain_raw: false,
            red_eye: false,
            advanced_color_restoration: false,
            keep_original: true,
            scan_length_mm: 250,
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        }
    }
}

fn settings_path(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
        .join("settings.json")
}

fn scanner_state_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
        .join("scanner-state")
}

fn ensure_scan_idle(state: &ScanState) -> Result<(), String> {
    if *state.running.lock().unwrap() {
        Err("Finish or stop the active scan first.".into())
    } else {
        Ok(())
    }
}

#[tauri::command(async)]
fn read_power_settings(app: AppHandle, state: State<ScanState>) -> Result<scanner::PowerSnapshot, String> {
    ensure_scan_idle(&state)?;
    scanner::read_power(&scanner_state_dir(&app))
}

#[tauri::command(async)]
fn apply_power_settings(
    app: AppHandle,
    changes: scanner::PowerChanges,
    state: State<ScanState>,
) -> Result<scanner::PowerSnapshot, String> {
    ensure_scan_idle(&state)?;
    scanner::apply_power(&scanner_state_dir(&app), changes)
}

#[tauri::command(async)]
fn check_usb_reconnection(app: AppHandle, state: State<ScanState>) -> Result<String, String> {
    ensure_scan_idle(&state)?;
    scanner::check_reconnection(&scanner_state_dir(&app))
}

fn legacy_settings_path() -> Option<PathBuf> {
    // One-time migration from the pre-rename bundle identifier
    // (de.robinerd.fastfoto-lite). Read once; the next save writes into the
    // current identifier's config dir.
    if cfg!(target_os = "macos") {
        std::env::var("HOME").ok().map(|home| {
            PathBuf::from(home)
                .join("Library/Application Support/de.robinerd.fastfoto-lite/settings.json")
        })
    } else {
        None
    }
}

#[tauri::command]
fn load_settings(app: AppHandle) -> ScanSettings {
    let p = settings_path(&app);
    fs::read_to_string(&p)
        .ok()
        .or_else(|| legacy_settings_path().and_then(|lp| fs::read_to_string(lp).ok()))
        .and_then(|s| {
            let has_back_mode = serde_json::from_str::<serde_json::Value>(&s)
                .ok()
                .and_then(|v| v.get("back_mode").cloned())
                .is_some();
            serde_json::from_str::<ScanSettings>(&s).ok().map(|mut settings| {
                if !has_back_mode && !settings.skip_blank_backs {
                    settings.back_mode = "always".into();
                }
                settings.skip_blank_backs = settings.back_mode == "auto";
                let old_default = format!("{}/Pictures/FastFotoLite", std::env::var("HOME").unwrap_or_default());
                if settings.output_dir == old_default {
                    settings.output_dir = default_output_dir();
                }
                settings
            })
        })
        .unwrap_or_default()
}

#[tauri::command]
fn save_settings(app: AppHandle, settings: ScanSettings) -> Result<(), String> {
    let p = settings_path(&app);
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(p, serde_json::to_string_pretty(&settings).unwrap()).map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct ScannerStatus {
    pub scanimage: bool,
    pub device: Option<String>,
    pub running: bool,
    pub error: Option<String>,
}

fn resolve_status_device(
    root: &Path,
    can_scan: bool,
    discover: impl Fn() -> Result<Vec<scanner::UsbScanner>, String>,
    wake: impl Fn(&Path, &str) -> Result<(), String>,
) -> (Option<String>, Option<String>) {
    let scanners = match discover() {
        Ok(scanners) => scanners,
        Err(e) => return (None, Some(format!("USB discovery failed: {e}"))),
    };
    if scanners.is_empty() {
        return (None, None);
    }
    if scanners.len() > 1 {
        return (None, Some("More than one FF-680W is connected. Connect only the intended scanner.".into()));
    }
    let name = scanner::usb_device_name(&scanners[0]);
    if !can_scan {
        return (Some(name), None);
    }
    match wake(root, &name) {
        Ok(()) => (Some(name), None),
        Err(e) => (None, Some(e)),
    }
}

#[tauri::command(async)]
fn scanner_status(app: AppHandle, state: State<ScanState>) -> ScannerStatus {
    let scanimage = which_scanimage();
    let running = *state.running.lock().unwrap();
    let (device, error) = if running {
        (state.device_cache.lock().unwrap().clone(), None)
    } else {
        resolve_status_device(
            &scanner_state_dir(&app),
            scanimage.is_some(),
            scanner::discover,
            scanner::wake,
        )
    };
    if !running {
        *state.device_cache.lock().unwrap() = device.clone();
    }
    ScannerStatus {
        scanimage: scanimage.is_some(),
        device,
        running,
        error,
    }
}

fn which_scanimage() -> Option<PathBuf> {
    for c in ["/opt/homebrew/bin/scanimage", "/usr/local/bin/scanimage", "/opt/local/bin/scanimage"] {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn usb_gap_dylib_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Some(contents) = dir.parent() {
                candidates.push(contents.join("Resources/libff680w_usb_gap.dylib"));
            }
            candidates.push(dir.join("libff680w_usb_gap.dylib"));
        }
    }
    if let Some(built) = option_env!("STACKFOTO_USB_GAP_DYLIB") {
        candidates.push(PathBuf::from(built));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn gap_insert_libraries(existing: Option<std::ffi::OsString>, dylib: &Path) -> std::ffi::OsString {
    let mut joined = std::ffi::OsString::new();
    if let Some(existing) = existing.filter(|s| !s.is_empty()) {
        joined.push(existing);
        joined.push(":");
    }
    joined.push(dylib.as_os_str());
    joined
}

#[cfg(target_os = "macos")]
fn apply_scanimage_gap_shim(cmd: &mut Command) {
    if let Some(dylib) = usb_gap_dylib_path() {
        cmd.env(
            "DYLD_INSERT_LIBRARIES",
            gap_insert_libraries(std::env::var_os("DYLD_INSERT_LIBRARIES"), &dylib),
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_scanimage_gap_shim(_cmd: &mut Command) {}

#[derive(Serialize, Clone)]
struct PagePayload {
    page: u32,
    path: String,
    thumb: Option<String>, // small jpeg data URL
    crop_warning: Option<process::CropWarning>,
}

#[derive(Serialize, Clone)]
struct DonePayload {
    pages: u32,
    skipped: u32,
    cancelled: bool,
    error: Option<String>,
    jam: bool,
    can_resume: bool,
}

fn mode_arg(color_mode: &str) -> &'static str {
    match color_mode {
        "gray" => "Gray",
        "lineart" => "Lineart",
        _ => "Color",
    }
}

fn page_number(path: &Path) -> Option<u32> {
    let stem = path.file_stem()?.to_str()?;
    let stem = stem.strip_suffix("_b").unwrap_or(stem);
    let stem = stem.strip_suffix("_a").unwrap_or(stem);
    stem.rsplit('_').next()?.parse().ok()
}

fn is_back_page(page: u32, face_up: bool) -> bool {
    if face_up {
        page % 2 == 1
    } else {
        page % 2 == 0
    }
}

// Epson convention: back sides are named <prefix>_NNNN_b.<ext>
fn rename_to_back(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap().to_string_lossy();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let dest = path.with_file_name(format!("{stem}_b.{ext}"));
    match fs::rename(path, &dest) {
        Ok(()) => dest,
        Err(_) => path.to_path_buf(),
    }
}

fn make_preview(path: &Path, max_px: u32) -> Option<String> {
    let img = codec::open(path).ok()?;
    let thumb = img.thumbnail(max_px, max_px);
    let mut buf = Cursor::new(Vec::new());
    thumb.write_to(&mut buf, image::ImageFormat::Jpeg).ok()?;
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
    ))
}

fn canonical_home_path(path: &str) -> Result<PathBuf, String> {
    let p = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let home = std::env::var("HOME").unwrap_or_default();
    if !p.starts_with(&home) {
        return Err("path outside home directory".into());
    }
    Ok(p)
}

fn jpeg_data_url(img: &DynamicImage) -> Result<String, String> {
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
    ))
}

#[tauri::command]
async fn preview_image(path: String, max_px: Option<u32>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || preview_image_blocking(path, max_px))
        .await
        .map_err(|e| e.to_string())?
}

fn preview_image_blocking(path: String, max_px: Option<u32>) -> Result<String, String> {
    let p = canonical_home_path(&path)?;
    let max = max_px.unwrap_or(1600);
    let cached = process::preview_path_for(&p);
    if let Ok(bytes) = fs::read(&cached) {
        if max >= 1600 {
            return Ok(format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ));
        }
        let cached = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
        return jpeg_data_url(&cached.thumbnail(max, max));
    }
    let img = codec::open(&p)?;
    process::write_preview(&img, &p);
    jpeg_data_url(&img.thumbnail(max, max))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageVariants {
    original: Option<String>,
    enhanced: Option<String>,
}

fn variant_paths(path: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let (original, enhanced) = if let Some(base) = stem.strip_suffix("_a") {
        (path.with_file_name(format!("{base}.{ext}")), path.to_path_buf())
    } else {
        (path.to_path_buf(), path.with_file_name(format!("{stem}_a.{ext}")))
    };
    (original.exists().then_some(original), enhanced.exists().then_some(enhanced))
}

#[tauri::command]
fn image_variants(path: String) -> Result<ImageVariants, String> {
    let p = canonical_home_path(&path)?;
    let (original, enhanced) = variant_paths(&p);
    Ok(ImageVariants {
        original: original.map(|p| p.to_string_lossy().into_owned()),
        enhanced: enhanced.map(|p| p.to_string_lossy().into_owned()),
    })
}

#[derive(Serialize)]
struct CropReviewResponse {
    warning: process::CropWarning,
    crop: process::CropRect,
    suggested_crop: Option<process::CropRect>,
    source_width: u32,
    source_height: u32,
    image: String,
}

#[tauri::command]
async fn crop_review(path: String) -> Result<CropReviewResponse, String> {
    tauri::async_runtime::spawn_blocking(move || crop_review_blocking(path))
        .await
        .map_err(|e| e.to_string())?
}

fn crop_review_blocking(path: String) -> Result<CropReviewResponse, String> {
    let p = canonical_home_path(&path)?;
    let review = process::load_crop_review(&p)?;
    let source = process::review_source_path(&p);
    let img = image::open(source).map_err(|e| e.to_string())?;
    let suggested_crop = (review.warning.reason == process::CropWarningReason::AspectRatio)
        .then(|| process::suggested_ratio_crop(review.crop, review.warning.expected_ratio))
        .flatten();
    Ok(CropReviewResponse {
        warning: review.warning,
        crop: review.crop,
        suggested_crop,
        source_width: review.source_width,
        source_height: review.source_height,
        image: jpeg_data_url(&img.thumbnail(1400, 1400))?,
    })
}

#[tauri::command]
async fn apply_crop(path: String, crop: Option<process::CropRect>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let p = canonical_home_path(&path)?;
        apply_crop_to_path(&p, crop)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn apply_crop_to_path(path: &Path, crop: Option<process::CropRect>) -> Result<(), String> {
    let review = process::load_crop_review(path)?;
    if crop.is_none() || crop == Some(review.crop) {
        process::clear_crop_review(path);
        return Ok(());
    }
    let crop = crop.unwrap();
    let valid = crop.width >= 20
        && crop.height >= 20
        && crop.x.checked_add(crop.width).is_some_and(|x| x <= review.source_width)
        && crop.y.checked_add(crop.height).is_some_and(|y| y <= review.source_height);
    if !valid {
        return Err("Crop rectangle is outside the source image".into());
    }

    let (original, enhanced) = variant_paths(path);
    let mut cropped = Vec::new();
    for output in [original, enhanced].into_iter().flatten() {
        let source = process::review_source_path(&output);
        let img = image::open(&source)
            .map_err(|e| format!("Could not open crop source for {}: {e}", output.display()))?;
        cropped.push((output, img.crop_imm(crop.x, crop.y, crop.width, crop.height)));
    }
    if cropped.is_empty() {
        return Err("No output images found for this crop review".into());
    }
    for (output, img) in cropped {
        codec::save(&img, &output, 95)?;
        process::write_preview(&img, &output);
    }
    process::clear_crop_review(path);
    Ok(())
}

// case-preserving, filesystem- and printf-safe; whitespace becomes _
fn slug(s: &str) -> String {
    s.trim()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

#[tauri::command(async)]
fn start_scan(app: AppHandle, settings: ScanSettings, state: State<ScanState>) -> Result<(), String> {
    {
        let running = state.running.lock().unwrap();
        if *running {
            return Err("A scan is already running".into());
        }
    }

    const VALID_DPI: [u32; 10] = [50, 75, 100, 150, 200, 240, 300, 360, 400, 600];
    if !VALID_DPI.contains(&settings.dpi) {
        return Err(format!("Unsupported resolution {} dpi (FF-680W max is 600)", settings.dpi));
    }
    if !["auto", "always", "never"].contains(&settings.back_mode.as_str()) {
        return Err("Back sides must be Auto, Always, or Never".into());
    }
    if !["face-up", "face-down"].contains(&settings.feed_orientation.as_str()) {
        return Err("Feed orientation must be Face up or Face down".into());
    }

    // session dir from batch metadata, Epson FastFoto convention:
    // "2021_August_Topic_Camera" (parts optional, timestamp fallback)
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June",
        "July", "August", "September", "October", "November", "December",
    ];
    let now = chrono::Local::now();
    let mut parts: Vec<String> = Vec::new();
    let year = settings.year.trim();
    if !year.is_empty() {
        parts.push(year.to_string());
        if let Ok(m) = settings.month.trim().parse::<usize>() {
            if (1..=12).contains(&m) {
                parts.push(MONTHS[m - 1].to_string());
            }
        }
    }
    let topic = slug(&settings.topic);
    let camera = slug(&settings.camera);
    if !topic.is_empty() {
        parts.push(topic.clone());
    }
    if !camera.is_empty() {
        parts.push(camera);
    }
    let name = if parts.is_empty() {
        now.format("%Y-%m-%d_%H%M%S").to_string()
    } else {
        parts.join("_")
    };
    let base = PathBuf::from(&settings.output_dir).join(name);
    let mut session = base.clone();
    for i in 2.. {
        if !session.exists() {
            break;
        }
        session = base.with_file_name(format!("{}-{i}", base.file_name().unwrap().to_string_lossy()));
    }
    fs::create_dir_all(&session).map_err(|e| e.to_string())?;

    let meta = serde_json::json!({
        "year": settings.year.trim(), "month": settings.month.trim(),
        "topic": settings.topic.trim(), "camera": settings.camera.trim(),
        "scanned_at": now.to_rfc3339(), "dpi": settings.dpi,
        "color_mode": settings.color_mode, "format": settings.format,
        "both_sides": settings.both_sides,
        "feed_orientation": settings.feed_orientation,
        "back_mode": settings.back_mode,
        "retain_raw": settings.retain_raw,
        "red_eye": settings.red_eye,
        "advanced_color_restoration": settings.advanced_color_restoration,
    });
    let _ = fs::write(session.join("metadata.json"), serde_json::to_string_pretty(&meta).unwrap());

    // Epson convention: file prefix = session folder name.
    // % must not reach the printf pattern from user input
    let prefix = session.file_name().unwrap().to_string_lossy().replace('%', "");

    spawn_batch(&app, state.inner(), settings, session, prefix, 1)
}

#[derive(Clone)]
pub struct ResumeInfo {
    pub session: PathBuf,
    pub prefix: String,
    pub start_page: u32,
    pub settings: ScanSettings,
}

#[tauri::command(async)]
fn resume_scan(app: AppHandle, state: State<ScanState>) -> Result<(), String> {
    let info = state.resume.lock().unwrap().clone().ok_or("Nothing to resume")?;
    spawn_batch(&app, state.inner(), info.settings, info.session, info.prefix, info.start_page)
}

fn should_reset_device_cache(page_count: u32, error: Option<&str>) -> bool {
    if page_count > 0 {
        return false;
    }
    error.is_some_and(|error| {
        let error = error.to_lowercase();
        [
            "no scanner found",
            "device not found",
            "open of device",
            "failed to open",
            "device disappeared",
        ]
        .iter()
        .any(|needle| error.contains(needle))
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_batch(
    app: &AppHandle,
    state: &ScanState,
    settings: ScanSettings,
    session: PathBuf,
    prefix: String,
    start_page: u32,
) -> Result<(), String> {
    {
        let running = state.running.lock().unwrap();
        if *running {
            return Err("A scan is already running".into());
        }
    }

    let scanimage = which_scanimage().ok_or("scanimage not found (brew install sane-backends)")?;
    // libusb descriptor discovery is instant and sends no scanner commands, unlike
    // `scanimage -L` whose 0.9 s lock timeout fails on a waking FF-680W.
    let cached = state.device_cache.lock().unwrap().clone();
    let device = match scanner::first_usb_device_name()? {
        Some(d) => {
            *state.device_cache.lock().unwrap() = Some(d.clone());
            d
        }
        None => cached.ok_or("No FF-680W found on USB. Connect it and switch it on.")?,
    };

    let scanner_root = scanner_state_dir(app);
    scanner::preflight(&scanner_root, &device)?;

    // scan to raw PNM: scanimage's own PNG encoder would stall the feeder
    // between sheets (single-threaded zlib); all compression happens in our
    // worker pool instead, off the scanner path
    let pattern = session.join(format!("{}_%04d.pnm", prefix));

    let mut cmd = Command::new(&scanimage);
    apply_scanimage_gap_shim(&mut cmd);
    cmd.arg("-d").arg(&device)
        .arg(format!("--batch={}", pattern.to_string_lossy()))
        .arg(format!("--batch-start={start_page}")) // >1 when resuming after a jam
        .arg("--batch-print") // prints each filename to stdout once the file is complete
        .arg("--format=pnm")
        .arg(format!("--resolution={}", settings.dpi))
        .arg(format!("--mode={}", mode_arg(&settings.color_mode)));
    if settings.both_sides {
        cmd.arg("--source=ADF Duplex");
    }
    if settings.deskew {
        cmd.arg("--adf-skew=yes");
    }
    // Without -y scanimage scans the max 393.7 mm window for every photo (142 MB
    // PNM per side at 600 dpi and long inter-sheet travel/re-setup).
    let scan_len = settings.scan_length_mm.clamp(50, 394);
    cmd.arg("-y").arg(scan_len.to_string());
    cmd.env("LC_ALL", "C"); // English error messages we can match on
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("Failed to start scanimage: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    state.cancel.store(false, Ordering::SeqCst);
    *state.child_pid.lock().unwrap() = Some(child.id());
    *state.running.lock().unwrap() = true;

    let page_count = Arc::new(AtomicU32::new(0));
    let kept_pages = Arc::new(AtomicU32::new(0));
    let skipped = Arc::new(AtomicU32::new(0));
    let workers_left = Arc::new(AtomicU32::new(2));
    let crop_aspects = Arc::new(process::CropAspects::default());

    struct WorkerDone(Arc<AtomicU32>);
    impl Drop for WorkerDone {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let page_opts = PageOpts {
        auto_crop: settings.auto_crop,
        auto_enhance: settings.auto_enhance,
        advanced_color_restoration: settings.advanced_color_restoration,
        red_eye: settings.red_eye,
        auto_rotate: settings.auto_rotate,
        auto_rotate_mode: settings.auto_rotate_mode.clone(),
        back_mode: settings.back_mode.clone(),
        retain_raw: settings.retain_raw,
        keep_original: settings.keep_original,
        dpi: settings.dpi,
        format: settings.format.clone(),
        year: settings.year.clone(),
        month: settings.month.clone(),
        topic: settings.topic.clone(),
        camera: settings.camera.clone(),
    };
    let both_sides = settings.both_sides;
    let face_up = settings.feed_orientation != "face-down";
    let base = start_page - 1; // pages already in the session from earlier runs

    // Bounded queue caps how many unconverted 90–142 MB PNM files can pile up on
    // disk. Workers pull items off a shared receiver; guard decrements on exit.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, u32)>(8);
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..2 {
        let app = app.clone();
        let rx = rx.clone();
        let skipped = skipped.clone();
        let kept_pages = kept_pages.clone();
        let done_guard = WorkerDone(workers_left.clone());
        let page_opts = page_opts.clone();
        let crop_aspects = crop_aspects.clone();
        std::thread::spawn(move || {
            let _done_guard = done_guard;
            loop {
                let msg = { rx.lock().unwrap().recv() };
                let Ok((path, seq)) = msg else { break };
                // Face-up duplex captures back then photo; face-down reverses the pair.
                let physical_page = base + seq + 1;
                let is_back = if both_sides {
                    is_back_page(physical_page, face_up)
                } else {
                    face_up
                };
                let path = if is_back { rename_to_back(&path) } else { path };
                let result = process_page_with_review(
                    &path,
                    is_back,
                    &page_opts,
                    Some(crop_aspects.as_ref()),
                );
                if let Some(note) = &result.note {
                    eprintln!("page {}: {note}", base + seq + 1);
                }
                if !result.kept {
                    skipped.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                kept_pages.fetch_add(1, Ordering::SeqCst);
                let out = result.out_path.unwrap_or(path);
                let thumb = make_preview(&out, 320);
                let _ = app.emit(
                    "scan-page",
                    PagePayload {
                        page: page_number(&out).unwrap_or(base + seq + 1),
                        path: out.to_string_lossy().into(),
                        thumb,
                        crop_warning: result.crop_warning,
                    },
                );
            }
        });
    }

    // stdout: one filename per completed page (thanks to --batch-print)
    {
        let session = session.clone();
        let page_count = page_count.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let path = PathBuf::from(line.trim());
                if !path.starts_with(&session) {
                    continue;
                }
                let seq = page_count.fetch_add(1, Ordering::SeqCst);
                if tx.send((path, seq)).is_err() {
                    break;
                }
            }
            drop(tx);
        });
    }

    // stderr: collected so scan-done can say WHY a scan failed (busy, jam, empty ADF...)
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    {
        let stderr_buf = stderr_buf.clone();
        std::thread::spawn(move || {
            let mut buf = stderr_buf.lock().unwrap();
            let mut take = stderr.take(64 * 1024);
            let mut bytes = Vec::new();
            if take.read_to_end(&mut bytes).is_ok() {
                *buf = String::from_utf8_lossy(&bytes).into();
            }
        });
    }

    // wait thread: the single place that clears `running`
    {
        let app = app.clone();
        let device_for_recovery = device.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let state_h = app.state::<ScanState>();
            *state_h.child_pid.lock().unwrap() = None;

            // Hold `running` and scan-done until all queued pages are converted and
            // their PNM intermediates deleted. scanimage EOF closes tx, after which
            // each worker drains the rest and drops its WorkerDone guard.
            while workers_left.load(Ordering::SeqCst) > 0 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            *state_h.running.lock().unwrap() = false;

            let cancelled = state_h.cancel.load(Ordering::SeqCst);
            let skipped = skipped.load(Ordering::SeqCst);
            let pages = kept_pages.load(Ordering::SeqCst);
            let ok = matches!(status, Ok(s) if s.success());
            let error = if cancelled || ok {
                None
            } else {
                let tail: String = stderr_buf
                    .lock()
                    .unwrap()
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(if tail.is_empty() {
                    format!("scanimage exited with {status:?}")
                } else {
                    let message: String = tail.chars().take(500).collect();
                    let lower = message.to_lowercase();
                    if lower.contains("busy") || lower.contains("resource unavailable") {
                        format!("Scanner is busy — quit Epson FastFoto / Epson Scan 2, then try again.\n{message}")
                    } else {
                        message
                    }
                })
            };

            if should_reset_device_cache(page_count.load(Ordering::SeqCst), error.as_deref()) {
                *state_h.device_cache.lock().unwrap() = None;
            }

            let jam = error
                .as_deref()
                .map(|e| {
                    let e = e.to_lowercase();
                    e.contains("jam") || e.contains("cover open")
                })
                .unwrap_or(false);
            let can_resume = cancelled || error.is_some();
            let io_interrupted = status.as_ref().ok().and_then(|s| {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    s.signal()
                }
                #[cfg(not(unix))]
                {
                    None
                }
            }) == Some(9) || error.as_deref().is_some_and(|e| {
                let e = e.to_lowercase();
                e.contains("i/o error") || e.contains("device disappeared") || e.contains("operation was cancelled")
            });
            if io_interrupted {
                if let Some((bus, address)) = scanner::parse_usb_bus_address(&device_for_recovery) {
                    scanner::mark_scan_unclean(&scanner_root, bus, address);
                }
            }
            if can_resume {
                // Resume duplex at a pair boundary so back/photo pairing stays intact.
                // An unpaired last side is rescanned; simplex simply continues to the next page.
                let total = base + page_count.load(Ordering::SeqCst);
                let next_start = if settings.both_sides && total % 2 == 1 { total.max(1) } else { total + 1 };
                *state_h.resume.lock().unwrap() = Some(ResumeInfo {
                    session: session.clone(),
                    prefix: prefix.clone(),
                    start_page: next_start,
                    settings: settings.clone(),
                });
            } else {
                *state_h.resume.lock().unwrap() = None;
            }

            let _ = app.emit(
                "scan-done",
                DonePayload { pages, skipped, cancelled, error, jam, can_resume },
            );
        });
    }

    Ok(())
}

#[tauri::command]
fn cancel_scan(state: State<ScanState>) {
    state.cancel.store(true, Ordering::SeqCst);
    let pid = *state.child_pid.lock().unwrap();
    if let Some(pid) = pid {
        // SIGINT lets scanimage stop the scanner cleanly; SIGKILL is the fallback
        // (a hard kill mid-command can leave the FF-680W's firmware confused)
        unsafe { libc::kill(pid as i32, libc::SIGINT) };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(5));
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        });
    }
}

#[tauri::command]
fn reveal_in_finder(path: String) {
    Command::new("open").args(["-R", &path]).spawn().ok();
}

#[derive(Serialize)]
struct OutputStats {
    photos: u64,
    bytes: u64,
}

#[tauri::command]
async fn output_stats(output_dir: String) -> Result<OutputStats, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut stats = OutputStats { photos: 0, bytes: 0 };
        collect_stats(Path::new(&output_dir), &mut stats);
        stats
    })
    .await
    .map_err(|e| e.to_string())
}

fn collect_stats(dir: &Path, stats: &mut OutputStats) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            collect_stats(&p, stats);
        } else {
            let is_image = p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| matches!(x.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "heic" | "heif"))
                .unwrap_or(false);
            if is_image {
                stats.photos += 1;
                stats.bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
}

fn is_back_path(path: &Path) -> bool {
    path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with("_b"))
}

fn collect_run_pages(dir: &Path) -> Vec<PagePayload> {
    let mut pages: BTreeMap<(u32, bool), PathBuf> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_image = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "heic" | "heif")
        });
        if !is_image {
            continue;
        }
        let Some(page) = page_number(&path) else {
            continue;
        };
        let key = (page, is_back_path(&path));
        let enhanced = path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with("_a"));
        let replace = match pages.get(&key) {
            Some(existing) => enhanced && !existing.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with("_a")),
            None => true,
        };
        if replace {
            pages.insert(key, path);
        }
    }
    pages.into_values().map(|path| PagePayload {
        page: page_number(&path).unwrap_or(0),
        path: path.to_string_lossy().into_owned(),
        thumb: None,
        crop_warning: process::crop_warning_for(&path),
    }).collect()
}

#[tauri::command]
async fn scan_run_pages(path: String) -> Result<Vec<PagePayload>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = canonical_home_path(&path)?;
        Ok(collect_run_pages(&path))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct ScanRun {
    name: String,
    path: String,
    photos: usize,
    cover: Option<String>,
    modified: u64,
}

#[tauri::command]
async fn scan_runs(output_dir: String) -> Result<Vec<ScanRun>, String> {
    tauri::async_runtime::spawn_blocking(move || scan_runs_blocking(output_dir))
        .await
        .map_err(|e| e.to_string())?
}

fn scan_runs_blocking(output_dir: String) -> Result<Vec<ScanRun>, String> {
    if !Path::new(&output_dir).exists() {
        return Ok(Vec::new());
    }
    let root = canonical_home_path(&output_dir)?;
    let mut runs = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| e.to_string())?.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let pages = collect_run_pages(&path);
        if pages.is_empty() {
            continue;
        }
        let photos = pages.iter().filter(|p| !is_back_path(Path::new(&p.path))).count();
        let cover = pages.iter()
            .find(|p| !is_back_path(Path::new(&p.path)))
            .or_else(|| pages.first())
            .map(|p| p.path.clone());
        let modified = entry.metadata().ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        runs.push(ScanRun {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            photos,
            cover,
            modified,
        });
    }
    runs.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
    Ok(runs)
}

#[tauri::command]
async fn rotate_image(path: String, clockwise: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || rotate_image_blocking(path, clockwise))
        .await
        .map_err(|e| e.to_string())?
}

fn rotate_image_blocking(path: String, clockwise: bool) -> Result<(), String> {
    let p = canonical_home_path(&path)?;
    if process::load_crop_review(&p).is_ok() {
        return Err("Resolve the pending crop review before rotating this photo".into());
    }
    let (original, enhanced) = variant_paths(&p);
    for path in [original, enhanced].into_iter().flatten() {
        rotate_one(&path, clockwise)?;
    }
    Ok(())
}

fn rotate_one(path: &Path, clockwise: bool) -> Result<(), String> {
    let img = codec::open(path)?;
    let img = if clockwise { img.rotate90() } else { img.rotate270() };
    codec::save(&img, path, 95)?;
    process::write_preview(&img, path);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(ScanState {
            cancel: AtomicBool::new(false),
            running: Mutex::new(false),
            child_pid: Mutex::new(None),
            resume: Mutex::new(None),
            device_cache: Mutex::new(None),
        })
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            start_scan,
            resume_scan,
            cancel_scan,
            scanner_status,
            reveal_in_finder,
            preview_image,
            image_variants,
            crop_review,
            apply_crop,
            rotate_image,
            output_stats,
            scan_runs,
            scan_run_pages,
            read_power_settings,
            apply_power_settings,
            check_usb_reconnection,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_device_errors_clear_the_cached_device() {
        assert!(!should_reset_device_cache(0, Some("scanimage: sane_read: Document feeder out of documents")));
        assert!(!should_reset_device_cache(0, Some("scanimage: sane_read: Error during device I/O (jam)")));
        assert!(!should_reset_device_cache(0, None));
        assert!(!should_reset_device_cache(2, Some("open of device epsonds:libusb:000:001 failed")));
        assert!(should_reset_device_cache(0, Some("open of device epsonds:libusb:000:001 failed")));
        assert!(should_reset_device_cache(0, Some("No scanner found")));
        assert!(should_reset_device_cache(0, Some("device disappeared")));
    }

    fn test_usb_scanner(bus: u8, address: u8) -> scanner::UsbScanner {
        scanner::UsbScanner {
            bus,
            address,
            port: "1".into(),
            interface: 0,
            endpoint_out: 1,
            endpoint_in: 0x82,
        }
    }

    #[test]
    fn status_discovery_uses_libusb_and_wakes_usb_scanner() {
        let root = Path::new("/tmp/stackfoto-test-state");
        let (device, error) = resolve_status_device(
            root,
            true,
            || Ok(vec![test_usb_scanner(1, 4)]),
            |r, name| {
                assert_eq!(r, root);
                assert_eq!(name, "epsonds:libusb:001:004");
                Ok(())
            },
        );
        assert_eq!(device.as_deref(), Some("epsonds:libusb:001:004"));
        assert!(error.is_none());

        let (none_device, none_error) = resolve_status_device(
            root,
            true,
            || Ok(Vec::new()),
            |_, _| panic!("must not wake an absent scanner"),
        );
        assert!(none_device.is_none());
        assert!(none_error.is_none());

        let (busy_device, busy_error) = resolve_status_device(
            root,
            true,
            || Ok(vec![test_usb_scanner(1, 4)]),
            |_, _| Err("still waking".into()),
        );
        assert!(busy_device.is_none());
        assert_eq!(busy_error.as_deref(), Some("still waking"));

        let (multi_device, multi_error) = resolve_status_device(
            root,
            true,
            || Ok(vec![test_usb_scanner(1, 4), test_usb_scanner(1, 5)]),
            |_, _| panic!("must not wake when multiple scanners are connected"),
        );
        assert!(multi_device.is_none());
        assert!(multi_error.unwrap().contains("More than one"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn usb_gap_shim_is_built_and_formatted_for_dyld_insert() {
        let path = usb_gap_dylib_path().expect("usb-gap dylib built by build.rs");
        let value = gap_insert_libraries(Some(std::ffi::OsString::from("/tmp/other.dylib")), &path);
        assert_eq!(value, std::ffi::OsString::from(format!("/tmp/other.dylib:{}", path.display())));
        let bare = gap_insert_libraries(None, &path);
        assert_eq!(bare, path.into_os_string());
    }

    #[test]
    fn run_pages_group_copies_and_prefer_enhanced() {
        let dir = std::env::temp_dir().join(format!("ffl_run_pages_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "2021_July_0001.jpg",
            "2021_July_0001_a.jpg",
            "2021_July_0001_b.jpg",
            "2021_July_0002.png",
            "2021_July_0003.heic",
            "notes.txt",
        ] {
            fs::write(dir.join(name), []).unwrap();
        }
        let pages = collect_run_pages(&dir);
        assert_eq!(pages.len(), 4);
        assert!(pages[0].path.ends_with("2021_July_0001_a.jpg"));
        assert!(pages[1].path.ends_with("2021_July_0001_b.jpg"));
        assert!(pages[2].path.ends_with("2021_July_0002.png"));
        assert!(pages[3].path.ends_with("2021_July_0003.heic"));
        let (original, enhanced) = variant_paths(Path::new(&pages[0].path));
        assert!(original.unwrap().ends_with("2021_July_0001.jpg"));
        assert!(enhanced.unwrap().ends_with("2021_July_0001_a.jpg"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn real_archive_listing() {
        let dir = std::env::var("FFL_ARCHIVE_DIR").expect("set FFL_ARCHIVE_DIR");
        let runs = scan_runs_blocking(dir).unwrap();
        assert!(!runs.is_empty());
        for run in runs {
            assert!(run.cover.is_some());
            println!("{}: {} photos", run.name, run.photos);
        }
    }

    #[test]
    fn suggested_crop_matches_batch_ratio_within_frame() {
        use process::{suggested_ratio_crop, CropRect};
        let crop = CropRect { x: 100, y: 50, width: 1000, height: 800 };
        let suggested = suggested_ratio_crop(crop, 1.5).unwrap();
        assert_eq!(suggested, CropRect { x: 100, y: 116, width: 1000, height: 667 });
        assert!((suggested.width as f64 / suggested.height as f64 - 1.5).abs() < 0.01);
        assert!(suggested.x >= crop.x && suggested.y >= crop.y);
        assert!(suggested.x + suggested.width <= crop.x + crop.width);
        assert!(suggested.y + suggested.height <= crop.y + crop.height);
        let portrait = suggested_ratio_crop(CropRect { x: 0, y: 0, width: 600, height: 1000 }, 1.5).unwrap();
        assert_eq!(portrait, CropRect { x: 0, y: 50, width: 600, height: 900 });
        assert!(suggested_ratio_crop(crop, 0.0).is_none());
    }

    #[test]
    fn missed_auto_crop_creates_a_manually_editable_review() {
        let dir = std::env::temp_dir().join(format!("ffl_no_crop_review_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan_0002.pnm");
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(800, 1000, image::Rgb([205, 211, 219])))
            .save(&path)
            .unwrap();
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
            dpi: 100,
            format: "jpeg".into(),
            year: String::new(),
            month: String::new(),
            topic: String::new(),
            camera: String::new(),
        };
        let aspects = process::CropAspects::default();
        let result = process_page_with_review(&path, false, &opts, Some(&aspects));
        let warning = result.crop_warning.expect("missed crop should be flagged");
        assert_eq!(warning.reason, process::CropWarningReason::NoCrop);
        let out = result.out_path.unwrap();
        let review = process::load_crop_review(&out).unwrap();
        assert_eq!(review.warning.reason, process::CropWarningReason::NoCrop);
        assert_eq!(review.crop, process::CropRect { x: 0, y: 0, width: 800, height: 1000 });
        assert_eq!((image::open(&out).unwrap().width(), image::open(&out).unwrap().height()), (800, 1000));

        apply_crop_to_path(&out, Some(process::CropRect {
            x: 100,
            y: 150,
            width: 400,
            height: 500,
        })).unwrap();
        assert_eq!((image::open(&out).unwrap().width(), image::open(&out).unwrap().height()), (400, 500));
        assert!(process::load_crop_review(&out).is_err());
        assert!(!process::review_source_path(&out).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outlier_crop_can_restore_the_full_scan() {
        let dir = std::env::temp_dir().join(format!("ffl_crop_review_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("2026_December_0002.pnm");
        let mut buf = image::RgbImage::from_pixel(1000, 800, image::Rgb([202, 210, 219]));
        for y in 150..650 {
            for x in 180..820 {
                let v = 45 + ((x * 3 + y * 5) % 180) as u8;
                buf.put_pixel(x, y, image::Rgb([v, v / 2, 255 - v]));
            }
        }
        DynamicImage::ImageRgb8(buf).save(&path).unwrap();
        let aspects = process::CropAspects::default();
        for _ in 0..3 {
            aspects.observe(3000, 2000);
        }
        let opts = PageOpts {
            auto_crop: true,
            auto_enhance: true,
            advanced_color_restoration: false,
            red_eye: false,
            auto_rotate: true,
            auto_rotate_mode: "90".into(),
            back_mode: "always".into(),
            retain_raw: false,
            keep_original: true,
            dpi: 125,
            format: "jpeg".into(),
            year: "2026".into(),
            month: "12".into(),
            topic: String::new(),
            camera: String::new(),
        };
        let result = process_page_with_review(&path, false, &opts, Some(&aspects));
        assert!(result.crop_warning.is_some());
        let out = result.out_path.unwrap();
        let original = dir.join("2026_December_0002.jpg");
        assert!(out.ends_with("2026_December_0002_a.jpg"));
        assert!(process::load_crop_review(&out).is_ok());
        assert_ne!((image::open(&out).unwrap().width(), image::open(&out).unwrap().height()), (1000, 800));

        let review = process::load_crop_review(&out).unwrap();
        assert_eq!((review.source_width, review.source_height), (800, 1000));
        apply_crop_to_path(&out, Some(process::CropRect {
            x: 0,
            y: 0,
            width: 800,
            height: 1000,
        })).unwrap();
        for output in [&original, &out] {
            let restored = image::open(output).unwrap();
            assert_eq!((restored.width(), restored.height()), (800, 1000));
            assert!(!process::review_source_path(output).exists());
        }
        assert!(process::load_crop_review(&out).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_rotation_updates_dimensions_and_preview() {
        let dir = std::env::temp_dir().join(format!("ffl_rotate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("photo.jpg");
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(20, 10, image::Rgb([80, 100, 120])))
            .save(&path)
            .unwrap();
        rotate_one(&path, true).unwrap();
        let rotated = image::open(&path).unwrap();
        assert_eq!((rotated.width(), rotated.height()), (10, 20));
        assert!(process::preview_path_for(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn manual_heic_rotation_preserves_dimensions_and_fastfoto_metadata() {
        let dir = std::env::temp_dir().join(format!("ffl_heic_rotate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("photo.pnm");
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(20, 10, image::Rgb([80, 100, 120])))
            .save(&path)
            .unwrap();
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
            topic: "Holiday".into(),
            camera: "Canon AE-1".into(),
        };
        let out = process::process_page(&path, false, &opts).out_path.unwrap();
        rotate_one(&out, true).unwrap();
        let rotated = codec::open(&out).unwrap();
        assert_eq!((rotated.width(), rotated.height()), (10, 20));
        let text = String::from_utf8_lossy(&fs::read(&out).unwrap()).into_owned();
        assert!(text.contains("1987:06:01 12:00:00"));
        assert!(text.contains("http://fastfoto.com/1.0/"));
        assert!(text.contains("Holiday"));
        assert!(process::preview_path_for(&out).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

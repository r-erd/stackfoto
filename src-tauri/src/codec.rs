use image::DynamicImage;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

const EXIFTOOL_CONFIG: &str = r#"%Image::ExifTool::UserDefined = (
    'Image::ExifTool::XMP::Main' => {
        ff => { SubDirectory => { TagTable => 'Image::ExifTool::UserDefined::FastFoto' } },
    },
);
%Image::ExifTool::UserDefined::FastFoto = (
    GROUPS => { 0 => 'XMP', 1 => 'XMP-ff', 2 => 'Image' },
    NAMESPACE => { ff => 'http://fastfoto.com/1.0/' },
    WRITABLE => 'string',
    AutoEnhancement => { },
    ColorRestoration => { },
    Backside => { },
    RedEyeCorrection => { },
);
require Image::ExifTool::XMP;
Image::ExifTool::XMP::RegisterNamespace(\%Image::ExifTool::UserDefined::FastFoto);
1;
"#;

struct TempPath(PathBuf);

impl TempPath {
    fn new(extension: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "ffl-codec-{}-{nanos}-{id}.{extension}",
            std::process::id()
        )))
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn extension(format: &str) -> &'static str {
    match format {
        "png" => "png",
        "heic" | "heif" => "heic",
        _ => "jpg",
    }
}

pub fn is_heic(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("heic") || e.eq_ignore_ascii_case("heif"))
}

fn convert(source: &Path, destination: &Path, format: &str, quality: Option<u8>) -> Result<(), String> {
    let mut command = Command::new("/usr/bin/sips");
    command.arg("-s").arg("format").arg(format);
    if let Some(quality) = quality {
        command.arg("-s").arg("formatOptions").arg(quality.to_string());
    }
    let output = command
        .arg(source)
        .arg("--out")
        .arg(destination)
        .output()
        .map_err(|e| format!("Could not run macOS sips: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Err(if stderr.is_empty() { stdout } else { stderr })
}

fn copy_xmp(source: &Path, destination: &Path) -> Result<(), String> {
    let exiftool = ["/opt/homebrew/bin/exiftool", "/usr/local/bin/exiftool", "/opt/local/bin/exiftool"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.exists())
        .ok_or_else(|| "HEIC metadata requires exiftool (brew install exiftool)".to_string())?;
    let config = TempPath::new("config");
    fs::write(&config.0, EXIFTOOL_CONFIG).map_err(|e| format!("Could not write ExifTool configuration: {e}"))?;
    let output = Command::new(exiftool)
        .arg("-config")
        .arg(&config.0)
        .arg("-overwrite_original")
        .arg("-tagsFromFile")
        .arg(source)
        .arg("-XMP:all")
        .arg(destination)
        .output()
        .map_err(|e| format!("Could not run exiftool: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if message.is_empty() { "ExifTool could not preserve HEIC XMP metadata".into() } else { message })
}

pub fn open(path: &Path) -> Result<DynamicImage, String> {
    if !is_heic(path) {
        return image::open(path).map_err(|e| e.to_string());
    }
    let decoded = TempPath::new("png");
    convert(path, &decoded.0, "png", None)?;
    image::open(&decoded.0).map_err(|e| format!("Could not decode converted HEIC image: {e}"))
}

pub fn encode_heic(jpeg: Vec<u8>, quality: u8) -> Result<Vec<u8>, String> {
    let source = TempPath::new("jpg");
    let output = TempPath::new("heic");
    fs::write(&source.0, &jpeg).map_err(|e| format!("Could not write HEIC intermediate: {e}"))?;
    convert(&source.0, &output.0, "heic", Some(quality))?;
    copy_xmp(&source.0, &output.0)?;
    fs::read(&output.0).map_err(|e| format!("Could not read encoded HEIC image: {e}"))
}

fn jpeg_metadata(jpeg: &[u8]) -> Option<(Vec<&[u8]>, usize)> {
    if jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut metadata = Vec::new();
    let mut pos = 2;
    while pos + 4 <= jpeg.len() && jpeg[pos] == 0xFF {
        let marker = jpeg[pos + 1];
        if !(0xE0..=0xEF).contains(&marker) {
            break;
        }
        let length = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if length < 2 || pos + 2 + length > jpeg.len() {
            return None;
        }
        let end = pos + 2 + length;
        metadata.push(&jpeg[pos..end]);
        pos = end;
    }
    Some((metadata, pos))
}

fn copy_jpeg_metadata(source: &[u8], target: &mut Vec<u8>) {
    let Some((metadata, _)) = jpeg_metadata(source) else {
        return;
    };
    let Some((_, body)) = jpeg_metadata(target) else {
        return;
    };
    if metadata.is_empty() {
        return;
    }
    let mut combined = Vec::with_capacity(target.len() + metadata.iter().map(|s| s.len()).sum::<usize>());
    combined.extend_from_slice(&target[..2]);
    for segment in metadata {
        combined.extend_from_slice(segment);
    }
    combined.extend_from_slice(&target[body..]);
    *target = combined;
}

fn existing_heic_metadata(path: &Path) -> Result<Vec<u8>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let source = TempPath::new("jpg");
    convert(path, &source.0, "jpeg", Some(100))?;
    copy_xmp(path, &source.0)?;
    fs::read(&source.0).map_err(|e| format!("Could not read HEIC metadata: {e}"))
}

pub fn save(img: &DynamicImage, path: &Path, quality: u8) -> Result<(), String> {
    if is_heic(path) {
        let existing = existing_heic_metadata(path)?;
        let mut jpeg = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100);
        img.write_with_encoder(encoder).map_err(|e| e.to_string())?;
        if !existing.is_empty() {
            copy_jpeg_metadata(&existing, &mut jpeg);
        }
        let bytes = encode_heic(jpeg, quality)?;
        return fs::write(path, bytes).map_err(|e| e.to_string());
    }

    let is_jpeg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    if is_jpeg {
        let file = fs::File::create(path).map_err(|e| e.to_string())?;
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, quality);
        img.write_with_encoder(encoder).map_err(|e| e.to_string())
    } else {
        let mut file = fs::File::create(path).map_err(|e| e.to_string())?;
        img.write_to(&mut file, image::ImageFormat::Png).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn output_extensions_are_explicit() {
        assert_eq!(extension("jpeg"), "jpg");
        assert_eq!(extension("png"), "png");
        assert_eq!(extension("heic"), "heic");
    }

    #[test]
    fn jpeg_metadata_replaces_the_new_encoder_application_segments() {
        let mut source = vec![0xFF, 0xD8];
        source.extend_from_slice(&[0xFF, 0xE1, 0, 7, b'E', b'x', b'i', b'f', 0]);
        source.extend_from_slice(&[0xFF, 0xD9]);
        let mut target = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, b'J', b'F', 0xFF, 0xD9];
        copy_jpeg_metadata(&source, &mut target);
        assert!(target.windows(4).any(|w| w == b"Exif"));
        assert!(!target.windows(2).any(|w| w == [0xFF, 0xE0]));
        assert_eq!(&target[target.len() - 2..], &[0xFF, 0xD9]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn heic_round_trip_preserves_dimensions_and_metadata_on_resave() {
        let dir = std::env::temp_dir().join(format!("ffl_heic_codec_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("photo.heic");
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(37, 23, |x, y| {
            Rgb([(x * 5) as u8, (y * 7) as u8, 100])
        }));
        save(&img, &path, 90).unwrap();
        let decoded = open(&path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (37, 23));

        let mut source_jpeg = Vec::new();
        img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut source_jpeg, 100))
            .unwrap();
        source_jpeg.splice(2..2, [0xFF, 0xE1, 0, 14, b'E', b'x', b'i', b'f', 0, 0, b't', b'e', b's', b't', 0, 0]);
        fs::write(&path, encode_heic(source_jpeg, 90).unwrap()).unwrap();
        save(&decoded, &path, 95).unwrap();
        let metadata = existing_heic_metadata(&path).unwrap();
        assert!(metadata.windows(4).any(|w| w == b"Exif"));
        assert_eq!((open(&path).unwrap().width(), open(&path).unwrap().height()), (37, 23));
        let _ = fs::remove_dir_all(&dir);
    }
}

use crate::error::{ConvertError, Result};
use crate::format::Format;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const SNIFF_LEN: usize = 8192;

/// Stream-level metadata probed from media containers (via `ffprobe` when available).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaStreamInfo {
    pub has_video: bool,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub duration_secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u32>,
}

/// Complete inspection result for an input file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputInspection {
    pub format: Format,
    pub extension_format: Option<Format>,
    pub extension_mismatch: bool,
    pub file_size: u64,
    pub detection_method: String,
    pub media: Option<MediaStreamInfo>,
}

/// Inspect an input file by reading its magic bytes / container headers (never trusting only
/// the file extension).
pub fn inspect_file(path: &Path) -> Result<InputInspection> {
    if !path.exists() {
        return Err(ConvertError::InputNotFound(path.to_path_buf()));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|e| ConvertError::io(format!("reading metadata for {}", path.display()), e))?;
    if !metadata.is_file() {
        return Err(ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: "path is not a regular file".to_string(),
        });
    }
    let file_size = metadata.len();
    if file_size == 0 {
        return Err(ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: "file is empty (0 bytes)".to_string(),
        });
    }

    let mut file =
        File::open(path).map_err(|e| ConvertError::io(format!("opening {}", path.display()), e))?;
    let mut buf = vec![0u8; SNIFF_LEN.min(file_size as usize)];
    let n = file
        .read(&mut buf)
        .map_err(|e| ConvertError::io(format!("reading header of {}", path.display()), e))?;
    buf.truncate(n);

    let ext_fmt = Format::from_path(path);
    let (format, method) = detect_bytes(&buf, ext_fmt, path)?;

    let extension_mismatch = ext_fmt.is_some_and(|e| e != format);

    Ok(InputInspection {
        format,
        extension_format: ext_fmt,
        extension_mismatch,
        file_size,
        detection_method: method.to_string(),
        media: None,
    })
}

/// Detect format from leading bytes, with optional extension hint strictly for disambiguating
/// plain-text structured formats (CSV/YAML/TOML) after confirming the bytes are valid UTF-8 text.
pub fn detect_bytes(
    buf: &[u8],
    ext_hint: Option<Format>,
    path: &Path,
) -> Result<(Format, &'static str)> {
    // 1. Exact binary signatures & container box inspection (highest confidence).
    if let Some((fmt, method)) = detect_binary_magic(buf, path) {
        return Ok((fmt, method));
    }

    // 2. Fallback to `infer` crate for standard magic numbers.
    if let Some(kind) = infer::get(buf) {
        if let Some(fmt) = map_infer_mime(kind.mime_type(), buf, path) {
            return Ok((fmt, "magic_bytes(infer)"));
        }
    }

    // 3. Text-based formats: ensure the header is valid UTF-8 without NUL bytes.
    if !buf.contains(&0) {
        if let Ok(text) = std::str::from_utf8(buf) {
            let trimmed = text.trim_start_matches('\u{feff}').trim_start();
            if is_svg_text(trimmed) {
                return Ok((Format::Svg, "xml_svg_signature"));
            }
            if let Some((fmt, method)) = detect_structured_text(trimmed, ext_hint, path) {
                return Ok((fmt, method));
            }
        }
    }

    Err(ConvertError::InvalidInput {
        path: path.to_path_buf(),
        reason: "unrecognized file signature (magic bytes do not match any supported format)"
            .to_string(),
    })
}

fn detect_binary_magic(buf: &[u8], path: &Path) -> Option<(Format, &'static str)> {
    // PNG
    if buf.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some((Format::Png, "magic_bytes(png)"));
    }
    // JPEG
    if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF {
        return Some((Format::Jpeg, "magic_bytes(jpeg)"));
    }
    // GIF87a / GIF89a
    if buf.starts_with(b"GIF87a") || buf.starts_with(b"GIF89a") {
        return Some((Format::Gif, "magic_bytes(gif)"));
    }
    // PDF (allow small leading whitespace/BOM before %PDF-)
    if buf.starts_with(b"%PDF-") || buf.windows(5).take(16).any(|w| w == b"%PDF-") {
        return Some((Format::Pdf, "magic_bytes(pdf)"));
    }
    // TIFF (little-endian or big-endian)
    if buf.starts_with(&[b'I', b'I', 0x2A, 0x00]) || buf.starts_with(&[b'M', b'M', 0x00, 0x2A]) {
        return Some((Format::Tiff, "magic_bytes(tiff)"));
    }
    // BMP
    if buf.len() >= 14 && buf.starts_with(b"BM") {
        // Basic sanity: bytes 6..10 are reserved (0) in standard BMP headers.
        if buf[6..10] == [0, 0, 0, 0] {
            return Some((Format::Bmp, "magic_bytes(bmp)"));
        }
    }
    // ICO
    if buf.len() >= 6 && buf[0..4] == [0x00, 0x00, 0x01, 0x00] {
        let count = u16::from_le_bytes([buf[4], buf[5]]);
        if count > 0 {
            return Some((Format::Ico, "magic_bytes(ico)"));
        }
    }
    // RIFF container: WebP, WAV, AVI
    if buf.len() >= 12 && &buf[0..4] == b"RIFF" {
        match &buf[8..12] {
            b"WEBP" => return Some((Format::Webp, "magic_bytes(riff/webp)")),
            b"WAVE" => return Some((Format::Wav, "magic_bytes(riff/wave)")),
            b"AVI " => return Some((Format::Avi, "magic_bytes(riff/avi)")),
            _ => {}
        }
    }
    // ISOBMFF (ftyp box): AVIF, MOV, M4A, MP4
    if buf.len() >= 12 && &buf[4..8] == b"ftyp" {
        return classify_isobmff(buf);
    }
    // EBML (Matroska / WebM)
    if buf.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        if find_subslice(buf, b"webm") {
            return Some((Format::Webm, "magic_bytes(ebml/webm)"));
        }
        return Some((Format::Mkv, "magic_bytes(ebml/matroska)"));
    }
    // FLAC
    if buf.starts_with(b"fLaC") {
        return Some((Format::Flac, "magic_bytes(flac)"));
    }
    // Ogg container (Opus vs Vorbis/Ogg)
    if buf.starts_with(b"OggS") {
        if find_subslice(buf, b"OpusHead") {
            return Some((Format::Opus, "magic_bytes(ogg/opus)"));
        }
        return Some((Format::Ogg, "magic_bytes(ogg)"));
    }
    // MP3 (ID3 tag or MPEG Layer III frame sync)
    if buf.starts_with(b"ID3") {
        return Some((Format::Mp3, "magic_bytes(mp3/id3)"));
    }
    if buf.len() >= 2 && buf[0] == 0xFF && matches!(buf[1] & 0xFE, 0xFA | 0xF2 | 0xE2) {
        return Some((Format::Mp3, "magic_bytes(mp3/sync)"));
    }
    // ADTS AAC frame sync
    if buf.len() >= 2 && buf[0] == 0xFF && (buf[1] == 0xF1 || buf[1] == 0xF9) {
        return Some((Format::Aac, "magic_bytes(aac/adts)"));
    }
    // ZIP (local file header or empty archive EOCD)
    if buf.starts_with(&[0x50, 0x4B, 0x03, 0x04]) || buf.starts_with(&[0x50, 0x4B, 0x05, 0x06]) {
        return Some((Format::Zip, "magic_bytes(zip)"));
    }
    // GZIP -> verify if inner stream is tar (TAR.GZ)
    if buf.starts_with(&[0x1F, 0x8B]) && is_gzip_tar(path) {
        return Some((Format::TarGz, "magic_bytes(gzip/tar)"));
    }
    // ZSTD -> verify if inner stream is tar (TAR.ZST)
    if buf.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) && is_zstd_tar(path) {
        return Some((Format::TarZst, "magic_bytes(zstd/tar)"));
    }
    None
}

fn classify_isobmff(buf: &[u8]) -> Option<(Format, &'static str)> {
    let box_size = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let end = box_size.min(buf.len()).max(12);
    let major = &buf[8..12];
    let compat_region = if end > 16 { &buf[16..end] } else { &[] };

    if major == b"avif" || major == b"avis" || has_brand(compat_region, b"avif") {
        return Some((Format::Avif, "magic_bytes(isobmff/avif)"));
    }
    if major == b"qt  " {
        return Some((Format::Mov, "magic_bytes(isobmff/mov)"));
    }
    if major == b"M4A " || major == b"M4B " {
        return Some((Format::M4a, "magic_bytes(isobmff/m4a)"));
    }
    // General MP4 brands
    Some((Format::Mp4, "magic_bytes(isobmff/mp4)"))
}

fn has_brand(region: &[u8], brand: &[u8; 4]) -> bool {
    region.chunks_exact(4).any(|chunk| chunk == brand)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn is_gzip_tar(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut decoder = flate2::read::GzDecoder::new(file);
    let mut header = [0u8; 512];
    if decoder.read_exact(&mut header).is_ok() {
        return looks_like_tar_header(&header);
    }
    // Empty tar.gz fallback: accept if extension explicitly says tar.gz / tgz
    matches!(Format::from_path(path), Some(Format::TarGz))
}

fn is_zstd_tar(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(mut decoder) = zstd::stream::read::Decoder::new(file) else {
        return false;
    };
    let mut header = [0u8; 512];
    if decoder.read_exact(&mut header).is_ok() {
        return looks_like_tar_header(&header);
    }
    matches!(Format::from_path(path), Some(Format::TarZst))
}

fn looks_like_tar_header(header: &[u8; 512]) -> bool {
    // POSIX ustar magic at offset 257 ("ustar\0" or "ustar ")
    if &header[257..262] == b"ustar" {
        return true;
    }
    // Empty tar archive (all zeros)
    header.iter().all(|&b| b == 0)
}

fn map_infer_mime(mime: &str, buf: &[u8], path: &Path) -> Option<Format> {
    match mime {
        "image/png" => Some(Format::Png),
        "image/jpeg" => Some(Format::Jpeg),
        "image/gif" => Some(Format::Gif),
        "image/webp" => Some(Format::Webp),
        "image/avif" => Some(Format::Avif),
        "image/tiff" => Some(Format::Tiff),
        "image/bmp" => Some(Format::Bmp),
        "image/vnd.microsoft.icon" | "image/x-icon" => Some(Format::Ico),
        "video/mp4" => Some(Format::Mp4),
        "video/x-matroska" => {
            if find_subslice(buf, b"webm") {
                Some(Format::Webm)
            } else {
                Some(Format::Mkv)
            }
        }
        "video/webm" => Some(Format::Webm),
        "video/quicktime" => Some(Format::Mov),
        "video/x-msvideo" => Some(Format::Avi),
        "audio/mpeg" => Some(Format::Mp3),
        "audio/x-flac" | "audio/flac" => Some(Format::Flac),
        "audio/x-wav" | "audio/wav" => Some(Format::Wav),
        "audio/ogg" => Some(Format::Ogg),
        "audio/aac" => Some(Format::Aac),
        "audio/m4a" | "audio/mp4" => Some(Format::M4a),
        "application/pdf" => Some(Format::Pdf),
        "application/zip" => Some(Format::Zip),
        "application/gzip" if is_gzip_tar(path) => Some(Format::TarGz),
        "application/zstd" if is_zstd_tar(path) => Some(Format::TarZst),
        _ => None,
    }
}

fn is_svg_text(trimmed: &str) -> bool {
    let prefix = &trimmed[..trimmed.len().min(1024)];
    let lower = prefix.to_ascii_lowercase();
    lower.starts_with("<svg")
        || (lower.starts_with("<?xml") && lower.contains("<svg"))
        || (lower.starts_with("<!doctype svg"))
}

fn detect_structured_text(
    trimmed: &str,
    ext_hint: Option<Format>,
    path: &Path,
) -> Option<(Format, &'static str)> {
    // If file is small enough (<= 16 MB), validate text syntax cleanly when detecting.
    let full_text = std::fs::read_to_string(path).ok();

    // JSON starts with { or [
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Some(ref s) = full_text {
            if serde_json::from_str::<serde_json::Value>(s).is_ok() {
                return Some((Format::Json, "text_parse(json)"));
            }
        }
    }

    // Use extension hint only as a candidate parser, still verifying syntax!
    match ext_hint {
        Some(Format::Toml) => {
            if let Some(ref s) = full_text {
                if toml::from_str::<toml::Value>(s).is_ok() {
                    return Some((Format::Toml, "text_parse(toml)"));
                }
            }
        }
        Some(Format::Yaml) => {
            if let Some(ref s) = full_text {
                if serde_yaml_ng::from_str::<serde_yaml_ng::Value>(s).is_ok() {
                    return Some((Format::Yaml, "text_parse(yaml)"));
                }
            }
        }
        Some(Format::Csv) => {
            if looks_like_csv(trimmed) {
                return Some((Format::Csv, "text_structure(csv)"));
            }
        }
        Some(Format::Json) => {
            if let Some(ref s) = full_text {
                if serde_json::from_str::<serde_json::Value>(s).is_ok() {
                    return Some((Format::Json, "text_parse(json)"));
                }
            }
        }
        _ => {
            // Heuristic without extension hint: try TOML, then YAML, then CSV
            if let Some(ref s) = full_text {
                if s.contains('=') && toml::from_str::<toml::Value>(s).is_ok() {
                    return Some((Format::Toml, "text_parse(toml)"));
                }
                if (trimmed.starts_with("---")
                    || (trimmed.contains(": ") && !trimmed.contains(',')))
                    && serde_yaml_ng::from_str::<serde_yaml_ng::Value>(s).is_ok()
                {
                    return Some((Format::Yaml, "text_parse(yaml)"));
                }
            }
            if looks_like_csv(trimmed) {
                return Some((Format::Csv, "text_structure(csv)"));
            }
        }
    }

    None
}

fn looks_like_csv(trimmed: &str) -> bool {
    let mut lines = trimmed.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else {
        return false;
    };
    if !header.contains(',') {
        return false;
    }
    let header_cols = header.split(',').count();
    if header_cols < 2 {
        return false;
    }
    // Either header-only CSV or at least one consistent data row
    match lines.next() {
        Some(row) => row.contains(','),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn detects_png_even_with_wrong_extension() {
        let mut f = NamedTempFile::with_suffix(".jpg").unwrap();
        f.write_all(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0])
            .unwrap();
        let insp = inspect_file(f.path()).unwrap();
        assert_eq!(insp.format, Format::Png);
        assert_eq!(insp.extension_format, Some(Format::Jpeg));
        assert!(insp.extension_mismatch);
    }

    #[test]
    fn detects_gif_and_svg_and_json() {
        let mut gif = NamedTempFile::with_suffix(".bin").unwrap();
        gif.write_all(b"GIF89a\x01\x00\x01\x00\x00\x00\x00")
            .unwrap();
        assert_eq!(inspect_file(gif.path()).unwrap().format, Format::Gif);

        let mut svg = NamedTempFile::with_suffix(".txt").unwrap();
        svg.write_all(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>")
            .unwrap();
        assert_eq!(inspect_file(svg.path()).unwrap().format, Format::Svg);

        let mut json = NamedTempFile::with_suffix(".dat").unwrap();
        json.write_all(b"{\"hello\": \"world\"}").unwrap();
        assert_eq!(inspect_file(json.path()).unwrap().format, Format::Json);
    }

    #[test]
    fn rejects_random_garbage() {
        let mut f = NamedTempFile::with_suffix(".png").unwrap();
        f.write_all(&[0x00, 0x01, 0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF])
            .unwrap();
        let err = inspect_file(f.path()).unwrap_err();
        assert_eq!(err.exit_code(), crate::error::exit_code::INVALID_INPUT);
    }
}

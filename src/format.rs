use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

/// High-level semantic category of a file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    RasterImage,
    AnimatedImage,
    VectorImage,
    Video,
    Audio,
    Document,
    StructuredData,
    Archive,
}

impl fmt::Display for MediaKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::RasterImage => "raster image",
            Self::AnimatedImage => "animated image",
            Self::VectorImage => "vector image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
            Self::StructuredData => "structured data",
            Self::Archive => "archive",
        };
        f.write_str(s)
    }
}

/// Compile-time capability flags describing what a format can structurally represent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatCapabilities {
    pub kind: MediaKind,
    pub is_raster: bool,
    pub is_vector: bool,
    pub is_animated: bool,
    pub has_visual_frames: bool,
    pub can_contain_audio: bool,
    pub is_paged_document: bool,
    pub is_tabular_data: bool,
    pub is_hierarchical_data: bool,
    pub is_archive: bool,
    pub supports_alpha: bool,
    pub supports_lossless: bool,
}

/// Supported file formats across all domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    // Raster & animated images
    Png,
    Jpeg,
    Webp,
    Avif,
    Tiff,
    Bmp,
    Ico,
    Gif,
    // Vector images
    Svg,
    // Video containers
    Mp4,
    Mkv,
    Webm,
    Mov,
    Avi,
    // Audio formats
    Mp3,
    Flac,
    Wav,
    Ogg,
    Opus,
    Aac,
    M4a,
    // Paged documents
    Pdf,
    // Structured data
    Csv,
    Json,
    Yaml,
    Toml,
    // Archives
    Zip,
    TarGz,
    TarZst,
}

impl Format {
    /// Complete ordered list of all supported formats.
    pub const ALL: &'static [Format] = &[
        // Images
        Self::Png,
        Self::Jpeg,
        Self::Webp,
        Self::Avif,
        Self::Tiff,
        Self::Bmp,
        Self::Ico,
        Self::Gif,
        Self::Svg,
        // Documents
        Self::Pdf,
        // Video
        Self::Mp4,
        Self::Mkv,
        Self::Webm,
        Self::Mov,
        Self::Avi,
        // Audio
        Self::Mp3,
        Self::Flac,
        Self::Wav,
        Self::Ogg,
        Self::Opus,
        Self::Aac,
        Self::M4a,
        // Structured data
        Self::Csv,
        Self::Json,
        Self::Yaml,
        Self::Toml,
        // Archives
        Self::Zip,
        Self::TarGz,
        Self::TarZst,
    ];

    /// Canonical lowercase format name (also default file extension).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Tiff => "tiff",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Gif => "gif",
            Self::Svg => "svg",
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Mov => "mov",
            Self::Avi => "avi",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Ogg => "ogg",
            Self::Opus => "opus",
            Self::Aac => "aac",
            Self::M4a => "m4a",
            Self::Pdf => "pdf",
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
            Self::TarZst => "tar.zst",
        }
    }

    /// File extension used when writing new files of this format.
    pub const fn extension(self) -> &'static str {
        self.name()
    }

    /// Primary MIME type.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Tiff => "image/tiff",
            Self::Bmp => "image/bmp",
            Self::Ico => "image/x-icon",
            Self::Gif => "image/gif",
            Self::Svg => "image/svg+xml",
            Self::Mp4 => "video/mp4",
            Self::Mkv => "video/x-matroska",
            Self::Webm => "video/webm",
            Self::Mov => "video/quicktime",
            Self::Avi => "video/x-msvideo",
            Self::Mp3 => "audio/mpeg",
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
            Self::Ogg => "audio/ogg",
            Self::Opus => "audio/opus",
            Self::Aac => "audio/aac",
            Self::M4a => "audio/mp4",
            Self::Pdf => "application/pdf",
            Self::Csv => "text/csv",
            Self::Json => "application/json",
            Self::Yaml => "application/yaml",
            Self::Toml => "application/toml",
            Self::Zip => "application/zip",
            Self::TarGz => "application/gzip",
            Self::TarZst => "application/zstd",
        }
    }

    /// Recognized CLI names / file extensions for this format.
    pub const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Png => &["png"],
            Self::Jpeg => &["jpg", "jpeg", "jpe"],
            Self::Webp => &["webp"],
            Self::Avif => &["avif"],
            Self::Tiff => &["tiff", "tif"],
            Self::Bmp => &["bmp"],
            Self::Ico => &["ico"],
            Self::Gif => &["gif"],
            Self::Svg => &["svg"],
            Self::Mp4 => &["mp4", "m4v"],
            Self::Mkv => &["mkv"],
            Self::Webm => &["webm"],
            Self::Mov => &["mov"],
            Self::Avi => &["avi"],
            Self::Mp3 => &["mp3"],
            Self::Flac => &["flac"],
            Self::Wav => &["wav", "wave"],
            Self::Ogg => &["ogg", "oga"],
            Self::Opus => &["opus"],
            Self::Aac => &["aac"],
            Self::M4a => &["m4a"],
            Self::Pdf => &["pdf"],
            Self::Csv => &["csv"],
            Self::Json => &["json"],
            Self::Yaml => &["yaml", "yml"],
            Self::Toml => &["toml"],
            Self::Zip => &["zip"],
            Self::TarGz => &["tar.gz", "tgz", "targz"],
            Self::TarZst => &["tar.zst", "tzst", "tarzst", "tar.zstd"],
        }
    }

    /// Strongly typed capabilities for conversion validation and routing.
    pub const fn capabilities(self) -> FormatCapabilities {
        match self {
            Self::Png => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Jpeg => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: false,
            },
            Self::Webp => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Avif => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: false,
            },
            Self::Tiff => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Bmp => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: true,
            },
            Self::Ico => FormatCapabilities {
                kind: MediaKind::RasterImage,
                is_raster: true,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Gif => FormatCapabilities {
                kind: MediaKind::AnimatedImage,
                is_raster: true,
                is_vector: false,
                is_animated: true,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Svg => FormatCapabilities {
                kind: MediaKind::VectorImage,
                is_raster: false,
                is_vector: true,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Mp4 | Self::Mkv | Self::Webm | Self::Mov | Self::Avi => FormatCapabilities {
                kind: MediaKind::Video,
                is_raster: false,
                is_vector: false,
                is_animated: true,
                has_visual_frames: true,
                can_contain_audio: true,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: true,
            },
            Self::Mp3 | Self::Ogg | Self::Opus | Self::Aac | Self::M4a => FormatCapabilities {
                kind: MediaKind::Audio,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: false,
                can_contain_audio: true,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: false,
            },
            Self::Flac | Self::Wav => FormatCapabilities {
                kind: MediaKind::Audio,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: false,
                can_contain_audio: true,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: true,
            },
            Self::Pdf => FormatCapabilities {
                kind: MediaKind::Document,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: true,
                can_contain_audio: false,
                is_paged_document: true,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: true,
                supports_lossless: true,
            },
            Self::Csv => FormatCapabilities {
                kind: MediaKind::StructuredData,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: false,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: true,
                is_hierarchical_data: false,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: true,
            },
            Self::Json | Self::Yaml | Self::Toml => FormatCapabilities {
                kind: MediaKind::StructuredData,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: false,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: true,
                is_hierarchical_data: true,
                is_archive: false,
                supports_alpha: false,
                supports_lossless: true,
            },
            Self::Zip | Self::TarGz | Self::TarZst => FormatCapabilities {
                kind: MediaKind::Archive,
                is_raster: false,
                is_vector: false,
                is_animated: false,
                has_visual_frames: false,
                can_contain_audio: false,
                is_paged_document: false,
                is_tabular_data: false,
                is_hierarchical_data: false,
                is_archive: true,
                supports_alpha: false,
                supports_lossless: true,
            },
        }
    }

    pub const fn kind(self) -> MediaKind {
        self.capabilities().kind
    }

    /// Parse a format from a CLI string or extension (leading dots are ignored).
    pub fn from_name(input: &str) -> Option<Self> {
        let normalized = input.trim().trim_start_matches('.').to_ascii_lowercase();
        Self::ALL
            .iter()
            .find(|&&fmt| fmt.aliases().contains(&normalized.as_str()))
            .copied()
    }

    /// Infer a format from a filesystem path's extension (including compound extensions like `.tar.gz`).
    pub fn from_path(path: &Path) -> Option<Self> {
        let file_name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if file_name.ends_with(".tar.gz") {
            return Some(Self::TarGz);
        }
        if file_name.ends_with(".tar.zst") || file_name.ends_with(".tar.zstd") {
            return Some(Self::TarZst);
        }
        let ext = path.extension()?.to_string_lossy();
        Self::from_name(&ext)
    }

    /// Strip a known (including compound) extension from a file name to produce its stem.
    pub fn stem_without_known_ext(path: &Path) -> String {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output".to_string());
        let lower = name.to_ascii_lowercase();
        for compound in [".tar.gz", ".tar.zst", ".tar.zstd"] {
            if lower.ends_with(compound) && name.len() > compound.len() {
                return name[..name.len() - compound.len()].to_string();
            }
        }
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(name)
    }

    /// Whether this format is a raster image that can be produced as an image target.
    pub const fn is_raster_target(self) -> bool {
        matches!(
            self,
            Self::Png
                | Self::Jpeg
                | Self::Webp
                | Self::Avif
                | Self::Tiff
                | Self::Bmp
                | Self::Ico
                | Self::Gif
        )
    }

    /// Whether this format is a static (non-animated-only) raster target for PDF/video frames.
    pub const fn is_frame_image_target(self) -> bool {
        matches!(
            self,
            Self::Png | Self::Jpeg | Self::Webp | Self::Avif | Self::Tiff | Self::Bmp | Self::Ico
        )
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aliases_and_compound_extensions() {
        assert_eq!(Format::from_name("JPG"), Some(Format::Jpeg));
        assert_eq!(Format::from_name(".yml"), Some(Format::Yaml));
        assert_eq!(Format::from_name("tar.gz"), Some(Format::TarGz));
        assert_eq!(Format::from_name("tzst"), Some(Format::TarZst));
        assert_eq!(
            Format::from_path(Path::new("/tmp/archive.tar.gz")),
            Some(Format::TarGz)
        );
        assert_eq!(
            Format::from_path(Path::new("backup.tar.zst")),
            Some(Format::TarZst)
        );
        assert_eq!(
            Format::stem_without_known_ext(Path::new("/a/b/archive.tar.gz")),
            "archive"
        );
    }
}

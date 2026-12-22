use crate::detect::MediaStreamInfo;
use crate::error::{ConvertError, Result};
use crate::format::{Format, MediaKind};
use crate::options::QualityPreset;
use serde::{Deserialize, Serialize};

/// Concrete conversion route selected by the capability graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum ConversionRoute {
    ImageToImage {
        source: Format,
        target: Format,
    },
    SvgToImage {
        target: Format,
    },
    ImageToPdf {
        source: Format,
        jpeg_passthrough: bool,
    },
    PdfToImage {
        target: Format,
    },
    VideoToVideo {
        source: Format,
        target: Format,
        remux_fast_path: bool,
    },
    VideoToGif {
        source: Format,
    },
    GifToVideo {
        target: Format,
    },
    VideoToAudio {
        source: Format,
        target: Format,
        stream_copy_codec: Option<String>,
    },
    VideoToImage {
        source: Format,
        target: Format,
    },
    AudioToAudio {
        source: Format,
        target: Format,
        stream_copy_codec: Option<String>,
    },
    DataToData {
        source: Format,
        target: Format,
    },
    ArchiveToArchive {
        source: Format,
        target: Format,
    },
}

impl ConversionRoute {
    /// Human-readable description of the route (including any fast-path optimization).
    pub fn description(&self) -> String {
        match self {
            Self::ImageToImage { source, target } => {
                format!("raster image convert ({source} -> {target})")
            }
            Self::SvgToImage { target } => format!("SVG rasterization (svg -> {target})"),
            Self::ImageToPdf {
                source,
                jpeg_passthrough: true,
            } => format!("image to PDF ({source} -> pdf, zero-reencode JPEG passthrough)"),
            Self::ImageToPdf {
                source,
                jpeg_passthrough: false,
            } => format!("image to PDF ({source} -> pdf, FlateDecode)"),
            Self::PdfToImage { target } => format!("PDF page rasterization (pdf -> {target})"),
            Self::VideoToVideo {
                source,
                target,
                remux_fast_path: true,
            } => format!("video container remux ({source} -> {target}, stream-copy fast path)"),
            Self::VideoToVideo {
                source,
                target,
                remux_fast_path: false,
            } => format!("video transcode ({source} -> {target})"),
            Self::VideoToGif { source } => {
                format!("video to palette-optimized GIF ({source} -> gif, two-pass palette)")
            }
            Self::GifToVideo { target } => format!("animated GIF to video (gif -> {target})"),
            Self::VideoToAudio {
                source,
                target,
                stream_copy_codec: Some(codec),
            } => format!(
                "video audio extraction ({source} -> {target}, zero-reencode {codec} stream copy)"
            ),
            Self::VideoToAudio {
                source,
                target,
                stream_copy_codec: None,
            } => format!("video audio extraction ({source} -> {target}, transcode)"),
            Self::VideoToImage { source, target } => {
                format!("video frame extraction ({source} -> {target})")
            }
            Self::AudioToAudio {
                source,
                target,
                stream_copy_codec: Some(codec),
            } => format!(
                "audio container remux ({source} -> {target}, zero-reencode {codec} stream copy)"
            ),
            Self::AudioToAudio {
                source,
                target,
                stream_copy_codec: None,
            } => format!("audio transcode ({source} -> {target})"),
            Self::DataToData { source, target } => {
                format!("structured data convert ({source} -> {target})")
            }
            Self::ArchiveToArchive { source, target } => {
                format!("archive repack ({source} -> {target})")
            }
        }
    }

    pub fn is_fast_path(&self) -> bool {
        matches!(
            self,
            Self::ImageToPdf {
                jpeg_passthrough: true,
                ..
            } | Self::VideoToVideo {
                remux_fast_path: true,
                ..
            } | Self::VideoToAudio {
                stream_copy_codec: Some(_),
                ..
            } | Self::AudioToAudio {
                stream_copy_codec: Some(_),
                ..
            }
        )
    }

    /// Whether this route requires external `ffmpeg`/`ffprobe` binaries.
    pub fn requires_ffmpeg(&self) -> bool {
        matches!(
            self,
            Self::VideoToVideo { .. }
                | Self::VideoToGif { .. }
                | Self::GifToVideo { .. }
                | Self::VideoToAudio { .. }
                | Self::VideoToImage { .. }
                | Self::AudioToAudio { .. }
        )
    }

    /// Whether this route requires an external PDF renderer (`pdftoppm` / `pdftocairo` / `mutool`).
    pub fn requires_pdf_renderer(&self) -> bool {
        matches!(self, Self::PdfToImage { .. })
    }
}

/// Return all logical target formats supported for a given source format.
pub fn valid_targets(source: Format) -> Vec<Format> {
    Format::ALL
        .iter()
        .copied()
        .filter(|&target| plan_route(source, target, None, QualityPreset::Balanced).is_ok())
        .collect()
}

/// Validate a conversion against the strongly typed capability graph and optional runtime
/// stream probe info, returning either a concrete [`ConversionRoute`] or an actionable rejection.
pub fn plan_route(
    source: Format,
    target: Format,
    media: Option<&MediaStreamInfo>,
    quality: QualityPreset,
) -> Result<ConversionRoute> {
    let src_cap = source.capabilities();
    let dst_cap = target.capabilities();

    // Same-format conversions are allowed for re-encoding images/video/audio with different
    // presets (e.g., optimizing a PNG/JPEG/MP4), except nonsensical no-ops like SVG -> SVG or PDF -> PDF.
    if source == target {
        match source {
            Format::Svg | Format::Pdf => {
                let suggestions = suggestion_names(source);
                return Err(ConvertError::unsupported(
                    source.name(),
                    target.name(),
                    format!("converting {source} to itself is a no-op"),
                    &suggestions,
                ));
            }
            _ => {}
        }
    }

    match (src_cap.kind, dst_cap.kind) {
        // --- Raster Image -> Raster / Animated Image ---
        (MediaKind::RasterImage, MediaKind::RasterImage | MediaKind::AnimatedImage) => {
            Ok(ConversionRoute::ImageToImage { source, target })
        }

        // --- Animated Image (GIF) -> Raster Image / GIF ---
        (MediaKind::AnimatedImage, MediaKind::RasterImage | MediaKind::AnimatedImage) => {
            Ok(ConversionRoute::ImageToImage { source, target })
        }

        // --- Animated Image (GIF) -> Video ---
        (MediaKind::AnimatedImage, MediaKind::Video) => Ok(ConversionRoute::GifToVideo { target }),

        // --- Vector (SVG) -> Raster Image ---
        (MediaKind::VectorImage, MediaKind::RasterImage | MediaKind::AnimatedImage) => {
            Ok(ConversionRoute::SvgToImage { target })
        }

        // --- Images (Raster / Animated / Vector) -> PDF ---
        (
            MediaKind::RasterImage | MediaKind::AnimatedImage | MediaKind::VectorImage,
            MediaKind::Document,
        ) if target == Format::Pdf => Ok(ConversionRoute::ImageToPdf {
            source,
            jpeg_passthrough: source == Format::Jpeg,
        }),

        // --- PDF -> Raster Image(s) ---
        (MediaKind::Document, MediaKind::RasterImage)
            if source == Format::Pdf && target.is_frame_image_target() =>
        {
            Ok(ConversionRoute::PdfToImage { target })
        }

        // --- Video -> Video ---
        (MediaKind::Video, MediaKind::Video) => {
            if let Some(info) = media {
                if !info.has_video {
                    return Err(ConvertError::unsupported(
                        source.name(),
                        target.name(),
                        "input container has no video stream",
                        &["mp3", "m4a", "flac", "wav", "opus"],
                    ));
                }
            }
            let remux_fast_path = can_remux_video(source, target, media, quality);
            Ok(ConversionRoute::VideoToVideo {
                source,
                target,
                remux_fast_path,
            })
        }

        // --- Video -> GIF ---
        (MediaKind::Video, MediaKind::AnimatedImage) if target == Format::Gif => {
            if let Some(info) = media {
                if !info.has_video {
                    return Err(ConvertError::unsupported(
                        source.name(),
                        target.name(),
                        "input file has no video stream to render as GIF",
                        &["mp3", "m4a", "flac", "wav"],
                    ));
                }
            }
            Ok(ConversionRoute::VideoToGif { source })
        }

        // --- Video -> Audio extraction ---
        (MediaKind::Video, MediaKind::Audio) => {
            if let Some(info) = media {
                if !info.has_audio {
                    return Err(ConvertError::unsupported(
                        source.name(),
                        target.name(),
                        format!(
                            "input video ({source}) contains no audio stream to extract"
                        ),
                        &["mp4", "mkv", "webm", "gif", "png", "jpg"],
                    ));
                }
            }
            let stream_copy_codec = detect_audio_stream_copy(media, target);
            Ok(ConversionRoute::VideoToAudio {
                source,
                target,
                stream_copy_codec,
            })
        }

        // --- Video -> Image frame/thumbnail ---
        (MediaKind::Video, MediaKind::RasterImage) if target.is_frame_image_target() => {
            if let Some(info) = media {
                if !info.has_video {
                    return Err(ConvertError::unsupported(
                        source.name(),
                        target.name(),
                        "input container has no video stream to extract a frame from",
                        &["mp3", "m4a", "flac", "wav"],
                    ));
                }
            }
            Ok(ConversionRoute::VideoToImage { source, target })
        }

        // --- Audio -> Audio ---
        (MediaKind::Audio, MediaKind::Audio) => {
            if let Some(info) = media {
                if !info.has_audio {
                    return Err(ConvertError::unsupported(
                        source.name(),
                        target.name(),
                        "input file contains no audio stream",
                        &[],
                    ));
                }
            }
            let stream_copy_codec = if source != target && quality == QualityPreset::Lossless {
                detect_audio_stream_copy(media, target)
            } else {
                None
            };
            Ok(ConversionRoute::AudioToAudio {
                source,
                target,
                stream_copy_codec,
            })
        }

        // --- Structured Data <-> Structured Data ---
        (MediaKind::StructuredData, MediaKind::StructuredData) => {
            Ok(ConversionRoute::DataToData { source, target })
        }

        // --- Archive <-> Archive ---
        (MediaKind::Archive, MediaKind::Archive) => {
            Ok(ConversionRoute::ArchiveToArchive { source, target })
        }

        // --- Explicit, helpful rejections for nonsensical conversions ---
        (MediaKind::AnimatedImage, MediaKind::Audio) => Err(ConvertError::unsupported(
            source.name(),
            target.name(),
            format!(
                "{source} is an animated image format with no audio stream; converting to audio ({target}) is not possible"
            ),
            &["mp4", "webm", "mkv", "png", "webp", "pdf"],
        )),

        (MediaKind::RasterImage | MediaKind::VectorImage, MediaKind::Audio) => {
            Err(ConvertError::unsupported(
                source.name(),
                target.name(),
                format!(
                    "{source} is a static {kind} with no audio track; converting to audio ({target}) is not supported",
                    kind = src_cap.kind
                ),
                &["png", "jpg", "webp", "avif", "tiff", "pdf"],
            ))
        }

        (MediaKind::RasterImage | MediaKind::VectorImage, MediaKind::Video) => {
            Err(ConvertError::unsupported(
                source.name(),
                target.name(),
                format!(
                    "{source} is a static {kind}, not a video or animation; converting directly to video ({target}) is not supported",
                    kind = src_cap.kind
                ),
                &["png", "jpg", "webp", "avif", "pdf"],
            ))
        }

        (_, MediaKind::VectorImage) => Err(ConvertError::unsupported(
            source.name(),
            target.name(),
            "converting raster/media/document inputs to vector SVG requires lossy vector tracing and is not supported",
            &suggestion_names(source),
        )),

        (
            MediaKind::Audio,
            MediaKind::RasterImage
            | MediaKind::AnimatedImage
            | MediaKind::Video
            | MediaKind::Document,
        ) => Err(ConvertError::unsupported(
            source.name(),
            target.name(),
            format!(
                "{source} is an audio-only format with no visual frames; converting to {kind} ({target}) is not supported",
                kind = dst_cap.kind
            ),
            &["mp3", "flac", "wav", "ogg", "opus", "aac", "m4a"],
        )),

        (MediaKind::Document, MediaKind::Audio | MediaKind::Video | MediaKind::AnimatedImage) => {
            Err(ConvertError::unsupported(
                source.name(),
                target.name(),
                format!(
                    "{source} is a paged document without audio or video streams; convert to raster images instead"
                ),
                &["png", "jpg", "webp", "tiff"],
            ))
        }

        _ => Err(ConvertError::unsupported(
            source.name(),
            target.name(),
            format!(
                "converting {} ({}) to {} ({}) is not a logical conversion",
                src_cap.kind, source, dst_cap.kind, target
            ),
            &suggestion_names(source),
        )),
    }
}

/// Check whether an audio stream codec can be losslessly stream-copied into `target`.
pub fn detect_audio_stream_copy(media: Option<&MediaStreamInfo>, target: Format) -> Option<String> {
    let codec = media?.audio_codec.as_deref()?.to_ascii_lowercase();
    let compatible = match target {
        Format::M4a | Format::Aac => codec == "aac",
        Format::Mp3 => codec == "mp3",
        Format::Flac => codec == "flac",
        Format::Opus => codec == "opus",
        Format::Ogg => matches!(codec.as_str(), "vorbis" | "opus" | "flac"),
        Format::Wav => codec.starts_with("pcm_"),
        _ => false,
    };
    if compatible {
        Some(codec)
    } else {
        None
    }
}

/// Check whether a video container swap can use `-c copy` (zero-reencode remux).
pub fn can_remux_video(
    source: Format,
    target: Format,
    media: Option<&MediaStreamInfo>,
    quality: QualityPreset,
) -> bool {
    if source == target {
        return false;
    }
    let Some(info) = media else {
        // Without probe info we only mark lossless remux candidate conservatively.
        return quality == QualityPreset::Lossless
            && matches!(
                (source, target),
                (Format::Mkv, Format::Mp4)
                    | (Format::Mp4, Format::Mkv)
                    | (Format::Mov, Format::Mp4)
                    | (Format::Mp4, Format::Mov)
                    | (Format::Mov, Format::Mkv)
                    | (Format::Mkv, Format::Mov)
            );
    };

    let vcodec = info
        .video_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let acodec = info
        .audio_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    let video_ok = match target {
        Format::Mp4 | Format::Mov => matches!(vcodec.as_str(), "h264" | "hevc" | "mpeg4" | "av1"),
        Format::Mkv => !vcodec.is_empty(),
        Format::Webm => matches!(vcodec.as_str(), "vp8" | "vp9" | "av1"),
        Format::Avi => matches!(vcodec.as_str(), "mpeg4" | "mjpeg" | "h264"),
        _ => false,
    };

    let audio_ok = if !info.has_audio {
        true
    } else {
        match target {
            Format::Mp4 | Format::Mov => matches!(acodec.as_str(), "aac" | "mp3" | "ac3" | "alac"),
            Format::Mkv => !acodec.is_empty(),
            Format::Webm => matches!(acodec.as_str(), "opus" | "vorbis"),
            Format::Avi => matches!(acodec.as_str(), "mp3" | "pcm_s16le" | "ac3"),
            _ => false,
        }
    };

    // Remux automatically when codecs are already compatible for Balanced/Lossless container swaps.
    video_ok && audio_ok && matches!(quality, QualityPreset::Balanced | QualityPreset::Lossless)
}

fn suggestion_names(source: Format) -> Vec<&'static str> {
    match source.kind() {
        MediaKind::RasterImage => vec!["png", "jpg", "webp", "avif", "tiff", "bmp", "ico", "pdf"],
        MediaKind::AnimatedImage => vec!["mp4", "webm", "mkv", "png", "webp", "pdf"],
        MediaKind::VectorImage => vec!["png", "jpg", "webp", "tiff", "pdf"],
        MediaKind::Video => vec![
            "mp4", "mkv", "webm", "mov", "gif", "mp3", "m4a", "flac", "png",
        ],
        MediaKind::Audio => vec!["mp3", "flac", "wav", "ogg", "opus", "aac", "m4a"],
        MediaKind::Document => vec!["png", "jpg", "webp", "tiff"],
        MediaKind::StructuredData => vec!["csv", "json", "yaml", "toml"],
        MediaKind::Archive => vec!["zip", "tar.gz", "tar.zst"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_nonsensical_conversions() {
        let cases = [
            (Format::Gif, Format::Mp3),
            (Format::Png, Format::Wav),
            (Format::Jpeg, Format::Mp4),
            (Format::Mp3, Format::Png),
            (Format::Flac, Format::Pdf),
            (Format::Pdf, Format::Mp3),
            (Format::Png, Format::Svg),
            (Format::Csv, Format::Png),
            (Format::Zip, Format::Mp4),
        ];
        for (src, dst) in cases {
            let err = plan_route(src, dst, None, QualityPreset::Balanced).unwrap_err();
            assert_eq!(
                err.exit_code(),
                crate::error::exit_code::UNSUPPORTED_CONVERSION,
                "{src} -> {dst} should be rejected"
            );
        }
    }

    #[test]
    fn selects_fast_paths_when_compatible() {
        let mp4_aac = MediaStreamInfo {
            has_video: true,
            has_audio: true,
            video_codec: Some("h264".into()),
            audio_codec: Some("aac".into()),
            ..Default::default()
        };
        let route = plan_route(
            Format::Mp4,
            Format::M4a,
            Some(&mp4_aac),
            QualityPreset::Balanced,
        )
        .unwrap();
        assert!(route.is_fast_path());

        let remux = plan_route(
            Format::Mkv,
            Format::Mp4,
            Some(&mp4_aac),
            QualityPreset::Balanced,
        )
        .unwrap();
        assert!(remux.is_fast_path());

        let jpg_pdf = plan_route(Format::Jpeg, Format::Pdf, None, QualityPreset::Balanced).unwrap();
        assert!(jpg_pdf.is_fast_path());
    }

    #[test]
    fn rejects_video_to_audio_when_video_has_no_audio_stream() {
        let silent_video = MediaStreamInfo {
            has_video: true,
            has_audio: false,
            video_codec: Some("h264".into()),
            ..Default::default()
        };
        let err = plan_route(
            Format::Mp4,
            Format::Mp3,
            Some(&silent_video),
            QualityPreset::Balanced,
        )
        .unwrap_err();
        assert_eq!(
            err.exit_code(),
            crate::error::exit_code::UNSUPPORTED_CONVERSION
        );
    }
}

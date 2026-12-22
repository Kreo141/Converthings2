use crate::atomic::AtomicOutput;
use crate::cancel::CancellationController;
use crate::convert::image as img_conv;
use crate::convert::{ConvertContext, ConvertResult, Converter};
use crate::detect::MediaStreamInfo;
use crate::error::{ConvertError, Result};
use crate::format::Format;
use crate::graph::ConversionRoute;
use crate::options::{HwAccelMode, QualityPreset, ToolPaths};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct MediaConverter;

static AVAILABLE_ENCODERS: OnceLock<HashSet<String>> = OnceLock::new();
static FAILED_HW_ENCODERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn failed_hw_cache() -> &'static Mutex<HashSet<String>> {
    FAILED_HW_ENCODERS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Locate the `ffmpeg` binary via explicit option or `PATH`.
pub fn find_ffmpeg(tools: &ToolPaths) -> Result<PathBuf> {
    if let Some(ref p) = tools.ffmpeg {
        return Ok(p.clone());
    }
    which::which("ffmpeg").map_err(|_| ConvertError::MissingBackend {
        tool: "ffmpeg".to_string(),
        install_hint: "Install FFmpeg (`sudo apt install ffmpeg` on Debian/Ubuntu, `winget install Gyan.FFmpeg` or `scoop install ffmpeg` on Windows) or pass `--ffmpeg-path`.".to_string(),
    })
}

/// Locate the `ffprobe` binary via explicit option, sibling of `ffmpeg`, or `PATH`.
pub fn find_ffprobe(tools: &ToolPaths) -> Result<PathBuf> {
    if let Some(ref p) = tools.ffprobe {
        return Ok(p.clone());
    }
    if let Some(ref ffmpeg) = tools.ffmpeg {
        if let Some(parent) = ffmpeg.parent() {
            let name = if cfg!(windows) {
                "ffprobe.exe"
            } else {
                "ffprobe"
            };
            let sibling = parent.join(name);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }
    which::which("ffprobe").map_err(|_| ConvertError::MissingBackend {
        tool: "ffprobe".to_string(),
        install_hint: "Install FFmpeg (which bundles ffprobe) or pass `--ffprobe-path`."
            .to_string(),
    })
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    sample_rate: Option<String>,
    channels: Option<u32>,
    disposition: Option<FfprobeDisposition>,
}

#[derive(Debug, Deserialize)]
struct FfprobeDisposition {
    attached_pic: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

/// Probe media container streams via `ffprobe`.
pub fn probe_media(path: &Path, tools: &ToolPaths) -> Result<MediaStreamInfo> {
    let ffprobe = find_ffprobe(tools)?;
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ConvertError::io("spawning ffprobe", e))?;

    if !output.status.success() {
        return Err(ConvertError::failed(
            format!("probing media streams of {}", path.display()),
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout).map_err(|e| {
        ConvertError::failed(
            format!("parsing ffprobe JSON for {}", path.display()),
            e.to_string(),
        )
    })?;

    let mut info = MediaStreamInfo::default();
    if let Some(fmt) = parsed.format {
        info.duration_secs = fmt.duration.and_then(|d| d.parse::<f64>().ok());
    }

    for stream in parsed.streams {
        let is_attached_pic = stream
            .disposition
            .as_ref()
            .and_then(|d| d.attached_pic)
            .unwrap_or(0)
            == 1;

        match stream.codec_type.as_deref() {
            Some("video") if !is_attached_pic => {
                if !info.has_video {
                    info.has_video = true;
                    info.video_codec = stream.codec_name;
                    info.width = stream.width;
                    info.height = stream.height;
                }
            }
            Some("audio") if !info.has_audio => {
                info.has_audio = true;
                info.audio_codec = stream.codec_name;
                info.audio_sample_rate = stream.sample_rate.and_then(|s| s.parse::<u32>().ok());
                info.audio_channels = stream.channels;
            }
            _ => {}
        }
    }

    Ok(info)
}

/// Query and cache encoders supported by the local `ffmpeg` build.
fn available_encoders(ffmpeg: &Path) -> &'static HashSet<String> {
    AVAILABLE_ENCODERS.get_or_init(|| {
        let mut set = HashSet::new();
        if let Ok(out) = Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let trimmed = line.trim();
                    // Lines look like: " V..... libx264  libx264 H.264 / AVC ..."
                    let mut parts = trimmed.split_whitespace();
                    if let (Some(flags), Some(name)) = (parts.next(), parts.next()) {
                        if flags.len() == 6 && (flags.starts_with('V') || flags.starts_with('A')) {
                            set.insert(name.to_string());
                        }
                    }
                }
            }
        }
        set
    })
}

fn select_hw_h264_encoder(ffmpeg: &Path, mode: HwAccelMode) -> Option<&'static str> {
    if mode == HwAccelMode::Off {
        return None;
    }
    let encoders = available_encoders(ffmpeg);
    let failed = failed_hw_cache().lock().ok();

    let candidates: &[&'static str] = match mode {
        HwAccelMode::Off => &[],
        HwAccelMode::Nvenc => &["h264_nvenc"],
        HwAccelMode::Vaapi => &["h264_vaapi"],
        HwAccelMode::Qsv => &["h264_qsv"],
        HwAccelMode::Amf => &["h264_amf"],
        HwAccelMode::Auto => {
            if cfg!(windows) {
                &["h264_nvenc", "h264_qsv", "h264_amf"]
            } else {
                &["h264_nvenc", "h264_qsv", "h264_vaapi"]
            }
        }
    };

    for &enc in candidates {
        let previously_failed = failed.as_ref().is_some_and(|f| f.contains(enc));
        if encoders.contains(enc) && !previously_failed {
            return Some(enc);
        }
    }
    None
}

impl Converter for MediaConverter {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult> {
        CancellationController::global().check()?;
        let ffmpeg = find_ffmpeg(&ctx.options.tools)?;

        match &ctx.route {
            ConversionRoute::VideoToVideo {
                target,
                remux_fast_path,
                ..
            } => convert_video_to_video(&ffmpeg, ctx, *target, *remux_fast_path),
            ConversionRoute::VideoToGif { .. } => convert_video_to_gif(&ffmpeg, ctx),
            ConversionRoute::GifToVideo { target } => convert_gif_to_video(&ffmpeg, ctx, *target),
            ConversionRoute::VideoToAudio {
                target,
                stream_copy_codec,
                ..
            } => convert_to_audio(&ffmpeg, ctx, *target, stream_copy_codec.as_deref(), true),
            ConversionRoute::AudioToAudio {
                target,
                stream_copy_codec,
                ..
            } => convert_to_audio(&ffmpeg, ctx, *target, stream_copy_codec.as_deref(), false),
            ConversionRoute::VideoToImage { target, .. } => {
                extract_video_frame(&ffmpeg, ctx, *target)
            }
            other => Err(ConvertError::failed(
                "media converter",
                format!("unexpected route: {other:?}"),
            )),
        }
    }
}

fn convert_video_to_video(
    ffmpeg: &Path,
    ctx: &ConvertContext,
    target: Format,
    remux_fast_path: bool,
) -> Result<ConvertResult> {
    let mut warnings = Vec::new();
    let wants_filter = ctx.options.width.is_some() || ctx.options.fps.is_some();

    // Try stream-copy remux fast path first when compatible and no video filtering requested.
    if remux_fast_path && !wants_filter {
        let atomic = AtomicOutput::new(
            ctx.output.clone(),
            ctx.options.conflict,
            Some(target.extension()),
        )?;
        let mut args = vec![
            "-y".to_string(),
            "-i".to_string(),
            ctx.primary_input().to_string_lossy().into_owned(),
            "-map".to_string(),
            "0:v:0".to_string(),
            "-map".to_string(),
            "0:a?".to_string(),
            "-map_metadata".to_string(),
            "0".to_string(),
            "-c".to_string(),
            "copy".to_string(),
        ];
        if matches!(target, Format::Mp4 | Format::Mov) {
            args.push("-movflags".into());
            args.push("+faststart".into());
        }
        args.push(atomic.temp_path().to_string_lossy().into_owned());

        if run_ffmpeg(ffmpeg, &args, ctx).is_ok() {
            let dest = atomic.commit()?;
            let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            ctx.report_progress(1.0);
            return Ok(ConvertResult {
                outputs: vec![dest],
                bytes_in: ctx.inspection.file_size,
                bytes_out,
                route_description: ctx.route.description(),
                fast_path: true,
                hwaccel_used: None,
                warnings,
            });
        } else {
            warnings.push(
                "Container stream-copy remux failed for source streams; falling back to transcode."
                    .to_string(),
            );
        }
    }

    // Transcode path with optional hardware encoder and automatic CPU fallback.
    let supports_h264 = matches!(target, Format::Mp4 | Format::Mkv | Format::Mov);
    let hw_enc = if supports_h264 && ctx.options.quality != QualityPreset::Lossless {
        select_hw_h264_encoder(ffmpeg, ctx.options.hwaccel)
    } else {
        None
    };

    if let Some(hw) = hw_enc {
        let atomic = AtomicOutput::new(
            ctx.output.clone(),
            ctx.options.conflict,
            Some(target.extension()),
        )?;
        let args = build_video_transcode_args(ctx, target, atomic.temp_path(), Some(hw));
        match run_ffmpeg(ffmpeg, &args, ctx) {
            Ok(()) => {
                let dest = atomic.commit()?;
                let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                ctx.report_progress(1.0);
                return Ok(ConvertResult {
                    outputs: vec![dest],
                    bytes_in: ctx.inspection.file_size,
                    bytes_out,
                    route_description: format!(
                        "video transcode ({} -> {}, hwaccel: {hw})",
                        ctx.inspection.format, target
                    ),
                    fast_path: false,
                    hwaccel_used: Some(hw.to_string()),
                    warnings,
                });
            }
            Err(ConvertError::Cancelled) => return Err(ConvertError::Cancelled),
            Err(_) => {
                if let Ok(mut cache) = failed_hw_cache().lock() {
                    cache.insert(hw.to_string());
                }
                warnings.push(format!(
                    "Hardware encoder `{hw}` unavailable at runtime; automatically fell back to CPU encoder."
                ));
            }
        }
    }

    let atomic = AtomicOutput::new(
        ctx.output.clone(),
        ctx.options.conflict,
        Some(target.extension()),
    )?;
    let args = build_video_transcode_args(ctx, target, atomic.temp_path(), None);
    run_ffmpeg(ffmpeg, &args, ctx)?;
    let dest = atomic.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: ctx.inspection.file_size,
        bytes_out,
        route_description: format!(
            "video transcode ({} -> {}, CPU)",
            ctx.inspection.format, target
        ),
        fast_path: false,
        hwaccel_used: None,
        warnings,
    })
}

fn build_video_transcode_args(
    ctx: &ConvertContext,
    target: Format,
    out_path: &Path,
    hw_encoder: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-y".to_string(),
        "-threads".to_string(),
        ctx.codec_threads.max(1).to_string(),
    ];

    if hw_encoder == Some("h264_vaapi") {
        args.extend(["-vaapi_device".into(), "/dev/dri/renderD128".into()]);
    }

    args.extend([
        "-i".into(),
        ctx.primary_input().to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a?".into(),
        "-map_metadata".into(),
        "0".into(),
    ]);

    // Video filters (scaling / fps / vaapi upload)
    let mut vf_parts: Vec<String> = Vec::new();
    if let Some(fps) = ctx.options.fps {
        vf_parts.push(format!("fps={fps}"));
    }
    if let Some(w) = ctx.options.width {
        vf_parts.push(format!("scale={w}:-2:flags=lanczos"));
    } else {
        // Ensure even dimensions for YUV 4:2:0 encoders
        vf_parts.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }
    if hw_encoder == Some("h264_vaapi") {
        vf_parts.push("format=nv12,hwupload".into());
    }
    if !vf_parts.is_empty() {
        args.push("-vf".into());
        args.push(vf_parts.join(","));
    }

    match target {
        Format::Mp4 | Format::Mov | Format::Mkv => {
            if let Some(hw) = hw_encoder {
                args.extend(["-c:v".into(), hw.into()]);
                if hw == "h264_nvenc" {
                    let cq = match ctx.options.quality {
                        QualityPreset::Fast => "26",
                        QualityPreset::Balanced => "22",
                        QualityPreset::Best | QualityPreset::Lossless => "18",
                    };
                    args.extend(["-cq".into(), cq.into()]);
                }
            } else {
                let (preset, crf) = match ctx.options.quality {
                    QualityPreset::Fast => ("veryfast", "26"),
                    QualityPreset::Balanced => ("medium", "22"),
                    QualityPreset::Best => ("slow", "18"),
                    QualityPreset::Lossless => ("veryslow", "0"),
                };
                args.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    preset.into(),
                    "-crf".into(),
                    crf.into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
            }

            if target == Format::Mkv && ctx.options.quality == QualityPreset::Lossless {
                args.extend(["-c:a".into(), "flac".into()]);
            } else {
                let ab = match ctx.options.quality {
                    QualityPreset::Fast => "128k",
                    QualityPreset::Balanced => "192k",
                    QualityPreset::Best | QualityPreset::Lossless => "256k",
                };
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), ab.into()]);
            }

            if matches!(target, Format::Mp4 | Format::Mov) {
                args.extend(["-movflags".into(), "+faststart".into()]);
            }
        }
        Format::Webm => {
            let (crf, cpu_used) = match ctx.options.quality {
                QualityPreset::Fast => ("35", "5"),
                QualityPreset::Balanced => ("30", "3"),
                QualityPreset::Best => ("24", "1"),
                QualityPreset::Lossless => ("0", "2"),
            };
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                crf.into(),
                "-b:v".into(),
                "0".into(),
                "-cpu-used".into(),
                cpu_used.into(),
                "-row-mt".into(),
                "1".into(),
            ]);
            if ctx.options.quality == QualityPreset::Lossless {
                args.extend(["-lossless".into(), "1".into()]);
            }
            args.extend([
                "-c:a".into(),
                "libopus".into(),
                "-b:a".into(),
                "128k".into(),
            ]);
        }
        Format::Avi => {
            let qscale = match ctx.options.quality {
                QualityPreset::Fast => "7",
                QualityPreset::Balanced => "4",
                QualityPreset::Best | QualityPreset::Lossless => "2",
            };
            args.extend([
                "-c:v".into(),
                "mpeg4".into(),
                "-q:v".into(),
                qscale.into(),
                "-c:a".into(),
                "libmp3lame".into(),
                "-q:a".into(),
                "2".into(),
            ]);
        }
        _ => {}
    }

    args.push(out_path.to_string_lossy().into_owned());
    args
}

/// High-quality Video -> GIF using FFmpeg's two-stage `palettegen` + `paletteuse` filter graph.
fn convert_video_to_gif(ffmpeg: &Path, ctx: &ConvertContext) -> Result<ConvertResult> {
    let atomic = AtomicOutput::new(ctx.output.clone(), ctx.options.conflict, Some("gif"))?;

    let fps = ctx.options.fps.unwrap_or(match ctx.options.quality {
        QualityPreset::Fast => 10,
        QualityPreset::Balanced => 15,
        QualityPreset::Best | QualityPreset::Lossless => 20,
    });

    let scale_expr = if let Some(w) = ctx.options.width {
        format!("scale={w}:-1:flags=lanczos")
    } else {
        match ctx.options.quality {
            QualityPreset::Fast => "scale='min(480,iw)':-1:flags=lanczos".to_string(),
            QualityPreset::Balanced => "scale='min(640,iw)':-1:flags=lanczos".to_string(),
            QualityPreset::Best | QualityPreset::Lossless => {
                "scale=iw:ih:flags=lanczos".to_string()
            }
        }
    };

    let dither = match ctx.options.quality {
        QualityPreset::Fast => "bayer:bayer_scale=3",
        QualityPreset::Balanced => "bayer:bayer_scale=5",
        QualityPreset::Best | QualityPreset::Lossless => "floyd_steinberg",
    };

    let filter_complex = format!(
        "fps={fps},{scale_expr},split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither={dither}"
    );

    let args = vec![
        "-y".into(),
        "-threads".into(),
        ctx.codec_threads.max(1).to_string(),
        "-i".into(),
        ctx.primary_input().to_string_lossy().into_owned(),
        "-filter_complex".into(),
        filter_complex,
        "-loop".into(),
        "0".into(),
        atomic.temp_path().to_string_lossy().into_owned(),
    ];

    run_ffmpeg(ffmpeg, &args, ctx)?;
    let dest = atomic.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: ctx.inspection.file_size,
        bytes_out,
        route_description: ctx.route.description(),
        fast_path: false,
        hwaccel_used: None,
        warnings: Vec::new(),
    })
}

/// Animated GIF -> Video with `yuv420p` and even dimensions for universal player compatibility.
fn convert_gif_to_video(
    ffmpeg: &Path,
    ctx: &ConvertContext,
    target: Format,
) -> Result<ConvertResult> {
    let atomic = AtomicOutput::new(
        ctx.output.clone(),
        ctx.options.conflict,
        Some(target.extension()),
    )?;

    let mut args = vec![
        "-y".to_string(),
        "-threads".to_string(),
        ctx.codec_threads.max(1).to_string(),
        "-i".to_string(),
        ctx.primary_input().to_string_lossy().into_owned(),
        "-an".to_string(),
    ];

    let mut vf = Vec::new();
    if let Some(fps) = ctx.options.fps {
        vf.push(format!("fps={fps}"));
    }
    if let Some(w) = ctx.options.width {
        vf.push(format!("scale={w}:-2:flags=lanczos"));
    } else {
        vf.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }
    args.extend(["-vf".into(), vf.join(",")]);

    match target {
        Format::Mp4 | Format::Mov | Format::Mkv => {
            let (preset, crf) = match ctx.options.quality {
                QualityPreset::Fast => ("veryfast", "25"),
                QualityPreset::Balanced => ("medium", "20"),
                QualityPreset::Best => ("slow", "17"),
                QualityPreset::Lossless => ("veryslow", "0"),
            };
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                preset.into(),
                "-crf".into(),
                crf.into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if matches!(target, Format::Mp4 | Format::Mov) {
                args.extend(["-movflags".into(), "+faststart".into()]);
            }
        }
        Format::Webm => {
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                "28".into(),
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        Format::Avi => {
            args.extend(["-c:v".into(), "mpeg4".into(), "-q:v".into(), "4".into()]);
        }
        _ => {}
    }

    args.push(atomic.temp_path().to_string_lossy().into_owned());
    run_ffmpeg(ffmpeg, &args, ctx)?;
    let dest = atomic.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: ctx.inspection.file_size,
        bytes_out,
        route_description: ctx.route.description(),
        fast_path: false,
        hwaccel_used: None,
        warnings: Vec::new(),
    })
}

/// Video -> Audio extraction or Audio <-> Audio conversion with metadata preservation and
/// automatic stream-copy fast path.
fn convert_to_audio(
    ffmpeg: &Path,
    ctx: &ConvertContext,
    target: Format,
    stream_copy_codec: Option<&str>,
    from_video: bool,
) -> Result<ConvertResult> {
    let mut warnings = Vec::new();
    let atomic = AtomicOutput::new(
        ctx.output.clone(),
        ctx.options.conflict,
        Some(target.extension()),
    )?;

    if let Some(codec) = stream_copy_codec {
        let mut args = vec![
            "-y".to_string(),
            "-i".to_string(),
            ctx.primary_input().to_string_lossy().into_owned(),
            "-vn".to_string(),
            "-map".to_string(),
            "0:a:0".to_string(),
            "-map_metadata".to_string(),
            "0".to_string(),
            "-c:a".to_string(),
            "copy".to_string(),
        ];
        if target == Format::M4a {
            args.extend(["-movflags".into(), "+faststart".into()]);
        }
        args.push(atomic.temp_path().to_string_lossy().into_owned());

        if run_ffmpeg(ffmpeg, &args, ctx).is_ok() {
            let dest = atomic.commit()?;
            let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            ctx.report_progress(1.0);
            return Ok(ConvertResult {
                outputs: vec![dest],
                bytes_in: ctx.inspection.file_size,
                bytes_out,
                route_description: ctx.route.description(),
                fast_path: true,
                hwaccel_used: None,
                warnings,
            });
        }
        warnings.push(format!(
            "Audio stream copy ({codec}) failed for target container; falling back to transcode."
        ));
    }

    let atomic_tx = AtomicOutput::new(
        ctx.output.clone(),
        ctx.options.conflict,
        Some(target.extension()),
    )?;
    let mut args = vec![
        "-y".to_string(),
        "-threads".to_string(),
        ctx.codec_threads.max(1).to_string(),
        "-i".to_string(),
        ctx.primary_input().to_string_lossy().into_owned(),
        "-vn".to_string(),
        "-map".to_string(),
        "0:a:0".to_string(),
        "-map_metadata".to_string(),
        "0".to_string(),
    ];

    match target {
        Format::Mp3 => {
            let q = match ctx.options.quality {
                QualityPreset::Fast => "4",
                QualityPreset::Balanced => "2",
                QualityPreset::Best | QualityPreset::Lossless => "0",
            };
            args.extend(["-c:a".into(), "libmp3lame".into(), "-q:a".into(), q.into()]);
        }
        Format::Flac => {
            let level = match ctx.options.quality {
                QualityPreset::Fast => "1",
                QualityPreset::Balanced => "5",
                QualityPreset::Best | QualityPreset::Lossless => "8",
            };
            args.extend([
                "-c:a".into(),
                "flac".into(),
                "-compression_level".into(),
                level.into(),
            ]);
        }
        Format::Wav => {
            let codec = match ctx.options.quality {
                QualityPreset::Best | QualityPreset::Lossless => "pcm_s24le",
                _ => "pcm_s16le",
            };
            args.extend(["-c:a".into(), codec.into()]);
        }
        Format::Ogg => {
            let q = match ctx.options.quality {
                QualityPreset::Fast => "4",
                QualityPreset::Balanced => "6",
                QualityPreset::Best | QualityPreset::Lossless => "9",
            };
            args.extend(["-c:a".into(), "libvorbis".into(), "-q:a".into(), q.into()]);
        }
        Format::Opus => {
            let br = match ctx.options.quality {
                QualityPreset::Fast => "96k",
                QualityPreset::Balanced => "128k",
                QualityPreset::Best | QualityPreset::Lossless => "192k",
            };
            args.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), br.into()]);
        }
        Format::Aac => {
            let br = match ctx.options.quality {
                QualityPreset::Fast => "128k",
                QualityPreset::Balanced => "192k",
                QualityPreset::Best | QualityPreset::Lossless => "256k",
            };
            args.extend([
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                br.into(),
                "-f".into(),
                "adts".into(),
            ]);
        }
        Format::M4a => {
            let br = match ctx.options.quality {
                QualityPreset::Fast => "128k",
                QualityPreset::Balanced => "192k",
                QualityPreset::Best | QualityPreset::Lossless => "256k",
            };
            args.extend([
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                br.into(),
                "-movflags".into(),
                "+faststart".into(),
            ]);
        }
        _ => {}
    }

    args.push(atomic_tx.temp_path().to_string_lossy().into_owned());
    run_ffmpeg(ffmpeg, &args, ctx)?;
    let dest = atomic_tx.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    let desc = if from_video {
        format!(
            "video audio extraction ({} -> {}, transcode)",
            ctx.inspection.format, target
        )
    } else {
        format!("audio transcode ({} -> {})", ctx.inspection.format, target)
    };

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: ctx.inspection.file_size,
        bytes_out,
        route_description: desc,
        fast_path: false,
        hwaccel_used: None,
        warnings,
    })
}

/// Extract a single video frame/thumbnail via FFmpeg and encode through our pure-Rust image
/// encoder so all raster targets (`PNG`, `JPEG`, `WebP`, `AVIF`, `TIFF`, `BMP`, `ICO`) work
/// identically with atomic commits.
fn extract_video_frame(
    ffmpeg: &Path,
    ctx: &ConvertContext,
    target: Format,
) -> Result<ConvertResult> {
    CancellationController::global().check()?;

    let seek_ts = if let Some(ref ts) = ctx.options.timestamp {
        ts.clone()
    } else if let Some(dur) = ctx.inspection.media.as_ref().and_then(|m| m.duration_secs) {
        let t = (dur * 0.1).clamp(0.0, 1.0);
        format!("{t:.3}")
    } else {
        "0".to_string()
    };

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-ss", &seek_ts, "-i"])
        .arg(ctx.primary_input())
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| ConvertError::io("spawning ffmpeg for video frame extraction", e))?;

    if !out.status.success() || out.stdout.is_empty() {
        return Err(ConvertError::failed(
            "extracting video frame",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }

    ctx.report_progress(0.55);

    let mut img = image::load_from_memory_with_format(&out.stdout, image::ImageFormat::Png)
        .map_err(|e| ConvertError::failed("decoding extracted video frame", e.to_string()))?;

    if let Some(target_w) = ctx.options.width {
        if target_w > 0 && img.width() != target_w {
            let scale = target_w as f64 / img.width().max(1) as f64;
            let target_h = ((img.height() as f64 * scale).round() as u32).max(1);
            img = img.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
        }
    }

    let mut warnings = Vec::new();
    if target == Format::Ico && (img.width() > 256 || img.height() > 256) {
        warnings.push("ICO supports max 256x256; resized extracted frame to fit.".to_string());
        img = img.resize(256, 256, image::imageops::FilterType::Lanczos3);
    }

    let mut atomic = AtomicOutput::new(
        ctx.output.clone(),
        ctx.options.conflict,
        Some(target.extension()),
    )?;
    img_conv::encode_image(
        &img,
        target,
        atomic.as_file_mut(),
        &ctx.options,
        ctx.codec_threads,
    )?;
    let dest = atomic.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: ctx.inspection.file_size,
        bytes_out,
        route_description: ctx.route.description(),
        fast_path: false,
        hwaccel_used: None,
        warnings,
    })
}

/// Execute `ffmpeg` with live progress parsing (`-progress pipe:1`) and responsive Ctrl+C kill.
fn run_ffmpeg(ffmpeg: &Path, extra_args: &[String], ctx: &ConvertContext) -> Result<()> {
    CancellationController::global().check()?;

    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
    ]);
    cmd.args(extra_args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| ConvertError::io("spawning ffmpeg", e))?;

    let duration_us = ctx
        .inspection
        .media
        .as_ref()
        .and_then(|m| m.duration_secs)
        .filter(|&d| d > 0.0)
        .map(|d| d * 1_000_000.0);

    let progress_cb = ctx.progress.clone();
    let stdout_handle = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(std::result::Result::ok) {
                if let Some(val) = line.strip_prefix("out_time_us=") {
                    if let (Ok(us), Some(total_us), Some(cb)) =
                        (val.trim().parse::<f64>(), duration_us, &progress_cb)
                    {
                        cb((us / total_us).clamp(0.0, 0.99));
                    }
                }
            }
        })
    });

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        })
    });

    let status = loop {
        if CancellationController::global().is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            return Err(ConvertError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(ConvertError::io("waiting for ffmpeg", e)),
        }
    };

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    let stderr_msg = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let msg = stderr_msg.trim();
        return Err(ConvertError::failed(
            "ffmpeg conversion",
            if msg.is_empty() {
                format!("ffmpeg exited with status {status}")
            } else {
                msg.to_string()
            },
        ));
    }

    Ok(())
}

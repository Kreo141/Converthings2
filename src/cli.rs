use crate::batch::{inspect_full, run_batch, BatchReport, ConversionJob, JobStatus};
use crate::error::{exit_code, ConvertError, Result};
use crate::format::{Format, MediaKind};
use crate::graph::{plan_route, valid_targets};
use crate::options::{
    parse_hex_rgb, ConflictPolicy, ConvertOptions, HwAccelMode, QualityPreset, ToolPaths,
};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "converthings",
    version,
    about = "High-performance, ultra-reliable, cross-platform CLI file converter",
    long_about = "High-performance, ultra-reliable, cross-platform CLI file converter supporting images, SVG, PDF, video, audio, GIF, structured data, and archives.",
    args_conflicts_with_subcommands = false
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Positional arguments:
    ///   - Single file:  <INPUT> <OUTPUT>
    ///   - Multi-image:  <IMG1> <IMG2> ... <OUTPUT.pdf>
    ///   - Batch mode:   <INPUTS...> --to <FORMAT> [--out-dir <DIR>]
    #[arg(value_name = "PATHS")]
    pub paths: Vec<OsString>,

    /// Target format for batch conversion (e.g., webp, mp4, gif, mp3, pdf, yaml)
    #[arg(long, value_name = "FORMAT")]
    pub to: Option<String>,

    /// Explicit output file path (overrides destination inference; merges multiple images when targeting PDF)
    #[arg(short = 'o', long = "output", value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Output directory for batch conversions
    #[arg(long = "out-dir", value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Prioritize conversion speed over compression/quality
    #[arg(long, conflicts_with_all = ["balanced", "best", "lossless"])]
    pub fast: bool,

    /// Balanced speed and quality (default)
    #[arg(long, conflicts_with_all = ["fast", "best", "lossless"])]
    pub balanced: bool,

    /// Prioritize highest perceptual quality / compression
    #[arg(long, conflicts_with_all = ["fast", "balanced", "lossless"])]
    pub best: bool,

    /// Lossless encoding or zero-reencode stream copy where supported
    #[arg(long, conflicts_with_all = ["fast", "balanced", "best"])]
    pub lossless: bool,

    /// Overwrite existing destination files atomically
    #[arg(long, conflicts_with = "skip_existing")]
    pub overwrite: bool,

    /// Skip inputs whose destination file already exists
    #[arg(long = "skip-existing", conflicts_with = "overwrite")]
    pub skip_existing: bool,

    /// Validate inputs and print planned conversion routes without writing any files
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Number of parallel file conversion workers (auto-balanced with codec threads)
    #[arg(short = 'j', long = "jobs", value_name = "N")]
    pub jobs: Option<usize>,

    /// Hardware video acceleration mode: auto, off, nvenc, vaapi, qsv, amf
    #[arg(long = "hwaccel", default_value = "auto", value_name = "MODE")]
    pub hwaccel: String,

    /// Target frame rate (for GIF or video transcoding)
    #[arg(long, value_name = "FPS")]
    pub fps: Option<u32>,

    /// Target width in pixels (aspect ratio preserved)
    #[arg(long, value_name = "PX")]
    pub width: Option<u32>,

    /// Render resolution in DPI (for PDF -> image, image -> PDF, SVG -> image)
    #[arg(long, value_name = "DPI")]
    pub dpi: Option<u32>,

    /// Frame extraction timestamp for video -> image (e.g. 00:00:02.5 or 1.5)
    #[arg(long, value_name = "TIME")]
    pub timestamp: Option<String>,

    /// Background RGB hex color for alpha flattening (JPEG/BMP), e.g. #ffffff
    #[arg(long, default_value = "#ffffff", value_name = "HEX")]
    pub background: String,

    /// Emit machine-readable JSON output to stdout
    #[arg(long, global = true)]
    pub json: bool,

    /// Suppress progress bars and informational output
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    /// Show detailed route and codec diagnostics
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    /// Override path to the `ffmpeg` binary
    #[arg(long = "ffmpeg-path", env = "CONVERTHINGS_FFMPEG", global = true)]
    pub ffmpeg_path: Option<PathBuf>,

    /// Override path to the `ffprobe` binary
    #[arg(long = "ffprobe-path", env = "CONVERTHINGS_FFPROBE", global = true)]
    pub ffprobe_path: Option<PathBuf>,

    /// Override path to `pdftoppm`
    #[arg(long = "pdftoppm-path", env = "CONVERTHINGS_PDFTOPPM", global = true)]
    pub pdftoppm_path: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List all supported file formats grouped by domain
    Formats,
    /// Check whether converting a source format (or file) to a target format is valid
    CanConvert(CanConvertArgs),
    /// Inspect a file's magic-byte format, media streams, and valid conversion targets
    Info(InfoArgs),
}

#[derive(Debug, Args)]
pub struct CanConvertArgs {
    /// Source format name (e.g., gif, mp4) or path to an existing file
    pub source: OsString,
    /// Target format name (e.g., mp3, webp, pdf)
    pub target: String,
}

#[derive(Debug, Args)]
pub struct InfoArgs {
    /// Path to file to inspect
    pub file: PathBuf,
}

impl Cli {
    pub fn build_options(&self) -> Result<ConvertOptions> {
        let quality = if self.fast {
            QualityPreset::Fast
        } else if self.best {
            QualityPreset::Best
        } else if self.lossless {
            QualityPreset::Lossless
        } else {
            QualityPreset::Balanced
        };

        let conflict = if self.overwrite {
            ConflictPolicy::Overwrite
        } else if self.skip_existing {
            ConflictPolicy::Skip
        } else {
            ConflictPolicy::Fail
        };

        let hwaccel = HwAccelMode::from_str_cli(&self.hwaccel).ok_or_else(|| {
            ConvertError::Usage(format!(
                "invalid --hwaccel mode '{}'; expected one of: auto, off, nvenc, vaapi, qsv, amf",
                self.hwaccel
            ))
        })?;

        let background_rgb = parse_hex_rgb(&self.background).ok_or_else(|| {
            ConvertError::Usage(format!(
                "invalid --background hex color '{}'; expected #RRGGBB (e.g. #ffffff)",
                self.background
            ))
        })?;

        if let Some(0) = self.jobs {
            return Err(ConvertError::Usage("--jobs must be at least 1".to_string()));
        }

        Ok(ConvertOptions {
            quality,
            conflict,
            hwaccel,
            dry_run: self.dry_run,
            quiet: self.quiet,
            verbose: self.verbose,
            json: self.json,
            jobs: self.jobs,
            fps: self.fps,
            width: self.width,
            dpi: self.dpi,
            timestamp: self.timestamp.clone(),
            background_rgb,
            tools: ToolPaths {
                ffmpeg: self.ffmpeg_path.clone(),
                ffprobe: self.ffprobe_path.clone(),
                pdftoppm: self.pdftoppm_path.clone(),
                pdftocairo: None,
                mutool: None,
            },
        })
    }
}

/// Main CLI dispatcher returning a deterministic exit code.
pub fn execute_cli(cli: Cli) -> i32 {
    let options = match cli.build_options() {
        Ok(o) => o,
        Err(e) => {
            emit_top_error(&e, cli.json);
            return e.exit_code();
        }
    };

    if let Some(ref cmd) = cli.command {
        return match cmd {
            Command::Formats => handle_formats(&options),
            Command::CanConvert(args) => handle_can_convert(args, &options),
            Command::Info(args) => handle_info(args, &options),
        };
    }

    let jobs = match resolve_jobs(&cli) {
        Ok(j) => j,
        Err(e) => {
            emit_top_error(&e, options.json);
            return e.exit_code();
        }
    };

    match run_batch(jobs, &options) {
        Ok(report) => {
            print_batch_report(&report, &options);
            report.exit_code()
        }
        Err(e) => {
            emit_top_error(&e, options.json);
            e.exit_code()
        }
    }
}

/// Expand input arguments (including Windows/quoted glob wildcards) while preserving literal
/// non-UTF-8 paths verbatim when they exist on disk.
pub fn expand_input_paths(raw_args: &[OsString]) -> Result<Vec<PathBuf>> {
    let mut expanded = Vec::new();
    for raw in raw_args {
        let literal = PathBuf::from(raw);
        if literal.exists() {
            expanded.push(literal);
            continue;
        }
        if let Some(s) = raw.to_str() {
            if s.contains('*') || s.contains('?') || s.contains('[') {
                let mut matches: Vec<PathBuf> = glob::glob(s)
                    .map_err(|e| ConvertError::Usage(format!("invalid glob pattern '{s}': {e}")))?
                    .filter_map(std::result::Result::ok)
                    .filter(|p| p.is_file())
                    .collect();
                matches.sort();
                if matches.is_empty() {
                    return Err(ConvertError::InputNotFound(PathBuf::from(s)));
                }
                expanded.extend(matches);
                continue;
            }
        }
        // Keep non-existent path so downstream reports a clean InputNotFound error.
        expanded.push(literal);
    }
    Ok(expanded)
}

/// Resolve CLI positional paths & flags into one or more [`ConversionJob`] items.
fn resolve_jobs(cli: &Cli) -> Result<Vec<ConversionJob>> {
    if cli.paths.is_empty() {
        return Err(ConvertError::Usage(
            "no input files specified. Run `converthings --help` for usage examples.".to_string(),
        ));
    }

    // Case 1: Explicit `--to <FORMAT>` batch mode (or `--to pdf -o merged.pdf`)
    if let Some(ref to_str) = cli.to {
        let target_format = Format::from_name(to_str).ok_or_else(|| {
            ConvertError::Usage(format!(
                "unknown target format '{to_str}'. Run `converthings formats` to list supported formats."
            ))
        })?;
        let inputs = expand_input_paths(&cli.paths)?;

        if let Some(ref explicit_out) = cli.output {
            if inputs.len() > 1 && target_format != Format::Pdf {
                return Err(ConvertError::Usage(
                    "`-o/--output` with multiple inputs is only supported when merging images into PDF; use `--out-dir` for batch conversions.".to_string(),
                ));
            }
            return Ok(vec![ConversionJob {
                inputs,
                output: explicit_out.clone(),
                target_format,
            }]);
        }

        let mut jobs = Vec::with_capacity(inputs.len());
        for input in inputs {
            let out_dir = cli.out_dir.as_deref().unwrap_or_else(|| {
                input
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
            });
            let stem = Format::stem_without_known_ext(&input);
            let out_path = out_dir.join(format!("{stem}.{}", target_format.extension()));
            jobs.push(ConversionJob {
                inputs: vec![input],
                output: out_path,
                target_format,
            });
        }
        return Ok(jobs);
    }

    // Case 2: Explicit `-o <OUTPUT>` without `--to`
    if let Some(ref explicit_out) = cli.output {
        let target_format = Format::from_path(explicit_out).ok_or_else(|| {
            ConvertError::Usage(format!(
                "could not infer target format from output path '{}'; pass `--to <FORMAT>`",
                explicit_out.display()
            ))
        })?;
        let inputs = expand_input_paths(&cli.paths)?;
        if inputs.len() > 1 && target_format != Format::Pdf {
            return Err(ConvertError::Usage(
                "multiple inputs with a single `-o/--output` file is only supported when creating a multi-page PDF".to_string(),
            ));
        }
        return Ok(vec![ConversionJob {
            inputs,
            output: explicit_out.clone(),
            target_format,
        }]);
    }

    // Case 3: Direct positional syntax: `<INPUT> <OUTPUT>` or `<IMG1> <IMG2>... <OUT.pdf>`
    if cli.paths.len() < 2 {
        return Err(ConvertError::Usage(
            "expected `<INPUT> <OUTPUT>` or `<INPUTS...> --to <FORMAT>`".to_string(),
        ));
    }

    let (raw_inputs, raw_output) = cli.paths.split_at(cli.paths.len() - 1);
    let output_path = PathBuf::from(&raw_output[0]);
    let target_format = Format::from_path(&output_path).ok_or_else(|| {
        ConvertError::Usage(format!(
            "could not infer target format from output path '{}'; specify a recognized extension or use `--to <FORMAT>`",
            output_path.display()
        ))
    })?;

    let inputs = expand_input_paths(raw_inputs)?;

    if inputs.len() > 1 && target_format != Format::Pdf {
        return Err(ConvertError::Usage(format!(
            "multiple inputs ({}) given with single output '{}'; use `--to {} --out-dir <DIR>` for batch conversion (or output to `.pdf` to merge images)",
            inputs.len(),
            output_path.display(),
            target_format
        )));
    }

    Ok(vec![ConversionJob {
        inputs,
        output: output_path,
        target_format,
    }])
}

#[derive(Serialize)]
struct FormatSummary {
    name: &'static str,
    kind: MediaKind,
    mime: &'static str,
    aliases: &'static [&'static str],
    valid_targets: Vec<&'static str>,
}

fn handle_formats(options: &ConvertOptions) -> i32 {
    if options.json {
        let items: Vec<FormatSummary> = Format::ALL
            .iter()
            .map(|&f| FormatSummary {
                name: f.name(),
                kind: f.kind(),
                mime: f.mime_type(),
                aliases: f.aliases(),
                valid_targets: valid_targets(f).into_iter().map(Format::name).collect(),
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_string())
        );
        return exit_code::SUCCESS;
    }

    let categories: &[(&str, &[MediaKind])] = &[
        (
            "Images & Vector",
            &[
                MediaKind::RasterImage,
                MediaKind::AnimatedImage,
                MediaKind::VectorImage,
            ],
        ),
        ("Documents", &[MediaKind::Document]),
        ("Video", &[MediaKind::Video]),
        ("Audio", &[MediaKind::Audio]),
        ("Structured Data", &[MediaKind::StructuredData]),
        ("Archives", &[MediaKind::Archive]),
    ];

    println!("Supported Formats:");
    for (title, kinds) in categories {
        let fmts: Vec<String> = Format::ALL
            .iter()
            .filter(|f| kinds.contains(&f.kind()))
            .map(|f| {
                if f.aliases().len() > 1 {
                    format!("{} ({})", f.name(), f.aliases().join("/"))
                } else {
                    f.name().to_string()
                }
            })
            .collect();
        println!("  {title:<17} {}", fmts.join(", "));
    }
    println!("\nTip: run `converthings can-convert <from> <to>` or `converthings info <file>` for exact route details.");
    exit_code::SUCCESS
}

#[derive(Serialize)]
struct CanConvertResponse {
    allowed: bool,
    source: String,
    target: String,
    route: Option<String>,
    fast_path: bool,
    reason: Option<String>,
    valid_targets: Vec<&'static str>,
}

fn handle_can_convert(args: &CanConvertArgs, options: &ConvertOptions) -> i32 {
    let Some(target) = Format::from_name(&args.target) else {
        let err = ConvertError::Usage(format!("unknown target format '{}'", args.target));
        emit_top_error(&err, options.json);
        return err.exit_code();
    };

    let src_path = PathBuf::from(&args.source);
    let (source_fmt, media_info) = if src_path.is_file() {
        match inspect_full(&src_path, options) {
            Ok(insp) => (insp.format, insp.media),
            Err(e) => {
                emit_top_error(&e, options.json);
                return e.exit_code();
            }
        }
    } else {
        let src_str = args.source.to_string_lossy();
        match Format::from_name(&src_str) {
            Some(f) => (f, None),
            None => {
                let err = ConvertError::Usage(format!(
                    "'{src_str}' is neither an existing file nor a known format name"
                ));
                emit_top_error(&err, options.json);
                return err.exit_code();
            }
        }
    };

    let targets: Vec<&'static str> = valid_targets(source_fmt)
        .into_iter()
        .map(Format::name)
        .collect();

    match plan_route(source_fmt, target, media_info.as_ref(), options.quality) {
        Ok(route) => {
            if options.json {
                let resp = CanConvertResponse {
                    allowed: true,
                    source: source_fmt.name().to_string(),
                    target: target.name().to_string(),
                    route: Some(route.description()),
                    fast_path: route.is_fast_path(),
                    reason: None,
                    valid_targets: targets,
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            } else if !options.quiet {
                println!(
                    "YES: {} -> {} ({})",
                    source_fmt,
                    target,
                    route.description()
                );
            }
            exit_code::SUCCESS
        }
        Err(err) => {
            if options.json {
                let resp = CanConvertResponse {
                    allowed: false,
                    source: source_fmt.name().to_string(),
                    target: target.name().to_string(),
                    route: None,
                    fast_path: false,
                    reason: Some(err.to_string()),
                    valid_targets: targets,
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_default()
                );
            } else {
                eprintln!("NO: {err}");
            }
            err.exit_code()
        }
    }
}

#[derive(Serialize)]
struct InfoResponse {
    path: PathBuf,
    format: Format,
    kind: MediaKind,
    mime: &'static str,
    file_size: u64,
    detection_method: String,
    extension_mismatch: bool,
    media: Option<crate::detect::MediaStreamInfo>,
    valid_targets: Vec<&'static str>,
}

fn handle_info(args: &InfoArgs, options: &ConvertOptions) -> i32 {
    let insp = match inspect_full(&args.file, options) {
        Ok(i) => i,
        Err(e) => {
            emit_top_error(&e, options.json);
            return e.exit_code();
        }
    };

    let targets: Vec<&'static str> = valid_targets(insp.format)
        .into_iter()
        .map(Format::name)
        .collect();

    if options.json {
        let resp = InfoResponse {
            path: args.file.clone(),
            format: insp.format,
            kind: insp.format.kind(),
            mime: insp.format.mime_type(),
            file_size: insp.file_size,
            detection_method: insp.detection_method,
            extension_mismatch: insp.extension_mismatch,
            media: insp.media,
            valid_targets: targets,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).unwrap_or_default()
        );
        return exit_code::SUCCESS;
    }

    println!("File:       {}", args.file.display());
    println!(
        "Format:     {} ({}, {})",
        insp.format,
        insp.format.kind(),
        insp.format.mime_type()
    );
    println!("Detection:  {}", insp.detection_method);
    println!("Size:       {}", format_bytes(insp.file_size));
    if insp.extension_mismatch {
        if let Some(ext) = insp.extension_format {
            println!(
                "Warning:    File extension says `{ext}` but content is `{}`",
                insp.format
            );
        }
    }
    if let Some(ref m) = insp.media {
        if m.has_video {
            println!(
                "Video:      {} ({}x{})",
                m.video_codec.as_deref().unwrap_or("unknown"),
                m.width.unwrap_or(0),
                m.height.unwrap_or(0)
            );
        }
        if m.has_audio {
            println!(
                "Audio:      {} ({} Hz, {} ch)",
                m.audio_codec.as_deref().unwrap_or("unknown"),
                m.audio_sample_rate.unwrap_or(0),
                m.audio_channels.unwrap_or(0)
            );
        }
        if let Some(dur) = m.duration_secs {
            println!("Duration:   {dur:.2}s");
        }
    }
    println!("Targets:    {}", targets.join(", "));
    exit_code::SUCCESS
}

fn print_batch_report(report: &BatchReport, options: &ConvertOptions) {
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string())
        );
        return;
    }

    for job in &report.jobs {
        for w in &job.warnings {
            if !options.quiet {
                eprintln!("warning: {w}");
            }
        }
        match job.status {
            JobStatus::Succeeded => {
                if !options.quiet {
                    let in_label = if job.inputs.len() > 1 {
                        format!("{} files", job.inputs.len())
                    } else {
                        job.inputs[0].display().to_string()
                    };
                    let out_label = if job.outputs.len() > 1 {
                        format!(
                            "{} (+{} more)",
                            job.outputs[0].display(),
                            job.outputs.len() - 1
                        )
                    } else {
                        job.outputs[0].display().to_string()
                    };
                    let tag = if job.fast_path {
                        " [fast-path]"
                    } else if let Some(ref hw) = job.hwaccel {
                        if options.verbose {
                            eprintln!("info: used hardware encoder {hw}");
                        }
                        " [hwaccel]"
                    } else {
                        ""
                    };
                    println!(
                        "OK   {in_label} -> {out_label} ({} -> {}, {} ms){tag}",
                        format_bytes(job.bytes_in),
                        format_bytes(job.bytes_out),
                        job.duration_ms
                    );
                    if options.verbose {
                        if let Some(ref r) = job.route {
                            println!("     route: {r}");
                        }
                    }
                }
            }
            JobStatus::Skipped => {
                if !options.quiet {
                    println!("SKIP {} (destination exists)", job.outputs[0].display());
                }
            }
            JobStatus::DryRun => {
                if !options.quiet {
                    println!(
                        "PLAN {} -> {} [{}]",
                        job.inputs[0].display(),
                        job.outputs[0].display(),
                        job.route.as_deref().unwrap_or("unknown")
                    );
                }
            }
            JobStatus::Failed => {
                eprintln!(
                    "ERR  {}: {}",
                    job.inputs[0].display(),
                    job.error.as_deref().unwrap_or("unknown error")
                );
            }
        }
    }

    if !options.quiet && report.total > 1 {
        println!(
            "Done: {} succeeded, {} skipped, {} failed ({} ms, workers={}, codec_threads={})",
            report.succeeded,
            report.skipped,
            report.failed,
            report.duration_ms,
            report.thread_budget.file_workers,
            report.thread_budget.codec_threads
        );
    }
}

fn emit_top_error(err: &ConvertError, as_json: bool) {
    if as_json {
        #[derive(Serialize)]
        struct JsonError {
            error: String,
            exit_code: i32,
        }
        let payload = JsonError {
            error: err.to_string(),
            exit_code: err.exit_code(),
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        eprintln!("error: {err}");
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.2} MiB", b / MB)
    } else if b >= KB {
        format!("{:.1} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

use crate::atomic::prepare_destination;
use crate::cancel::CancellationController;
use crate::convert::media::probe_media;
use crate::convert::{execute_route, ConvertContext};
use crate::detect::{inspect_file, InputInspection};
use crate::error::{exit_code, ConvertError, Result};
use crate::format::{Format, MediaKind};
use crate::graph::{plan_route, ConversionRoute};
use crate::options::{ConflictPolicy, ConvertOptions, ThreadBudget};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// A single unit of conversion work (1 file -> 1+ outputs, or N images -> 1 multi-page PDF).
#[derive(Debug, Clone)]
pub struct ConversionJob {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    pub target_format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Succeeded,
    Skipped,
    DryRun,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobReport {
    pub inputs: Vec<PathBuf>,
    pub outputs: Vec<PathBuf>,
    pub source_format: Option<Format>,
    pub target_format: Format,
    pub status: JobStatus,
    pub route: Option<String>,
    pub fast_path: bool,
    pub hwaccel: Option<String>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub duration_ms: u64,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub exit_code: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchReport {
    pub total: usize,
    pub succeeded: usize,
    pub skipped: usize,
    pub dry_run: usize,
    pub failed: usize,
    pub duration_ms: u64,
    pub thread_budget: ThreadBudget,
    pub jobs: Vec<JobReport>,
}

impl BatchReport {
    pub fn exit_code(&self) -> i32 {
        if CancellationController::global().is_cancelled() {
            return exit_code::INTERRUPTED;
        }
        if self.failed == 0 {
            return exit_code::SUCCESS;
        }
        if self.total == 1 {
            return self
                .jobs
                .first()
                .map(|j| j.exit_code)
                .unwrap_or(exit_code::GENERAL_ERROR);
        }
        if self.succeeded > 0 || self.skipped > 0 {
            exit_code::PARTIAL_BATCH_FAILURE
        } else {
            // All jobs failed: if they share a single specific error code, preserve it!
            let first = self
                .jobs
                .first()
                .map(|j| j.exit_code)
                .unwrap_or(exit_code::GENERAL_ERROR);
            if self.jobs.iter().all(|j| j.exit_code == first) {
                first
            } else {
                exit_code::GENERAL_ERROR
            }
        }
    }
}

/// Execute one or more conversion jobs using a bounded `rayon` pool and coordinated `ThreadBudget`.
pub fn run_batch(jobs: Vec<ConversionJob>, options: &ConvertOptions) -> Result<BatchReport> {
    let start = Instant::now();
    let budget = ThreadBudget::compute(options.jobs, jobs.len());

    let show_progress = !options.quiet && !options.json && !options.dry_run && !jobs.is_empty();
    let multi = MultiProgress::with_draw_target(if show_progress {
        ProgressDrawTarget::stderr()
    } else {
        ProgressDrawTarget::hidden()
    });

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(budget.file_workers)
        .build()
        .map_err(|e| ConvertError::failed("initializing worker thread pool", e.to_string()))?;

    let reports: Vec<JobReport> = pool.install(|| {
        jobs.into_par_iter()
            .map(|job| run_single_job(job, options, budget.codec_threads, &multi, show_progress))
            .collect()
    });

    let mut succeeded = 0;
    let mut skipped = 0;
    let mut dry_run = 0;
    let mut failed = 0;
    for r in &reports {
        match r.status {
            JobStatus::Succeeded => succeeded += 1,
            JobStatus::Skipped => skipped += 1,
            JobStatus::DryRun => dry_run += 1,
            JobStatus::Failed => failed += 1,
        }
    }

    Ok(BatchReport {
        total: reports.len(),
        succeeded,
        skipped,
        dry_run,
        failed,
        duration_ms: start.elapsed().as_millis() as u64,
        thread_budget: budget,
        jobs: reports,
    })
}

fn run_single_job(
    job: ConversionJob,
    options: &ConvertOptions,
    codec_threads: usize,
    multi: &MultiProgress,
    show_progress: bool,
) -> JobReport {
    let start = Instant::now();
    let label = job
        .inputs
        .first()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "input".to_string());

    let pb = if show_progress {
        let pb = multi.add(ProgressBar::new(100));
        pb.set_style(
            ProgressStyle::with_template(
                "{spinner:.cyan} [{bar:24.cyan/blue}] {percent:>3}% {msg}",
            )
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=> "),
        );
        pb.set_message(format!(
            "{label} -> {}",
            job.output
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| job.target_format.to_string())
        ));
        Some(pb)
    } else {
        None
    };

    let finish_report = |report: JobReport| {
        if let Some(ref bar) = pb {
            match report.status {
                JobStatus::Succeeded => {
                    bar.set_position(100);
                    bar.finish_and_clear();
                }
                JobStatus::Skipped | JobStatus::DryRun => bar.finish_and_clear(),
                JobStatus::Failed => bar.abandon(),
            }
        }
        report
    };

    if CancellationController::global().is_cancelled() {
        return finish_report(failed_report(&job, None, 0, start, ConvertError::Cancelled));
    }

    // 1. Magic-byte inspection of primary input (and all inputs if multi-image -> PDF).
    let mut inspection = match inspect_file(&job.inputs[0]) {
        Ok(insp) => insp,
        Err(err) => return finish_report(failed_report(&job, None, 0, start, err)),
    };

    let mut warnings = Vec::new();
    if inspection.extension_mismatch {
        if let Some(ext_fmt) = inspection.extension_format {
            warnings.push(format!(
                "Extension suggests `{ext_fmt}` but magic bytes detected `{}` (using detected format).",
                inspection.format
            ));
        }
    }

    // 2. If media container (Video/Audio/GIF -> Video/Audio/Image), probe streams via ffprobe
    //    so we can verify audio presence and select stream-copy fast paths!
    if needs_stream_probe(inspection.format, job.target_format) {
        match probe_media(&job.inputs[0], &options.tools) {
            Ok(media_info) => inspection.media = Some(media_info),
            Err(ConvertError::MissingBackend { tool, install_hint }) => {
                return finish_report(failed_report(
                    &job,
                    Some(inspection.format),
                    inspection.file_size,
                    start,
                    ConvertError::MissingBackend { tool, install_hint },
                ));
            }
            Err(_) => {
                // Non-fatal probe failure: route planner still runs conservatively.
            }
        }
    }

    // 3. Validate logical conversion and plan route.
    let route = match plan_route(
        inspection.format,
        job.target_format,
        inspection.media.as_ref(),
        options.quality,
    ) {
        Ok(r) => r,
        Err(err) => {
            return finish_report(failed_report(
                &job,
                Some(inspection.format),
                inspection.file_size,
                start,
                err,
            ));
        }
    };

    // Validate extra inputs for multi-image -> PDF
    if job.inputs.len() > 1 {
        if !matches!(route, ConversionRoute::ImageToPdf { .. }) {
            return finish_report(failed_report(
                &job,
                Some(inspection.format),
                inspection.file_size,
                start,
                ConvertError::Usage(
                    "multiple input files targeting a single output path is only supported when merging images into a PDF"
                        .to_string(),
                ),
            ));
        }
        for extra in &job.inputs[1..] {
            match inspect_file(extra) {
                Ok(insp)
                    if matches!(
                        insp.format.kind(),
                        MediaKind::RasterImage | MediaKind::AnimatedImage | MediaKind::VectorImage
                    ) => {}
                Ok(insp) => {
                    return finish_report(failed_report(
                        &job,
                        Some(insp.format),
                        inspection.file_size,
                        start,
                        ConvertError::unsupported(
                            insp.format.name(),
                            "pdf",
                            format!("cannot merge non-image `{}` into PDF", extra.display()),
                            &[],
                        ),
                    ));
                }
                Err(err) => {
                    return finish_report(failed_report(
                        &job,
                        Some(inspection.format),
                        inspection.file_size,
                        start,
                        err,
                    ));
                }
            }
        }
    }

    // 4. Dry-run returns planned route without touching disk.
    if options.dry_run {
        if job.output.exists() && options.conflict == ConflictPolicy::Skip {
            return finish_report(JobReport {
                inputs: job.inputs,
                outputs: vec![job.output],
                source_format: Some(inspection.format),
                target_format: job.target_format,
                status: JobStatus::Skipped,
                route: Some(route.description()),
                fast_path: route.is_fast_path(),
                hwaccel: None,
                bytes_in: inspection.file_size,
                bytes_out: 0,
                duration_ms: start.elapsed().as_millis() as u64,
                warnings,
                error: None,
                exit_code: exit_code::SUCCESS,
            });
        }
        if job.output.exists() && options.conflict == ConflictPolicy::Fail {
            return finish_report(failed_report(
                &job,
                Some(inspection.format),
                inspection.file_size,
                start,
                ConvertError::OutputExists(job.output.clone()),
            ));
        }
        return finish_report(JobReport {
            inputs: job.inputs,
            outputs: vec![job.output],
            source_format: Some(inspection.format),
            target_format: job.target_format,
            status: JobStatus::DryRun,
            route: Some(route.description()),
            fast_path: route.is_fast_path(),
            hwaccel: None,
            bytes_in: inspection.file_size,
            bytes_out: 0,
            duration_ms: start.elapsed().as_millis() as u64,
            warnings,
            error: None,
            exit_code: exit_code::SUCCESS,
        });
    }

    // 5. Conflict check & parent directory creation.
    match prepare_destination(&job.output, options.conflict) {
        Ok(false) => {
            return finish_report(JobReport {
                inputs: job.inputs,
                outputs: vec![job.output],
                source_format: Some(inspection.format),
                target_format: job.target_format,
                status: JobStatus::Skipped,
                route: Some(route.description()),
                fast_path: route.is_fast_path(),
                hwaccel: None,
                bytes_in: inspection.file_size,
                bytes_out: 0,
                duration_ms: start.elapsed().as_millis() as u64,
                warnings,
                error: None,
                exit_code: exit_code::SUCCESS,
            });
        }
        Ok(true) => {}
        Err(err) => {
            return finish_report(failed_report(
                &job,
                Some(inspection.format),
                inspection.file_size,
                start,
                err,
            ));
        }
    }

    // 6. Execute conversion.
    let progress_cb = pb.as_ref().map(|bar| {
        let bar_clone = bar.clone();
        Arc::new(move |fraction: f64| {
            bar_clone.set_position((fraction * 100.0).round() as u64);
        }) as crate::convert::ProgressCallback
    });

    let ctx = ConvertContext {
        inputs: job.inputs.clone(),
        output: job.output.clone(),
        inspection: inspection.clone(),
        route: route.clone(),
        options: options.clone(),
        codec_threads,
        progress: progress_cb,
    };

    match execute_route(&ctx) {
        Ok(res) => {
            warnings.extend(res.warnings);
            finish_report(JobReport {
                inputs: job.inputs,
                outputs: res.outputs,
                source_format: Some(inspection.format),
                target_format: job.target_format,
                status: JobStatus::Succeeded,
                route: Some(res.route_description),
                fast_path: res.fast_path,
                hwaccel: res.hwaccel_used,
                bytes_in: res.bytes_in,
                bytes_out: res.bytes_out,
                duration_ms: start.elapsed().as_millis() as u64,
                warnings,
                error: None,
                exit_code: exit_code::SUCCESS,
            })
        }
        Err(err) => finish_report(failed_report(
            &job,
            Some(inspection.format),
            inspection.file_size,
            start,
            err,
        )),
    }
}

fn needs_stream_probe(source: Format, target: Format) -> bool {
    matches!(source.kind(), MediaKind::Video | MediaKind::Audio)
        && matches!(
            target.kind(),
            MediaKind::Video | MediaKind::Audio | MediaKind::AnimatedImage | MediaKind::RasterImage
        )
}

fn failed_report(
    job: &ConversionJob,
    source_format: Option<Format>,
    bytes_in: u64,
    start: Instant,
    err: ConvertError,
) -> JobReport {
    JobReport {
        inputs: job.inputs.clone(),
        outputs: vec![job.output.clone()],
        source_format,
        target_format: job.target_format,
        status: JobStatus::Failed,
        route: None,
        fast_path: false,
        hwaccel: None,
        bytes_in,
        bytes_out: 0,
        duration_ms: start.elapsed().as_millis() as u64,
        warnings: Vec::new(),
        error: Some(err.to_string()),
        exit_code: err.exit_code(),
    }
}

/// Inspect a file fully (magic bytes + optional ffprobe stream info) for the `info` command.
pub fn inspect_full(path: &std::path::Path, options: &ConvertOptions) -> Result<InputInspection> {
    let mut insp = inspect_file(path)?;
    if matches!(
        insp.format.kind(),
        MediaKind::Video | MediaKind::Audio | MediaKind::AnimatedImage
    ) {
        if let Ok(media) = probe_media(path, &options.tools) {
            insp.media = Some(media);
        }
    }
    Ok(insp)
}

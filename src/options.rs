use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Quality / speed trade-off preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityPreset {
    Fast,
    #[default]
    Balanced,
    Best,
    Lossless,
}

impl std::fmt::Display for QualityPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fast => f.write_str("fast"),
            Self::Balanced => f.write_str("balanced"),
            Self::Best => f.write_str("best"),
            Self::Lossless => f.write_str("lossless"),
        }
    }
}

/// How to handle an existing destination file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Fail,
    Overwrite,
    Skip,
}

/// Hardware acceleration policy for video encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HwAccelMode {
    #[default]
    Auto,
    Off,
    Nvenc,
    Vaapi,
    Qsv,
    Amf,
}

impl HwAccelMode {
    pub fn from_str_cli(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" | "none" | "cpu" => Some(Self::Off),
            "nvenc" | "cuda" => Some(Self::Nvenc),
            "vaapi" => Some(Self::Vaapi),
            "qsv" => Some(Self::Qsv),
            "amf" => Some(Self::Amf),
            _ => None,
        }
    }
}

/// Optional explicit paths to external helper executables.
#[derive(Debug, Clone, Default)]
pub struct ToolPaths {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub pdftoppm: Option<PathBuf>,
    pub pdftocairo: Option<PathBuf>,
    pub mutool: Option<PathBuf>,
}

/// Coordinates CPU cores between file-level batch parallelism and codec-level multithreading
/// so active threads never heavily oversubscribe the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadBudget {
    pub total_cores: usize,
    pub file_workers: usize,
    pub codec_threads: usize,
}

impl ThreadBudget {
    pub fn compute(requested_jobs: Option<usize>, task_count: usize) -> Self {
        let total_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);
        Self::compute_with_cores(total_cores, requested_jobs, task_count)
    }

    pub fn compute_with_cores(
        total_cores: usize,
        requested_jobs: Option<usize>,
        task_count: usize,
    ) -> Self {
        let cores = total_cores.max(1);
        let tasks = task_count.max(1);
        let desired_workers = requested_jobs.unwrap_or(cores).max(1);
        let file_workers = desired_workers.min(tasks).min(cores.saturating_mul(2));
        let codec_threads = (cores / file_workers).max(1);
        Self {
            total_cores: cores,
            file_workers,
            codec_threads,
        }
    }
}

/// Conversion options passed to converters.
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    pub quality: QualityPreset,
    pub conflict: ConflictPolicy,
    pub hwaccel: HwAccelMode,
    pub dry_run: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub json: bool,
    pub jobs: Option<usize>,
    pub fps: Option<u32>,
    pub width: Option<u32>,
    pub dpi: Option<u32>,
    pub timestamp: Option<String>,
    pub background_rgb: [u8; 3],
    pub tools: ToolPaths,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            quality: QualityPreset::Balanced,
            conflict: ConflictPolicy::Fail,
            hwaccel: HwAccelMode::Auto,
            dry_run: false,
            quiet: false,
            verbose: false,
            json: false,
            jobs: None,
            fps: None,
            width: None,
            dpi: None,
            timestamp: None,
            background_rgb: [255, 255, 255],
            tools: ToolPaths::default(),
        }
    }
}

/// Parse a `#RRGGBB` or `RRGGBB` hex color into RGB bytes.
pub fn parse_hex_rgb(input: &str) -> Option<[u8; 3]> {
    let hex = input.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_budget_prevents_oversubscription() {
        // 8 cores, 1 file -> 1 file worker, 8 codec threads
        let b1 = ThreadBudget::compute_with_cores(8, None, 1);
        assert_eq!(b1.file_workers, 1);
        assert_eq!(b1.codec_threads, 8);

        // 8 cores, 4 files -> 4 file workers, 2 codec threads
        let b4 = ThreadBudget::compute_with_cores(8, None, 4);
        assert_eq!(b4.file_workers, 4);
        assert_eq!(b4.codec_threads, 2);

        // 8 cores, 100 files -> 8 file workers, 1 codec thread
        let b100 = ThreadBudget::compute_with_cores(8, None, 100);
        assert_eq!(b100.file_workers, 8);
        assert_eq!(b100.codec_threads, 1);

        // Explicit -j 2 on 8 cores with 10 files -> 2 workers, 4 codec threads
        let b_exp = ThreadBudget::compute_with_cores(8, Some(2), 10);
        assert_eq!(b_exp.file_workers, 2);
        assert_eq!(b_exp.codec_threads, 4);
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_hex_rgb("#ff8800"), Some([255, 136, 0]));
        assert_eq!(parse_hex_rgb("000000"), Some([0, 0, 0]));
        assert_eq!(parse_hex_rgb("xyz"), None);
    }
}

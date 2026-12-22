pub mod archive;
pub mod data;
pub mod image;
pub mod media;
pub mod pdf;

use crate::detect::InputInspection;
use crate::error::Result;
use crate::graph::ConversionRoute;
use crate::options::ConvertOptions;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// Progress callback taking a normalized fraction in `0.0..=1.0`.
pub type ProgressCallback = Arc<dyn Fn(f64) + Send + Sync>;

/// Execution context passed to a [`Converter`].
pub struct ConvertContext {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    pub inspection: InputInspection,
    pub route: ConversionRoute,
    pub options: ConvertOptions,
    pub codec_threads: usize,
    pub progress: Option<ProgressCallback>,
}

impl ConvertContext {
    pub fn primary_input(&self) -> &std::path::Path {
        &self.inputs[0]
    }

    pub fn report_progress(&self, fraction: f64) {
        if let Some(ref cb) = self.progress {
            cb(fraction.clamp(0.0, 1.0));
        }
    }
}

/// Summary of a completed single conversion unit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConvertResult {
    pub outputs: Vec<PathBuf>,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub route_description: String,
    pub fast_path: bool,
    pub hwaccel_used: Option<String>,
    pub warnings: Vec<String>,
}

/// Trait implemented by each domain converter.
pub trait Converter: Send + Sync {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult>;
}

/// Dispatch a planned conversion route to the matching domain converter.
pub fn execute_route(ctx: &ConvertContext) -> Result<ConvertResult> {
    match &ctx.route {
        ConversionRoute::ImageToImage { .. } | ConversionRoute::SvgToImage { .. } => {
            image::ImageConverter.convert(ctx)
        }
        ConversionRoute::ImageToPdf { .. } | ConversionRoute::PdfToImage { .. } => {
            pdf::PdfConverter.convert(ctx)
        }
        ConversionRoute::VideoToVideo { .. }
        | ConversionRoute::VideoToGif { .. }
        | ConversionRoute::GifToVideo { .. }
        | ConversionRoute::VideoToAudio { .. }
        | ConversionRoute::VideoToImage { .. }
        | ConversionRoute::AudioToAudio { .. } => media::MediaConverter.convert(ctx),
        ConversionRoute::DataToData { .. } => data::DataConverter.convert(ctx),
        ConversionRoute::ArchiveToArchive { .. } => archive::ArchiveConverter.convert(ctx),
    }
}

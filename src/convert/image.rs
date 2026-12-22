use crate::atomic::AtomicOutput;
use crate::cancel::CancellationController;
use crate::convert::{ConvertContext, ConvertResult, Converter};
use crate::error::{ConvertError, Result};
use crate::format::Format;
use crate::graph::ConversionRoute;
use crate::options::{ConvertOptions, QualityPreset};
use image::codecs::avif::AvifEncoder;
use image::codecs::bmp::BmpEncoder;
use image::codecs::gif::GifEncoder;
use image::codecs::ico::IcoEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::tiff::TiffEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder, ImageFormat, ImageReader, RgbImage, Rgba};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

pub struct ImageConverter;

impl Converter for ImageConverter {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult> {
        CancellationController::global().check()?;
        let input = ctx.primary_input();
        let mut warnings = Vec::new();

        let (source, target) = match &ctx.route {
            ConversionRoute::ImageToImage { source, target } => (*source, *target),
            ConversionRoute::SvgToImage { target } => (Format::Svg, *target),
            other => {
                return Err(ConvertError::failed(
                    "image converter",
                    format!("unexpected route: {other:?}"),
                ));
            }
        };

        ctx.report_progress(0.1);

        let mut img = decode_visual(input, source, &ctx.options)?;
        CancellationController::global().check()?;
        ctx.report_progress(0.45);

        // Apply optional width resizing while preserving aspect ratio (for raster inputs; SVG
        // already rasterizes natively at the requested width for sharp vectors).
        if source != Format::Svg {
            if let Some(target_w) = ctx.options.width {
                if target_w > 0 && img.width() != target_w {
                    let scale = target_w as f64 / img.width().max(1) as f64;
                    let target_h = ((img.height() as f64 * scale).round() as u32).max(1);
                    let filter = match ctx.options.quality {
                        QualityPreset::Fast => FilterType::Triangle,
                        QualityPreset::Balanced => FilterType::CatmullRom,
                        QualityPreset::Best | QualityPreset::Lossless => FilterType::Lanczos3,
                    };
                    img = img.resize_exact(target_w, target_h, filter);
                }
            }
        }

        // ICO specification supports at most 256x256 dimensions.
        if target == Format::Ico && (img.width() > 256 || img.height() > 256) {
            warnings.push(format!(
                "ICO supports max 256x256; resized {}x{} to fit within 256x256",
                img.width(),
                img.height()
            ));
            img = img.resize(256, 256, FilterType::Lanczos3);
        }

        if target == Format::Jpeg && ctx.options.quality == QualityPreset::Lossless {
            warnings.push(
                "JPEG is inherently lossy; encoded at maximum quality (98). Use PNG, WebP, or TIFF for true lossless output.".to_string(),
            );
        }

        let mut atomic = AtomicOutput::new(
            ctx.output.clone(),
            ctx.options.conflict,
            Some(target.extension()),
        )?;

        encode_image(
            &img,
            target,
            atomic.as_file_mut(),
            &ctx.options,
            ctx.codec_threads,
        )?;
        ctx.report_progress(0.95);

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
}

/// Decode any raster image or SVG into a [`DynamicImage`].
pub fn decode_visual(
    path: &Path,
    format: Format,
    options: &ConvertOptions,
) -> Result<DynamicImage> {
    if format == Format::Svg {
        return render_svg(path, options);
    }

    let file = File::open(path)
        .map_err(|e| ConvertError::io(format!("opening image {}", path.display()), e))?;
    let reader = BufReader::new(file);

    let decoded = if let Some(img_fmt) = to_image_format(format) {
        ImageReader::with_format(reader, img_fmt).decode()
    } else {
        ImageReader::new(reader)
            .with_guessed_format()
            .map_err(|e| ConvertError::io(format!("guessing format of {}", path.display()), e))?
            .decode()
    };

    match decoded {
        Ok(img) => Ok(img),
        Err(err) => {
            // Pure-Rust `image` 0.25 encodes AVIF via `ravif`, while AVIF decoding can require
            // an external decoder if not built with native dav1d. Fall back cleanly to `ffmpeg`
            // when decoding AVIF if `ffmpeg` is available on the host.
            if format == Format::Avif {
                if let Ok(fallback) = decode_via_ffmpeg_fallback(path, options) {
                    return Ok(fallback);
                }
            }
            Err(ConvertError::failed(
                format!("decoding {format} image {}", path.display()),
                err.to_string(),
            ))
        }
    }
}

fn decode_via_ffmpeg_fallback(path: &Path, options: &ConvertOptions) -> Result<DynamicImage> {
    let ffmpeg = crate::convert::media::find_ffmpeg(&options.tools)?;
    let out = std::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
        .map_err(|e| ConvertError::io("spawning ffmpeg for AVIF decode fallback", e))?;
    if !out.status.success() {
        return Err(ConvertError::failed(
            "AVIF decode fallback",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    image::load_from_memory_with_format(&out.stdout, ImageFormat::Png)
        .map_err(|e| ConvertError::failed("decoding fallback PNG stream", e.to_string()))
}

/// Rasterize an SVG document to RGBA8 using pure-Rust `resvg` + `tiny-skia`.
pub fn render_svg(path: &Path, options: &ConvertOptions) -> Result<DynamicImage> {
    let svg_bytes = std::fs::read(path)
        .map_err(|e| ConvertError::io(format!("reading SVG {}", path.display()), e))?;

    let mut usvg_opts = resvg::usvg::Options::default();
    if let Some(parent) = path.parent() {
        usvg_opts.resources_dir = Some(parent.to_path_buf());
    }
    usvg_opts.fontdb_mut().load_system_fonts();

    let tree = resvg::usvg::Tree::from_data(&svg_bytes, &usvg_opts).map_err(|e| {
        ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: format!("invalid SVG document: {e}"),
        }
    })?;

    let orig_size = tree.size();
    let scale = if let Some(target_w) = options.width {
        if target_w > 0 && orig_size.width() > 0.0 {
            target_w as f32 / orig_size.width()
        } else {
            1.0
        }
    } else if let Some(dpi) = options.dpi {
        (dpi as f32 / 96.0).max(0.1)
    } else {
        1.0
    };

    let width = ((orig_size.width() * scale).ceil() as u32).max(1);
    let height = ((orig_size.height() * scale).ceil() as u32).max(1);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height).ok_or_else(|| {
        ConvertError::failed(
            "SVG rasterization",
            format!("failed to allocate {width}x{height} pixel buffer"),
        )
    })?;

    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // Convert premultiplied RGBA from tiny-skia into straight RGBA for `image`.
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        rgba.push(c.red());
        rgba.push(c.green());
        rgba.push(c.blue());
        rgba.push(c.alpha());
    }

    let buf = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| ConvertError::failed("SVG rasterization", "buffer size mismatch"))?;
    Ok(DynamicImage::ImageRgba8(buf))
}

/// Encode a [`DynamicImage`] to `target` format into `writer`.
pub fn encode_image<W: Write + std::io::Seek>(
    img: &DynamicImage,
    target: Format,
    writer: &mut W,
    options: &ConvertOptions,
    codec_threads: usize,
) -> Result<()> {
    match target {
        Format::Png => {
            let (compression, filter) = match options.quality {
                QualityPreset::Fast => (CompressionType::Fast, PngFilterType::NoFilter),
                QualityPreset::Balanced => (CompressionType::Default, PngFilterType::Adaptive),
                QualityPreset::Best | QualityPreset::Lossless => {
                    (CompressionType::Best, PngFilterType::Adaptive)
                }
            };
            let rgba = img.to_rgba8();
            let mut bw = BufWriter::new(writer);
            let encoder = PngEncoder::new_with_quality(&mut bw, compression, filter);
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| ConvertError::failed("encoding PNG", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing PNG output", e))?;
        }
        Format::Jpeg => {
            let quality = match options.quality {
                QualityPreset::Fast => 78,
                QualityPreset::Balanced => 85,
                QualityPreset::Best => 93,
                QualityPreset::Lossless => 98,
            };
            let rgb = flatten_to_rgb(img, options.background_rgb);
            let mut bw = BufWriter::new(writer);
            let mut encoder = JpegEncoder::new_with_quality(&mut bw, quality);
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| ConvertError::failed("encoding JPEG", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing JPEG output", e))?;
        }
        Format::Webp => {
            let rgba = img.to_rgba8();
            let mut bw = BufWriter::new(writer);
            let encoder = WebPEncoder::new_lossless(&mut bw);
            encoder
                .encode(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| ConvertError::failed("encoding WebP", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing WebP output", e))?;
        }
        Format::Avif => {
            let (speed, quality) = match options.quality {
                QualityPreset::Fast => (8, 70),
                QualityPreset::Balanced => (6, 80),
                QualityPreset::Best => (3, 90),
                QualityPreset::Lossless => (4, 100),
            };
            let rgba = img.to_rgba8();
            let mut bw = BufWriter::new(writer);
            let encoder = AvifEncoder::new_with_speed_quality(&mut bw, speed, quality)
                .with_num_threads(Some(codec_threads.max(1)));
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| ConvertError::failed("encoding AVIF", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing AVIF output", e))?;
        }
        Format::Tiff => {
            let rgba = img.to_rgba8();
            let encoder = TiffEncoder::new(writer);
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| ConvertError::failed("encoding TIFF", e.to_string()))?;
        }
        Format::Bmp => {
            let rgb = flatten_to_rgb(img, options.background_rgb);
            let mut bw = BufWriter::new(writer);
            let mut encoder = BmpEncoder::new(&mut bw);
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| ConvertError::failed("encoding BMP", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing BMP output", e))?;
        }
        Format::Ico => {
            let rgba = img.to_rgba8();
            let mut bw = BufWriter::new(writer);
            let encoder = IcoEncoder::new(&mut bw);
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| ConvertError::failed("encoding ICO", e.to_string()))?;
            bw.flush()
                .map_err(|e| ConvertError::io("flushing ICO output", e))?;
        }
        Format::Gif => {
            let speed = match options.quality {
                QualityPreset::Fast => 15,
                QualityPreset::Balanced => 10,
                QualityPreset::Best | QualityPreset::Lossless => 1,
            };
            let rgba = img.to_rgba8();
            let mut bw = BufWriter::new(writer);
            let mut encoder = GifEncoder::new_with_speed(&mut bw, speed);
            encoder
                .encode_frame(image::Frame::new(rgba))
                .map_err(|e| ConvertError::failed("encoding GIF", e.to_string()))?;
            drop(encoder);
            bw.flush()
                .map_err(|e| ConvertError::io("flushing GIF output", e))?;
        }
        other => {
            return Err(ConvertError::failed(
                "image encoder",
                format!("unsupported raster target format: {other}"),
            ));
        }
    }
    Ok(())
}

/// Flatten an image with potential alpha channel onto a solid RGB background.
pub fn flatten_to_rgb(img: &DynamicImage, bg: [u8; 3]) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (x, y, Rgba([r, g, b, a])) in rgba.enumerate_pixels() {
        let alpha = u16::from(*a);
        let inv = 255 - alpha;
        let out_r = ((u16::from(*r) * alpha + u16::from(bg[0]) * inv + 127) / 255) as u8;
        let out_g = ((u16::from(*g) * alpha + u16::from(bg[1]) * inv + 127) / 255) as u8;
        let out_b = ((u16::from(*b) * alpha + u16::from(bg[2]) * inv + 127) / 255) as u8;
        rgb.put_pixel(x, y, image::Rgb([out_r, out_g, out_b]));
    }
    rgb
}

fn to_image_format(format: Format) -> Option<ImageFormat> {
    match format {
        Format::Png => Some(ImageFormat::Png),
        Format::Jpeg => Some(ImageFormat::Jpeg),
        Format::Webp => Some(ImageFormat::WebP),
        Format::Avif => Some(ImageFormat::Avif),
        Format::Tiff => Some(ImageFormat::Tiff),
        Format::Bmp => Some(ImageFormat::Bmp),
        Format::Ico => Some(ImageFormat::Ico),
        Format::Gif => Some(ImageFormat::Gif),
        _ => None,
    }
}

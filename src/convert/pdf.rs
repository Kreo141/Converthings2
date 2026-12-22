use crate::atomic::{AtomicOutput, AtomicStageDir};
use crate::cancel::CancellationController;
use crate::convert::image as img_conv;
use crate::convert::{ConvertContext, ConvertResult, Converter};
use crate::detect::inspect_file;
use crate::error::{ConvertError, Result};
use crate::format::Format;
use crate::graph::ConversionRoute;
use crate::options::{QualityPreset, ToolPaths};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub struct PdfConverter;

impl Converter for PdfConverter {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult> {
        match &ctx.route {
            ConversionRoute::ImageToPdf { .. } => images_to_pdf(ctx),
            ConversionRoute::PdfToImage { target } => pdf_to_images(ctx, *target),
            other => Err(ConvertError::failed(
                "PDF converter",
                format!("unexpected route: {other:?}"),
            )),
        }
    }
}

/// Pure-Rust single or multi-image to PDF assembler using `pdf-writer`.
/// Uses zero-reencode `/DCTDecode` passthrough for standard RGB/Grayscale JPEGs!
fn images_to_pdf(ctx: &ConvertContext) -> Result<ConvertResult> {
    CancellationController::global().check()?;

    let mut pdf = Pdf::new();
    let mut next_id = 1i32;
    let mut alloc = || {
        let r = Ref::new(next_id);
        next_id += 1;
        r
    };

    let catalog_id = alloc();
    let page_tree_id = alloc();

    let dpi = ctx.options.dpi.unwrap_or(72).max(1) as f32;
    let pt_per_px = 72.0 / dpi;

    let mut page_ids = Vec::with_capacity(ctx.inputs.len());
    let mut bytes_in_total = 0u64;
    let mut all_jpeg_passthrough = true;

    let total_inputs = ctx.inputs.len().max(1);
    for (idx, input_path) in ctx.inputs.iter().enumerate() {
        CancellationController::global().check()?;
        let insp = if idx == 0 {
            ctx.inspection.clone()
        } else {
            inspect_file(input_path)?
        };
        bytes_in_total += insp.file_size;

        let page_id = alloc();
        let content_id = alloc();
        let image_id = alloc();
        page_ids.push(page_id);

        // Try zero-reencode JPEG passthrough when input is JPEG and no width resize requested.
        let mut used_passthrough = false;
        let (width_px, height_px) = if insp.format == Format::Jpeg && ctx.options.width.is_none() {
            if let Some(jpeg) = try_read_passthrough_jpeg(input_path)? {
                let mut xobj = pdf.image_xobject(image_id, &jpeg.bytes);
                xobj.filter(Filter::DctDecode);
                xobj.width(jpeg.width as i32);
                xobj.height(jpeg.height as i32);
                if jpeg.components == 1 {
                    xobj.color_space().device_gray();
                } else {
                    xobj.color_space().device_rgb();
                }
                xobj.bits_per_component(8);
                xobj.finish();
                used_passthrough = true;
                (jpeg.width, jpeg.height)
            } else {
                all_jpeg_passthrough = false;
                embed_decoded_image(&mut pdf, &mut alloc, image_id, input_path, insp.format, ctx)?
            }
        } else {
            all_jpeg_passthrough = false;
            embed_decoded_image(&mut pdf, &mut alloc, image_id, input_path, insp.format, ctx)?
        };

        if !used_passthrough {
            all_jpeg_passthrough = false;
        }

        let page_w = (width_px as f32 * pt_per_px).max(1.0);
        let page_h = (height_px as f32 * pt_per_px).max(1.0);

        let image_name = Name(b"Im0");
        let mut content = Content::new();
        content.save_state();
        content.transform([page_w, 0.0, 0.0, page_h, 0.0, 0.0]);
        content.x_object(image_name);
        content.restore_state();
        pdf.stream(content_id, &content.finish());

        let mut page = pdf.page(page_id);
        page.parent(page_tree_id);
        page.media_box(Rect::new(0.0, 0.0, page_w, page_h));
        page.contents(content_id);
        page.resources().x_objects().pair(image_name, image_id);
        page.finish();

        ctx.report_progress(((idx + 1) as f64 / total_inputs as f64) * 0.9);
    }

    pdf.catalog(catalog_id).pages(page_tree_id);
    pdf.pages(page_tree_id)
        .kids(page_ids.iter().copied())
        .count(page_ids.len() as i32);

    let pdf_bytes = pdf.finish();

    let mut atomic = AtomicOutput::new(ctx.output.clone(), ctx.options.conflict, Some("pdf"))?;
    atomic
        .as_file_mut()
        .write_all(&pdf_bytes)
        .map_err(|e| ConvertError::io("writing PDF bytes", e))?;
    let dest = atomic.commit()?;
    let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    ctx.report_progress(1.0);

    let route_desc = if ctx.inputs.len() > 1 {
        format!(
            "multi-image to PDF ({} pages -> pdf{})",
            ctx.inputs.len(),
            if all_jpeg_passthrough {
                ", zero-reencode JPEG passthrough"
            } else {
                ""
            }
        )
    } else if all_jpeg_passthrough {
        ctx.route.description()
    } else {
        format!(
            "image to PDF ({} -> pdf, FlateDecode)",
            ctx.inspection.format
        )
    };

    Ok(ConvertResult {
        outputs: vec![dest],
        bytes_in: bytes_in_total,
        bytes_out,
        route_description: route_desc,
        fast_path: all_jpeg_passthrough,
        hwaccel_used: None,
        warnings: Vec::new(),
    })
}

fn embed_decoded_image(
    pdf: &mut Pdf,
    alloc: &mut impl FnMut() -> Ref,
    image_id: Ref,
    input_path: &Path,
    format: Format,
    ctx: &ConvertContext,
) -> Result<(u32, u32)> {
    let mut img = img_conv::decode_visual(input_path, format, &ctx.options)?;
    if format != Format::Svg {
        if let Some(target_w) = ctx.options.width {
            if target_w > 0 && img.width() != target_w {
                let scale = target_w as f64 / img.width().max(1) as f64;
                let target_h = ((img.height() as f64 * scale).round() as u32).max(1);
                img = img.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
            }
        }
    }

    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let pixel_count = (w as usize) * (h as usize);
    let mut rgb_raw = Vec::with_capacity(pixel_count * 3);
    let mut alpha_raw = Vec::with_capacity(pixel_count);
    let mut has_alpha = false;

    for px in rgba.pixels() {
        rgb_raw.push(px[0]);
        rgb_raw.push(px[1]);
        rgb_raw.push(px[2]);
        alpha_raw.push(px[3]);
        if px[3] < 255 {
            has_alpha = true;
        }
    }

    let compression = match ctx.options.quality {
        QualityPreset::Fast => Compression::fast(),
        QualityPreset::Balanced => Compression::default(),
        QualityPreset::Best | QualityPreset::Lossless => Compression::best(),
    };

    let rgb_compressed = zlib_compress(&rgb_raw, compression)?;
    let smask_id = if has_alpha {
        let mask_ref = alloc();
        let alpha_compressed = zlib_compress(&alpha_raw, compression)?;
        let mut smask = pdf.image_xobject(mask_ref, &alpha_compressed);
        smask.filter(Filter::FlateDecode);
        smask.width(w as i32);
        smask.height(h as i32);
        smask.color_space().device_gray();
        smask.bits_per_component(8);
        smask.finish();
        Some(mask_ref)
    } else {
        None
    };

    let mut xobj = pdf.image_xobject(image_id, &rgb_compressed);
    xobj.filter(Filter::FlateDecode);
    xobj.width(w as i32);
    xobj.height(h as i32);
    xobj.color_space().device_rgb();
    xobj.bits_per_component(8);
    if let Some(mask_ref) = smask_id {
        xobj.s_mask(mask_ref);
    }
    xobj.finish();

    Ok((w, h))
}

fn zlib_compress(data: &[u8], level: Compression) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), level);
    enc.write_all(data)
        .map_err(|e| ConvertError::io("compressing PDF image stream", e))?;
    enc.finish()
        .map_err(|e| ConvertError::io("finalizing PDF image stream", e))
}

struct JpegPassthrough {
    width: u32,
    height: u32,
    components: u8,
    bytes: Vec<u8>,
}

/// Inspect JPEG SOF markers to verify standard 8-bit Grayscale (1-component) or RGB/YCbCr
/// (3-component) JPEG suitable for zero-reencode `/DCTDecode` PDF embedding.
fn try_read_passthrough_jpeg(path: &Path) -> Result<Option<JpegPassthrough>> {
    let bytes = std::fs::read(path)
        .map_err(|e| ConvertError::io(format!("reading JPEG {}", path.display()), e))?;
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Ok(None);
    }
    let mut i = 2usize;
    while i + 4 < bytes.len() {
        if bytes[i] != 0xFF {
            return Ok(None);
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        // Standalone markers without length field
        if matches!(marker, 0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }

        // Baseline / Extended / Progressive SOF markers (SOF0, SOF1, SOF2)
        if matches!(marker, 0xC0..=0xC2) && seg_len >= 8 {
            let precision = bytes[i + 2];
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let components = bytes[i + 7];
            if precision == 8 && (components == 1 || components == 3) && width > 0 && height > 0 {
                return Ok(Some(JpegPassthrough {
                    width,
                    height,
                    components,
                    bytes,
                }));
            }
            return Ok(None);
        }
        i += seg_len;
    }
    Ok(None)
}

#[derive(Debug, Clone)]
enum PdfRenderer {
    Pdftoppm(PathBuf),
    Pdftocairo(PathBuf),
    Mutool(PathBuf),
}

fn find_pdf_renderer(tools: &ToolPaths) -> Result<PdfRenderer> {
    if let Some(ref p) = tools.pdftoppm {
        return Ok(PdfRenderer::Pdftoppm(p.clone()));
    }
    if let Some(ref p) = tools.pdftocairo {
        return Ok(PdfRenderer::Pdftocairo(p.clone()));
    }
    if let Some(ref p) = tools.mutool {
        return Ok(PdfRenderer::Mutool(p.clone()));
    }
    if let Ok(p) = which::which("pdftoppm") {
        return Ok(PdfRenderer::Pdftoppm(p));
    }
    if let Ok(p) = which::which("pdftocairo") {
        return Ok(PdfRenderer::Pdftocairo(p));
    }
    if let Ok(p) = which::which("mutool") {
        return Ok(PdfRenderer::Mutool(p));
    }
    Err(ConvertError::MissingBackend {
        tool: "pdftoppm (Poppler) or mutool (MuPDF)".to_string(),
        install_hint: "Install Poppler (`sudo apt install poppler-utils` on Debian/Ubuntu, `winget install oschwartz10612.Poppler` or `scoop install poppler` on Windows) or pass `--pdftoppm-path`.".to_string(),
    })
}

/// Rasterize PDF pages into one or more images using Poppler (`pdftoppm`/`pdftocairo`) or MuPDF
/// (`mutool`), staged atomically in a sibling temporary directory.
fn pdf_to_images(ctx: &ConvertContext, target: Format) -> Result<ConvertResult> {
    CancellationController::global().check()?;
    let renderer = find_pdf_renderer(&ctx.options.tools)?;

    let dpi = ctx.options.dpi.unwrap_or(match ctx.options.quality {
        QualityPreset::Fast => 100,
        QualityPreset::Balanced => 150,
        QualityPreset::Best | QualityPreset::Lossless => 300,
    });

    let parent_dir = ctx
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = AtomicStageDir::in_parent(parent_dir)?;
    let prefix = stage.path().join("page");

    let direct_jpeg = target == Format::Jpeg && ctx.options.width.is_none();
    let direct_png = target == Format::Png && ctx.options.width.is_none();

    let mut cmd = match &renderer {
        PdfRenderer::Pdftoppm(bin) | PdfRenderer::Pdftocairo(bin) => {
            let mut c = Command::new(bin);
            if direct_jpeg {
                c.arg("-jpeg");
            } else {
                c.arg("-png");
            }
            c.args(["-r", &dpi.to_string()]);
            c.arg(ctx.primary_input());
            c.arg(&prefix);
            c
        }
        PdfRenderer::Mutool(bin) => {
            let mut c = Command::new(bin);
            let out_pattern = stage.path().join("page-%04d.png");
            c.args(["draw", "-r", &dpi.to_string(), "-o"]);
            c.arg(&out_pattern);
            c.arg(ctx.primary_input());
            c
        }
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| ConvertError::io("spawning PDF renderer", e))?;

    // Wait while polling Ctrl+C cancellation so we never leave orphan processes.
    let status = loop {
        if CancellationController::global().is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ConvertError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(ConvertError::io("waiting for PDF renderer", e)),
        }
    };

    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut err_pipe) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut err_pipe, &mut stderr);
        }
        return Err(ConvertError::failed(
            "PDF rasterization",
            stderr.trim().to_string(),
        ));
    }

    ctx.report_progress(0.6);

    // Collect rendered pages in deterministic page order.
    let mut rendered: Vec<PathBuf> = std::fs::read_dir(stage.path())
        .map_err(|e| ConvertError::io("reading PDF staging directory", e))?
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| p.is_file())
        .collect();
    rendered.sort();

    if rendered.is_empty() {
        return Err(ConvertError::failed(
            "PDF rasterization",
            "PDF renderer produced 0 pages (document may be empty or encrypted)",
        ));
    }

    let base_stem = Format::stem_without_known_ext(&ctx.output);
    let mut final_outputs = Vec::with_capacity(rendered.len());
    let mut bytes_out_total = 0u64;

    for (idx, page_file) in rendered.iter().enumerate() {
        CancellationController::global().check()?;

        let dest_path = if rendered.len() == 1 {
            ctx.output.clone()
        } else {
            parent_dir.join(format!("{base_stem}-{:03}.{}", idx + 1, target.extension()))
        };

        if direct_png || direct_jpeg {
            let committed =
                AtomicStageDir::commit_file(page_file, &dest_path, ctx.options.conflict)?;
            bytes_out_total += std::fs::metadata(&committed).map(|m| m.len()).unwrap_or(0);
            final_outputs.push(committed);
        } else {
            // Re-encode rendered PNG page into target raster format (WebP, AVIF, TIFF, BMP, ICO, etc.).
            let mut img = img_conv::decode_visual(page_file, Format::Png, &ctx.options)?;
            if let Some(target_w) = ctx.options.width {
                if target_w > 0 && img.width() != target_w {
                    let scale = target_w as f64 / img.width().max(1) as f64;
                    let target_h = ((img.height() as f64 * scale).round() as u32).max(1);
                    img =
                        img.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
                }
            }
            if target == Format::Ico && (img.width() > 256 || img.height() > 256) {
                img = img.resize(256, 256, image::imageops::FilterType::Lanczos3);
            }
            let mut atomic =
                AtomicOutput::new(dest_path, ctx.options.conflict, Some(target.extension()))?;
            img_conv::encode_image(
                &img,
                target,
                atomic.as_file_mut(),
                &ctx.options,
                ctx.codec_threads,
            )?;
            let committed = atomic.commit()?;
            bytes_out_total += std::fs::metadata(&committed).map(|m| m.len()).unwrap_or(0);
            final_outputs.push(committed);
        }

        ctx.report_progress(0.6 + 0.4 * ((idx + 1) as f64 / rendered.len() as f64));
    }

    Ok(ConvertResult {
        outputs: final_outputs,
        bytes_in: ctx.inspection.file_size,
        bytes_out: bytes_out_total,
        route_description: format!(
            "PDF rasterization ({} page{} -> {})",
            rendered.len(),
            if rendered.len() == 1 { "" } else { "s" },
            target
        ),
        fast_path: false,
        hwaccel_used: None,
        warnings: Vec::new(),
    })
}

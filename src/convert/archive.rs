use crate::atomic::AtomicOutput;
use crate::cancel::CancellationController;
use crate::convert::{ConvertContext, ConvertResult, Converter};
use crate::error::{ConvertError, Result};
use crate::format::Format;
use crate::graph::ConversionRoute;
use crate::options::QualityPreset;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub struct ArchiveConverter;

struct EntryData {
    rel_path: PathBuf,
    is_dir: bool,
    mode: u32,
    data: Vec<u8>,
}

impl Converter for ArchiveConverter {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult> {
        CancellationController::global().check()?;

        let (source, target) = match &ctx.route {
            ConversionRoute::ArchiveToArchive { source, target } => (*source, *target),
            other => {
                return Err(ConvertError::failed(
                    "archive converter",
                    format!("unexpected route: {other:?}"),
                ));
            }
        };

        let entries = read_archive_entries(ctx.primary_input(), source)?;
        CancellationController::global().check()?;
        ctx.report_progress(0.5);

        let mut atomic = AtomicOutput::new(
            ctx.output.clone(),
            ctx.options.conflict,
            Some(target.extension()),
        )?;

        write_archive_entries(
            &entries,
            target,
            atomic.as_file_mut(),
            ctx.options.quality,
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
            warnings: Vec::new(),
        })
    }
}

/// Sanitize an archive entry path to strictly prevent zip-slip / path-traversal attacks.
fn sanitize_entry_path(raw: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn read_archive_entries(path: &Path, source: Format) -> Result<Vec<EntryData>> {
    let file = File::open(path)
        .map_err(|e| ConvertError::io(format!("opening archive {}", path.display()), e))?;
    let reader = BufReader::new(file);

    match source {
        Format::Zip => {
            let mut archive = ZipArchive::new(reader).map_err(|e| ConvertError::InvalidInput {
                path: path.to_path_buf(),
                reason: format!("invalid ZIP archive: {e}"),
            })?;
            let mut entries = Vec::with_capacity(archive.len());
            for i in 0..archive.len() {
                CancellationController::global().check()?;
                let mut item = archive
                    .by_index(i)
                    .map_err(|e| ConvertError::failed("reading ZIP entry", e.to_string()))?;
                let Some(enclosed) = item
                    .enclosed_name()
                    .as_deref()
                    .and_then(sanitize_entry_path)
                else {
                    continue;
                };
                let is_dir = item.is_dir();
                let mode = item
                    .unix_mode()
                    .unwrap_or(if is_dir { 0o755 } else { 0o644 });
                let mut data = Vec::new();
                if !is_dir {
                    item.read_to_end(&mut data)
                        .map_err(|e| ConvertError::io("reading ZIP entry contents", e))?;
                }
                entries.push(EntryData {
                    rel_path: enclosed,
                    is_dir,
                    mode,
                    data,
                });
            }
            Ok(entries)
        }
        Format::TarGz => {
            let gz = GzDecoder::new(reader);
            read_tar_stream(gz, path)
        }
        Format::TarZst => {
            let zst = zstd::stream::read::Decoder::new(reader)
                .map_err(|e| ConvertError::io("initializing zstd decoder", e))?;
            read_tar_stream(zst, path)
        }
        other => Err(ConvertError::failed(
            "archive reader",
            format!("unsupported archive format: {other}"),
        )),
    }
}

fn read_tar_stream<R: Read>(stream: R, path: &Path) -> Result<Vec<EntryData>> {
    let mut archive = tar::Archive::new(stream);
    let mut entries = Vec::new();
    let iter = archive.entries().map_err(|e| ConvertError::InvalidInput {
        path: path.to_path_buf(),
        reason: format!("invalid TAR archive: {e}"),
    })?;
    for entry_res in iter {
        CancellationController::global().check()?;
        let mut entry = entry_res.map_err(|e| ConvertError::io("reading TAR entry header", e))?;
        let raw_path = entry
            .path()
            .map_err(|e| ConvertError::io("reading TAR entry path", e))?
            .into_owned();
        let Some(clean) = sanitize_entry_path(&raw_path) else {
            continue;
        };
        let is_dir = entry.header().entry_type().is_dir();
        if !is_dir && !entry.header().entry_type().is_file() {
            continue;
        }
        let mode = entry
            .header()
            .mode()
            .unwrap_or(if is_dir { 0o755 } else { 0o644 });
        let mut data = Vec::new();
        if !is_dir {
            entry
                .read_to_end(&mut data)
                .map_err(|e| ConvertError::io("reading TAR entry payload", e))?;
        }
        entries.push(EntryData {
            rel_path: clean,
            is_dir,
            mode,
            data,
        });
    }
    Ok(entries)
}

fn write_archive_entries(
    entries: &[EntryData],
    target: Format,
    file: &mut File,
    quality: QualityPreset,
    codec_threads: usize,
) -> Result<()> {
    match target {
        Format::Zip => {
            let level = match quality {
                QualityPreset::Fast => 1,
                QualityPreset::Balanced => 6,
                QualityPreset::Best | QualityPreset::Lossless => 9,
            };
            let mut zip = ZipWriter::new(BufWriter::new(file));
            for entry in entries {
                CancellationController::global().check()?;
                let name = entry.rel_path.to_string_lossy().replace('\\', "/");
                let opts = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .compression_level(Some(level))
                    .unix_permissions(entry.mode);
                if entry.is_dir {
                    zip.add_directory(name, opts)
                        .map_err(|e| ConvertError::failed("writing ZIP dir", e.to_string()))?;
                } else {
                    zip.start_file(name, opts)
                        .map_err(|e| ConvertError::failed("writing ZIP file", e.to_string()))?;
                    zip.write_all(&entry.data)
                        .map_err(|e| ConvertError::io("writing ZIP payload", e))?;
                }
            }
            zip.finish()
                .map_err(|e| ConvertError::failed("finalizing ZIP archive", e.to_string()))?;
            Ok(())
        }
        Format::TarGz => {
            let level = match quality {
                QualityPreset::Fast => Compression::fast(),
                QualityPreset::Balanced => Compression::default(),
                QualityPreset::Best | QualityPreset::Lossless => Compression::best(),
            };
            let enc = GzEncoder::new(BufWriter::new(file), level);
            let mut builder = tar::Builder::new(enc);
            append_tar_entries(&mut builder, entries)?;
            let enc = builder
                .into_inner()
                .map_err(|e| ConvertError::io("finalizing TAR stream", e))?;
            enc.finish()
                .map_err(|e| ConvertError::io("finalizing gzip stream", e))?;
            Ok(())
        }
        Format::TarZst => {
            let level = match quality {
                QualityPreset::Fast => 1,
                QualityPreset::Balanced => 3,
                QualityPreset::Best | QualityPreset::Lossless => 12,
            };
            let mut enc = zstd::stream::write::Encoder::new(BufWriter::new(file), level)
                .map_err(|e| ConvertError::io("initializing zstd encoder", e))?;
            if codec_threads > 1 {
                let _ = enc.multithread(codec_threads as u32);
            }
            let mut builder = tar::Builder::new(enc);
            append_tar_entries(&mut builder, entries)?;
            let enc = builder
                .into_inner()
                .map_err(|e| ConvertError::io("finalizing TAR stream", e))?;
            enc.finish()
                .map_err(|e| ConvertError::io("finalizing zstd stream", e))?;
            Ok(())
        }
        other => Err(ConvertError::failed(
            "archive writer",
            format!("unsupported archive target: {other}"),
        )),
    }
}

fn append_tar_entries<W: Write>(
    builder: &mut tar::Builder<W>,
    entries: &[EntryData],
) -> Result<()> {
    for entry in entries {
        CancellationController::global().check()?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(entry.mode);
        if entry.is_dir {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_cksum();
            builder
                .append_data(&mut header, &entry.rel_path, std::io::empty())
                .map_err(|e| ConvertError::io("appending TAR dir", e))?;
        } else {
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(entry.data.len() as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, &entry.rel_path, entry.data.as_slice())
                .map_err(|e| ConvertError::io("appending TAR file", e))?;
        }
    }
    Ok(())
}

# Converthings — Architecture & Implementation Plan

> **Binary / Crate Name:** `converthings`  
> **Target Platforms:** Linux (`x86_64`, `aarch64`) & Windows (`x86_64`, `aarch64`)  
> **Language:** Rust (stable, Edition 2021/2024)

---

## 1. Product Vision & Engineering Principles

`converthings` is a high-performance, ultra-reliable, cross-platform CLI file converter designed for developers, power users, and automation pipelines.

1. **Blazing Fast & Low Overhead:** Native Rust binary with sub-10 ms startup, streaming/buffered I/O for large inputs, zero-reencode fast paths (container remuxing, audio stream copy, direct JPEG-to-PDF embedding), bounded parallelism that avoids CPU oversubscription, optional hardware-accelerated video transcoding with automatic CPU fallback, and an aggressive release profile (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `strip = true`, `panic = "abort"`).
2. **Rock-Solid Reliability:** Panic-free on malformed user input, magic-byte/container inspection rather than blind trust in file extensions, atomic writes via sibling temporary files in the destination directory (`tempfile` + atomic rename/persist), graceful `SIGINT`/`Ctrl+C` cancellation on both Linux and Windows that terminates child processes and removes all partial temp files, and deterministic exit codes.
3. **Cross-Platform First (Linux & Windows):** All paths use `std::path::Path`/`PathBuf` and non-UTF-8 `OsStr` where appropriate; automatic Windows wildcard/glob expansion when shells such as `cmd.exe` pass literal `*.png`; zero Unix-only shell or signal assumptions; static/portable binary distribution.
4. **Practical & Logical Conversions Only:** Every requested conversion is checked against a strongly typed capability graph and probed stream metadata. Nonsensical conversions (e.g., `GIF → MP3`, `PNG → WAV`, `MP4(no audio) → FLAC`, `JSON(scalar) → CSV`) are rejected upfront with deterministic exit code `3` and actionable suggestions.

---

## 2. Rust Stack & Backend Strategy

### 2.1 Crate Layout

A single clean Rust package with a public library (`src/lib.rs`) and thin CLI binary (`src/main.rs`), structured into focused modules:

```text
Converthings2/
├── Cargo.toml
├── PLAN.md
├── README.md
├── .github/workflows/ci.yml        # ubuntu-latest + windows-latest CI & release matrix
├── src/
│   ├── main.rs                     # Entrypoint, exit code mapping, signal wiring
│   ├── lib.rs                      # Public orchestration API
│   ├── cli.rs                      # clap CLI, subcommands, glob expansion, output resolution
│   ├── error.rs                    # Typed error hierarchy + deterministic exit codes
│   ├── format.rs                   # Format enum, MediaKind, capabilities, extensions, MIME
│   ├── detect.rs                   # Magic-byte/container sniffer + ffprobe stream inspection
│   ├── graph.rs                    # Typed conversion capability graph & route planner
│   ├── options.rs                  # Quality presets, conflict policy, hwaccel, ThreadBudget
│   ├── cancel.rs                   # Cross-platform Ctrl+C token, child reaper, temp cleaner
│   ├── atomic.rs                   # Atomic sibling temp file writer & staging directory
│   ├── batch.rs                    # Rayon parallel batch runner, progress bars, JSON report
│   └── convert/
│       ├── mod.rs                  # Converter trait & registry dispatcher
│       ├── image.rs                # Pure-Rust raster image ↔ image & SVG → raster
│       ├── pdf.rs                  # Pure-Rust Image(s) → PDF & Poppler/MuPDF PDF → Image(s)
│       ├── media.rs                # FFmpeg Video/Audio/GIF/Frame converter + hwaccel fallback
│       ├── data.rs                 # Pure-Rust CSV ↔ JSON ↔ YAML ↔ TOML
│       └── archive.rs              # Pure-Rust ZIP ↔ TAR.GZ ↔ TAR.ZST
├── tests/                          # Unit + end-to-end integration tests with generated fixtures
└── benches/                        # Reproducible throughput & latency benchmarks
```

### 2.2 Backend Strategy & Trade-Off Justifications

| Domain | Backend Choice | Justification |
| :--- | :--- | :--- |
| **Raster Images (`PNG`, `JPEG`, `WebP`, `AVIF`, `TIFF`, `BMP`, `ICO`, `GIF`)** | Pure Rust (`image` crate + `ravif` encoder) | Fast, memory-safe, zero external runtime dependencies, identical behavior on Linux and Windows, tiny binary footprint. |
| **Vector (`SVG` → raster)** | Pure Rust (`resvg` + `usvg` + `tiny-skia`) | Spec-compliant, deterministic SVG rendering without librsvg/Cairo/Pango C dependencies on Windows. |
| **Image(s) → PDF** | Pure Rust (`pdf-writer` + `flate2`) | Zero-unsafe, tiny footprint, supports **zero-reencode JPEG passthrough** (`/DCTDecode`) and lossless FlateDecode RGB + `/SMask` alpha embedding for PNG/WebP/etc., plus multi-image multi-page PDF assembly. |
| **PDF → Image(s)** | External `pdftoppm` / `pdftocairo` (Poppler) or `mutool` (MuPDF) with auto-detection | High-fidelity PDF rasterization (CID fonts, shading, transparency, ICC profiles) requires a mature renderer. Linking PDFium/Poppler via C FFI adds massive platform-specific binary/build complexity and licensing friction; subprocess orchestration with automatic binary discovery (`PATH` + override env/flag) keeps builds 100% reliable on Linux & Windows while offering crisp diagnostics when missing. |
| **Video, Audio & Animated GIF (`MP4`, `MKV`, `WebM`, `MOV`, `GIF`, `MP3`, `FLAC`, `WAV`, `OGG`, `Opus`, `AAC`, `M4A`)** | External `ffmpeg` + `ffprobe` orchestration | Linking `libav*` (`ffmpeg-sys`/`ffmpeg-next`) breaks frequently across Windows MSVC/Linux distros, bloats binaries by 50–100 MB, and complicates GPL/LGPL licensing (e.g., `libx264`). Subprocess orchestration provides: (1) MIT/Apache-2.0 clean licensing, (2) zero-C-toolchain static Rust builds, (3) process isolation so malformed media cannot crash the CLI, (4) full hardware encoder access (`nvenc`, `vaapi`, `qsv`, `amf`), and (5) real-time progress via `-progress pipe:1`. |
| **Structured Data (`CSV`, `JSON`, `YAML`, `TOML`)** | Pure Rust (`csv`, `serde_json`, `serde_yaml_ng`, `toml`) | Instantaneous, zero external deps, strict schema validation (rejects non-tabular CSV or non-table TOML roots cleanly). |
| **Archives (`ZIP`, `TAR.GZ`, `TAR.ZST`)** | Pure Rust/bundled (`zip`, `tar`, `flate2`, `zstd`) | Streaming archive repacking with zip-slip path-traversal protection and atomic output. |

### 2.3 Core Rust Dependencies

- **CLI & UX:** `clap` (derive), `indicatif`, `glob`
- **Concurrency & Signals:** `rayon`, `ctrlc`
- **Reliability & I/O:** `tempfile`, `thiserror`, `which`
- **Detection & Serialization:** `infer`, `serde`, `serde_json`, `serde_yaml_ng`, `toml`, `csv`
- **Codecs & Rendering:** `image`, `resvg`, `pdf-writer`, `flate2`, `zip`, `tar`, `zstd`

---

## 3. System Architecture & Typed Conversion Graph

### 3.1 Conversion Pipeline

```text
Input Path(s)
   │
   ▼
[1. Input Inspection & Magic-Byte Detection (detect.rs)]
   ├─ Reads leading header bytes (4–8 KB) + container boxes (ftyp/RIFF/OGG/EBML)
   ├─ Cross-checks extension vs. actual bytes (warns or uses true detected format)
   └─ Optionally probes media streams via ffprobe (has_video, has_audio, codecs, duration)
   │
   ▼
[2. Typed Conversion Graph & Route Planner (graph.rs)]
   ├─ Checks (SourceFormat, InputCapabilities) ──▶ TargetFormat
   ├─ Rejects illogical conversions with explanation & valid target suggestions
   └─ Selects optimal Route:
        • DirectStreamCopy (e.g., MKV→MP4 remux, MP4(aac)→M4A audio copy, JPEG→PDF passthrough)
        • Transcode / Render / Repack (with quality preset & hwaccel plan)
   │
   ▼
[3. Execution & Atomic Commit (convert/* + atomic.rs + cancel.rs)]
   ├─ Allocates sibling temp file/dir in destination parent directory
   ├─ Registers temp artifact + active child PID with CancellationToken
   ├─ Executes converter with bounded ThreadBudget & progress callback
   └─ Atomically persists temp file (respecting --overwrite / --skip-existing)
```

### 3.2 Strongly Typed Media & Capability Model

Every format declares compile-time `FormatCapabilities`:

- `MediaKind`: `RasterImage`, `VectorImage`, `AnimatedImage`, `Video`, `Audio`, `Document`, `StructuredData`, `Archive`
- Capability flags: `is_raster`, `is_vector`, `is_animated`, `has_visual_frames`, `can_contain_audio`, `is_paged_document`, `is_tabular_data`, `is_hierarchical_data`, `is_archive`
- Runtime `InputInspection` refines container facts: `has_video_stream`, `has_audio_stream`, `audio_codec`, `video_codec`, `duration_secs`, `frame_count`, `dimensions`.

### 3.3 Explicit Rejection Examples

- `GIF → MP3 / WAV / FLAC` → Rejected: *"GIF is an image/animation format with no audio stream; converting to audio (MP3) is not supported. Valid targets include: mp4, webm, mkv, png, webp."*
- `PNG / JPEG → WAV / MP3` → Rejected: *"Static raster images contain no audio track."*
- `MP3 / FLAC → PNG / MP4` → Rejected: *"Audio-only formats cannot be converted to raster images or video without synthesized visuals."*
- `MP4 (video-only, no audio stream) → MP3 / FLAC` → Rejected after `ffprobe`: *"Input video contains no audio stream to extract."*
- `PDF → MP3 / MP4` → Rejected: *"PDF is a paged document; convert to raster images (png, jpg, webp, tiff) instead."*

---

## 4. CLI UX & Ergonomics

### 4.1 Commands & Invocation Patterns

```bash
# Direct single-file conversion (target inferred from output extension)
converthings input.mp4 output.gif
converthings photo.png photo.webp --best
converthings clip.mkv soundtrack.m4a          # auto stream-copy when AAC!

# Multi-image to single multi-page PDF
converthings page1.png page2.jpg album.pdf

# Batch conversion (works identically on Linux & Windows cmd/PowerShell)
converthings "*.png" --to webp --out-dir ./converted -j 4
converthings video1.mov video2.mkv --to mp4 --balanced

# Discovery & inspection commands
converthings formats                          # list all supported formats by category
converthings formats --json                   # machine-readable format matrix
converthings can-convert input.gif mp3        # check route & explain why allowed/rejected
converthings info sample.mp4                  # magic-byte format + stream metadata + valid targets
```

### 4.2 Flags & Presets

- **Quality Presets** (mutually exclusive): `--fast`, `--balanced` (default), `--best`, `--lossless`
- **Safety & Conflict Policy:** `--overwrite`, `--skip-existing`, `--dry-run` (default: fail if destination exists so user data is never silently overwritten)
- **Concurrency & Hardware:** `-j, --jobs <N>` (parallel file workers), `--hwaccel <auto|off|nvenc|vaapi|qsv|amf>`
- **Format-Specific Tuning:** `--fps <N>` (GIF), `--width <PX>` (GIF/SVG/image scale), `--dpi <N>` (PDF→image), `--timestamp <TIME>` (video→image frame extraction), `--background <HEX>` (alpha flattening for JPEG/BMP)
- **Scripting & Output:** `--json`, `--quiet`, `-v/--verbose`, `--out-dir <DIR>`
- **Tool Overrides:** `--ffmpeg-path <PATH>`, `--ffprobe-path <PATH>`, `--pdftoppm-path <PATH>` (and matching `CONVERTHINGS_*` env vars)

### 4.3 Deterministic Exit Codes

| Code | Meaning |
| :--- | :--- |
| `0` | Success (all conversions completed or dry-run valid) |
| `1` | General runtime / I/O / codec failure |
| `2` | CLI argument / usage error |
| `3` | Unsupported or nonsensical conversion rejected |
| `4` | Required external backend (`ffmpeg`, `ffprobe`, `pdftoppm`) not found |
| `5` | Invalid/corrupted input or unrecognized magic bytes |
| `6` | Destination already exists (conflict policy = fail) |
| `7` | Partial batch failure (some files succeeded, at least one failed) |
| `130` | Interrupted by `SIGINT` / `Ctrl+C` (all temp files cleaned up) |

---

## 5. Performance & Reliability Strategy

### 5.1 Zero-Reencode Fast Paths

1. **Video → Audio Stream Copy:** When `ffprobe` confirms the input audio codec is natively supported by the target format (e.g., `aac` → `m4a`/`aac`, `opus` → `opus`/`ogg`, `mp3` → `mp3`, `flac` → `flac`, `vorbis` → `ogg`), invoke `ffmpeg -vn -c:a copy` — instantaneous and 100% lossless.
2. **Video ↔ Video Remux:** When `--lossless` is requested (or same-codec container swap like `MKV → MP4` with H.264/HEVC + AAC/Opus compatibility), perform `-c copy` remuxing with `+faststart` for MP4.
3. **JPEG → PDF Passthrough:** When embedding JPEG into PDF, copy the raw JPEG bitstream directly into a `/DCTDecode` PDF image XObject with zero decompression or re-encoding.
4. **Same-Format Copy Check:** Detect no-op same-format conversions when no transformations are requested and inform the user clearly.

### 5.2 Bounded Parallelism (`ThreadBudget`)

Naively combining `rayon` file-level parallelism with multi-threaded FFmpeg/AVIF codecs spawns $N_{\text{cores}}^2$ threads, causing context-switch thrashing and high RSS. `ThreadBudget::compute(total_cores, requested_jobs, file_count)` partitions threads cleanly:

- `file_workers = min(requested_jobs.unwrap_or(total_cores), file_count).max(1)`
- `codec_threads = (total_cores / file_workers).max(1)`
- Passed explicitly to FFmpeg (`-threads <codec_threads>`) and AVIF (`ravif` thread count), ensuring total active threads remain bounded near `total_cores`.

### 5.3 Atomic Writes & Signal Safety

- Every output writes to `.converthings-<pid>-<rand>.<ext>.tmp` inside the **same directory** as the target path (guaranteeing same-filesystem atomic rename on both POSIX and Windows NTFS).
- Multi-file outputs (e.g., PDF → N images) stage into a hidden sibling temp directory and atomically commit each page file, rolling back/removing the staging directory on any failure or cancellation.
- A global `CancellationController` wired to `ctrlc::set_handler` sets an atomic cancellation flag, kills any running child processes (`ffmpeg`/`pdftoppm`), removes all tracked temp files/dirs, and exits cleanly with code `130`.

---

## 6. Milestone Plan

### Phase 1 — Core Foundation, Images & PDF
- Initialize Cargo project with optimized release profile (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `strip = true`).
- Implement `error.rs`, `format.rs`, `detect.rs` (magic-byte + container header inspection), `graph.rs` (typed capability graph & rejections), `options.rs` (`ThreadBudget`), `cancel.rs`, `atomic.rs`, and `cli.rs` (`clap` + Windows glob expansion).
- Implement pure-Rust **Image ↔ Image** (`PNG`, `JPEG`, `WebP`, `AVIF`, `TIFF`, `BMP`, `ICO`, `GIF`), **SVG → Raster** (`resvg`), **Image(s) → PDF** (`pdf-writer` with JPEG fast-path), and **PDF → Image(s)** (Poppler/MuPDF with atomic staging).
- Verify `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`.

### Phase 2 — Media Backend (Video/Audio/GIF), Data/Archives & Batch Engine
- Implement `media.rs` with `ffprobe` stream inspection, FFmpeg execution, real-time progress parsing, stream-copy fast paths (Video→Audio, Video↔Video remux), two-pass palette-optimized Video→GIF, GIF→Video (`yuv420p` + even dims), Video→Image frame extraction, Audio↔Audio with metadata preservation, and hardware encoder probing with automatic CPU fallback.
- Implement pure-Rust **Structured Data** (`CSV ↔ JSON ↔ YAML ↔ TOML`) and **Archives** (`ZIP ↔ TAR.GZ ↔ TAR.ZST`).
- Implement `batch.rs` (`rayon` thread pool with `ThreadBudget`, `indicatif` multi-progress, `--dry-run`, `--json` summary, partial failure handling).
- Verify all quality checks and run real media/PDF/image/data conversions.

### Phase 3 — Full Verification, Benchmarks, Docs & Cross-Platform CI
- Build comprehensive unit and end-to-end integration test suites with programmatically generated fixtures (images, SVG, multi-page PDF, synthetic video/audio/GIF via FFmpeg, structured data, archives, corrupted files, negative tests for nonsensical conversions).
- Write reproducible benchmark suite measuring real conversion latency & throughput across images, JPEG→PDF fast-path vs PNG→PDF, video remux vs transcode, audio stream-copy vs transcode, and parallel batch scaling.
- Write `README.md` with installation instructions (Linux & Windows), usage examples, conversion matrix, and benchmark results.
- Add `.github/workflows/ci.yml` testing `fmt`, `clippy`, `test`, and release builds on both `ubuntu-latest` and `windows-latest`.

# Converthings

A high-performance, ultra-reliable, cross-platform CLI file converter written in **Rust** (`#![forbid(unsafe_code)]`), targeting **Linux** and **Windows**.

---

## Highlights

- **Blazing Fast & Fast-Path Aware:**
  - Zero-reencode **JPEG → PDF** passthrough (`/DCTDecode`) — 39× faster than raster recompression.
  - Zero-reencode **Video → Audio** stream copy (`-c:a copy`) when the source audio codec matches the target container (e.g., AAC in MP4 → M4A, Opus in WebM → Opus).
  - Zero-reencode **Video ↔ Video** container remuxing (`-c copy`) when codecs are compatible (e.g., MKV ↔ MP4 ↔ MOV).
  - Bounded parallelism (`ThreadBudget`) splits CPU cores between `rayon` file workers and per-job codec threads so batch runs maximize throughput without oversubscribing the CPU.
  - Optional hardware video acceleration (`--hwaccel auto|nvenc|vaapi|qsv|amf`) with automatic runtime fallback to CPU encoding.
- **Rock-Solid Reliability:**
  - **Magic-byte & container inspection** (ISOBMFF `ftyp`, EBML DocType, RIFF, Ogg, tar-inside-gz/zst, SVG/JSON/YAML/TOML/CSV) — never blindly trusts file extensions.
  - **Strongly typed conversion graph** explicitly rejects nonsensical conversions (`GIF → MP3`, `PNG → WAV`, `MP4(silent) → FLAC`, `MP3 → PNG`, nested `JSON → CSV`) with deterministic exit code `3` and actionable target suggestions.
  - **Atomic sibling temp-file commits** guarantee existing files are never corrupted or left as partial garbage on failure.
  - **Graceful `Ctrl+C` / `SIGINT` cleanup** on both Linux and Windows terminates active child processes and deletes in-flight temporary artifacts.
- **Cross-Platform First (Linux & Windows):**
  - First-class `Path`/`PathBuf`/`OsStr` handling and built-in wildcard glob expansion (so `converthings "*.png" --to webp` works seamlessly in Windows `cmd.exe`, PowerShell, and POSIX shells).

---

## Supported Conversion Matrix

| Domain | Formats | Backend | Highlights |
| :--- | :--- | :--- | :--- |
| **Raster & Vector Images** | `png`, `jpg`/`jpeg`, `webp`, `avif`, `tiff`, `bmp`, `ico`, `gif`, `svg` (input) | Pure Rust (`image`, `ravif`, `resvg`) | Alpha background flattening for JPEG/BMP, ICO auto-fit `<= 256×256`, sharp SVG rasterization at any `--width` / `--dpi` |
| **Image(s) ↔ PDF** | `images → pdf`, `pdf → png/jpg/webp/avif/tiff/bmp/ico` | Pure Rust `pdf-writer` (to PDF) + Poppler `pdftoppm`/`pdftocairo` or MuPDF `mutool` (from PDF) | Multi-image to multi-page PDF, `/DCTDecode` JPEG fast-path, `/SMask` alpha support, atomic multi-page staging |
| **Video & Animated GIF** | `mp4`, `mkv`, `webm`, `mov`, `avi`, `gif` | `ffmpeg` + `ffprobe` | Container remux fast-path, two-pass palette-optimized `video → gif`, odd-dimension safe `gif → video`, frame extraction `video → image`, hwaccel + CPU fallback |
| **Audio** | `mp3`, `flac`, `wav`, `ogg`, `opus`, `aac`, `m4a` | `ffmpeg` + `ffprobe` | Metadata tag preservation (`-map_metadata 0`), automatic audio stream-copy fast-path |
| **Structured Data** | `csv`, `json`, `yaml`/`yml`, `toml` | Pure Rust (`csv`, `serde_json`, `serde_yaml_ng`, `toml`) | Schema validation (cleanly rejects non-tabular CSV or non-table TOML roots) |
| **Archives** | `zip`, `tar.gz`/`tgz`, `tar.zst`/`tzst` | Rust + bundled zstd (`zip`, `tar`, `flate2`, `zstd`) | Streaming repacking with zip-slip path-traversal sanitization |

---

## Installation

Converthings is a command-line tool. The executable is called `converthings` on Linux and `converthings.exe` on Windows. Pick **one** of the two install paths below.

### Option 1: Download a release (no Rust needed)

Get the binary archive for your system from [GitHub Releases](https://github.com/Kreo141/Converthings2/releases). Choose the archive named `converthings-v…`, not GitHub’s **Source code** download.

**Linux x86_64 (including Linux Mint):** Download the `x86_64-unknown-linux-gnu.tar.gz` asset and extract it. For v0.1.0, if the archive is in your Downloads folder:

```bash
cd ~/Downloads
tar -xzf converthings-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
cd converthings-v0.1.0-x86_64-unknown-linux-gnu
./converthings --version
```

If that works, install it system-wide so it runs from any directory:

```bash
sudo install -m 755 ./converthings /usr/local/bin/converthings
converthings --version
```

If the binary reports `GLIBC_2.43' not found` (or another missing `GLIBC_*` version), the release was built against a newer glibc than your system has. Use Option 2 on the machine where you’ll run Converthings. **Do not replace your system glibc.** The source install below can replace an incompatible copy already in `/usr/local/bin`.

**Windows x86_64:** Download the `x86_64-pc-windows-msvc.zip` asset, extract it, and open PowerShell in the extracted folder. Run `.\converthings.exe --version`. To run `converthings` from other folders, add the executable’s folder to your user `PATH` and open a new terminal.

### Option 2: Build from source

Install [Rust and Cargo](https://rustup.rs/) with a current stable toolchain. On Linux Mint or Ubuntu/Debian, also install the native build tools if needed: `sudo apt install build-essential git`.

**Linux:** Build in a regular terminal on the target machine. If you already cloned the repo, skip the `git clone` line and enter that checkout instead. The example checks out the v0.1.0 release.

```bash
git clone --branch v0.1.0 --depth 1 https://github.com/Kreo141/Converthings2.git
cd Converthings2
cargo build --release --locked &&
  ./target/release/converthings --version &&
  sudo install -m 755 ./target/release/converthings /usr/local/bin/converthings &&
  converthings --version
```

In a source checkout, the built executable is in `target/release/`, not next to `Cargo.toml`. If `install` says `cannot stat './converthings'`, use `./target/release/converthings` after building.

**Windows:** With the Rust MSVC toolchain and Visual Studio C++ Build Tools installed, run `cargo build --release --locked` from the source checkout, then run `.\target\release\converthings.exe --version`.

### Try your first conversion

From a folder with a file named `photo.png`:

```bash
converthings photo.png photo.webp
```

Put the input path first and the desired output path second. The output extension picks the format. Quote paths with spaces. Run `converthings --help` for options or `converthings formats` for supported formats.

### Optional Runtime Backends

Pure-Rust domains (Images, SVG, Image→PDF, Structured Data, Archives) work out of the box with **zero external dependencies**.

For **Video/Audio/GIF** (`ffmpeg` + `ffprobe`) and **PDF → Image** (`pdftoppm`):

- **Linux Mint / Ubuntu / Debian:**
  ```bash
  sudo apt-get install ffmpeg poppler-utils
  ```
- **Windows (winget / scoop / chocolatey):**
  ```powershell
  winget install Gyan.FFmpeg
  scoop install ffmpeg poppler
  # or: choco install ffmpeg poppler
  ```

You can also point to portable binaries via `--ffmpeg-path`, `--ffprobe-path`, `--pdftoppm-path` (or `CONVERTHINGS_FFMPEG`, `CONVERTHINGS_FFPROBE`, `CONVERTHINGS_PDFTOPPM`).

---

## Usage Examples

```bash
# Single-file conversions (target inferred from output extension)
converthings clip.mp4 clip.gif --fps 15 --width 640
converthings movie.mkv soundtrack.m4a           # auto stream-copy if AAC!
converthings movie.mkv movie.mp4                # auto remux fast-path!
converthings photo.png photo.webp --best
converthings logo.svg logo.png --width 512
converthings clip.mp4 thumbnail.jpg --timestamp 00:00:02.5

# Multi-image to a single multi-page PDF
converthings page1.png page2.jpg diagram.svg deck.pdf

# Multi-page PDF to images (outputs pages-001.webp, pages-002.webp, ...)
converthings deck.pdf pages.webp --dpi 200

# Parallel batch conversion (works on Linux shells and Windows cmd/PowerShell)
converthings "*.png" --to webp --out-dir ./converted -j 4
converthings "*.wav" --to flac --best --skip-existing

# Structured data & archives
converthings metrics.csv metrics.json
converthings config.yaml config.toml
converthings release.zip release.tar.zst --best

# Discovery, dry-run & scripting
converthings formats
converthings can-convert clip.gif mp3           # exits with code 3 + explanation
converthings info movie.mp4 --json
converthings "*.png" --to jpg --dry-run --json
```

---

## Quality Presets & Safety Flags

| Flag | Behavior |
| :--- | :--- |
| `--fast` | Fastest encoding settings (lower compression / faster presets) |
| `--balanced` | Default speed/quality trade-off |
| `--best` | Maximum perceptual quality / tighter compression |
| `--lossless` | Lossless encoding or stream-copy where format supports it |
| `--overwrite` | Atomically replace existing destination files |
| `--skip-existing` | Skip jobs whose destination already exists |
| `--dry-run` | Validate inputs and print planned routes without writing files |
| `-j, --jobs <N>` | Override parallel file workers (automatically balanced with codec threads) |
| `--hwaccel <MODE>` | `auto` (default), `off`, `nvenc`, `vaapi`, `qsv`, `amf` (falls back to CPU on runtime error) |
| `--json` / `--quiet` | Structured JSON summary output / silent scripting mode |

---

## Deterministic Exit Codes

| Exit Code | Meaning |
| :---: | :--- |
| `0` | Success |
| `1` | General runtime / I/O / codec failure |
| `2` | Invalid CLI arguments or usage error |
| `3` | Nonsensical or unsupported conversion rejected |
| `4` | Missing required external backend (`ffmpeg`, `ffprobe`, `pdftoppm`) |
| `5` | Missing, empty, corrupted, or unrecognized input file |
| `6` | Destination file already exists (default safety policy) |
| `7` | Partial batch failure (some files succeeded, at least one failed) |
| `130` | Interrupted by `Ctrl+C` / `SIGINT` (all temporary files cleaned up) |

---

## Benchmarks

Measured with `cargo bench --bench throughput` (`release` profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `strip = true`) on Linux x86_64 (4 CPU cores, FFmpeg 6.1.1):

| Workload | Avg Latency | Notes |
| :--- | ---: | :--- |
| **PNG → JPEG** (1920×1080, balanced) | `151.3 ms` | Pure Rust |
| **PNG → WebP lossless** (1920×1080) | `76.8 ms` | Pure Rust |
| **JPEG → PDF** (1920×1080, `/DCTDecode` fast-path) | **`9.4 ms`** | **39.2× faster** than PNG → PDF FlateDecode (`367.1 ms`) |
| **Batch 16× PNG → JPEG** (640×480, `-j 1`) | `432.6 ms` | Serial baseline |
| **Batch 16× PNG → JPEG** (640×480, `-j 4` auto) | **`162.0 ms`** | **2.67× speedup** (~10.1 ms/image) on 4 cores |
| **MP4 → MKV** (5s 360p, stream-copy remux) | `230.2 ms` | Zero-reencode `-c copy` fast-path |
| **MP4 → M4A** (5s, AAC stream-copy) | `228.3 ms` | Zero-reencode `-c:a copy` vs `274.6 ms` MP3 transcode (O(1) on longer files) |
| **MP4 → GIF** (5s 360p, 2-pass palette) | `911.9 ms` | `palettegen` + `paletteuse` high-quality dithering |
| **CSV → JSON** (10,000 rows, balanced) | **`28.5 ms`** | Pure Rust |

Reproduce locally anytime:
```bash
cargo bench --bench throughput
```

---

## Development & Verification

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

See [PLAN.md](PLAN.md) for full architecture details and design rationales.

use assert_cmd::Command;
use converthings::detect::inspect_file;
use converthings::error::exit_code;
use converthings::format::Format;
use image::{Rgba, RgbaImage};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::TempDir;

fn cli() -> Command {
    Command::cargo_bin("converthings").expect("converthings binary built")
}

fn make_rgba_png(path: &Path, w: u32, h: u32) {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / w.max(1)) as u8;
        let g = ((y * 255) / h.max(1)) as u8;
        let b = 140u8;
        let a = if x < w / 2 { 128 } else { 255 };
        *px = Rgba([r, g, b, a]);
    }
    img.save_with_format(path, image::ImageFormat::Png).unwrap();
}

fn make_jpeg(path: &Path, w: u32, h: u32) {
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x % 255) as u8, (y % 255) as u8, ((x + y) % 255) as u8]);
    }
    img.save_with_format(path, image::ImageFormat::Jpeg)
        .unwrap();
}

fn make_svg(path: &Path) {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80" viewBox="0 0 120 80">
  <rect x="0" y="0" width="120" height="80" fill="#1e293b"/>
  <circle cx="60" cy="40" r="28" fill="#38bdf8"/>
</svg>"##;
    fs::write(path, svg).unwrap();
}

fn make_zip(path: &Path) {
    let f = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("docs/readme.txt", opts).unwrap();
    zip.write_all(b"Hello from Converthings archive test!\n")
        .unwrap();
    zip.start_file("data/numbers.csv", opts).unwrap();
    zip.write_all(b"id,val\n1,100\n2,200\n").unwrap();
    zip.finish().unwrap();
}

fn has_tool(name: &str) -> bool {
    which::which(name).is_ok()
}

fn generate_sample_mp4(path: &Path, with_audio: bool) {
    let mut cmd = StdCommand::new("ffmpeg");
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=duration=1.2:size=160x120:rate=15",
    ]);
    if with_audio {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1.2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-metadata",
            "title=ConverthingsTest",
            "-shortest",
        ]);
    } else {
        cmd.args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-an"]);
    }
    cmd.arg(path);
    let status = cmd.status().expect("ffmpeg should run");
    assert!(status.success(), "failed to generate sample mp4");
}

fn generate_sample_wav(path: &Path) {
    let status = StdCommand::new("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=523.25:duration=1.0",
            "-metadata",
            "title=ConverthingsTone",
            "-metadata",
            "artist=TestSuite",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg should run");
    assert!(status.success(), "failed to generate sample wav");
}

#[test]
fn discovery_commands_work_and_emit_valid_json() {
    let out = cli()
        .args(["formats", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json: Value = serde_json::from_slice(&out).unwrap();
    let arr = json.as_array().unwrap();
    assert!(arr.len() >= 25);

    cli()
        .args(["can-convert", "png", "webp"])
        .assert()
        .success();

    cli()
        .args(["can-convert", "gif", "mp3"])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);

    cli()
        .args(["can-convert", "png", "wav"])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);

    cli()
        .args(["can-convert", "mp3", "png"])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);

    cli()
        .args(["can-convert", "pdf", "mp4"])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);
}

#[test]
fn image_and_svg_conversions_and_magic_byte_safety() {
    let dir = TempDir::new().unwrap();
    let png = dir.path().join("sample.png");
    make_rgba_png(&png, 320, 200);

    // PNG -> JPEG with alpha background flattening
    let jpg = dir.path().join("out.jpg");
    cli()
        .args([
            png.to_str().unwrap(),
            jpg.to_str().unwrap(),
            "--background",
            "#00ff00",
            "--best",
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&jpg).unwrap().format, Format::Jpeg);

    // PNG -> WebP, TIFF, BMP, ICO (auto-resized <= 256), AVIF
    for (ext, expected) in [
        ("webp", Format::Webp),
        ("tiff", Format::Tiff),
        ("bmp", Format::Bmp),
        ("ico", Format::Ico),
        ("avif", Format::Avif),
    ] {
        let out_path = dir.path().join(format!("out.{ext}"));
        cli()
            .args([png.to_str().unwrap(), out_path.to_str().unwrap(), "--fast"])
            .assert()
            .success();
        assert_eq!(inspect_file(&out_path).unwrap().format, expected);
    }

    // AVIF -> PNG round-trip (uses pure-Rust or ffmpeg fallback)
    if has_tool("ffmpeg") {
        let avif = dir.path().join("out.avif");
        let avif_to_png = dir.path().join("from_avif.png");
        cli()
            .args([avif.to_str().unwrap(), avif_to_png.to_str().unwrap()])
            .assert()
            .success();
        assert_eq!(inspect_file(&avif_to_png).unwrap().format, Format::Png);
    }

    // SVG -> PNG with explicit width
    let svg = dir.path().join("icon.svg");
    make_svg(&svg);
    let svg_png = dir.path().join("icon.png");
    cli()
        .args([
            svg.to_str().unwrap(),
            svg_png.to_str().unwrap(),
            "--width",
            "240",
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&svg_png).unwrap().format, Format::Png);
    let dims = image::image_dimensions(&svg_png).unwrap();
    assert_eq!(dims, (240, 160));

    // Extension spoofing: PNG content saved with `.jpg` extension still decodes cleanly!
    let spoofed = dir.path().join("spoofed.jpg");
    fs::copy(&png, &spoofed).unwrap();
    let from_spoofed = dir.path().join("from_spoofed.webp");
    let out = cli()
        .args([
            spoofed.to_str().unwrap(),
            from_spoofed.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["jobs"][0]["source_format"], "png");
    assert_eq!(inspect_file(&from_spoofed).unwrap().format, Format::Webp);

    // Corrupted input fails cleanly with exit code 5 and leaves no output file
    let bad = dir.path().join("corrupt.png");
    fs::write(&bad, b"\x00\x01\xDE\xAD\xBE\xEF").unwrap();
    let bad_out = dir.path().join("never.webp");
    cli()
        .args([bad.to_str().unwrap(), bad_out.to_str().unwrap()])
        .assert()
        .code(exit_code::INVALID_INPUT);
    assert!(!bad_out.exists());
}

#[test]
fn image_to_pdf_fast_path_and_pdf_to_images_round_trip() {
    let dir = TempDir::new().unwrap();
    let jpg = dir.path().join("photo.jpg");
    let png = dir.path().join("overlay.png");
    let svg = dir.path().join("vector.svg");
    make_jpeg(&jpg, 200, 150);
    make_rgba_png(&png, 160, 120);
    make_svg(&svg);

    // 1. Single JPEG -> PDF uses zero-reencode /DCTDecode fast path
    let single_pdf = dir.path().join("single.pdf");
    let out = cli()
        .args([
            jpg.to_str().unwrap(),
            single_pdf.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["jobs"][0]["fast_path"], true);
    assert_eq!(inspect_file(&single_pdf).unwrap().format, Format::Pdf);

    // 2. Multi-image (PNG + JPEG + SVG) -> 3-page PDF
    let multi_pdf = dir.path().join("album.pdf");
    cli()
        .args([
            png.to_str().unwrap(),
            jpg.to_str().unwrap(),
            svg.to_str().unwrap(),
            multi_pdf.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&multi_pdf).unwrap().format, Format::Pdf);

    // 3. PDF -> Images (requires pdftoppm/mutool)
    if has_tool("pdftoppm") || has_tool("pdftocairo") || has_tool("mutool") {
        // Single-page PDF -> single exact PNG path
        let single_page_png = dir.path().join("rendered_single.png");
        cli()
            .args([
                single_pdf.to_str().unwrap(),
                single_page_png.to_str().unwrap(),
                "--fast",
            ])
            .assert()
            .success();
        assert_eq!(inspect_file(&single_page_png).unwrap().format, Format::Png);

        // 3-page PDF -> 3 WebP page files (album-001.webp .. album-003.webp)
        let multi_out = dir.path().join("pages.webp");
        cli()
            .args([
                multi_pdf.to_str().unwrap(),
                multi_out.to_str().unwrap(),
                "--dpi",
                "96",
            ])
            .assert()
            .success();
        for idx in 1..=3 {
            let page = dir.path().join(format!("pages-{idx:03}.webp"));
            assert!(page.exists(), "missing rendered page {}", page.display());
            assert_eq!(inspect_file(&page).unwrap().format, Format::Webp);
        }
    }
}

#[test]
fn video_audio_and_gif_end_to_end_including_fast_paths_and_rejections() {
    if !has_tool("ffmpeg") || !has_tool("ffprobe") {
        eprintln!("skipping media integration test: ffmpeg/ffprobe not installed");
        return;
    }

    let dir = TempDir::new().unwrap();
    let mp4 = dir.path().join("clip.mp4");
    let silent_mp4 = dir.path().join("silent.mp4");
    let wav = dir.path().join("tone.wav");
    generate_sample_mp4(&mp4, true);
    generate_sample_mp4(&silent_mp4, false);
    generate_sample_wav(&wav);

    // 1. Video -> Video remux fast path (MP4 -> MKV)
    let mkv = dir.path().join("clip.mkv");
    let out = cli()
        .args([mp4.to_str().unwrap(), mkv.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["jobs"][0]["fast_path"], true);
    assert_eq!(inspect_file(&mkv).unwrap().format, Format::Mkv);

    // 2. Video -> WebM transcode
    let webm = dir.path().join("clip.webm");
    cli()
        .args([
            mp4.to_str().unwrap(),
            webm.to_str().unwrap(),
            "--fast",
            "--hwaccel",
            "off",
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&webm).unwrap().format, Format::Webm);

    // 3. Video -> GIF (palette-optimized)
    let gif = dir.path().join("clip.gif");
    cli()
        .args([
            mp4.to_str().unwrap(),
            gif.to_str().unwrap(),
            "--fps",
            "10",
            "--width",
            "121", // odd width to also test GIF -> MP4 even-dimension handling!
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&gif).unwrap().format, Format::Gif);

    // 4. GIF -> MP4 (even-dimension safe yuv420p)
    let from_gif = dir.path().join("from_gif.mp4");
    cli()
        .args([gif.to_str().unwrap(), from_gif.to_str().unwrap(), "--fast"])
        .assert()
        .success();
    assert_eq!(inspect_file(&from_gif).unwrap().format, Format::Mp4);

    // 5. Nonsensical GIF -> MP3 rejected cleanly with exit code 3
    let bad_gif_mp3 = dir.path().join("impossible.mp3");
    cli()
        .args([gif.to_str().unwrap(), bad_gif_mp3.to_str().unwrap()])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);
    assert!(!bad_gif_mp3.exists());

    // 6. Video -> Audio stream-copy fast path (MP4 with AAC -> M4A)
    let m4a = dir.path().join("audio.m4a");
    let out = cli()
        .args([mp4.to_str().unwrap(), m4a.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["jobs"][0]["fast_path"], true);
    assert_eq!(inspect_file(&m4a).unwrap().format, Format::M4a);

    // 7. Video -> Audio transcode (MP4 -> MP3 & FLAC)
    let mp3 = dir.path().join("audio.mp3");
    cli()
        .args([mp4.to_str().unwrap(), mp3.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&mp3).unwrap().format, Format::Mp3);

    // 8. Silent video -> MP3 cleanly rejected (no audio stream!)
    let silent_mp3 = dir.path().join("silent.mp3");
    cli()
        .args([silent_mp4.to_str().unwrap(), silent_mp3.to_str().unwrap()])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);
    assert!(!silent_mp3.exists());

    // 9. Video -> Image frame extraction
    let frame = dir.path().join("thumb.webp");
    cli()
        .args([
            mp4.to_str().unwrap(),
            frame.to_str().unwrap(),
            "--timestamp",
            "0.2",
        ])
        .assert()
        .success();
    assert_eq!(inspect_file(&frame).unwrap().format, Format::Webp);

    // 10. Audio -> Audio chain (WAV -> FLAC -> Opus -> OGG -> MP3) + metadata preservation
    let flac = dir.path().join("tone.flac");
    let opus = dir.path().join("tone.opus");
    let ogg = dir.path().join("tone.ogg");
    cli()
        .args([wav.to_str().unwrap(), flac.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&flac).unwrap().format, Format::Flac);

    cli()
        .args([flac.to_str().unwrap(), opus.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&opus).unwrap().format, Format::Opus);

    cli()
        .args([flac.to_str().unwrap(), ogg.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&ogg).unwrap().format, Format::Ogg);

    // Verify metadata tag `title=ConverthingsTone` survived WAV -> FLAC!
    let probe_tags = StdCommand::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-show_entries",
            "format_tags=title",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(&flac)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&probe_tags.stdout).trim(),
        "ConverthingsTone"
    );

    // 11. Audio -> Image cleanly rejected
    let bad_audio_png = dir.path().join("impossible.png");
    cli()
        .args([mp3.to_str().unwrap(), bad_audio_png.to_str().unwrap()])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);
}

#[test]
fn structured_data_and_archives_round_trip() {
    let dir = TempDir::new().unwrap();

    // CSV -> JSON -> YAML -> TOML -> CSV
    let csv_in = dir.path().join("users.csv");
    fs::write(&csv_in, "name,age,active\nalice,30,true\nbob,25,false\n").unwrap();

    let json_p = dir.path().join("users.json");
    let yaml_p = dir.path().join("users.yaml");
    let toml_p = dir.path().join("users.toml");
    let csv_out = dir.path().join("users_roundtrip.csv");

    cli()
        .args([csv_in.to_str().unwrap(), json_p.to_str().unwrap()])
        .assert()
        .success();
    cli()
        .args([json_p.to_str().unwrap(), yaml_p.to_str().unwrap()])
        .assert()
        .success();
    cli()
        .args([yaml_p.to_str().unwrap(), toml_p.to_str().unwrap()])
        .assert()
        .success();
    cli()
        .args([toml_p.to_str().unwrap(), csv_out.to_str().unwrap()])
        .assert()
        .success();

    let roundtrip = fs::read_to_string(&csv_out).unwrap();
    assert!(roundtrip.contains("alice"));
    assert!(roundtrip.contains("bob"));

    // Nested JSON -> CSV rejected cleanly
    let nested = dir.path().join("nested.json");
    fs::write(&nested, r#"[{"a": {"deep": 1}}]"#).unwrap();
    cli()
        .args([
            nested.to_str().unwrap(),
            dir.path().join("nested.csv").to_str().unwrap(),
        ])
        .assert()
        .code(exit_code::UNSUPPORTED_CONVERSION);

    // Archives: ZIP -> TAR.GZ -> TAR.ZST -> ZIP
    let zip_in = dir.path().join("bundle.zip");
    make_zip(&zip_in);

    let tgz = dir.path().join("bundle.tar.gz");
    let tzst = dir.path().join("bundle.tar.zst");
    let zip_out = dir.path().join("bundle_out.zip");

    cli()
        .args([zip_in.to_str().unwrap(), tgz.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&tgz).unwrap().format, Format::TarGz);

    cli()
        .args([tgz.to_str().unwrap(), tzst.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&tzst).unwrap().format, Format::TarZst);

    cli()
        .args([tzst.to_str().unwrap(), zip_out.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(inspect_file(&zip_out).unwrap().format, Format::Zip);

    // Verify exact entry contents survived all 3 archive repacks
    let mut archive = zip::ZipArchive::new(File::open(&zip_out).unwrap()).unwrap();
    let mut readme = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("docs/readme.txt").unwrap(),
        &mut readme,
    )
    .unwrap();
    assert_eq!(readme, "Hello from Converthings archive test!\n");
}

#[test]
fn batch_glob_conflict_policies_dry_run_and_partial_failure() {
    let dir = TempDir::new().unwrap();
    for i in 1..=4 {
        make_rgba_png(&dir.path().join(format!("img_{i}.png")), 64, 64);
    }
    let out_dir = dir.path().join("converted");

    // 1. Dry-run with glob pattern creates NO files
    let glob_pattern = dir.path().join("*.png").to_string_lossy().into_owned();
    let dry_out = cli()
        .args([
            &glob_pattern,
            "--to",
            "webp",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dry_json: Value = serde_json::from_slice(&dry_out).unwrap();
    assert_eq!(dry_json["dry_run"], 4);
    assert!(!out_dir.exists());

    // 2. Real parallel batch conversion with glob pattern (simulates Windows unexpanded wildcards)
    let batch_out = cli()
        .args([
            &glob_pattern,
            "--to",
            "webp",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "-j",
            "2",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let batch_json: Value = serde_json::from_slice(&batch_out).unwrap();
    assert_eq!(batch_json["succeeded"], 4);
    for i in 1..=4 {
        assert!(out_dir.join(format!("img_{i}.webp")).exists());
    }

    // 3. Default conflict policy refuses to overwrite (exit 6)
    cli()
        .args([
            &glob_pattern,
            "--to",
            "webp",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .assert()
        .code(exit_code::OUTPUT_EXISTS);

    // 4. --skip-existing skips cleanly (exit 0)
    let skip_out = cli()
        .args([
            &glob_pattern,
            "--to",
            "webp",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--skip-existing",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let skip_json: Value = serde_json::from_slice(&skip_out).unwrap();
    assert_eq!(skip_json["skipped"], 4);

    // 5. --overwrite replaces cleanly (exit 0)
    cli()
        .args([
            &glob_pattern,
            "--to",
            "webp",
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--overwrite",
        ])
        .assert()
        .success();

    // 6. Partial batch failure returns deterministic exit code 7
    let corrupt = dir.path().join("broken.bin");
    fs::write(&corrupt, b"\x00\xFF\x00\xFF\x00\xFF").unwrap();
    let partial_dir = dir.path().join("partial_out");
    cli()
        .args([
            dir.path().join("img_1.png").to_str().unwrap(),
            corrupt.to_str().unwrap(),
            "--to",
            "jpg",
            "--out-dir",
            partial_dir.to_str().unwrap(),
        ])
        .assert()
        .code(exit_code::PARTIAL_BATCH_FAILURE);
    assert!(partial_dir.join("img_1.jpg").exists());
}

#[test]
fn info_empty_missing_and_hwaccel_cpu_fallback() {
    let dir = TempDir::new().unwrap();

    // Missing file -> exit code 5
    cli()
        .args([
            dir.path().join("does_not_exist.png").to_str().unwrap(),
            dir.path().join("out.webp").to_str().unwrap(),
        ])
        .assert()
        .code(exit_code::INVALID_INPUT);

    // 0-byte empty file -> exit code 5
    let empty = dir.path().join("empty.png");
    fs::write(&empty, b"").unwrap();
    cli()
        .args([
            empty.to_str().unwrap(),
            dir.path().join("o.jpg").to_str().unwrap(),
        ])
        .assert()
        .code(exit_code::INVALID_INPUT);

    // `info --json` on a real image & video
    let png = dir.path().join("check.png");
    make_rgba_png(&png, 64, 48);
    let info_out = cli()
        .args(["info", png.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let info_json: Value = serde_json::from_slice(&info_out).unwrap();
    assert_eq!(info_json["format"], "png");
    assert_eq!(info_json["extension_mismatch"], false);

    if has_tool("ffmpeg") && has_tool("ffprobe") {
        let mp4 = dir.path().join("hw_src.mp4");
        generate_sample_mp4(&mp4, true);

        let vid_info = cli()
            .args(["info", mp4.to_str().unwrap(), "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let vid_json: Value = serde_json::from_slice(&vid_info).unwrap();
        assert_eq!(vid_json["format"], "mp4");
        assert_eq!(vid_json["media"]["has_video"], true);
        assert_eq!(vid_json["media"]["has_audio"], true);

        // Requesting an unavailable hardware encoder (`--hwaccel nvenc` on CPU-only machine)
        // must seamlessly fall back to CPU libx264 and succeed!
        let hw_out = dir.path().join("hw_fallback.mp4");
        cli()
            .args([
                mp4.to_str().unwrap(),
                hw_out.to_str().unwrap(),
                "--fast",
                "--hwaccel",
                "nvenc",
            ])
            .assert()
            .success();
        assert_eq!(inspect_file(&hw_out).unwrap().format, Format::Mp4);
    }
}

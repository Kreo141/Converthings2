use converthings::batch::{run_batch, ConversionJob};
use converthings::format::Format;
use converthings::options::{ConflictPolicy, ConvertOptions, QualityPreset};
use image::{Rgb, RgbImage};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn make_gradient_png(path: &Path, w: u32, h: u32) {
    let mut img = RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / w.max(1)) as u8;
        let g = ((y * 255) / h.max(1)) as u8;
        let b = (((x ^ y) * 3) % 256) as u8;
        *px = Rgb([r, g, b]);
    }
    img.save_with_format(path, image::ImageFormat::Png).unwrap();
}

fn make_gradient_jpeg(path: &Path, w: u32, h: u32) {
    let mut img = RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / w.max(1)) as u8;
        let g = ((y * 255) / h.max(1)) as u8;
        let b = (((x + y) * 2) % 256) as u8;
        *px = Rgb([r, g, b]);
    }
    img.save_with_format(path, image::ImageFormat::Jpeg)
        .unwrap();
}

fn bench_run<F: FnMut()>(name: &str, iters: u32, mut f: F) -> Duration {
    // Warmup
    f();
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let avg = start.elapsed() / iters;
    println!(
        "{name:<48} {:>8.2} ms  (avg over {iters} runs)",
        avg.as_secs_f64() * 1000.0
    );
    avg
}

fn main() {
    let dir = TempDir::new().unwrap();
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    println!("Converthings Benchmark Suite (CPU cores: {cores})");
    println!("{}", "=".repeat(78));

    // Fixtures
    let png_1080 = dir.path().join("frame_1080p.png");
    let jpg_1080 = dir.path().join("frame_1080p.jpg");
    make_gradient_png(&png_1080, 1920, 1080);
    make_gradient_jpeg(&jpg_1080, 1920, 1080);

    let mut base_opts = ConvertOptions {
        conflict: ConflictPolicy::Overwrite,
        quiet: true,
        quality: QualityPreset::Balanced,
        ..Default::default()
    };

    // 1. Image conversions (1920x1080)
    let out_jpg = dir.path().join("out_1080p.jpg");
    bench_run("PNG -> JPEG (1920x1080, balanced)", 5, || {
        let job = ConversionJob {
            inputs: vec![png_1080.clone()],
            output: out_jpg.clone(),
            target_format: Format::Jpeg,
        };
        let r = run_batch(vec![job], &base_opts).unwrap();
        assert_eq!(r.succeeded, 1);
    });

    let out_webp = dir.path().join("out_1080p.webp");
    bench_run("PNG -> WebP lossless (1920x1080)", 3, || {
        let job = ConversionJob {
            inputs: vec![png_1080.clone()],
            output: out_webp.clone(),
            target_format: Format::Webp,
        };
        let r = run_batch(vec![job], &base_opts).unwrap();
        assert_eq!(r.succeeded, 1);
    });

    // 2. JPEG -> PDF zero-reencode fast path vs PNG -> PDF FlateDecode
    let out_jpg_pdf = dir.path().join("jpg_passthrough.pdf");
    let t_jpg_pdf = bench_run("JPEG -> PDF (1920x1080, /DCTDecode fast-path)", 5, || {
        let job = ConversionJob {
            inputs: vec![jpg_1080.clone()],
            output: out_jpg_pdf.clone(),
            target_format: Format::Pdf,
        };
        let r = run_batch(vec![job], &base_opts).unwrap();
        assert!(r.jobs[0].fast_path);
    });

    let out_png_pdf = dir.path().join("png_flate.pdf");
    let t_png_pdf = bench_run("PNG  -> PDF (1920x1080, FlateDecode)", 3, || {
        let job = ConversionJob {
            inputs: vec![png_1080.clone()],
            output: out_png_pdf.clone(),
            target_format: Format::Pdf,
        };
        let r = run_batch(vec![job], &base_opts).unwrap();
        assert_eq!(r.succeeded, 1);
    });
    println!(
        "  -> JPEG->PDF fast-path speedup vs PNG->PDF: {:.1}x",
        t_png_pdf.as_secs_f64() / t_jpg_pdf.as_secs_f64().max(1e-6)
    );

    // 3. Batch parallelism scaling (16 x 640x480 PNG -> JPEG: -j 1 vs auto)
    let mut batch_inputs = Vec::new();
    for i in 0..16 {
        let p = dir.path().join(format!("batch_{i:02}.png"));
        make_gradient_png(&p, 640, 480);
        batch_inputs.push(p);
    }

    base_opts.jobs = Some(1);
    let t_serial = bench_run("Batch 16x PNG -> JPEG (640x480, -j 1)", 3, || {
        let jobs: Vec<ConversionJob> = batch_inputs
            .iter()
            .enumerate()
            .map(|(i, p)| ConversionJob {
                inputs: vec![p.clone()],
                output: dir.path().join(format!("batch_s_{i:02}.jpg")),
                target_format: Format::Jpeg,
            })
            .collect();
        let r = run_batch(jobs, &base_opts).unwrap();
        assert_eq!(r.succeeded, 16);
    });

    base_opts.jobs = None;
    let t_parallel = bench_run(
        &format!("Batch 16x PNG -> JPEG (640x480, -j {cores} auto)"),
        3,
        || {
            let jobs: Vec<ConversionJob> = batch_inputs
                .iter()
                .enumerate()
                .map(|(i, p)| ConversionJob {
                    inputs: vec![p.clone()],
                    output: dir.path().join(format!("batch_p_{i:02}.jpg")),
                    target_format: Format::Jpeg,
                })
                .collect();
            let r = run_batch(jobs, &base_opts).unwrap();
            assert_eq!(r.succeeded, 16);
        },
    );
    println!(
        "  -> Parallel batch speedup ({cores} cores): {:.2}x",
        t_serial.as_secs_f64() / t_parallel.as_secs_f64().max(1e-6)
    );

    // 4. Media fast paths vs transcode (if ffmpeg available)
    if which::which("ffmpeg").is_ok() && which::which("ffprobe").is_ok() {
        let sample_mp4 = dir.path().join("bench_clip.mp4");
        let ok = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=5:size=640x360:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=5",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-shortest",
            ])
            .arg(&sample_mp4)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if ok {
            let out_mkv = dir.path().join("bench_remux.mkv");
            let t_remux = bench_run("MP4 -> MKV (5s 360p, stream-copy remux)", 3, || {
                let job = ConversionJob {
                    inputs: vec![sample_mp4.clone()],
                    output: out_mkv.clone(),
                    target_format: Format::Mkv,
                };
                let r = run_batch(vec![job], &base_opts).unwrap();
                assert!(r.jobs[0].fast_path);
            });

            let out_m4a = dir.path().join("bench_copy.m4a");
            let t_audio_copy = bench_run("MP4 -> M4A (5s, AAC stream-copy fast-path)", 3, || {
                let job = ConversionJob {
                    inputs: vec![sample_mp4.clone()],
                    output: out_m4a.clone(),
                    target_format: Format::M4a,
                };
                let r = run_batch(vec![job], &base_opts).unwrap();
                assert!(r.jobs[0].fast_path);
            });

            let out_mp3 = dir.path().join("bench_tx.mp3");
            let t_audio_tx = bench_run("MP4 -> MP3 (5s, libmp3lame transcode)", 3, || {
                let job = ConversionJob {
                    inputs: vec![sample_mp4.clone()],
                    output: out_mp3.clone(),
                    target_format: Format::Mp3,
                };
                let r = run_batch(vec![job], &base_opts).unwrap();
                assert_eq!(r.succeeded, 1);
            });

            let out_gif = dir.path().join("bench_palette.gif");
            bench_run("MP4 -> GIF (5s 360p, 2-pass palette)", 2, || {
                let job = ConversionJob {
                    inputs: vec![sample_mp4.clone()],
                    output: out_gif.clone(),
                    target_format: Format::Gif,
                };
                let r = run_batch(vec![job], &base_opts).unwrap();
                assert_eq!(r.succeeded, 1);
            });

            println!(
                "  -> Video->Audio stream-copy speedup vs MP3 transcode: {:.2}x (remux: {:.1} ms)",
                t_audio_tx.as_secs_f64() / t_audio_copy.as_secs_f64().max(1e-6),
                t_remux.as_secs_f64() * 1000.0
            );
        }
    }

    // 5. Structured Data (10,000-row CSV -> JSON)
    let big_csv = dir.path().join("rows_10k.csv");
    let mut csv_buf = String::from("id,name,score,active\n");
    for i in 0..10_000 {
        csv_buf.push_str(&format!(
            "{i},user_{i},{:.2},{}\n",
            (i as f64) * 0.37,
            i % 2 == 0
        ));
    }
    std::fs::write(&big_csv, csv_buf).unwrap();

    let big_json = dir.path().join("rows_10k.json");
    bench_run("CSV -> JSON (10,000 rows, balanced)", 3, || {
        let job = ConversionJob {
            inputs: vec![big_csv.clone()],
            output: big_json.clone(),
            target_format: Format::Json,
        };
        let r = run_batch(vec![job], &base_opts).unwrap();
        assert_eq!(r.succeeded, 1);
    });
}

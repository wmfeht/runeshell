use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::*;

/// Minimal valid 1x1 PNG bytes with customizable dimensions in IHDR.
fn make_png_header(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out
}

fn make_jpeg_header(sof_marker: u8, app_padding: usize, w: u16, h: u16) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    if app_padding > 0 {
        let mut remaining = app_padding;
        while remaining > 0 {
            let chunk = remaining.min(60_000);
            let seg_len = (chunk + 2) as u16;
            out.extend_from_slice(&[0xff, 0xe1]);
            out.extend_from_slice(&seg_len.to_be_bytes());
            out.resize(out.len() + chunk, 0x42);
            remaining -= chunk;
        }
    }
    // SOF segment: marker + length(11) + precision(8) + height + width + comps(3)
    out.extend_from_slice(&[0xff, sof_marker]);
    out.extend_from_slice(&11u16.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&[3, 1, 0x11, 0]);
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

fn make_gif_header(version: &[u8; 6], w: u16, h: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(13);
    out.extend_from_slice(version);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0]);
    out
}

fn make_bmp_info_header(w: i32, h: i32) -> Vec<u8> {
    let mut out = vec![0u8; 26];
    out[0..2].copy_from_slice(b"BM");
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&w.to_le_bytes());
    out[22..26].copy_from_slice(&h.to_le_bytes());
    out
}

fn make_webp_vp8(w: u16, h: u16) -> Vec<u8> {
    let mut out = vec![0u8; 30];
    out[0..4].copy_from_slice(b"RIFF");
    out[8..12].copy_from_slice(b"WEBP");
    out[12..16].copy_from_slice(b"VP8 ");
    out[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    out[26..28].copy_from_slice(&w.to_le_bytes());
    out[28..30].copy_from_slice(&h.to_le_bytes());
    out
}

fn make_webp_vp8l(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; 25];
    out[0..4].copy_from_slice(b"RIFF");
    out[8..12].copy_from_slice(b"WEBP");
    out[12..16].copy_from_slice(b"VP8L");
    out[20] = 0x2f;
    let bits = ((w - 1) & 0x3fff) | (((h - 1) & 0x3fff) << 14);
    out[21..25].copy_from_slice(&bits.to_le_bytes());
    out
}

fn make_webp_vp8x(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; 30];
    out[0..4].copy_from_slice(b"RIFF");
    out[8..12].copy_from_slice(b"WEBP");
    out[12..16].copy_from_slice(b"VP8X");
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    out[24..27].copy_from_slice(&wm1[0..3]);
    out[27..30].copy_from_slice(&hm1[0..3]);
    out
}

#[test]
fn md5_matches_rfc_1321_vectors() {
    let vectors = [
        ("", "d41d8cd98f00b204e9800998ecf8427e"),
        ("a", "0cc175b9c0f1b6a831c399e269772661"),
        ("abc", "900150983cd24fb0d6963f7d28e17f72"),
        ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
        (
            "abcdefghijklmnopqrstuvwxyz",
            "c3fcd3d76192e4007dfb496cca67e13b",
        ),
        (
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            "d174ab98d277d9f5a5611c2c9f419d9f",
        ),
        (
            "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
            "57edf4a22be3c955ac49da2e2107b67a",
        ),
    ];
    for (input, expected) in vectors {
        assert_eq!(md5_hex(input.as_bytes()), expected, "vector: {input:?}");
    }
}

#[test]
fn omarchy_cache_key_matches_md5sum_and_stat_format() {
    let dir = tempfile::tempdir().expect("tempdir");
    let img = dir.path().join("01-wallpaper.png");
    fs::write(&img, make_png_header(1920, 1080)).expect("write png");

    let rust_hash = omarchy_thumbnail_hash(&img).expect("compute hash");

    // Cross-check against stock Omarchy's exact shell formula if `stat` and `md5sum` are present.
    if let Ok(stat_out) = Command::new("stat")
        .args(["-Lc", "%s:%Y"])
        .arg(&img)
        .stdin(Stdio::null())
        .output()
        && stat_out.status.success()
    {
        let sig = String::from_utf8_lossy(&stat_out.stdout).trim().to_owned();
        let payload = format!("{}\t{sig}", img.to_string_lossy());
        assert_eq!(md5_hex(payload.as_bytes()), rust_hash);

        if let Ok(mut child) = Command::new("md5sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        {
            use std::io::Write as _;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(payload.as_bytes()).expect("write md5sum");
            }
            let out = child.wait_with_output().expect("md5sum output");
            if out.status.success() {
                let cli_hash = String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                assert_eq!(rust_hash, cli_hash);
            }
        }
    }
}

#[test]
fn parses_header_only_dimensions_across_all_formats_and_rejects_corrupt_inputs() {
    assert_eq!(
        parse_image_dimensions(&make_png_header(3840, 2160)),
        Some((3840, 2160))
    );
    assert_eq!(
        parse_image_dimensions(&make_jpeg_header(0xc0, 64, 2560, 1440)),
        Some((2560, 1440))
    );
    assert_eq!(
        parse_image_dimensions(&make_jpeg_header(0xc2, 128, 1920, 1080)),
        Some((1920, 1080))
    );
    assert_eq!(
        parse_image_dimensions(&make_webp_vp8(1536, 864)),
        Some((1536, 864))
    );
    assert_eq!(
        parse_image_dimensions(&make_webp_vp8l(1280, 720)),
        Some((1280, 720))
    );
    assert_eq!(
        parse_image_dimensions(&make_webp_vp8x(4096, 2304)),
        Some((4096, 2304))
    );
    assert_eq!(
        parse_image_dimensions(&make_gif_header(b"GIF89a", 640, 480)),
        Some((640, 480))
    );
    assert_eq!(
        parse_image_dimensions(&make_gif_header(b"GIF87a", 320, 240)),
        Some((320, 240))
    );
    assert_eq!(
        parse_image_dimensions(&make_bmp_info_header(800, 600)),
        Some((800, 600))
    );
    // Top-down BMP has negative height.
    assert_eq!(
        parse_image_dimensions(&make_bmp_info_header(800, -600)),
        Some((800, 600))
    );

    // JPEG with >64 KiB EXIF APP1 padding must still parse via seek fallback on disk.
    let dir = tempfile::tempdir().expect("tempdir");
    let big_exif_jpg = dir.path().join("exif.jpg");
    fs::write(&big_exif_jpg, make_jpeg_header(0xc0, 90_000, 3440, 1440)).expect("write jpg");
    assert_eq!(read_image_dimensions(&big_exif_jpg), Some((3440, 1440)));

    // Truncated / malformed / zero-dimension headers return None safely without panicking.
    assert_eq!(parse_image_dimensions(&[]), None);
    assert_eq!(parse_image_dimensions(b"\x89PNG\r\n\x1a\n"), None);
    assert_eq!(parse_image_dimensions(&make_png_header(0, 1080)), None);
    assert_eq!(
        parse_image_dimensions(&[0xff, 0xd8, 0xff, 0xc0, 0x00, 0x01]),
        None
    );
    assert_eq!(
        parse_image_dimensions(&[0xff, 0xd8, 0xff, 0xe1, 0xff, 0xff]),
        None
    );
    assert_eq!(parse_image_dimensions(b"RIFF\x00\x00\x00\x00WEBP"), None);
    assert_eq!(
        parse_image_dimensions(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
        None
    );
    assert_eq!(parse_image_dimensions(b"GIF89a\x00\x00\x10\x00"), None);
    assert_eq!(parse_image_dimensions(b"BM\x00\x00"), None);
}

#[test]
fn thumbnail_manager_handles_cache_hits_dedup_atomic_write_and_failed_markers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cache_dir).expect("mkdir cache");

    let img_cached = dir.path().join("cached.png");
    let img_gen = dir.path().join("gen.png");
    let vid_fail = dir.path().join("broken.mp4");
    fs::write(&img_cached, make_png_header(1920, 1080)).expect("write cached");
    fs::write(&img_gen, make_png_header(3840, 2160)).expect("write gen");
    fs::write(&vid_fail, b"not a real video").expect("write broken video");

    // Pre-populate Tier 1 cache for img_cached.
    let cached_hash = omarchy_thumbnail_hash(&img_cached).expect("hash");
    let pre_cached = cache_dir.join(format!("{cached_hash}.jpg"));
    fs::write(&pre_cached, make_jpeg_header(0xc0, 0, 1536, 864)).expect("seed cache");

    let gen_calls = Arc::new(AtomicUsize::new(0));
    let seen_order = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let calls_cb = Arc::clone(&gen_calls);
    let order_cb = Arc::clone(&seen_order);

    let manager = ThumbnailManager::with_generator(
        cache_dir.clone(),
        Arc::new(move |src, tmp, _max_px| {
            calls_cb.fetch_add(1, Ordering::AcqRel);
            order_cb.lock().expect("lock order").push(src.to_path_buf());
            if is_video_path(src) {
                // Leave a partial file behind to verify cleanup on permanent failure.
                let _ = fs::write(tmp, b"partial");
                return GenerationOutcome::FailedPermanent;
            }
            // Write valid JPEG header to tmp so atomic rename + dimension probe succeeds.
            fs::write(tmp, make_jpeg_header(0xc0, 0, 1536, 864)).expect("write tmp jpg");
            GenerationOutcome::Generated
        }),
    );

    // Tier 1 cache hit returns immediately without invoking generator.
    assert_eq!(manager.cached_path_for(&img_cached), Some(pre_cached));
    assert_eq!(manager.cached_path_for(&img_gen), None);

    // Prefetch with duplicate entries for img_gen + already-cached + broken video.
    let (tx, rx) = mpsc::channel();
    manager.prefetch(
        vec![
            img_cached.clone(),
            img_gen.clone(),
            img_gen.clone(),
            vid_fail.clone(),
        ],
        1536,
        move |ready| {
            let _ = tx.send(ready);
        },
    );

    let ready = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("thumbnail ready event");
    assert_eq!(ready.source_path, img_gen);
    assert_eq!(ready.width, Some(1536));
    assert_eq!(ready.height, Some(864));
    assert!(ready.thumbnail_path.is_file());
    assert_eq!(
        manager.cached_path_for(&img_gen),
        Some(ready.thumbnail_path)
    );

    // Wait briefly for the broken video job to finish writing its `.failed` marker.
    let fail_hash = omarchy_thumbnail_hash(&vid_fail).expect("fail hash");
    let fail_marker = cache_dir.join(format!("{fail_hash}.jpg.failed"));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !fail_marker.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fail_marker.is_file(), "expected permanent failure marker");
    assert_eq!(manager.cached_path_for(&vid_fail), None);

    // Generator ran once for img_gen and once for vid_fail (never for cached or duplicate).
    assert_eq!(gen_calls.load(Ordering::Acquire), 2);

    // Re-prefetching the failed video or now-cached image must not invoke generator again.
    manager.prefetch(vec![img_gen, vid_fail], 1536, |_| {});
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(gen_calls.load(Ordering::Acquire), 2);

    // Verify zero stray `.tmp.jpg` files remain in cache_dir.
    let leftovers: Vec<_> = fs::read_dir(&cache_dir)
        .expect("read cache_dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "stray temp files found: {leftovers:?}"
    );

    manager.shutdown();
}

#[test]
fn dropping_thumbnail_manager_without_shutdown_exits_workers_and_breaks_arc_cycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    let img = dir.path().join("sample.png");
    fs::write(&img, make_png_header(640, 480)).expect("write img");

    // Track lifetime of the generator closure held inside ThumbnailManagerInner.
    let sentinel = Arc::new(());
    let weak_sentinel = Arc::downgrade(&sentinel);

    let (tx, rx) = mpsc::channel();
    let manager = ThumbnailManager::with_generator(
        cache_dir,
        Arc::new(move |_src, tmp, _max_px| {
            let _keep = Arc::clone(&sentinel);
            fs::write(tmp, make_jpeg_header(0xc0, 0, 320, 240)).expect("write tmp");
            GenerationOutcome::Generated
        }),
    );

    manager.prefetch(vec![img], 512, move |ready| {
        let _ = tx.send(ready);
    });
    rx.recv_timeout(Duration::from_secs(2))
        .expect("thumbnail ready");

    // Drop without calling `.shutdown()` — Owner::drop must wake & join workers so no Arc cycle leaks.
    drop(manager);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while weak_sentinel.strong_count() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        weak_sentinel.strong_count(),
        0,
        "worker threads and ThumbnailManagerInner must drop cleanly without explicit shutdown()"
    );
}

#[test]
fn prefetch_after_shutdown_is_noop_and_self_drop_in_callback_does_not_deadlock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    let img1 = dir.path().join("one.png");
    let img2 = dir.path().join("two.png");
    fs::write(&img1, make_png_header(640, 480)).expect("write img1");
    fs::write(&img2, make_png_header(640, 480)).expect("write img2");

    // 1. prefetch() after shutdown() must not start workers or run generator.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let mgr_stopped = ThumbnailManager::with_generator(
        cache_dir.clone(),
        Arc::new(move |_src, tmp, _| {
            calls_cb.fetch_add(1, Ordering::AcqRel);
            fs::write(tmp, make_jpeg_header(0xc0, 0, 320, 240)).expect("write tmp");
            GenerationOutcome::Generated
        }),
    );
    mgr_stopped.shutdown();
    mgr_stopped.prefetch(vec![img1], 512, |_| {});
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(calls.load(Ordering::Acquire), 0);

    // 2. Dropping the last ThumbnailManager clone inside `on_ready` (on a worker thread) must not
    //    panic or deadlock via self-join.
    let (done_tx, done_rx) = mpsc::channel();
    let mgr_self_drop = ThumbnailManager::with_generator(
        cache_dir,
        Arc::new(|_src, tmp, _| {
            fs::write(tmp, make_jpeg_header(0xc0, 0, 320, 240)).expect("write tmp");
            GenerationOutcome::Generated
        }),
    );
    let holder = Arc::new(Mutex::new(Some(mgr_self_drop.clone())));
    let holder_cb = Arc::clone(&holder);
    mgr_self_drop.prefetch(vec![img2], 512, move |_| {
        let dropped = holder_cb.lock().expect("lock holder").take();
        drop(dropped);
        let _ = done_tx.send(());
    });
    // Drop caller's handle so the callback holds the last clone.
    drop(mgr_self_drop);
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("on_ready completed without self-join deadlock");
}

#[test]
fn safe_cli_paths_prevent_leading_dash_option_injection() {
    let rel = Path::new("-weird-name.png");
    let safe_in = safe_cli_input_path(rel);
    assert!(
        !safe_in.to_string_lossy().starts_with('-'),
        "safe_cli_input_path must never start with `-`: {}",
        safe_in.display()
    );
    let safe_out = safe_cli_output_path(Path::new("-out.tmp.jpg"));
    assert!(
        !safe_out.to_string_lossy().starts_with('-'),
        "safe_cli_output_path must never start with `-`: {}",
        safe_out.display()
    );
}

#[test]
fn index_tsv_matches_omarchy_symlinked_previews_basename_and_canonical_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    let stock_bg_dir = dir
        .path()
        .join("usr/share/omarchy/themes/everforest/backgrounds");
    fs::create_dir_all(&cache_dir).expect("mkdir cache");
    fs::create_dir_all(&stock_bg_dir).expect("mkdir stock bg dir");

    let stock_img = stock_bg_dir.join("01-forest.png");
    fs::write(&stock_img, make_png_header(3840, 2160)).expect("write stock img");
    let sig = FileSignature::from_path(&stock_img).expect("file signature");

    // Seed an Omarchy `index.tsv` entry recorded under `~/.cache/omarchy/theme-selector/previews/everforest.png`
    // (stock Omarchy's symlinked theme preview path), NOT the `/usr/share/omarchy/themes/...` path.
    let indexed_preview_path = "/home/tester/.cache/omarchy/theme-selector/previews/everforest.png";
    let preview_key = format!("{indexed_preview_path}\t{}:{}", sig.size, sig.mtime_secs);
    let preview_hash = md5_hex(preview_key.as_bytes());
    let preview_thumb = cache_dir.join(format!("{preview_hash}.jpg"));
    fs::write(&preview_thumb, make_jpeg_header(0xc0, 0, 960, 540)).expect("write preview thumb");

    let index_line = format!(
        "{indexed_preview_path}\t{}:{}\t{preview_hash}\n",
        sig.size, sig.mtime_secs
    );
    fs::write(cache_dir.join("index.tsv"), &index_line).expect("write index.tsv");

    let gen_calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&gen_calls);
    let manager = ThumbnailManager::with_generator(
        cache_dir.clone(),
        Arc::new(move |_src, _tmp, _max_px| {
            calls_cb.fetch_add(1, Ordering::AcqRel);
            GenerationOutcome::Skipped
        }),
    );

    // 1. Unique `(size, mtime)` in `index.tsv` hits cache even without slug hint.
    assert_eq!(
        manager.cached_path_for(&stock_img),
        Some(preview_thumb.clone())
    );
    assert_eq!(
        manager.cached_path_for_theme_preview("everforest", &stock_img),
        Some(preview_thumb.clone())
    );

    // 2. `prefetch` skips `stock_img` because `index.tsv` already satisfied the cache lookup.
    manager.prefetch(vec![stock_img.clone()], 1536, |_| {});
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(gen_calls.load(Ordering::Acquire), 0);

    // 3. When two entries share `(size, mtime)`, prefer matching `<slug>.<ext>` or matching basename.
    let other_path = "/home/tester/.cache/omarchy/theme-selector/previews/other-theme.png";
    let other_hash = md5_hex(format!("{other_path}\t{}:{}", sig.size, sig.mtime_secs).as_bytes());
    let other_thumb = cache_dir.join(format!("{other_hash}.jpg"));
    fs::write(&other_thumb, make_jpeg_header(0xc0, 0, 960, 540)).expect("write other thumb");

    let two_entries = format!(
        "{other_path}\t{}:{}\t{other_hash}\n{indexed_preview_path}\t{}:{}\t{preview_hash}\n",
        sig.size, sig.mtime_secs, sig.size, sig.mtime_secs
    );
    fs::write(cache_dir.join("index.tsv"), two_entries).expect("update index.tsv with 2 entries");

    // Without slug or basename match, ambiguous `(size, mtime)` returns None rather than guessing.
    assert_eq!(manager.cached_path_for(&stock_img), None);
    // With theme slug hint, `<slug>.<ext>` disambiguates cleanly!
    assert_eq!(
        manager.cached_path_for_theme_preview("everforest", &stock_img),
        Some(preview_thumb.clone())
    );

    // Adding a matching basename entry (`current/theme/backgrounds/01-forest.png`) wins even without slug.
    let current_bg_path =
        "/home/tester/.local/state/omarchy/current/theme/backgrounds/01-forest.png";
    let current_bg_hash =
        md5_hex(format!("{current_bg_path}\t{}:{}", sig.size, sig.mtime_secs).as_bytes());
    let current_bg_thumb = cache_dir.join(format!("{current_bg_hash}.jpg"));
    fs::write(&current_bg_thumb, make_jpeg_header(0xc0, 0, 960, 540))
        .expect("write current bg thumb");
    let three_entries = format!(
        "{other_path}\t{}:{}\t{other_hash}\n{indexed_preview_path}\t{}:{}\t{preview_hash}\n{current_bg_path}\t{}:{}\t{current_bg_hash}\n",
        sig.size, sig.mtime_secs, sig.size, sig.mtime_secs, sig.size, sig.mtime_secs
    );
    fs::write(cache_dir.join("index.tsv"), three_entries).expect("update index.tsv with basename");
    assert_eq!(manager.cached_path_for(&stock_img), Some(current_bg_thumb));

    // 4. Canonical path hash fallback matches a symlinked path when target's canonical path is cached.
    #[cfg(unix)]
    {
        let canonical_src = dir.path().join("canonical-wallpaper.png");
        let symlink_src = dir.path().join("symlink-wallpaper.png");
        fs::write(&canonical_src, make_png_header(1920, 1080)).expect("write canonical src");
        std::os::unix::fs::symlink(&canonical_src, &symlink_src).expect("create symlink");
        let canon_path = fs::canonicalize(&canonical_src).expect("canonicalize");
        let canon_hash = omarchy_thumbnail_hash(&canon_path).expect("canonical hash");
        let canon_thumb = cache_dir.join(format!("{canon_hash}.jpg"));
        fs::write(&canon_thumb, make_jpeg_header(0xc0, 0, 960, 540)).expect("write canon thumb");
        assert_eq!(manager.cached_path_for(&symlink_src), Some(canon_thumb));
    }

    manager.shutdown();
}

#[test]
fn index_tsv_cache_reloads_only_when_file_metadata_changes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cache_dir).expect("mkdir cache");

    let img1 = dir.path().join("one.png");
    let img2 = dir.path().join("two.png");
    // Distinct file sizes so `(size, mtime)` is unique for each image.
    let mut png1 = make_png_header(1920, 1080);
    png1.extend_from_slice(b"payload-one");
    let mut png2 = make_png_header(2560, 1440);
    png2.extend_from_slice(b"payload-two-longer");
    fs::write(&img1, &png1).expect("write img1");
    fs::write(&img2, &png2).expect("write img2");

    let sig1 = FileSignature::from_path(&img1).expect("sig1");
    let sig2 = FileSignature::from_path(&img2).expect("sig2");

    let hash1 = md5_hex(format!("/alias/one.png\t{}:{}", sig1.size, sig1.mtime_secs).as_bytes());
    let thumb1 = cache_dir.join(format!("{hash1}.jpg"));
    fs::write(&thumb1, make_jpeg_header(0xc0, 0, 960, 540)).expect("write thumb1");

    let index_path = cache_dir.join("index.tsv");
    let initial_tsv = format!(
        "/alias/one.png\t{}:{}\t{hash1}\n",
        sig1.size, sig1.mtime_secs
    );
    fs::write(&index_path, &initial_tsv).expect("write initial index.tsv");

    let manager = ThumbnailManager::with_generator(
        cache_dir.clone(),
        Arc::new(|_src, _tmp, _max_px| GenerationOutcome::Skipped),
    );

    assert_eq!(manager.cached_path_for(&img1), Some(thumb1.clone()));
    assert_eq!(manager.index_parse_count(), 1);

    // Repeated lookups against unchanged `index.tsv` must reuse the in-memory index without re-parsing.
    assert_eq!(manager.cached_path_for(&img1), Some(thumb1));
    assert_eq!(manager.cached_path_for(&img2), None);
    assert_eq!(manager.index_parse_count(), 1);

    // Appending a second line changes `(len, mtime)` and triggers exactly one reload.
    let hash2 = md5_hex(format!("/alias/two.png\t{}:{}", sig2.size, sig2.mtime_secs).as_bytes());
    let thumb2 = cache_dir.join(format!("{hash2}.jpg"));
    fs::write(&thumb2, make_jpeg_header(0xc0, 0, 960, 540)).expect("write thumb2");
    let updated_tsv = format!(
        "{initial_tsv}/alias/two.png\t{}:{}\t{hash2}\n",
        sig2.size, sig2.mtime_secs
    );
    fs::write(&index_path, updated_tsv).expect("update index.tsv");

    assert_eq!(manager.cached_path_for(&img2), Some(thumb2));
    assert_eq!(manager.index_parse_count(), 2);

    manager.shutdown();
}

#[test]
fn image_thumbnail_generation_caps_long_edge_at_960() {
    assert_eq!(image_thumbnail_dimensions(1536), (960, 540));
    assert_eq!(image_thumbnail_dimensions(960), (960, 540));
    assert_eq!(image_thumbnail_dimensions(640), (640, 360));
    assert_eq!(image_thumbnail_dimensions(2048), (960, 540));

    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    let img_hi = dir.path().join("4k.png");
    let img_lo = dir.path().join("small.png");
    let vid = dir.path().join("loop.mp4");
    fs::write(&img_hi, make_png_header(3840, 2160)).expect("write 4k");
    fs::write(&img_lo, make_png_header(1280, 720)).expect("write small");
    fs::write(&vid, b"fake-video").expect("write video");

    let recorded = Arc::new(Mutex::new(Vec::<(PathBuf, u32)>::new()));
    let recorded_cb = Arc::clone(&recorded);
    let manager = ThumbnailManager::with_generator(
        cache_dir,
        Arc::new(move |src, tmp, max_px| {
            recorded_cb
                .lock()
                .expect("lock recorded")
                .push((src.to_path_buf(), max_px));
            let (w, h) = image_thumbnail_dimensions(max_px);
            fs::write(tmp, make_jpeg_header(0xc0, 0, w as u16, h as u16)).expect("write tmp");
            GenerationOutcome::Generated
        }),
    );

    let (tx, rx) = mpsc::channel();
    let tx_hi = tx.clone();
    manager.prefetch(vec![img_hi.clone(), vid.clone()], 1536, move |ready| {
        let _ = tx_hi.send(ready);
    });
    for _ in 0..2 {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("ready event for 1536 batch");
    }

    manager.prefetch(vec![img_lo.clone()], 512, move |ready| {
        let _ = tx.send(ready);
    });
    rx.recv_timeout(Duration::from_secs(2))
        .expect("ready event for 512 batch");

    let calls = recorded.lock().expect("lock recorded");
    assert_eq!(
        calls.iter().find(|(p, _)| p == &img_hi).map(|(_, px)| *px),
        Some(960),
        "image thumbnail max_px must be capped at 960"
    );
    assert_eq!(
        calls.iter().find(|(p, _)| p == &img_lo).map(|(_, px)| *px),
        Some(512),
        "smaller image max_px must be preserved"
    );
    assert_eq!(
        calls.iter().find(|(p, _)| p == &vid).map(|(_, px)| *px),
        Some(1536),
        "video thumbnail max_px should keep caller requested bound"
    );

    manager.shutdown();
}

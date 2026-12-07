use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zbus::zvariant::{OwnedValue, StructureBuilder, Value};

use crate::config::{NotificationRule, NotificationUrgency, NotificationsConfig};

use super::*;

fn make_service(dir: &tempfile::TempDir, cfg: NotificationsConfig) -> NotificationService {
    NotificationService::offline(cfg, dir.path().join("notif-state"))
}

fn simple_incoming(app: &str, summary: &str, body: &str) -> IncomingNotification {
    IncomingNotification {
        app_name: app.to_owned(),
        summary: summary.to_owned(),
        body: body.to_owned(),
        expire_timeout: -1,
        ..IncomingNotification::default()
    }
}

#[test]
fn markup_parser_handles_allowed_tags_entities_unknown_tags_urls_and_utf8() {
    let body = "<b>Hello</b> <em>world</em> <u>u</u> <s>s</s><br/>&amp;amp;quot;Vec<T> &lt;3 <script>alert(1)</script> 日本語 https://example.com/path_(1).";
    let parsed = parse_body(body, "ChatApp", None);

    assert!(parsed.source_origin.is_none());
    assert!(parsed.spans.iter().any(|s| s.bold && s.text == "Hello"));
    assert!(parsed.spans.iter().any(|s| s.italic && s.text == "world"));
    assert!(parsed.spans.iter().any(|s| s.underline && s.text == "u"));
    assert!(
        parsed
            .spans
            .iter()
            .any(|s| s.strikethrough && s.text == "s")
    );
    assert!(parsed.spans.iter().any(|s| s.text.contains('\n')));
    // 3-pass bounded entity decode: `&amp;amp;quot;` -> `&amp;quot;` -> `&quot;` -> `"`
    assert!(
        parsed
            .body_plain
            .contains("\"Vec<T> <3 <script>alert(1)</script>")
    );
    // Bare URL auto-linkified with balanced parentheses preserved and trailing period stripped.
    let link_span = parsed
        .spans
        .iter()
        .find(|s| s.link.is_some())
        .expect("bare URL span");
    assert_eq!(
        link_span.link.as_deref(),
        Some("https://example.com/path_(1)")
    );
    assert_eq!(link_span.text, "https://example.com/path_(1)");

    // Bounded at 3 passes: 4-deep escaping stops after 3 passes (`&quot;`).
    assert_eq!(decode_entities_bounded("&amp;amp;amp;quot;"), "&quot;");
    // Numeric entities decode safely while NUL/control codes remain undecoded.
    assert_eq!(decode_entities_bounded("&#65;&#x21;&#0;"), "A!&#0;");

    // Unsafe href stripped while preserving inner anchor text.
    let unsafe_link = parse_body(
        r#"<a href="javascript:alert(1)">Click me</a> and <a href="mailto:hi@example.com">Mail</a>"#,
        "App",
        None,
    );
    assert!(
        unsafe_link
            .spans
            .iter()
            .any(|s| s.text.contains("Click me") && s.link.is_none())
    );
    assert!(
        unsafe_link
            .spans
            .iter()
            .any(|s| s.text == "Mail" && s.link.as_deref() == Some("mailto:hi@example.com"))
    );
}

#[test]
fn url_validator_enforces_strict_allowlist_and_blocks_obfuscation() {
    assert!(validate_url("https://github.com/org/repo?a=1#top").is_some());
    assert!(validate_url("http://192.168.1.10:8080/status").is_some());
    assert!(validate_url("mailto:alice@example.org").is_some());

    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ftp://example.com/file",
        "https://user:pass@evil.com/x",
        "https://example.com/a/../../etc/passwd",
        "https://example.com/%2e%2e/secret",
        "https://example.com/foo\\bar",
        "http://2130706433/",
        "http://0x7f000001/",
        "http://0177.0.0.1/",
        "http://127.1/",
        "https://evil.com/line\nbreak",
        "https://пример.рф/",
        "mailto:not-an-email",
    ] {
        assert_eq!(validate_url(bad), None, "URL `{bad}` must be rejected");
    }
}

#[test]
fn browser_origin_lifting_works_only_for_known_browsers() {
    let raw = "<a href=\"https://www.github.com/pulls/42\">github.com</a>\n\nCI passed on main";
    let lifted = parse_body(raw, "Chromium", Some("chromium.desktop"));
    assert_eq!(lifted.source_origin.as_deref(), Some("github.com"));
    assert_eq!(lifted.body_plain, "CI passed on main");

    let zen = parse_body(
        "https://mail.google.com/mail/u/0\nNew message from Alice",
        "Zen Browser",
        Some("zen"),
    );
    assert_eq!(zen.source_origin.as_deref(), Some("mail.google.com"));
    assert_eq!(zen.body_plain, "New message from Alice");

    // Non-browser app does not lift leading link.
    let non_browser = parse_body(raw, "Slack", Some("slack"));
    assert!(non_browser.source_origin.is_none());
    assert!(non_browser.body_plain.contains("github.com"));
}

#[test]
fn image_data_rejects_bombs_and_downsamples_valid_payloads_to_bounded_thumbnail() {
    // Reject negative, zero, oversized dims, bad bps, bad channels, bad stride, truncated, >16MiB.
    let bombs = [
        RawImageData {
            width: 0,
            height: 16,
            rowstride: 64,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![0; 1024],
        },
        RawImageData {
            width: -16,
            height: 16,
            rowstride: 64,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![0; 1024],
        },
        RawImageData {
            width: 2049,
            height: 1,
            rowstride: 2049 * 4,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![0; 2049 * 4],
        },
        RawImageData {
            width: 16,
            height: 16,
            rowstride: 64,
            has_alpha: true,
            bits_per_sample: 16,
            channels: 4,
            data: vec![0; 16 * 16 * 8],
        },
        RawImageData {
            width: 16,
            height: 16,
            rowstride: 48,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 3, // has_alpha=true requires 4 channels
            data: vec![0; 16 * 48],
        },
        RawImageData {
            width: 16,
            height: 16,
            rowstride: 32, // smaller than width * channels
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![0; 16 * 64],
        },
        RawImageData {
            width: 16,
            height: 16,
            rowstride: 64,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![0; 100], // truncated
        },
    ];
    for (idx, bomb) in bombs.iter().enumerate() {
        assert!(
            validate_and_downsample_image_data(bomb).is_none(),
            "bomb case {idx} must be rejected"
        );
    }

    // Valid 512x256 RGB image with padded rowstride and unpadded last row -> downsampled to 128x64 RGBA.
    let w = 512usize;
    let h = 256usize;
    let stride = w * 3 + 12;
    let last_row = w * 3;
    let total = (h - 1) * stride + last_row;
    let mut data = vec![0u8; total];
    for y in 0..h {
        let base = y * stride;
        for x in 0..w {
            data[base + x * 3] = 200;
            data[base + x * 3 + 1] = 100;
            data[base + x * 3 + 2] = 50;
        }
    }
    let thumb = validate_and_downsample_image_data(&RawImageData {
        width: w as i32,
        height: h as i32,
        rowstride: stride as i32,
        has_alpha: false,
        bits_per_sample: 8,
        channels: 3,
        data,
    })
    .expect("valid RGB image-data");
    assert_eq!((thumb.width, thumb.height), (128, 64));
    assert_eq!(thumb.rgba.len(), 128 * 64 * 4);
    assert!(thumb.rgba.len() <= 64 * 1024);
    assert_eq!(&thumb.rgba[0..4], &[200, 100, 50, 255]);
}

#[test]
fn image_path_rejects_traversal_and_system_trees_and_snapshots_ephemeral_tmp_png() {
    for bad in [
        "/proc/self/environ",
        "/sys/kernel/notes",
        "/dev/null",
        "/etc/passwd",
        "/tmp/../etc/passwd",
        "relative/path.png",
        "file://remote.example/tmp/icon.png",
        "file:///etc/passwd",
    ] {
        assert!(
            validate_local_image_path(bad).is_none(),
            "unsafe image-path `{bad}` must be rejected"
        );
    }

    // Symlink in temp dir pointing to /etc/passwd must be rejected after canonicalization.
    let dir = tempfile::tempdir().expect("tempdir");
    #[cfg(unix)]
    {
        let link = dir.path().join("sneaky.png");
        if std::os::unix::fs::symlink("/etc/passwd", &link).is_ok() {
            assert!(validate_local_image_path(link.to_str().expect("utf8")).is_none());
        }
    }

    // Ephemeral `/tmp` PNG file is snapshotted into bounded in-memory RGBA so deleting it is safe.
    let tmp_png_path = dir.path().join("chromium-avatar.png");
    let png_bytes = crate::tray::encode_rgba_png(4, 4, &[0x80u8; 4 * 4 * 4]).expect("encode png");
    fs::write(&tmp_png_path, &png_bytes).expect("write png");

    // Verify resolver handles icon lookup via shared XdgIconCache AND snapshots `/tmp` PNG.
    let icons_root = dir.path().join("icons");
    fs::create_dir_all(icons_root.join("hicolor/48x48/apps")).expect("mkdir icons");
    let app_svg = icons_root.join("hicolor/48x48/apps/my-chat.svg");
    fs::write(&app_svg, "<svg/>").expect("write svg");

    let resolver = NotificationImageResolver::with_roots_and_cache(
        vec![icons_root],
        Some(Vec::new()),
        dir.path().join("ephemeral-cache"),
    );

    let resolved = resolver.resolve(None, tmp_png_path.to_str(), "", Some("my-chat.desktop"));
    assert_eq!(
        resolved.app_icon_path.as_deref(),
        Some(app_svg.to_string_lossy().as_ref())
    );
    // tempdir is under `/tmp` on Linux, so it should be snapshotted into `image_data`.
    if tmp_png_path.starts_with("/tmp") {
        let thumb = resolved.image_data.expect("snapshotted /tmp PNG thumbnail");
        assert_eq!((thumb.width, thumb.height), (4, 4));
        assert!(resolved.image_path.is_none());
        fs::remove_file(&tmp_png_path).expect("delete ephemeral /tmp file");
        assert_eq!(thumb.rgba.len(), 64);
    }

    assert!(resolver.icon_cache_len() >= 1);
    resolver.invalidate_icon_cache();
    assert_eq!(resolver.icon_cache_len(), 0);
}

#[test]
fn replaces_id_sync_tag_dedup_and_live_queue_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = make_service(&dir, NotificationsConfig::default());
    let t0 = Instant::now();

    // 1. `replaces_id` updates in-place.
    let first = svc.ingest_at(simple_incoming("App", "Downloading", "10%"), t0);
    assert_eq!(first.id, 1);
    let mut repl = simple_incoming("App", "Downloading", "90%");
    repl.replaces_id = first.id;
    let second = svc.ingest_at(repl, t0 + Duration::from_secs(1));
    assert_eq!(second.id, first.id);
    let snap = svc.snapshot();
    assert_eq!(snap.active_toasts.len(), 1);
    assert_eq!(snap.active_toasts[0].record.body_plain, "90%");
    assert_eq!(snap.history.len(), 1);

    // 2. Synchronous tag replaces per `(app_name, tag)` without colliding across apps.
    let mut vol1 = simple_incoming("OSD", "Volume", "50%");
    vol1.sync_tag = Some("volume".to_owned());
    let v1 = svc.ingest_at(vol1, t0 + Duration::from_secs(2));

    let mut vol2 = simple_incoming("OSD", "Volume", "60%");
    vol2.sync_tag = Some("volume".to_owned());
    let v2 = svc.ingest_at(vol2, t0 + Duration::from_secs(3));
    assert_eq!(v1.id, v2.id);

    let mut other_app_vol = simple_incoming("OtherOSD", "Volume", "70%");
    other_app_vol.sync_tag = Some("volume".to_owned());
    let v3 = svc.ingest_at(other_app_vol, t0 + Duration::from_secs(3));
    assert_ne!(v3.id, v1.id);

    // 3. Rapid duplicate suppression refreshes live toast without spawning a second card.
    let d1 = svc.ingest_at(simple_incoming("Mail", "New mail", "Hello"), t0);
    let d2 = svc.ingest_at(simple_incoming("Mail", "New mail", "Hello"), t0);
    assert_eq!(d1.id, d2.id);

    // 4. Active live queue caps at MAX_LIVE_TOASTS (100).
    svc.dismiss_all();
    let mut evicted_total = 0usize;
    for i in 0..(MAX_LIVE_TOASTS + 5) {
        let out = svc.ingest_at(simple_incoming("Flood", &format!("Msg {i}"), "body"), t0);
        evicted_total += out.evicted_ids.len();
    }
    assert_eq!(svc.snapshot().active_toasts.len(), MAX_LIVE_TOASTS);
    assert_eq!(evicted_total, 5);
}

#[test]
fn expiry_pause_resume_and_zero_idle_deadline() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = make_service(&dir, NotificationsConfig::default());
    let t0 = Instant::now();

    // Zero active toasts -> no deadline (zero idle polling!).
    assert_eq!(svc.next_expiry_deadline(), None);

    // Sticky normal toast and critical toast never schedule an expiry deadline.
    let mut sticky = simple_incoming("System", "Updating", "Please wait");
    sticky.omarchy_sticky = true;
    svc.ingest_at(sticky, t0);
    let mut crit = simple_incoming("Battery", "Low battery", "5%");
    crit.urgency = NotificationUrgency::Critical;
    svc.ingest_at(crit, t0);
    assert_eq!(svc.next_expiry_deadline(), None);

    // Expiring toast with explicit 4000ms timeout.
    let mut exp = simple_incoming("Chat", "Ping", "Hi");
    exp.expire_timeout = 4000;
    let exp_out = svc.ingest_at(exp, t0);
    assert_eq!(
        svc.next_expiry_deadline(),
        Some(t0 + Duration::from_millis(4000))
    );

    // Hover pause at +1500ms -> 2500ms remaining, deadline becomes None.
    svc.pause_timers_at(t0 + Duration::from_millis(1500));
    assert!(svc.snapshot().timers_paused);
    assert_eq!(svc.next_expiry_deadline(), None);

    // Even 10 seconds later while hovered, toast must NOT expire!
    assert!(svc.expire_due_at(t0 + Duration::from_secs(10)).is_empty());
    assert_eq!(svc.snapshot().active_toasts.len(), 3);

    // Resume at +10s -> deadline is +12.5s.
    svc.resume_timers_at(t0 + Duration::from_secs(10));
    assert!(!svc.snapshot().timers_paused);
    assert_eq!(
        svc.next_expiry_deadline(),
        Some(t0 + Duration::from_millis(12_500))
    );

    // Before +12.5s nothing expires; at +12.5s only the expiring toast expires (sticky + critical stay).
    assert!(
        svc.expire_due_at(t0 + Duration::from_millis(12_400))
            .is_empty()
    );
    let expired = svc.expire_due_at(t0 + Duration::from_millis(12_500));
    assert_eq!(expired, vec![exp_out.id]);
    assert_eq!(svc.snapshot().active_toasts.len(), 2);
    assert_eq!(svc.next_expiry_deadline(), None);
}

#[test]
fn dnd_fullscreen_quiet_critical_bypass_mute_and_ordered_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = NotificationsConfig {
        rules: vec![
            NotificationRule {
                app_name: Some("spam*".to_owned()),
                ignore: true,
                ..NotificationRule::default()
            },
            NotificationRule {
                category: Some("im.*".to_owned()),
                summary_contains: Some("urgent".to_owned()),
                bypass_dnd: true,
                timeout_ms: Some(15_000),
                urgency_override: Some(NotificationUrgency::Critical),
                ..NotificationRule::default()
            },
            NotificationRule {
                desktop_entry: Some("noisy-app".to_owned()),
                mute: true,
                ..NotificationRule::default()
            },
        ],
        ..NotificationsConfig::default()
    };
    let svc = make_service(&dir, cfg.clone());
    let t0 = Instant::now();

    // 1. Ignored app drops completely (neither toast nor history).
    let ign = svc.ingest_at(simple_incoming("SpamBot", "Buy now", "Deal"), t0);
    assert!(ign.ignored);
    assert!(!ign.shown_toast);
    assert!(svc.snapshot().active_toasts.is_empty());
    assert!(svc.snapshot().history.is_empty());

    // 2. Enable DND: normal silenced (still recorded in history), critical bypasses DND by default.
    assert!(svc.set_dnd(true));
    let norm = svc.ingest_at(simple_incoming("Mail", "Newsletter", "Weekly"), t0);
    assert!(!norm.shown_toast);
    assert_eq!(svc.snapshot().active_toasts.len(), 0);
    assert_eq!(svc.snapshot().history.len(), 1);
    assert!(svc.snapshot().history[0].silenced);

    let mut crit = simple_incoming("System", "Disk Full", "/ is 100%");
    crit.urgency = NotificationUrgency::Critical;
    let crit_out = svc.ingest_at(crit, t0);
    assert!(crit_out.shown_toast);
    assert_eq!(svc.snapshot().active_toasts.len(), 1);

    // 3. Rule with `bypass_dnd` + `urgency_override` + `timeout_ms` breaks through DND.
    let mut urgent_im = simple_incoming("Matrix", "URGENT deploy failed", "Check logs");
    urgent_im.category = Some("im.received".to_owned());
    let im_out = svc.ingest_at(urgent_im, t0);
    assert!(im_out.shown_toast);
    let im_toast = svc
        .snapshot()
        .active_toasts
        .into_iter()
        .find(|t| t.id() == im_out.id)
        .expect("urgent IM toast");
    assert_eq!(im_toast.urgency(), NotificationUrgency::Critical);
    assert_eq!(im_toast.timeout_ms, Some(15_000));

    // 4. Disabling `critical_bypasses_dnd` blocks critical alerts during DND.
    let mut stricter = cfg;
    stricter.critical_bypasses_dnd = false;
    svc.update_config(stricter);
    let mut crit2 = simple_incoming("Chat", "Critical ping", "Wake up");
    crit2.urgency = NotificationUrgency::Critical;
    let crit2_out = svc.ingest_at(crit2, t0);
    assert!(!crit2_out.shown_toast);

    // 5. Fullscreen quiet suppresses normal notifications when DND is off.
    svc.set_dnd(false);
    svc.set_fullscreen_active(true);
    let fs_norm = svc.ingest_at(simple_incoming("Mail", "In game", "Quiet"), t0);
    assert!(!fs_norm.shown_toast);
    assert!(svc.snapshot().fullscreen_quiet_active);

    // Omarchy action feedback bypasses fullscreen quiet.
    let mut omarchy_fb = simple_incoming("Omarchy", "Screenshot saved", "/tmp/shot.png");
    omarchy_fb.category = Some("omarchy-action".to_owned());
    let fb_out = svc.ingest_at(omarchy_fb, t0);
    assert!(fb_out.shown_toast);

    // 6. Per-app mute drops even critical notifications (no toast, no history, no unread badge);
    // unmuting restores them.
    svc.set_fullscreen_active(false);
    assert!(svc.set_app_muted("Discord", true));
    let history_before_mute = svc.snapshot().history.len();
    let unread_before_mute = svc.snapshot().unread_count;
    let mut disc = simple_incoming("Discord", "New ping", "Hey");
    disc.urgency = NotificationUrgency::Critical;
    let disc_out = svc.ingest_at(disc, t0);
    assert!(disc_out.ignored);
    assert!(!disc_out.shown_toast);
    assert_eq!(svc.snapshot().history.len(), history_before_mute);
    assert_eq!(svc.snapshot().unread_count, unread_before_mute);
    assert!(!svc.snapshot().history.iter().any(|h| h.id == disc_out.id));

    assert!(svc.set_app_muted("Discord", false));
    assert!(
        svc.ingest_at(simple_incoming("Discord", "Unmuted ping", "Hi"), t0)
            .shown_toast
    );

    // 7. Rule-muted `desktop_entry` also drops completely (no toast, no history, no unread badge).
    let history_before_rule_mute = svc.snapshot().history.len();
    let unread_before_rule_mute = svc.snapshot().unread_count;
    let mut noisy = simple_incoming("Noisy", "Update available", "v2");
    noisy.desktop_entry = Some("noisy-app.desktop".to_owned());
    let noisy_out = svc.ingest_at(noisy, t0);
    assert!(noisy_out.ignored);
    assert!(!noisy_out.shown_toast);
    assert_eq!(svc.snapshot().history.len(), history_before_rule_mute);
    assert_eq!(svc.snapshot().unread_count, unread_before_rule_mute);
    assert!(!svc.snapshot().history.iter().any(|h| h.id == noisy_out.id));
}

#[test]
fn ring_buffer_cap_transient_resident_and_private_persistence_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("notif-state");
    let cfg = NotificationsConfig {
        history_limit: 20, // minimum clamped limit
        ..NotificationsConfig::default()
    };

    let svc = NotificationService::offline(cfg.clone(), &state_dir);
    let t0 = Instant::now();

    // Push 25 non-transient notifications -> history capped at 20, unread_count == 20.
    for i in 1..=25 {
        let mut inc = simple_incoming("App", &format!("Item {i}"), "body");
        // Include valid image-data to verify history never stores RGBA bytes.
        inc.image_data = Some(RawImageData {
            width: 2,
            height: 2,
            rowstride: 8,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: vec![255; 16],
        });
        svc.ingest_at(inc, t0);
    }
    let snap = svc.snapshot();
    assert_eq!(snap.history.len(), 20);
    assert_eq!(snap.unread_count, 20);
    assert_eq!(snap.history[0].summary, "Item 25");
    assert_eq!(snap.history[19].summary, "Item 6");

    // Transient notification shows as toast but is excluded from history and unread count.
    let mut trans = simple_incoming("OSD", "Brightness", "80%");
    trans.transient = true;
    let trans_out = svc.ingest_at(trans, t0);
    assert!(trans_out.shown_toast);
    assert!(!svc.snapshot().history.iter().any(|h| h.id == trans_out.id));
    assert_eq!(svc.snapshot().unread_count, 20);

    // Resident notification remains active after invoke; non-resident is dismissed.
    let mut res = simple_incoming("Music", "Now Playing", "Track");
    res.resident = true;
    res.actions = vec![
        "default".to_owned(),
        "Open".to_owned(),
        "pause".to_owned(),
        "Pause".to_owned(),
    ];
    let res_out = svc.ingest_at(res, t0);
    let target = svc
        .invoke_action(res_out.id, "pause", None)
        .expect("invoke pause");
    assert_eq!(target.dbus_action_key.as_deref(), Some("pause"));
    assert!(target.resident);
    assert!(!target.dismissed_toast);
    assert!(
        svc.snapshot()
            .active_toasts
            .iter()
            .any(|t| t.id() == res_out.id)
    );

    // Dismiss by summary & remove/mark_all_read.
    let dismissed = svc.dismiss_by_summary("now playing");
    assert_eq!(dismissed, vec![res_out.id]);
    assert!(svc.remove_history(res_out.id));
    svc.set_dnd(true);
    svc.flush_persistence().expect("flush persistence");

    // Verify 0600 permissions on Unix and absence of raw RGBA arrays in history file.
    let state_file = state_dir.join("notifications-state.json");
    let history_file = state_dir.join("notifications-history.json");
    assert!(state_file.is_file());
    assert!(history_file.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&state_file)
                .expect("state meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&history_file)
                .expect("history meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let history_json = fs::read_to_string(&history_file).expect("read history");
    assert!(!history_json.contains("image_data"));
    assert!(!history_json.contains("Brightness")); // transient excluded

    // Reload a fresh NotificationService from the same state dir: DND, history, unread, and IDs persist!
    // History holds 19 items because adding `res` pushed out `Item 6` (cap 20) and `remove_history(res)` removed `res`.
    let reloaded = NotificationService::offline(cfg, &state_dir);
    let rsnap = reloaded.snapshot();
    assert!(rsnap.dnd);
    assert_eq!(rsnap.history.len(), 19);
    assert_eq!(rsnap.unread_count, 19);
    let next_out = reloaded.ingest_at(simple_incoming("App", "After restart", "hi"), t0);
    assert!(
        next_out.id > 25,
        "next_id must advance past persisted max ID"
    );

    reloaded.mark_all_read();
    assert_eq!(reloaded.snapshot().unread_count, 0);
    reloaded.clear_history();
    assert!(reloaded.snapshot().history.is_empty());
}

#[test]
fn omarchy_hints_validation_and_dbus_hint_parsing() {
    // Glyph validation.
    assert_eq!(validate_omarchy_glyph("󰂚"), Some("󰂚".to_owned()));
    assert_eq!(validate_omarchy_glyph(""), None);
    assert_eq!(validate_omarchy_glyph("way-too-long-glyph-string"), None);
    assert_eq!(validate_omarchy_glyph("a\nb"), None);

    // `omarchy-exec-argv` validation (rejects leading dash, whitespace in program, NUL, empty, >32).
    assert_eq!(
        parse_omarchy_exec_argv(r#"["xdg-open", "https://example.com"]"#),
        Some(vec![
            "xdg-open".to_owned(),
            "https://example.com".to_owned()
        ])
    );
    for bad in [
        "[]",
        r#"[""]"#,
        r#"["-rf", "/"]"#,
        r#"["sh -c", "id"]"#,
        r#"["echo", "bad\u0000nul"]"#,
        "not json",
    ] {
        assert_eq!(
            parse_omarchy_exec_argv(bad),
            None,
            "malicious omarchy-exec-argv `{bad}` must be rejected"
        );
    }

    // `omarchy-actions` caps at 3 valid entries and skips invalid argv/labels.
    let actions = parse_omarchy_actions(
        r#"[
            {"label": "Open", "argv": ["xdg-open", "/tmp"]},
            {"label": "BadCmd", "argv": ["-bad"]},
            {"label": "Two", "argv": ["true"]},
            {"label": "Three", "argv": ["true"]},
            {"label": "Four", "argv": ["true"]}
        ]"#,
    );
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0].label, "Open");
    assert_eq!(actions[1].label, "Two");
    assert_eq!(actions[2].label, "Three");

    // End-to-end D-Bus hints parsing including `(iiibiiay)` image-data.
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    hints.insert(
        "urgency".to_owned(),
        OwnedValue::try_from(Value::U8(2)).expect("urgency"),
    );
    hints.insert(
        "value".to_owned(),
        OwnedValue::try_from(Value::I32(75)).expect("value"),
    );
    hints.insert(
        "x-dunst-stack-tag".to_owned(),
        OwnedValue::try_from(Value::from("brightness")).expect("sync"),
    );
    hints.insert(
        "transient".to_owned(),
        OwnedValue::try_from(Value::Bool(true)).expect("transient"),
    );
    hints.insert(
        "resident".to_owned(),
        OwnedValue::try_from(Value::Bool(true)).expect("resident"),
    );
    hints.insert(
        "desktop-entry".to_owned(),
        OwnedValue::try_from(Value::from("firefox")).expect("desktop"),
    );
    hints.insert(
        "omarchy-glyph".to_owned(),
        OwnedValue::try_from(Value::from("󰃠")).expect("glyph"),
    );
    hints.insert(
        "omarchy-sticky".to_owned(),
        OwnedValue::try_from(Value::Bool(true)).expect("sticky"),
    );
    hints.insert(
        "omarchy-exec-argv".to_owned(),
        OwnedValue::try_from(Value::from(r#"["hyprctl","dispatch","focuswindow"]"#)).expect("exec"),
    );
    hints.insert(
        "omarchy-actions".to_owned(),
        OwnedValue::try_from(Value::from(r#"[{"label":"View","argv":["true"]}]"#))
            .expect("actions"),
    );
    let img_struct = StructureBuilder::new()
        .add_field(2i32)
        .add_field(2i32)
        .add_field(8i32)
        .add_field(true)
        .add_field(8i32)
        .add_field(4i32)
        .add_field(vec![255u8; 16])
        .build()
        .expect("image-data struct");
    hints.insert(
        "image-data".to_owned(),
        OwnedValue::try_from(Value::Structure(img_struct)).expect("img value"),
    );

    let parsed = parse_dbus_hints(&hints);
    assert_eq!(parsed.urgency, NotificationUrgency::Critical);
    assert_eq!(parsed.value, Some(75));
    assert_eq!(parsed.sync_tag.as_deref(), Some("brightness"));
    assert!(parsed.transient);
    assert!(parsed.resident);
    assert_eq!(parsed.desktop_entry.as_deref(), Some("firefox"));
    assert_eq!(parsed.omarchy_glyph.as_deref(), Some("󰃠"));
    assert!(parsed.omarchy_sticky);
    assert!(parsed.image_data.is_some());

    // Invoke an Omarchy action by index and verify `omarchy_argv` is returned cleanly.
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = make_service(&dir, NotificationsConfig::default());
    let mut inc = simple_incoming("Omarchy", "Backup ready", "Done");
    inc.omarchy_exec_argv_raw = parsed.omarchy_exec_argv_raw;
    inc.omarchy_actions_raw = parsed.omarchy_actions_raw;
    let out = svc.ingest(inc);
    let act = svc
        .invoke_action(out.id, "0", None)
        .expect("invoke omarchy action by index");
    assert_eq!(act.omarchy_argv, Some(vec!["true".to_owned()]));
    assert!(act.dbus_action_key.is_none());
}

#[test]
fn sound_respects_config_toggle_suppress_hint_dnd_and_rate_limit_cooldown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let played: Arc<Mutex<Vec<SoundRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let played_hook = Arc::clone(&played);
    let sound = SoundPlayer::mock(Duration::from_millis(500), move |req| {
        played_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(req.clone());
    });

    let cfg = NotificationsConfig::default(); // sound_enabled == false by default
    let svc = NotificationService::offline_with_deps(
        cfg.clone(),
        NotificationPaths::from_dir(dir.path().join("state")),
        NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            dir.path().join("cache"),
        ),
        sound,
    );
    let t0 = Instant::now();

    // 1. Disabled by default -> no sound.
    svc.ingest_at(simple_incoming("App", "Silent by default", "1"), t0);
    assert_eq!(played.lock().expect("lock").len(), 0);

    // 2. Enable sound -> fires default chime.
    let mut enabled_cfg = cfg;
    enabled_cfg.sound_enabled = true;
    svc.update_config(enabled_cfg);
    svc.ingest_at(simple_incoming("App", "Chime 1", "body"), t0);
    assert_eq!(played.lock().expect("lock").len(), 1);
    assert_eq!(
        played.lock().expect("lock")[0].sound_name.as_deref(),
        Some(DEFAULT_SOUND_NAME)
    );

    // 3. Burst within 500ms cooldown is rate-limited.
    svc.ingest_at(
        simple_incoming("App", "Chime 2 too soon", "body"),
        t0 + Duration::from_millis(200),
    );
    assert_eq!(played.lock().expect("lock").len(), 1);

    // 4. After 500ms cooldown with `suppress-sound: true` -> still silent.
    let mut suppressed = simple_incoming("App", "Suppressed", "body");
    suppressed.suppress_sound = true;
    svc.ingest_at(suppressed, t0 + Duration::from_millis(600));
    assert_eq!(played.lock().expect("lock").len(), 1);

    // 5. Silenced by DND -> silent.
    svc.set_dnd(true);
    svc.ingest_at(
        simple_incoming("App", "During DND", "body"),
        t0 + Duration::from_millis(700),
    );
    assert_eq!(played.lock().expect("lock").len(), 1);

    // 6. DND off and after cooldown with valid custom sound-name -> plays!
    svc.set_dnd(false);
    let mut custom = simple_incoming("App", "Custom chime", "body");
    custom.sound_name = Some("bell".to_owned());
    svc.ingest_at(custom, t0 + Duration::from_millis(800));
    assert_eq!(played.lock().expect("lock").len(), 2);
    assert_eq!(
        played.lock().expect("lock")[1].sound_name.as_deref(),
        Some("bell")
    );

    // Sound name / file validators reject unsafe inputs.
    assert_eq!(validate_sound_name("-evil"), None);
    assert_eq!(validate_sound_name("../bad"), None);
    assert_eq!(validate_sound_file("/etc/passwd"), None);
    assert_eq!(
        validate_sound_name("message-new-instant"),
        Some("message-new-instant".to_owned())
    );
}

#[test]
fn server_capabilities_and_direct_exec_validator_enforce_security_bounds() {
    assert_eq!(
        SERVER_CAPABILITIES,
        &[
            "actions",
            "action-icons",
            "body",
            "body-hyperlinks",
            "body-markup",
            "icon-static",
            "persistence",
            "x-canonical-private-synchronous",
        ]
    );
    assert!(!SERVER_CAPABILITIES.contains(&"body-images"));

    // `spawn_validated_argv` rejects unsafe commands before ever touching OS spawn.
    assert!(spawn_validated_argv(&[]).is_err());
    assert!(spawn_validated_argv(&["-c".to_owned(), "id".to_owned()]).is_err());
    assert!(spawn_validated_argv(&["sh -c".to_owned(), "id".to_owned()]).is_err());
    assert!(spawn_validated_argv(&["echo".to_owned(), "a\0b".to_owned()]).is_err());

    // `parse_image_data_value` rejects malformed tuple structures.
    let bad_val = OwnedValue::try_from(Value::from("not a struct")).expect("val");
    assert!(parse_image_data_value(&bad_val).is_none());
}

#[test]
fn markup_adversarial_32k_payloads_parse_in_linear_time() {
    let start = Instant::now();

    let many_lt = "<".repeat(32_768);
    let p1 = parse_body(&many_lt, "App", None);
    assert_eq!(p1.body_plain.len(), 32_768);

    let many_amp = "&".repeat(32_768);
    let p2 = parse_body(&many_amp, "App", None);
    assert_eq!(p2.body_plain.len(), 32_768);

    let many_parens = format!("https://example.com/{}", ")".repeat(16_000));
    let p3 = parse_body(&many_parens, "App", None);
    assert!(
        p3.spans
            .iter()
            .any(|s| s.link.as_deref() == Some("https://example.com/"))
    );

    // Browser origin lifter also handles 32 KiB of `<` before `\n` in O(N).
    let browser_adv = format!("{}\nBody text", "<".repeat(32_768));
    let p4 = parse_body(&browser_adv, "Chromium", Some("chromium.desktop"));
    assert!(p4.source_origin.is_none());
    assert!(p4.body_plain.ends_with("Body text"));

    assert!(
        start.elapsed() < Duration::from_secs(1),
        "adversarial 32 KiB markup payloads must parse in linear time, took {:?}",
        start.elapsed()
    );
}

#[test]
fn bounded_file_reader_and_image_dimension_cap_prevent_amplification() {
    let dir = tempfile::tempdir().expect("tempdir");

    // `read_bounded_file` rejects files larger than max_bytes without unbounded allocation.
    let big_file = dir.path().join("over-limit.bin");
    fs::write(&big_file, vec![b'A'; 1024]).expect("write file");
    assert!(images::read_bounded_file(&big_file, 512).is_none());
    assert_eq!(
        images::read_bounded_file(&big_file, 1024)
            .expect("within limit")
            .len(),
        1024
    );

    // `decode_and_downsample_file` enforces MAX_IMAGE_DATA_DIM (2048) limit.
    let wide_png = dir.path().join("wide-2049x1.png");
    let wide_rgba = vec![0xFFu8; 2049 * 4];
    let encoded = crate::tray::encode_rgba_png(2049, 1, &wide_rgba).expect("encode 2049x1 png");
    fs::write(&wide_png, &encoded).expect("write wide png");
    assert!(
        decode_and_downsample_file(&wide_png).is_none(),
        "PNG wider than MAX_IMAGE_DATA_DIM (2048) must be rejected"
    );

    // 2048x1 PNG is within limit and downsamples to 128x1.
    let ok_png = dir.path().join("ok-2048x1.png");
    let ok_rgba = vec![0xFFu8; 2048 * 4];
    let ok_encoded = crate::tray::encode_rgba_png(2048, 1, &ok_rgba).expect("encode 2048x1 png");
    fs::write(&ok_png, &ok_encoded).expect("write ok png");
    let decoded = decode_and_downsample_file(&ok_png).expect("2048x1 png within limit");
    assert_eq!((decoded.width, decoded.height), (128, 1));
}

#[test]
fn dbus_image_data_and_omarchy_json_validate_before_allocating() {
    // Malformed `image-data` header (2049px wide, or bps=16, or truncated array) rejected in dbus parser.
    let bad_dim = StructureBuilder::new()
        .add_field(2049i32)
        .add_field(1i32)
        .add_field(2049i32 * 4)
        .add_field(true)
        .add_field(8i32)
        .add_field(4i32)
        .add_field(vec![0u8; 16])
        .build()
        .expect("struct");
    assert!(
        parse_image_data_value(&OwnedValue::try_from(Value::Structure(bad_dim)).expect("val"))
            .is_none()
    );

    let bad_bps = StructureBuilder::new()
        .add_field(2i32)
        .add_field(2i32)
        .add_field(8i32)
        .add_field(true)
        .add_field(16i32)
        .add_field(4i32)
        .add_field(vec![0u8; 32])
        .build()
        .expect("struct");
    assert!(
        parse_image_data_value(&OwnedValue::try_from(Value::Structure(bad_bps)).expect("val"))
            .is_none()
    );

    let truncated = StructureBuilder::new()
        .add_field(4i32)
        .add_field(4i32)
        .add_field(16i32)
        .add_field(true)
        .add_field(8i32)
        .add_field(4i32)
        .add_field(vec![0u8; 12])
        .build()
        .expect("struct");
    assert!(
        parse_image_data_value(&OwnedValue::try_from(Value::Structure(truncated)).expect("val"))
            .is_none()
    );

    // Oversized JSON (> 64 KiB) rejected before `serde_json::from_str`.
    let huge_exec = format!(
        "[\"echo\", \"{}\"]",
        "x".repeat(MAX_OMARCHY_HINT_JSON_BYTES)
    );
    assert!(parse_omarchy_exec_argv(&huge_exec).is_none());

    let huge_actions = format!(
        "[{{\"label\":\"Go\",\"argv\":[\"echo\",\"{}\"]}}]",
        "x".repeat(MAX_OMARCHY_HINT_JSON_BYTES)
    );
    assert!(parse_omarchy_actions(&huge_actions).is_empty());
}

#[test]
fn unread_count_decrements_accurately_when_history_limit_shrinks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = NotificationsConfig {
        history_limit: 50,
        ..NotificationsConfig::default()
    };
    let svc = make_service(&dir, cfg.clone());
    let t0 = Instant::now();

    // Case 1: 35 unread items, shrink history_limit to 20 -> 15 unread evicted, unread_count == 20.
    for i in 1..=35 {
        svc.ingest_at(simple_incoming("App", &format!("Unread {i}"), "body"), t0);
    }
    assert_eq!(svc.snapshot().history.len(), 35);
    assert_eq!(svc.snapshot().unread_count, 35);

    let shrunk = NotificationsConfig {
        history_limit: 20,
        ..cfg.clone()
    };
    svc.update_config(shrunk);
    assert_eq!(svc.snapshot().history.len(), 20);
    assert_eq!(svc.snapshot().unread_count, 20);

    // Case 2: Mark all 20 read, expand to 50, add 10 unread, shrink back to 20 -> oldest 10 (all read)
    // dropped, unread_count must remain 10!
    svc.mark_all_read();
    assert_eq!(svc.snapshot().unread_count, 0);
    svc.update_config(cfg.clone());
    for i in 1..=10 {
        svc.ingest_at(simple_incoming("App", &format!("Fresh {i}"), "body"), t0);
    }
    assert_eq!(svc.snapshot().history.len(), 30);
    assert_eq!(svc.snapshot().unread_count, 10);

    svc.update_config(NotificationsConfig {
        history_limit: 20,
        ..cfg
    });
    assert_eq!(svc.snapshot().history.len(), 20);
    assert_eq!(svc.snapshot().unread_count, 10);
}

#[test]
fn replaces_id_u32_max_never_wraps_next_id_into_collision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("notif-state");
    let cfg = NotificationsConfig::default();
    let svc = NotificationService::offline(cfg.clone(), &state_dir);
    let t0 = Instant::now();

    let n1 = svc.ingest_at(simple_incoming("App", "First", "1"), t0);
    let n2 = svc.ingest_at(simple_incoming("App", "Second", "2"), t0);
    assert_eq!((n1.id, n2.id), (1, 2));

    let mut max_req = simple_incoming("App", "Max ID", "edge");
    max_req.replaces_id = u32::MAX;
    let n_max = svc.ingest_at(max_req, t0);
    assert_eq!(n_max.id, u32::MAX);

    // Subsequent auto-allocated ID must NOT wrap backwards to 1 or collide with 1 / 2 / u32::MAX!
    let n3 = svc.ingest_at(simple_incoming("App", "Third", "3"), t0);
    assert_eq!(n3.id, 3);
    assert_eq!(svc.snapshot().active_toasts.len(), 4);

    // Persist and reload: reloaded store with `u32::MAX` + `1..=3` in history must also allocate
    // a non-colliding ID!
    svc.flush_persistence().expect("flush");
    let reloaded = NotificationService::offline(cfg, &state_dir);
    let n4 = reloaded.ingest_at(simple_incoming("App", "After reload", "4"), t0);
    assert_ne!(n4.id, 0);
    assert_ne!(n4.id, 1);
    assert_ne!(n4.id, 2);
    assert_ne!(n4.id, 3);
    assert_ne!(n4.id, u32::MAX);
}

#[test]
fn spawn_validated_argv_reaps_child_and_async_persistence_runs_outside_store_lock() {
    // Valid command spawns cleanly and is reaped in background thread.
    spawn_validated_argv(&["true".to_owned()]).expect("spawn true");

    // Async persistence offloads atomic write + fsync onto Tokio's blocking pool outside the lock.
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("async-persist");
    let svc = NotificationService::offline(NotificationsConfig::default(), &state_dir);
    svc.send_test();
    svc.set_dnd(true);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    rt.block_on(async {
        svc.flush_persistence_async()
            .await
            .expect("flush_persistence_async");
    });

    assert!(state_dir.join("notifications-state.json").is_file());
    assert!(state_dir.join("notifications-history.json").is_file());

    // Verify failure restores dirty flags cleanly (writing into a path whose parent is a regular file).
    let blocker = dir.path().join("not-a-dir");
    fs::write(&blocker, b"file").expect("write blocker");
    let bad_svc = NotificationService::offline(
        NotificationsConfig::default(),
        blocker.join("nested-cannot-create"),
    );
    bad_svc.send_test();
    assert!(bad_svc.flush_persistence().is_err());
    // Dirty flag must still be preserved so a subsequent retry still attempts to write.
    assert!(bad_svc.flush_persistence().is_err());
}

#[test]
fn timers_paused_clears_when_active_toasts_empty_so_future_toasts_expire() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("pause-clear");
    let cfg = NotificationsConfig {
        default_timeout_ms: 4_000,
        pause_on_hover: true,
        ..NotificationsConfig::default()
    };
    let svc = NotificationService::offline(cfg, &state_dir);
    let t0 = Instant::now();

    // Pausing an empty stack is a no-op.
    svc.pause_timers_at(t0);
    assert!(!svc.snapshot().timers_paused);

    // 1. Single toast paused, then dismissed by ID -> timers_paused must reset to false.
    let n1 = svc.ingest_at(simple_incoming("App", "One", "body"), t0);
    svc.pause_timers_at(t0 + Duration::from_millis(500));
    assert!(svc.snapshot().timers_paused);
    assert!(svc.dismiss(n1.id));
    assert!(svc.snapshot().active_toasts.is_empty());
    assert!(
        !svc.snapshot().timers_paused,
        "dismissing last active toast must clear timers_paused"
    );

    // 2. Subsequent toast must NOT inherit a stuck pause and must expire normally!
    let t1 = t0 + Duration::from_secs(1);
    let n2 = svc.ingest_at(simple_incoming("App", "Two", "body"), t1);
    assert!(
        svc.next_expiry_deadline().is_some(),
        "new toast after empty stack must schedule an expiry deadline"
    );
    let expired = svc.expire_due_at(t1 + Duration::from_millis(4_500));
    assert_eq!(expired, vec![n2.id]);
    assert!(svc.snapshot().active_toasts.is_empty());
    assert!(!svc.snapshot().timers_paused);

    // 3. dismiss_all and dismiss_by_summary also clear timers_paused when emptying active stack.
    let _ = svc.ingest_at(simple_incoming("App", "Alpha", "body"), t1);
    svc.pause_timers_at(t1 + Duration::from_millis(100));
    assert!(svc.snapshot().timers_paused);
    assert_eq!(svc.dismiss_by_summary("alpha").len(), 1);
    assert!(!svc.snapshot().timers_paused);

    let _ = svc.ingest_at(simple_incoming("App", "Beta", "body"), t1);
    svc.pause_timers_at(t1 + Duration::from_millis(200));
    assert!(svc.snapshot().timers_paused);
    assert_eq!(svc.dismiss_all().len(), 1);
    assert!(!svc.snapshot().timers_paused);
}

#[test]
fn update_config_reconciles_runtime_muted_apps_even_when_config_unchanged() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("reconcile-mutes");
    let svc = NotificationService::offline(NotificationsConfig::default(), &state_dir);

    let notify_count = Arc::new(AtomicUsize::new(0));
    let notify_count_cb = Arc::clone(&notify_count);
    svc.subscribe(move |_| {
        notify_count_cb.fetch_add(1, Ordering::AcqRel);
    });

    // Runtime-mute an app while config.muted_apps is still empty.
    assert!(svc.set_app_muted("Slack", true));
    assert_eq!(svc.snapshot().muted_apps, vec!["slack".to_owned()]);
    let count_before = notify_count.load(Ordering::Acquire);

    // Passing identical NotificationsConfig::default() (with empty muted_apps) MUST reconcile
    // runtime_muted_apps and broadcast the updated snapshot so unmute from Settings takes effect.
    svc.update_config(NotificationsConfig::default());
    assert!(
        svc.snapshot().muted_apps.is_empty(),
        "update_config must clear stale runtime_muted_apps not present in config"
    );
    assert!(
        notify_count.load(Ordering::Acquire) > count_before,
        "reconciling runtime_muted_apps must notify subscribers even when config fields matched"
    );

    // Calling update_config again with identical config and no runtime mutes is a no-op.
    let count_after = notify_count.load(Ordering::Acquire);
    svc.update_config(NotificationsConfig::default());
    assert_eq!(notify_count.load(Ordering::Acquire), count_after);
}

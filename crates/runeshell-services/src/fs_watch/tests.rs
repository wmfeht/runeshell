use std::fs;
use std::sync::mpsc;

use super::*;
use crate::config::write_file_atomic;

#[test]
fn detects_atomic_rename_and_ancestor_directory_creation() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir = tempfile::tempdir().expect("tempdir");
    let nested_file = dir.path().join("omarchy/shell.json");

    // Target directory does not exist yet — watcher falls back to `dir.path()`.
    let target = WatchTarget::file(&nested_file);
    assert_eq!(target.watch_dir().as_deref(), Some(dir.path()));

    let (tx, rx) = mpsc::channel();
    let running = Arc::new(AtomicBool::new(true));
    let guard = spawn_debounced_watcher(
        rt.handle(),
        vec![target],
        Duration::from_millis(25),
        Arc::clone(&running),
        move || {
            let _ = tx.send(());
        },
    )
    .expect("spawn watcher");

    // Create missing parent directory + write atomically.
    write_file_atomic(&nested_file, br#"{"bar":{"position":"top"}}"#).expect("atomic write 1");
    rx.recv_timeout(Duration::from_secs(2))
        .expect("should receive notification on initial directory+file creation");

    // Subsequent atomic rename inside the newly created directory must also be detected.
    write_file_atomic(&nested_file, br#"{"bar":{"position":"bottom"}}"#).expect("atomic write 2");
    rx.recv_timeout(Duration::from_secs(2))
        .expect("should receive notification on atomic rename inside promoted dir");

    // Unrelated sibling file should not match `nested_file`.
    let unrelated = dir.path().join("unrelated.txt");
    fs::write(&unrelated, "ignore").expect("write unrelated");
    assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());

    running.store(false, Ordering::Release);
    drop(guard);
    rt.shutdown_background();
}

#[cfg(unix)]
#[test]
fn rewatches_directory_across_symlink_swap_for_omarchy_themes() {
    use std::os::unix::fs::symlink;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_a = dir.path().join("themes/alpha");
    let theme_b = dir.path().join("themes/beta");
    fs::create_dir_all(&current).expect("mkdir current");
    fs::create_dir_all(&theme_a).expect("mkdir theme_a");
    fs::create_dir_all(&theme_b).expect("mkdir theme_b");
    fs::write(theme_a.join("colors.toml"), "accent = \"#111111\"\n").expect("seed a");
    fs::write(theme_b.join("colors.toml"), "accent = \"#222222\"\n").expect("seed b");

    let theme_link = current.join("theme");
    symlink(&theme_a, &theme_link).expect("symlink theme -> alpha");

    let (tx, rx) = mpsc::channel();
    let running = Arc::new(AtomicBool::new(true));
    let guard = spawn_debounced_watcher(
        rt.handle(),
        theme_watch_targets(&current),
        Duration::from_millis(25),
        Arc::clone(&running),
        move || {
            let _ = tx.send(());
        },
    )
    .expect("spawn theme watcher");

    // 1. Atomic symlink swap: `current/theme` -> `themes/beta`.
    let tmp_link = current.join(".theme.next");
    symlink(&theme_b, &tmp_link).expect("create temp symlink");
    fs::rename(&tmp_link, &theme_link).expect("atomic symlink swap");
    rx.recv_timeout(Duration::from_secs(2))
        .expect("should notify on theme symlink swap");

    // Drain any trailing event before testing post-swap writes inside `themes/beta`.
    while rx.recv_timeout(Duration::from_millis(60)).is_ok() {}

    // 2. Subsequent edit inside `themes/beta/colors.toml` must fire because watch moved to beta's inode.
    fs::write(theme_b.join("colors.toml"), "accent = \"#3ee0e8\"\n").expect("edit beta colors");
    rx.recv_timeout(Duration::from_secs(2))
        .expect("should notify on edit inside swapped symlink target");

    running.store(false, Ordering::Release);
    drop(guard);
    rt.shutdown_background();
}

#[test]
fn concurrent_watchers_share_single_mux_debounce_independently_and_unwatch_on_drop() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir_shared = tempfile::tempdir().expect("tempdir shared");
    let dir_separate = tempfile::tempdir().expect("tempdir separate");
    let file_a = dir_shared.path().join("alpha.toml");
    let file_b = dir_shared.path().join("beta.toml");
    let file_c = dir_separate.path().join("gamma.json");

    let (tx_a, rx_a) = mpsc::channel();
    let (tx_b, rx_b) = mpsc::channel();
    let (tx_c, rx_c) = mpsc::channel();
    let running = Arc::new(AtomicBool::new(true));

    let guard_a = spawn_debounced_watcher(
        rt.handle(),
        vec![WatchTarget::file(&file_a)],
        Duration::from_millis(25),
        Arc::clone(&running),
        move || {
            let _ = tx_a.send(());
        },
    )
    .expect("spawn guard_a");

    assert_eq!(guard_a.mux_dir_refcount(dir_shared.path()), 1);

    let guard_b = spawn_debounced_watcher(
        rt.handle(),
        vec![WatchTarget::file(&file_b)],
        Duration::from_millis(25),
        Arc::clone(&running),
        move || {
            let _ = tx_b.send(());
        },
    )
    .expect("spawn guard_b");

    let guard_c = spawn_debounced_watcher(
        rt.handle(),
        vec![WatchTarget::file(&file_c)],
        Duration::from_millis(25),
        Arc::clone(&running),
        move || {
            let _ = tx_c.send(());
        },
    )
    .expect("spawn guard_c");

    // All concurrent WatchGuards share the exact same single RecommendedWatcher mux.
    assert_eq!(guard_a.mux_id(), guard_b.mux_id());
    assert_eq!(guard_a.mux_id(), guard_c.mux_id());
    assert_eq!(guard_a.mux_dir_refcount(dir_shared.path()), 2);
    assert_eq!(guard_c.mux_dir_refcount(dir_separate.path()), 1);

    // 1. Writing file_a notifies ONLY guard_a (not guard_b or guard_c).
    write_file_atomic(&file_a, b"v = 1\n").expect("write file_a");
    rx_a.recv_timeout(Duration::from_secs(2))
        .expect("guard_a should fire for alpha.toml");
    assert!(
        rx_b.recv_timeout(Duration::from_millis(120)).is_err(),
        "guard_b must not fire for alpha.toml"
    );
    assert!(
        rx_c.recv_timeout(Duration::from_millis(50)).is_err(),
        "guard_c must not fire for alpha.toml"
    );

    // 2. Writing file_c notifies ONLY guard_c.
    write_file_atomic(&file_c, br#"{"ok":true}"#).expect("write file_c");
    rx_c.recv_timeout(Duration::from_secs(2))
        .expect("guard_c should fire for gamma.json");
    assert!(
        rx_a.recv_timeout(Duration::from_millis(120)).is_err(),
        "guard_a must not fire for gamma.json"
    );

    // 3. Dropping guard_a decrements shared dir refcount 2 -> 1 synchronously while guard_b keeps working.
    drop(guard_a);
    assert_eq!(guard_b.mux_dir_refcount(dir_shared.path()), 1);

    write_file_atomic(&file_b, b"v = 2\n").expect("write file_b");
    rx_b.recv_timeout(Duration::from_secs(2))
        .expect("guard_b must keep receiving notifications after guard_a dropped");

    // 4. Dropping guard_b unwatches dir_shared (refcount 1 -> 0) synchronously while guard_c stays alive.
    drop(guard_b);
    assert_eq!(guard_c.mux_dir_refcount(dir_shared.path()), 0);
    assert_eq!(guard_c.mux_dir_refcount(dir_separate.path()), 1);

    // Hold a probe handle to the shared mux to confirm dir_separate drops to 0 when guard_c drops.
    let probe_mux = Arc::clone(&guard_c.registration.mux);
    running.store(false, Ordering::Release);
    drop(guard_c);
    assert_eq!(probe_mux.dir_refcount(dir_separate.path()), 0);
    drop(probe_mux);

    rt.shutdown_background();
}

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

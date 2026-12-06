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

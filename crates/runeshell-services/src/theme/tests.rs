use std::fs;

use super::*;

#[test]
fn loads_omarchy_theme_and_falls_back_cleanly_when_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");

    // Absent files -> bundled fallback
    let fallback = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, &current);
    assert!(!fallback.from_omarchy);
    assert!(!fallback.id.is_empty());

    // Valid Omarchy Quattro theme
    fs::write(current.join("theme.name"), "mirai\n").expect("write slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
    )
    .expect("write colors");

    let live = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, &current);
    assert!(live.from_omarchy);
    assert_eq!(live.id, "mirai");
    assert_eq!(live.name, "Mirai");
    assert!(!live.is_light);
}

#[test]
fn cycles_through_omarchy_and_bundled_themes() {
    let first = next_theme_source(&ThemeSource::OmarchyLive);
    assert!(matches!(first, ThemeSource::Bundled { .. }));

    let mut cursor = first.clone();
    let mut visited = 0usize;
    while cursor != ThemeSource::OmarchyLive && visited < 100 {
        cursor = next_theme_source(&cursor);
        visited += 1;
    }
    assert_eq!(cursor, ThemeSource::OmarchyLive);
    assert!(visited >= 1);
}

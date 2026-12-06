use super::*;

#[test]
fn parses_hokum_dnd_json_lines() {
    assert_eq!(parse_dnd_json_line("{\"dnd\":true}\n"), Some(true));
    assert_eq!(parse_dnd_json_line("{\"dnd\":false}"), Some(false));
    assert_eq!(parse_dnd_json_line(""), None);
    assert_eq!(parse_dnd_json_line("not json"), None);
}

#[test]
fn parses_control_center_sections() {
    assert_eq!(
        HokumSection::parse("notifications"),
        Some(HokumSection::Notifications)
    );
    assert_eq!(HokumSection::parse("sound"), Some(HokumSection::Sound));
    assert_eq!(HokumSection::parse("volume"), Some(HokumSection::Sound));
    assert_eq!(HokumSection::parse("bt"), Some(HokumSection::Bluetooth));
    assert_eq!(
        HokumSection::parse("bluetooth"),
        Some(HokumSection::Bluetooth)
    );
    assert_eq!(HokumSection::parse("unknown"), None);
}

#[test]
fn reports_unavailable_when_binary_absent() {
    let client = HokumClient::from_path(None);
    assert!(!client.is_available());
    assert_eq!(client.snapshot(), HokumSnapshot::unavailable());
    assert!(client.toggle_dnd().is_err());
    assert!(client.open(HokumSection::Sound).is_err());
}

#[test]
fn renders_and_syncs_strata_matched_hokum_kdl_theme() {
    let dir = tempfile::tempdir().expect("tempdir");
    let theme = crate::theme::ShellTheme::load_from_dir(
        &crate::theme::ThemeSource::OmarchyLive,
        dir.path(),
    );

    let kdl = render_theme_kdl(&theme);
    assert!(kdl.contains("name \"RuneShell\""));
    assert!(kdl.contains("width 340"));
    assert!(kdl.contains("font \"mono\""));
    assert!(kdl.contains("template \"card\""));
    assert!(kdl.contains("rule urgency=\"critical\""));

    let client = HokumClient::from_paths(None, Some(dir.path().to_path_buf()));
    client.sync_theme(&theme).expect("sync theme");
    let written =
        std::fs::read_to_string(dir.path().join("hokum/themes/runeshell.kdl")).expect("read kdl");
    assert_eq!(written, kdl);
}

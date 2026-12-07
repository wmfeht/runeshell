use anyhow::{Result, anyhow};
use rune::{App, AppSpec, WindowOptions};
use startmenu_omarchy::OmarchyPaths;
use startmenu_style::{FAMILIES, LauncherSettings};

use crate::APP_ID;
use crate::state::{HostKind, MenuState, QUERY_FIELD_KEY, on_key, on_modifiers, poll};
use crate::view;

/// Runs the start menu directly inside a standalone floating Rune window (ideal for `mise run dev`
/// and headless Rune inspection without starting the systemd daemon).
///
/// # Errors
/// Returns an error if the Rune window cannot start.
pub fn run_preview(route: String) -> Result<()> {
    rune::set_app_id(APP_ID);

    let (panel_w, panel_h) = view::panel_size(LauncherSettings::load_live().launcher_layout);

    let app = App::new(AppSpec {
        poll: Some(poll),
        on_key: Some(on_key),
        families: FAMILIES,
        ..AppSpec::new(
            "Omarchy Startmenu (Preview)",
            (panel_w + 32.0, panel_h + 32.0),
            unused,
            view::view,
        )
    })
    .float_on_open()
    .modifier_keys()
    .on_modifiers(on_modifiers)
    .window_options(WindowOptions {
        borderless: true,
        transparent: true,
        always_on_top: true,
        ..WindowOptions::default()
    })
    .args(std::iter::empty::<String>());

    let handle = app.handle();
    let host_handle = handle.clone();
    let app = app.init(move || {
        let mut state = MenuState::load(OmarchyPaths::discover(), &route);
        state.set_host(HostKind::Preview { app: host_handle });
        state
    });

    handle.update(|state, tx| {
        state.sync_font_families(tx);
        tx.focus(QUERY_FIELD_KEY, true);
    });

    app.try_run()
        .map_err(|err| anyhow!("preview window exited with error: {err}"))
}

fn unused() -> MenuState {
    unreachable!("MenuState is initialized via App::init")
}

//! Structured IPC dispatcher and backend trait for the `/usr/bin/omarchy-shell`
//! compatibility protocol.
//!
//! Routes incoming [`OmarchyCompatRequest`] frames from `runeshell-ipc` across core shell,
//! lock, idle, background, media, notifications, nightlight, battery, OSD, image-selector,
//! and extension/plugin targets, with transparent legacy `omarchy.*` -> `runeshell.*`
//! canonical extension aliasing.

use std::borrow::Cow;
use std::sync::Arc;

use runeshell_ipc::{OmarchyCompatReply, OmarchyCompatRequest};
use runeshell_services::{BarLayout, BarZone, ShellConfig, WidgetEntry};

/// Canonical Start Menu payload used when routing `omarchy.dock apps` to Start Menu's `apps` route.
pub const START_MENU_APPS_PAYLOAD: &str = r#"{"menu":"apps"}"#;

/// Legacy `omarchy.*` extension IDs transparently aliased to first-party `runeshell.*` IDs.
pub const LEGACY_EXTENSION_ALIASES: &[(&str, &str)] = &[
    ("omarchy.audio", "runeshell.audio"),
    ("omarchy.bluetooth", "runeshell.bluetooth"),
    ("omarchy.osd", "runeshell.osd"),
    ("omarchy.polkit", "runeshell.polkit"),
    ("omarchy.clipboard", "runeshell.clipboard"),
    ("omarchy.emojis", "runeshell.emojis"),
    ("omarchy.reminders", "runeshell.reminders"),
    ("omarchy.agents", "runeshell.agents"),
    ("omarchy.lock", "runeshell.lock"),
    ("omarchy.notifications", "runeshell.notifications"),
];

/// Resolves a legacy `omarchy.*` extension identifier to its canonical `runeshell.*` identifier.
///
/// Non-aliased IDs (such as `omarchy.bar`, `omarchy.clock`, `omarchy.menu`, `runeshell.*`,
/// or third-party extension IDs) are returned unchanged.
#[must_use]
pub fn resolve_canonical_extension_id(id: &str) -> Cow<'_, str> {
    match id {
        "omarchy.audio" => Cow::Borrowed("runeshell.audio"),
        "omarchy.bluetooth" => Cow::Borrowed("runeshell.bluetooth"),
        "omarchy.osd" => Cow::Borrowed("runeshell.osd"),
        "omarchy.polkit" => Cow::Borrowed("runeshell.polkit"),
        "omarchy.clipboard" => Cow::Borrowed("runeshell.clipboard"),
        "omarchy.emojis" => Cow::Borrowed("runeshell.emojis"),
        "omarchy.reminders" => Cow::Borrowed("runeshell.reminders"),
        "omarchy.agents" => Cow::Borrowed("runeshell.agents"),
        "omarchy.lock" => Cow::Borrowed("runeshell.lock"),
        "omarchy.notifications" => Cow::Borrowed("runeshell.notifications"),
        _ => Cow::Borrowed(id),
    }
}

/// Resolves a canonical `runeshell.*` extension ID back to its legacy `omarchy.*` alias, if any.
#[must_use]
pub fn legacy_extension_alias(canonical_id: &str) -> Option<&'static str> {
    LEGACY_EXTENSION_ALIASES
        .iter()
        .find_map(|&(legacy, canonical)| (canonical == canonical_id).then_some(legacy))
}

/// Looks up a [`WidgetEntry`] in [`BarLayout`] by exact ID, canonical alias, or legacy alias.
#[must_use]
pub fn find_bar_layout_entry<'a>(
    layout: &'a BarLayout,
    id: &str,
) -> Option<(BarZone, &'a WidgetEntry)> {
    if let Some(found) = layout.find_entry(id) {
        return Some(found);
    }
    let canonical = resolve_canonical_extension_id(id);
    if canonical.as_ref() != id
        && let Some(found) = layout.find_entry(canonical.as_ref())
    {
        return Some(found);
    }
    if let Some(legacy) = legacy_extension_alias(canonical.as_ref())
        && legacy != id
        && let Some(found) = layout.find_entry(legacy)
    {
        return Some(found);
    }
    None
}

/// Returns `true` if `id` (or its canonical/legacy alias) is listed in `config.disabled_plugins`.
#[must_use]
pub fn is_plugin_disabled_aliased(config: &ShellConfig, id: &str) -> bool {
    if config.is_plugin_disabled(id) {
        return true;
    }
    let canonical = resolve_canonical_extension_id(id);
    if canonical.as_ref() != id && config.is_plugin_disabled(canonical.as_ref()) {
        return true;
    }
    if let Some(legacy) = legacy_extension_alias(canonical.as_ref())
        && legacy != id
        && config.is_plugin_disabled(legacy)
    {
        return true;
    }
    false
}

/// Structured arguments for `background themeTransition`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundThemeTransitionRequest<'a> {
    pub from_path: &'a str,
    pub path: &'a str,
    pub final_path: &'a str,
    pub colors_b64: &'a str,
    pub shell_b64: &'a str,
}

/// Structured arguments for `image-selector open`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSelectorOpenRequest<'a> {
    pub image_dirs: &'a str,
    pub image_rows_b64: &'a str,
    pub selected_image: &'a str,
    pub selection_file: &'a str,
    pub done_file: &'a str,
    pub show_labels: &'a str,
    pub filterable: &'a str,
}

/// Structured arguments for `image-selector preload`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSelectorPreloadRequest<'a> {
    pub image_rows_b64: &'a str,
    pub selected_image: &'a str,
    pub show_labels: &'a str,
    pub filterable: &'a str,
}

/// Backend interface implementing the `omarchy-shell` compatibility targets.
///
/// Every method carries a safe, spec-compliant default so implementations (and Wave 2's
/// `ShellHost` adapter) can override only the subsystems they own while still answering
/// protocol health checks and benign no-ops consistently.
pub trait OmarchyCompatBackend {
    // -----------------------------------------------------------------------
    // `shell` target
    // -----------------------------------------------------------------------

    fn shell_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_desktop_ready(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("true")
    }

    fn shell_reload_config(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_rescan_plugins(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_reload_plugins(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_apply_theme(&self, _colors_b64: &str, _shell_b64: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_cycle_input(&self, _direction: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("not running")
    }

    fn shell_summon(&self, _id: &str, _payload_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_toggle(&self, _id: &str, _payload_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_hide(&self, _id: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_call(&self, _id: &str, _method: &str, _arg: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("unknown")
    }

    fn shell_toggle_panel_at(&self, _section: &str, _index: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("unknown")
    }

    fn shell_switch_background(&self, _path: &str, _intro_path: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_selected_background(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_prepare_theme_intro(
        &self,
        _from_path: &str,
        _token: &str,
        _colors_b64: &str,
        _shell_b64: &str,
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_play_theme_intro(
        &self,
        _token: &str,
        _still_path: &str,
        _intro_path: &str,
        _prepared: &str,
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_theme_intro_busy(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ready")
    }

    fn shell_theme_intro_status(&self, _token: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ready")
    }

    fn shell_theme_intro_cover_status(&self, _token: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ready")
    }

    fn shell_show_shutdown_cover(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("0")
    }

    fn shell_hide_shutdown_cover(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn shell_list_plugins(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("[]")
    }

    fn shell_put_bar_widget(&self, _id: &str, _placement_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_move_bar_widget(&self, _id: &str, _placement_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_set_bar_widget(
        &self,
        _id: &str,
        _key: &str,
        _value_json: &str,
        _selector_json: &str,
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_enable_plugin(&self, _id: &str, _placement_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_set_plugin_enabled(&self, _id: &str, _enabled: bool) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_toggle_bar_transparency(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_list_shell_config(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("{}")
    }

    fn shell_debug_bar_geometry(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("[]")
    }

    fn shell_debug_bar_widget_spans(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    // -----------------------------------------------------------------------
    // `lock` target
    // -----------------------------------------------------------------------

    fn lock_lock(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn lock_status(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(
            r#"{"locked":false,"requested":false,"pending":false,"sessionLocked":false,"secure":false}"#,
        )
    }

    fn lock_is_locked(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("false")
    }

    fn lock_wake(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("unlocked")
    }

    fn lock_preview(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn lock_hide_preview(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // `idle` target
    // -----------------------------------------------------------------------

    fn idle_status(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(r#"{"enabled":true,"stayAwake":false}"#)
    }

    fn idle_enable(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("enabled")
    }

    fn idle_disable(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("disabled")
    }

    fn idle_toggle(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("enabled")
    }

    fn idle_debug(&self) -> OmarchyCompatReply {
        self.idle_status()
    }

    // -----------------------------------------------------------------------
    // `background` target
    // -----------------------------------------------------------------------

    fn background_set(&self, _path: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_set_instant(&self, _path: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_refresh(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_set_suspended(&self, _suspended: bool) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_transition(&self, _from_path: &str, _path: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_theme_transition(
        &self,
        _request: &BackgroundThemeTransitionRequest<'_>,
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn background_prepare(&self, _path: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    // -----------------------------------------------------------------------
    // `media` target
    // -----------------------------------------------------------------------

    fn media_play_pause(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_next(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_previous(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_play(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_pause(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_status(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("{}")
    }

    fn media_source_switch(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_source_switch_previous(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_source_next(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_source_previous(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn media_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // `notifications` target
    // -----------------------------------------------------------------------

    fn notifications_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_is_dnd(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("off")
    }

    fn notifications_toggle_dnd(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("off")
    }

    fn notifications_set_dnd(&self, _enabled: bool) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("off")
    }

    fn notifications_dismiss(&self, _summary: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_dismiss_one(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_dismiss_all(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_act(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_invoke_last(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_invoke_action(&self, _index: usize) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_keyboard(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("none")
    }

    fn notifications_show_history(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_count(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("0")
    }

    fn notifications_expand(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("collapsed")
    }

    fn notifications_probe(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(r#"{"toasts":0,"doNotDisturb":false}"#)
    }

    // -----------------------------------------------------------------------
    // `nightlight` target
    // -----------------------------------------------------------------------

    fn nightlight_refresh(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn nightlight_toggle(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("disabled")
    }

    fn nightlight_enable(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("enabled")
    }

    fn nightlight_disable(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("disabled")
    }

    fn nightlight_status(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(r#"{"enabled":false,"temperature":6500}"#)
    }

    // -----------------------------------------------------------------------
    // `battery` target
    // -----------------------------------------------------------------------

    fn battery_refresh_power_profile(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn battery_refresh_charge_limit(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    fn battery_screen(&self, _screen_on: bool) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    // -----------------------------------------------------------------------
    // `osd` target
    // -----------------------------------------------------------------------

    fn osd_show(&self, _payload_json: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn osd_close(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn osd_state(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("closed")
    }

    fn osd_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // `image-selector` target
    // -----------------------------------------------------------------------

    fn image_selector_open(&self, _request: &ImageSelectorOpenRequest<'_>) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn image_selector_preload(
        &self,
        _request: &ImageSelectorPreloadRequest<'_>,
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn image_selector_cancel(&self, _done_file: &str) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn image_selector_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // `omarchy.dock` special compatibility route
    // -----------------------------------------------------------------------

    /// Routes `omarchy.dock apps` to Start Menu's `apps` route (Dock itself is out of scope).
    fn dock_apps(&self) -> OmarchyCompatReply {
        self.shell_toggle("omarchy.menu", START_MENU_APPS_PAYLOAD)
    }

    // -----------------------------------------------------------------------
    // Extension / plugin target forwarding
    // -----------------------------------------------------------------------

    /// Forwards an IPC call targeting an extension (`omarchy.*` or `runeshell.*`) after
    /// canonicalizing legacy `omarchy.*` IDs via [`resolve_canonical_extension_id`].
    fn call_extension_ipc(
        &self,
        _target: &str,
        _method: &str,
        _args: &[String],
    ) -> OmarchyCompatReply {
        OmarchyCompatReply::Skip
    }
}

/// Thin router wrapper around an [`OmarchyCompatBackend`] implementation.
#[derive(Clone, Debug)]
pub struct OmarchyCompatRouter<B> {
    backend: B,
}

impl<B> OmarchyCompatRouter<B> {
    /// Creates a new router wrapping `backend`.
    #[must_use]
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Returns a shared reference to the wrapped backend.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the wrapped backend.
    #[must_use]
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Consumes the router and returns the wrapped backend.
    #[must_use]
    pub fn into_inner(self) -> B {
        self.backend
    }
}

impl<B: OmarchyCompatBackend> OmarchyCompatRouter<B> {
    /// Dispatches a single [`OmarchyCompatRequest`] through [`dispatch_omarchy_compat`].
    #[must_use]
    pub fn dispatch(&self, req: &OmarchyCompatRequest) -> OmarchyCompatReply {
        dispatch_omarchy_compat(&self.backend, req)
    }
}

impl<B: OmarchyCompatBackend + Send + Sync + 'static> OmarchyCompatRouter<B> {
    /// Converts this router into a closure suitable for `OmarchyCompatServer::bind`.
    pub fn into_handler(self) -> impl Fn(OmarchyCompatRequest) -> OmarchyCompatReply + Send + Sync {
        let router = Arc::new(self);
        move |req| router.dispatch(&req)
    }
}

fn parse_bool_arg(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("true")
        || raw == "1"
        || raw.eq_ignore_ascii_case("on")
        || raw.eq_ignore_ascii_case("yes")
}

fn is_extension_target(target: &str) -> bool {
    target
        .strip_prefix("omarchy.")
        .is_some_and(|suffix| !suffix.is_empty())
        || target
            .strip_prefix("runeshell.")
            .is_some_and(|suffix| !suffix.is_empty())
}

/// Dispatches a decoded [`OmarchyCompatRequest`] against `backend`.
///
/// Unknown targets, unknown methods, or requests with invalid argument arity return
/// [`OmarchyCompatReply::Skip`].
#[must_use]
pub fn dispatch_omarchy_compat(
    backend: &dyn OmarchyCompatBackend,
    req: &OmarchyCompatRequest,
) -> OmarchyCompatReply {
    let args = req.args.as_slice();
    match req.target.as_str() {
        "shell" => dispatch_shell(backend, &req.method, args),
        "lock" => dispatch_lock(backend, &req.method, args),
        "idle" => dispatch_idle(backend, &req.method, args),
        "background" => dispatch_background(backend, &req.method, args),
        "media" => dispatch_media(backend, &req.method, args),
        "notifications" => dispatch_notifications(backend, &req.method, args),
        "nightlight" => dispatch_nightlight(backend, &req.method, args),
        "battery" => dispatch_battery(backend, &req.method, args),
        "osd" => dispatch_osd(backend, &req.method, args),
        "polkit" => backend.call_extension_ipc("runeshell.polkit", &req.method, args),
        "image-selector" => dispatch_image_selector(backend, &req.method, args),
        "omarchy.dock" => dispatch_dock(backend, &req.method, args),
        target if is_extension_target(target) => {
            let canonical = resolve_canonical_extension_id(target);
            backend.call_extension_ipc(canonical.as_ref(), &req.method, args)
        }
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_shell(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("ping", []) => backend.shell_ping(),
        ("desktopReady", []) => backend.shell_desktop_ready(),
        ("reloadConfig", []) => backend.shell_reload_config(),
        ("rescanPlugins", []) => backend.shell_rescan_plugins(),
        ("reloadPlugins", []) => backend.shell_reload_plugins(),
        ("applyTheme", [colors_b64, shell_b64]) => backend.shell_apply_theme(colors_b64, shell_b64),
        ("cycleInput", [direction]) => backend.shell_cycle_input(direction),
        ("summon", [id, payload_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_summon(canonical.as_ref(), payload_json)
        }
        ("toggle", [id, payload_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_toggle(canonical.as_ref(), payload_json)
        }
        ("hide", [id]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_hide(canonical.as_ref())
        }
        ("call", [id, call_method, arg]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_call(canonical.as_ref(), call_method, arg)
        }
        ("togglePanelAt", [section, index]) => backend.shell_toggle_panel_at(section, index),
        ("switchBackground", [path, intro_path]) => {
            backend.shell_switch_background(path, intro_path)
        }
        ("selectedBackground", []) => backend.shell_selected_background(),
        ("prepareThemeIntro", [from_path, token, colors_b64, shell_b64]) => {
            backend.shell_prepare_theme_intro(from_path, token, colors_b64, shell_b64)
        }
        ("playThemeIntro", [token, still_path, intro_path, prepared]) => {
            backend.shell_play_theme_intro(token, still_path, intro_path, prepared)
        }
        ("themeIntroBusy", []) => backend.shell_theme_intro_busy(),
        ("themeIntroStatus", [token]) => backend.shell_theme_intro_status(token),
        ("themeIntroCoverStatus", [token]) => backend.shell_theme_intro_cover_status(token),
        ("showShutdownCover", []) => backend.shell_show_shutdown_cover(),
        ("hideShutdownCover", []) => backend.shell_hide_shutdown_cover(),
        ("listPlugins", []) => backend.shell_list_plugins(),
        ("putBarWidget", [id, placement_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_put_bar_widget(canonical.as_ref(), placement_json)
        }
        ("moveBarWidget", [id, placement_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_move_bar_widget(canonical.as_ref(), placement_json)
        }
        ("setBarWidget", [id, key, value_json, selector_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_set_bar_widget(canonical.as_ref(), key, value_json, selector_json)
        }
        ("enablePlugin", [id, placement_json]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_enable_plugin(canonical.as_ref(), placement_json)
        }
        ("setPluginEnabled", [id, enabled]) => {
            let canonical = resolve_canonical_extension_id(id);
            backend.shell_set_plugin_enabled(canonical.as_ref(), parse_bool_arg(enabled))
        }
        ("toggleBarTransparency", []) => backend.shell_toggle_bar_transparency(),
        ("listShellConfig", []) => backend.shell_list_shell_config(),
        ("debugBarGeometry", []) => backend.shell_debug_bar_geometry(),
        ("debugBarWidgetSpans", []) => backend.shell_debug_bar_widget_spans(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_lock(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("lock", []) => backend.lock_lock(),
        ("status", []) => backend.lock_status(),
        ("isLocked", []) => backend.lock_is_locked(),
        ("wake", []) => backend.lock_wake(),
        ("preview", []) => backend.lock_preview(),
        ("hidePreview", []) => backend.lock_hide_preview(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_idle(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("status", []) => backend.idle_status(),
        ("enable", []) => backend.idle_enable(),
        ("disable", []) => backend.idle_disable(),
        ("toggle", []) => backend.idle_toggle(),
        ("debug", []) => backend.idle_debug(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_background(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("set", [path]) => backend.background_set(path),
        ("setInstant", [path]) => backend.background_set_instant(path),
        ("refresh", []) => backend.background_refresh(),
        ("setSuspended", [value]) => backend.background_set_suspended(parse_bool_arg(value)),
        ("transition", [from_path, path]) => backend.background_transition(from_path, path),
        ("themeTransition", [from_path, path, final_path, colors_b64, shell_b64]) => backend
            .background_theme_transition(&BackgroundThemeTransitionRequest {
                from_path,
                path,
                final_path,
                colors_b64,
                shell_b64,
            }),
        ("prepare", [path]) => backend.background_prepare(path),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_media(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("playPause", []) => backend.media_play_pause(),
        ("next", []) => backend.media_next(),
        ("previous", []) => backend.media_previous(),
        ("play", []) => backend.media_play(),
        ("pause", []) => backend.media_pause(),
        ("status", []) => backend.media_status(),
        ("sourceSwitch", []) => backend.media_source_switch(),
        ("sourceSwitchPrevious", []) => backend.media_source_switch_previous(),
        ("sourceNext", []) => backend.media_source_next(),
        ("sourcePrevious", []) => backend.media_source_previous(),
        ("ping", []) => backend.media_ping(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_notifications(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("ping", []) => backend.notifications_ping(),
        ("isDnd", []) => backend.notifications_is_dnd(),
        ("toggleDnd", []) => backend.notifications_toggle_dnd(),
        ("setDnd", [value]) => backend.notifications_set_dnd(parse_bool_arg(value)),
        ("dismiss", [summary]) => backend.notifications_dismiss(summary),
        ("dismissOne", []) => backend.notifications_dismiss_one(),
        ("dismissAll", []) => backend.notifications_dismiss_all(),
        ("act", []) => backend.notifications_act(),
        ("invokeLast", []) => backend.notifications_invoke_last(),
        ("invokeAction", [raw_index]) => match raw_index.parse::<usize>() {
            Ok(index) => backend.notifications_invoke_action(index),
            Err(_) => OmarchyCompatReply::Skip,
        },
        ("keyboard", []) => backend.notifications_keyboard(),
        ("showHistory", []) => backend.notifications_show_history(),
        ("count", []) => backend.notifications_count(),
        ("expand", []) => backend.notifications_expand(),
        ("probe", []) => backend.notifications_probe(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_nightlight(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("refresh", []) => backend.nightlight_refresh(),
        ("toggle", []) => backend.nightlight_toggle(),
        ("enable", []) => backend.nightlight_enable(),
        ("disable", []) => backend.nightlight_disable(),
        ("status", []) => backend.nightlight_status(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_battery(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("refreshPowerProfile", []) => backend.battery_refresh_power_profile(),
        ("refreshChargeLimit", []) => backend.battery_refresh_charge_limit(),
        ("screen", [state]) => backend.battery_screen(!state.eq_ignore_ascii_case("off")),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_osd(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("show", [payload_json]) => backend.osd_show(payload_json),
        ("close", []) => backend.osd_close(),
        ("state", []) => backend.osd_state(),
        ("ping", []) => backend.osd_ping(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_image_selector(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        (
            "open",
            [
                image_dirs,
                image_rows_b64,
                selected_image,
                selection_file,
                done_file,
                show_labels,
                filterable,
            ],
        ) => backend.image_selector_open(&ImageSelectorOpenRequest {
            image_dirs,
            image_rows_b64,
            selected_image,
            selection_file,
            done_file,
            show_labels,
            filterable,
        }),
        ("preload", [image_rows_b64, selected_image, show_labels, filterable]) => backend
            .image_selector_preload(&ImageSelectorPreloadRequest {
                image_rows_b64,
                selected_image,
                show_labels,
                filterable,
            }),
        ("cancel", [done_file]) => backend.image_selector_cancel(done_file),
        ("ping", []) => backend.image_selector_ping(),
        _ => OmarchyCompatReply::Skip,
    }
}

fn dispatch_dock(
    backend: &dyn OmarchyCompatBackend,
    method: &str,
    args: &[String],
) -> OmarchyCompatReply {
    match (method, args) {
        ("apps", []) => backend.dock_apps(),
        ("refresh", []) => OmarchyCompatReply::ok_empty(),
        _ => OmarchyCompatReply::Skip,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct DefaultBackend;

    impl OmarchyCompatBackend for DefaultBackend {}

    #[derive(Default)]
    struct RecordingBackend {
        calls: Mutex<Vec<String>>,
    }

    impl RecordingBackend {
        fn record(&self, entry: impl Into<String>) {
            let mut guard = self
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push(entry.into());
        }

        fn take_calls(&self) -> Vec<String> {
            let mut guard = self
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        }
    }

    impl OmarchyCompatBackend for RecordingBackend {
        fn shell_ping(&self) -> OmarchyCompatReply {
            self.record("shell.ping");
            OmarchyCompatReply::ok("ok")
        }

        fn shell_desktop_ready(&self) -> OmarchyCompatReply {
            self.record("shell.desktopReady");
            OmarchyCompatReply::ok("true")
        }

        fn shell_reload_config(&self) -> OmarchyCompatReply {
            self.record("shell.reloadConfig");
            OmarchyCompatReply::ok("ok")
        }

        fn shell_rescan_plugins(&self) -> OmarchyCompatReply {
            self.record("shell.rescanPlugins");
            OmarchyCompatReply::ok_empty()
        }

        fn shell_reload_plugins(&self) -> OmarchyCompatReply {
            self.record("shell.reloadPlugins");
            OmarchyCompatReply::ok_empty()
        }

        fn shell_apply_theme(&self, colors_b64: &str, shell_b64: &str) -> OmarchyCompatReply {
            self.record(format!("shell.applyTheme:{colors_b64}:{shell_b64}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_cycle_input(&self, direction: &str) -> OmarchyCompatReply {
            self.record(format!("shell.cycleInput:{direction}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_summon(&self, id: &str, payload_json: &str) -> OmarchyCompatReply {
            self.record(format!("shell.summon:{id}:{payload_json}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_toggle(&self, id: &str, payload_json: &str) -> OmarchyCompatReply {
            self.record(format!("shell.toggle:{id}:{payload_json}"));
            OmarchyCompatReply::ok_empty()
        }

        fn shell_hide(&self, id: &str) -> OmarchyCompatReply {
            self.record(format!("shell.hide:{id}"));
            OmarchyCompatReply::ok_empty()
        }

        fn shell_call(&self, id: &str, method: &str, arg: &str) -> OmarchyCompatReply {
            self.record(format!("shell.call:{id}:{method}:{arg}"));
            OmarchyCompatReply::ok("called")
        }

        fn shell_toggle_panel_at(&self, section: &str, index: &str) -> OmarchyCompatReply {
            self.record(format!("shell.togglePanelAt:{section}:{index}"));
            OmarchyCompatReply::ok("omarchy.clock")
        }

        fn shell_switch_background(&self, path: &str, intro_path: &str) -> OmarchyCompatReply {
            self.record(format!("shell.switchBackground:{path}:{intro_path}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_selected_background(&self) -> OmarchyCompatReply {
            self.record("shell.selectedBackground");
            OmarchyCompatReply::ok("/wallpapers/a.png")
        }

        fn shell_prepare_theme_intro(
            &self,
            from_path: &str,
            token: &str,
            colors_b64: &str,
            shell_b64: &str,
        ) -> OmarchyCompatReply {
            self.record(format!(
                "shell.prepareThemeIntro:{from_path}:{token}:{colors_b64}:{shell_b64}"
            ));
            OmarchyCompatReply::ok_empty()
        }

        fn shell_play_theme_intro(
            &self,
            token: &str,
            still_path: &str,
            intro_path: &str,
            prepared: &str,
        ) -> OmarchyCompatReply {
            self.record(format!(
                "shell.playThemeIntro:{token}:{still_path}:{intro_path}:{prepared}"
            ));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_theme_intro_busy(&self) -> OmarchyCompatReply {
            self.record("shell.themeIntroBusy");
            OmarchyCompatReply::ok("ready")
        }

        fn shell_theme_intro_status(&self, token: &str) -> OmarchyCompatReply {
            self.record(format!("shell.themeIntroStatus:{token}"));
            OmarchyCompatReply::ok("ready")
        }

        fn shell_theme_intro_cover_status(&self, token: &str) -> OmarchyCompatReply {
            self.record(format!("shell.themeIntroCoverStatus:{token}"));
            OmarchyCompatReply::ok("ready")
        }

        fn shell_show_shutdown_cover(&self) -> OmarchyCompatReply {
            self.record("shell.showShutdownCover");
            OmarchyCompatReply::ok("0")
        }

        fn shell_hide_shutdown_cover(&self) -> OmarchyCompatReply {
            self.record("shell.hideShutdownCover");
            OmarchyCompatReply::ok_empty()
        }

        fn shell_list_plugins(&self) -> OmarchyCompatReply {
            self.record("shell.listPlugins");
            OmarchyCompatReply::ok("[]")
        }

        fn shell_put_bar_widget(&self, id: &str, placement_json: &str) -> OmarchyCompatReply {
            self.record(format!("shell.putBarWidget:{id}:{placement_json}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_move_bar_widget(&self, id: &str, placement_json: &str) -> OmarchyCompatReply {
            self.record(format!("shell.moveBarWidget:{id}:{placement_json}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_set_bar_widget(
            &self,
            id: &str,
            key: &str,
            value_json: &str,
            selector_json: &str,
        ) -> OmarchyCompatReply {
            self.record(format!(
                "shell.setBarWidget:{id}:{key}:{value_json}:{selector_json}"
            ));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_enable_plugin(&self, id: &str, placement_json: &str) -> OmarchyCompatReply {
            self.record(format!("shell.enablePlugin:{id}:{placement_json}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_set_plugin_enabled(&self, id: &str, enabled: bool) -> OmarchyCompatReply {
            self.record(format!("shell.setPluginEnabled:{id}:{enabled}"));
            OmarchyCompatReply::ok("ok")
        }

        fn shell_toggle_bar_transparency(&self) -> OmarchyCompatReply {
            self.record("shell.toggleBarTransparency");
            OmarchyCompatReply::ok("ok")
        }

        fn shell_list_shell_config(&self) -> OmarchyCompatReply {
            self.record("shell.listShellConfig");
            OmarchyCompatReply::ok(r#"{"bar":{}}"#)
        }

        fn shell_debug_bar_geometry(&self) -> OmarchyCompatReply {
            self.record("shell.debugBarGeometry");
            OmarchyCompatReply::ok(r#"[{"x":0}]"#)
        }

        fn shell_debug_bar_widget_spans(&self) -> OmarchyCompatReply {
            self.record("shell.debugBarWidgetSpans");
            OmarchyCompatReply::ok("0..100")
        }

        fn lock_lock(&self) -> OmarchyCompatReply {
            self.record("lock.lock");
            OmarchyCompatReply::ok("ok")
        }

        fn lock_status(&self) -> OmarchyCompatReply {
            self.record("lock.status");
            OmarchyCompatReply::ok(r#"{"locked":true}"#)
        }

        fn lock_is_locked(&self) -> OmarchyCompatReply {
            self.record("lock.isLocked");
            OmarchyCompatReply::ok("true")
        }

        fn lock_wake(&self) -> OmarchyCompatReply {
            self.record("lock.wake");
            OmarchyCompatReply::ok("ok")
        }

        fn lock_preview(&self) -> OmarchyCompatReply {
            self.record("lock.preview");
            OmarchyCompatReply::ok("ok")
        }

        fn lock_hide_preview(&self) -> OmarchyCompatReply {
            self.record("lock.hidePreview");
            OmarchyCompatReply::ok("ok")
        }

        fn idle_status(&self) -> OmarchyCompatReply {
            self.record("idle.status");
            OmarchyCompatReply::ok(r#"{"enabled":true}"#)
        }

        fn idle_enable(&self) -> OmarchyCompatReply {
            self.record("idle.enable");
            OmarchyCompatReply::ok("enabled")
        }

        fn idle_disable(&self) -> OmarchyCompatReply {
            self.record("idle.disable");
            OmarchyCompatReply::ok("disabled")
        }

        fn idle_toggle(&self) -> OmarchyCompatReply {
            self.record("idle.toggle");
            OmarchyCompatReply::ok("disabled")
        }

        fn idle_debug(&self) -> OmarchyCompatReply {
            self.record("idle.debug");
            OmarchyCompatReply::ok(r#"{"debug":true}"#)
        }

        fn background_set(&self, path: &str) -> OmarchyCompatReply {
            self.record(format!("background.set:{path}"));
            OmarchyCompatReply::ok_empty()
        }

        fn background_set_instant(&self, path: &str) -> OmarchyCompatReply {
            self.record(format!("background.setInstant:{path}"));
            OmarchyCompatReply::ok_empty()
        }

        fn background_refresh(&self) -> OmarchyCompatReply {
            self.record("background.refresh");
            OmarchyCompatReply::ok_empty()
        }

        fn background_set_suspended(&self, suspended: bool) -> OmarchyCompatReply {
            self.record(format!("background.setSuspended:{suspended}"));
            OmarchyCompatReply::ok_empty()
        }

        fn background_transition(&self, from_path: &str, path: &str) -> OmarchyCompatReply {
            self.record(format!("background.transition:{from_path}:{path}"));
            OmarchyCompatReply::ok_empty()
        }

        fn background_theme_transition(
            &self,
            req: &BackgroundThemeTransitionRequest<'_>,
        ) -> OmarchyCompatReply {
            self.record(format!(
                "background.themeTransition:{}:{}:{}:{}:{}",
                req.from_path, req.path, req.final_path, req.colors_b64, req.shell_b64
            ));
            OmarchyCompatReply::ok_empty()
        }

        fn background_prepare(&self, path: &str) -> OmarchyCompatReply {
            self.record(format!("background.prepare:{path}"));
            OmarchyCompatReply::ok_empty()
        }

        fn media_play_pause(&self) -> OmarchyCompatReply {
            self.record("media.playPause");
            OmarchyCompatReply::ok("ok")
        }

        fn media_next(&self) -> OmarchyCompatReply {
            self.record("media.next");
            OmarchyCompatReply::ok("ok")
        }

        fn media_previous(&self) -> OmarchyCompatReply {
            self.record("media.previous");
            OmarchyCompatReply::ok("ok")
        }

        fn media_play(&self) -> OmarchyCompatReply {
            self.record("media.play");
            OmarchyCompatReply::ok("ok")
        }

        fn media_pause(&self) -> OmarchyCompatReply {
            self.record("media.pause");
            OmarchyCompatReply::ok("ok")
        }

        fn media_status(&self) -> OmarchyCompatReply {
            self.record("media.status");
            OmarchyCompatReply::ok(r#"{"playing":true}"#)
        }

        fn media_source_switch(&self) -> OmarchyCompatReply {
            self.record("media.sourceSwitch");
            OmarchyCompatReply::ok("ok")
        }

        fn media_source_switch_previous(&self) -> OmarchyCompatReply {
            self.record("media.sourceSwitchPrevious");
            OmarchyCompatReply::ok("ok")
        }

        fn media_source_next(&self) -> OmarchyCompatReply {
            self.record("media.sourceNext");
            OmarchyCompatReply::ok("ok")
        }

        fn media_source_previous(&self) -> OmarchyCompatReply {
            self.record("media.sourcePrevious");
            OmarchyCompatReply::ok("ok")
        }

        fn media_ping(&self) -> OmarchyCompatReply {
            self.record("media.ping");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_ping(&self) -> OmarchyCompatReply {
            self.record("notifications.ping");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_is_dnd(&self) -> OmarchyCompatReply {
            self.record("notifications.isDnd");
            OmarchyCompatReply::ok("off")
        }

        fn notifications_toggle_dnd(&self) -> OmarchyCompatReply {
            self.record("notifications.toggleDnd");
            OmarchyCompatReply::ok("on")
        }

        fn notifications_set_dnd(&self, enabled: bool) -> OmarchyCompatReply {
            self.record(format!("notifications.setDnd:{enabled}"));
            OmarchyCompatReply::ok(if enabled { "on" } else { "off" })
        }

        fn notifications_dismiss(&self, summary: &str) -> OmarchyCompatReply {
            self.record(format!("notifications.dismiss:{summary}"));
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_dismiss_one(&self) -> OmarchyCompatReply {
            self.record("notifications.dismissOne");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_dismiss_all(&self) -> OmarchyCompatReply {
            self.record("notifications.dismissAll");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_act(&self) -> OmarchyCompatReply {
            self.record("notifications.act");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_invoke_last(&self) -> OmarchyCompatReply {
            self.record("notifications.invokeLast");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_invoke_action(&self, index: usize) -> OmarchyCompatReply {
            self.record(format!("notifications.invokeAction:{index}"));
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_keyboard(&self) -> OmarchyCompatReply {
            self.record("notifications.keyboard");
            OmarchyCompatReply::ok("on")
        }

        fn notifications_show_history(&self) -> OmarchyCompatReply {
            self.record("notifications.showHistory");
            OmarchyCompatReply::ok("ok")
        }

        fn notifications_count(&self) -> OmarchyCompatReply {
            self.record("notifications.count");
            OmarchyCompatReply::ok("3")
        }

        fn notifications_expand(&self) -> OmarchyCompatReply {
            self.record("notifications.expand");
            OmarchyCompatReply::ok("expanded")
        }

        fn notifications_probe(&self) -> OmarchyCompatReply {
            self.record("notifications.probe");
            OmarchyCompatReply::ok(r#"{"toasts":3,"doNotDisturb":false}"#)
        }

        fn nightlight_refresh(&self) -> OmarchyCompatReply {
            self.record("nightlight.refresh");
            OmarchyCompatReply::ok_empty()
        }

        fn nightlight_toggle(&self) -> OmarchyCompatReply {
            self.record("nightlight.toggle");
            OmarchyCompatReply::ok("enabled")
        }

        fn nightlight_enable(&self) -> OmarchyCompatReply {
            self.record("nightlight.enable");
            OmarchyCompatReply::ok("enabled")
        }

        fn nightlight_disable(&self) -> OmarchyCompatReply {
            self.record("nightlight.disable");
            OmarchyCompatReply::ok("disabled")
        }

        fn nightlight_status(&self) -> OmarchyCompatReply {
            self.record("nightlight.status");
            OmarchyCompatReply::ok(r#"{"enabled":true,"temperature":4000}"#)
        }

        fn battery_refresh_power_profile(&self) -> OmarchyCompatReply {
            self.record("battery.refreshPowerProfile");
            OmarchyCompatReply::ok_empty()
        }

        fn battery_refresh_charge_limit(&self) -> OmarchyCompatReply {
            self.record("battery.refreshChargeLimit");
            OmarchyCompatReply::ok_empty()
        }

        fn battery_screen(&self, screen_on: bool) -> OmarchyCompatReply {
            self.record(format!("battery.screen:{screen_on}"));
            OmarchyCompatReply::ok_empty()
        }

        fn osd_show(&self, payload_json: &str) -> OmarchyCompatReply {
            self.record(format!("osd.show:{payload_json}"));
            OmarchyCompatReply::ok("ok")
        }

        fn osd_close(&self) -> OmarchyCompatReply {
            self.record("osd.close");
            OmarchyCompatReply::ok("ok")
        }

        fn osd_state(&self) -> OmarchyCompatReply {
            self.record("osd.state");
            OmarchyCompatReply::ok("open")
        }

        fn osd_ping(&self) -> OmarchyCompatReply {
            self.record("osd.ping");
            OmarchyCompatReply::ok("ok")
        }

        fn image_selector_open(&self, req: &ImageSelectorOpenRequest<'_>) -> OmarchyCompatReply {
            self.record(format!(
                "image-selector.open:{}:{}:{}:{}:{}:{}:{}",
                req.image_dirs,
                req.image_rows_b64,
                req.selected_image,
                req.selection_file,
                req.done_file,
                req.show_labels,
                req.filterable
            ));
            OmarchyCompatReply::ok("ok")
        }

        fn image_selector_preload(
            &self,
            req: &ImageSelectorPreloadRequest<'_>,
        ) -> OmarchyCompatReply {
            self.record(format!(
                "image-selector.preload:{}:{}:{}:{}",
                req.image_rows_b64, req.selected_image, req.show_labels, req.filterable
            ));
            OmarchyCompatReply::ok("ok")
        }

        fn image_selector_cancel(&self, done_file: &str) -> OmarchyCompatReply {
            self.record(format!("image-selector.cancel:{done_file}"));
            OmarchyCompatReply::ok("ok")
        }

        fn image_selector_ping(&self) -> OmarchyCompatReply {
            self.record("image-selector.ping");
            OmarchyCompatReply::ok("ok")
        }

        fn call_extension_ipc(
            &self,
            target: &str,
            method: &str,
            args: &[String],
        ) -> OmarchyCompatReply {
            self.record(format!("ext:{target}:{method}:{}", args.join(",")));
            OmarchyCompatReply::ok(format!("{target}.{method}"))
        }
    }

    fn req(target: &str, method: &str, args: &[&str]) -> OmarchyCompatRequest {
        OmarchyCompatRequest::new(
            target,
            method,
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        )
    }

    #[test]
    fn canonical_extension_aliasing_maps_legacy_first_party_ids_and_preserves_others() {
        for &(legacy, canonical) in LEGACY_EXTENSION_ALIASES {
            assert_eq!(resolve_canonical_extension_id(legacy), canonical);
            assert_eq!(resolve_canonical_extension_id(canonical), canonical);
        }

        for passthrough in [
            "omarchy.bar",
            "omarchy.indicators",
            "omarchy.clock",
            "omarchy.workspaces",
            "omarchy.system-update",
            "omarchy.menu",
            "omarchy.weather",
            "runeshell.custom",
            "thirdparty.widget",
        ] {
            assert_eq!(resolve_canonical_extension_id(passthrough), passthrough);
        }
    }

    #[test]
    fn router_dispatches_full_shell_and_service_matrix() {
        let router = OmarchyCompatRouter::new(RecordingBackend::default());

        let cases: Vec<(OmarchyCompatRequest, OmarchyCompatReply, &str)> = vec![
            // shell
            (
                req("shell", "ping", &[]),
                OmarchyCompatReply::ok("ok"),
                "shell.ping",
            ),
            (
                req("shell", "desktopReady", &[]),
                OmarchyCompatReply::ok("true"),
                "shell.desktopReady",
            ),
            (
                req("shell", "reloadConfig", &[]),
                OmarchyCompatReply::ok("ok"),
                "shell.reloadConfig",
            ),
            (
                req("shell", "rescanPlugins", &[]),
                OmarchyCompatReply::ok_empty(),
                "shell.rescanPlugins",
            ),
            (
                req("shell", "reloadPlugins", &[]),
                OmarchyCompatReply::ok_empty(),
                "shell.reloadPlugins",
            ),
            (
                req("shell", "applyTheme", &["c64", "s64"]),
                OmarchyCompatReply::ok("ok"),
                "shell.applyTheme:c64:s64",
            ),
            (
                req("shell", "cycleInput", &["next"]),
                OmarchyCompatReply::ok("ok"),
                "shell.cycleInput:next",
            ),
            (
                req("shell", "summon", &["omarchy.menu", r#"{"menu":"root"}"#]),
                OmarchyCompatReply::ok("ok"),
                r#"shell.summon:omarchy.menu:{"menu":"root"}"#,
            ),
            (
                req("shell", "toggle", &["omarchy.clipboard", "{}"]),
                OmarchyCompatReply::ok_empty(),
                "shell.toggle:runeshell.clipboard:{}",
            ),
            (
                req("shell", "hide", &["omarchy.emojis"]),
                OmarchyCompatReply::ok_empty(),
                "shell.hide:runeshell.emojis",
            ),
            (
                req("shell", "call", &["omarchy.reminders", "refresh", "{}"]),
                OmarchyCompatReply::ok("called"),
                "shell.call:runeshell.reminders:refresh:{}",
            ),
            (
                req("shell", "togglePanelAt", &["right", "0"]),
                OmarchyCompatReply::ok("omarchy.clock"),
                "shell.togglePanelAt:right:0",
            ),
            (
                req("shell", "switchBackground", &["/bg.png", ""]),
                OmarchyCompatReply::ok("ok"),
                "shell.switchBackground:/bg.png:",
            ),
            (
                req("shell", "selectedBackground", &[]),
                OmarchyCompatReply::ok("/wallpapers/a.png"),
                "shell.selectedBackground",
            ),
            (
                req("shell", "prepareThemeIntro", &["/a", "tok", "cb", "sb"]),
                OmarchyCompatReply::ok_empty(),
                "shell.prepareThemeIntro:/a:tok:cb:sb",
            ),
            (
                req("shell", "playThemeIntro", &["tok", "/s", "/i", "1"]),
                OmarchyCompatReply::ok("ok"),
                "shell.playThemeIntro:tok:/s:/i:1",
            ),
            (
                req("shell", "themeIntroBusy", &[]),
                OmarchyCompatReply::ok("ready"),
                "shell.themeIntroBusy",
            ),
            (
                req("shell", "themeIntroStatus", &["tok"]),
                OmarchyCompatReply::ok("ready"),
                "shell.themeIntroStatus:tok",
            ),
            (
                req("shell", "themeIntroCoverStatus", &["tok"]),
                OmarchyCompatReply::ok("ready"),
                "shell.themeIntroCoverStatus:tok",
            ),
            (
                req("shell", "showShutdownCover", &[]),
                OmarchyCompatReply::ok("0"),
                "shell.showShutdownCover",
            ),
            (
                req("shell", "hideShutdownCover", &[]),
                OmarchyCompatReply::ok_empty(),
                "shell.hideShutdownCover",
            ),
            (
                req("shell", "listPlugins", &[]),
                OmarchyCompatReply::ok("[]"),
                "shell.listPlugins",
            ),
            (
                req(
                    "shell",
                    "putBarWidget",
                    &["omarchy.audio", r#"{"section":"right"}"#],
                ),
                OmarchyCompatReply::ok("ok"),
                r#"shell.putBarWidget:runeshell.audio:{"section":"right"}"#,
            ),
            (
                req(
                    "shell",
                    "moveBarWidget",
                    &["omarchy.bluetooth", r#"{"index":1}"#],
                ),
                OmarchyCompatReply::ok("ok"),
                r#"shell.moveBarWidget:runeshell.bluetooth:{"index":1}"#,
            ),
            (
                req(
                    "shell",
                    "setBarWidget",
                    &["omarchy.clock", "fmt", "24", "{}"],
                ),
                OmarchyCompatReply::ok("ok"),
                "shell.setBarWidget:omarchy.clock:fmt:24:{}",
            ),
            (
                req("shell", "enablePlugin", &["omarchy.agents", "{}"]),
                OmarchyCompatReply::ok("ok"),
                "shell.enablePlugin:runeshell.agents:{}",
            ),
            (
                req("shell", "setPluginEnabled", &["omarchy.lock", "false"]),
                OmarchyCompatReply::ok("ok"),
                "shell.setPluginEnabled:runeshell.lock:false",
            ),
            (
                req("shell", "toggleBarTransparency", &[]),
                OmarchyCompatReply::ok("ok"),
                "shell.toggleBarTransparency",
            ),
            (
                req("shell", "listShellConfig", &[]),
                OmarchyCompatReply::ok(r#"{"bar":{}}"#),
                "shell.listShellConfig",
            ),
            (
                req("shell", "debugBarGeometry", &[]),
                OmarchyCompatReply::ok(r#"[{"x":0}]"#),
                "shell.debugBarGeometry",
            ),
            (
                req("shell", "debugBarWidgetSpans", &[]),
                OmarchyCompatReply::ok("0..100"),
                "shell.debugBarWidgetSpans",
            ),
            // lock
            (
                req("lock", "lock", &[]),
                OmarchyCompatReply::ok("ok"),
                "lock.lock",
            ),
            (
                req("lock", "status", &[]),
                OmarchyCompatReply::ok(r#"{"locked":true}"#),
                "lock.status",
            ),
            (
                req("lock", "isLocked", &[]),
                OmarchyCompatReply::ok("true"),
                "lock.isLocked",
            ),
            (
                req("lock", "wake", &[]),
                OmarchyCompatReply::ok("ok"),
                "lock.wake",
            ),
            (
                req("lock", "preview", &[]),
                OmarchyCompatReply::ok("ok"),
                "lock.preview",
            ),
            (
                req("lock", "hidePreview", &[]),
                OmarchyCompatReply::ok("ok"),
                "lock.hidePreview",
            ),
            // idle
            (
                req("idle", "status", &[]),
                OmarchyCompatReply::ok(r#"{"enabled":true}"#),
                "idle.status",
            ),
            (
                req("idle", "enable", &[]),
                OmarchyCompatReply::ok("enabled"),
                "idle.enable",
            ),
            (
                req("idle", "disable", &[]),
                OmarchyCompatReply::ok("disabled"),
                "idle.disable",
            ),
            (
                req("idle", "toggle", &[]),
                OmarchyCompatReply::ok("disabled"),
                "idle.toggle",
            ),
            (
                req("idle", "debug", &[]),
                OmarchyCompatReply::ok(r#"{"debug":true}"#),
                "idle.debug",
            ),
            // background
            (
                req("background", "set", &["/a.png"]),
                OmarchyCompatReply::ok_empty(),
                "background.set:/a.png",
            ),
            (
                req("background", "setInstant", &["/b.png"]),
                OmarchyCompatReply::ok_empty(),
                "background.setInstant:/b.png",
            ),
            (
                req("background", "refresh", &[]),
                OmarchyCompatReply::ok_empty(),
                "background.refresh",
            ),
            (
                req("background", "setSuspended", &["true"]),
                OmarchyCompatReply::ok_empty(),
                "background.setSuspended:true",
            ),
            (
                req("background", "transition", &["/a.png", "/b.png"]),
                OmarchyCompatReply::ok_empty(),
                "background.transition:/a.png:/b.png",
            ),
            (
                req(
                    "background",
                    "themeTransition",
                    &["/a", "/b", "/c", "cb", "sb"],
                ),
                OmarchyCompatReply::ok_empty(),
                "background.themeTransition:/a:/b:/c:cb:sb",
            ),
            (
                req("background", "prepare", &["/c.png"]),
                OmarchyCompatReply::ok_empty(),
                "background.prepare:/c.png",
            ),
            // media
            (
                req("media", "playPause", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.playPause",
            ),
            (
                req("media", "next", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.next",
            ),
            (
                req("media", "previous", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.previous",
            ),
            (
                req("media", "play", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.play",
            ),
            (
                req("media", "pause", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.pause",
            ),
            (
                req("media", "status", &[]),
                OmarchyCompatReply::ok(r#"{"playing":true}"#),
                "media.status",
            ),
            (
                req("media", "sourceSwitch", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.sourceSwitch",
            ),
            (
                req("media", "sourceSwitchPrevious", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.sourceSwitchPrevious",
            ),
            (
                req("media", "sourceNext", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.sourceNext",
            ),
            (
                req("media", "sourcePrevious", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.sourcePrevious",
            ),
            (
                req("media", "ping", &[]),
                OmarchyCompatReply::ok("ok"),
                "media.ping",
            ),
            // notifications
            (
                req("notifications", "ping", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.ping",
            ),
            (
                req("notifications", "isDnd", &[]),
                OmarchyCompatReply::ok("off"),
                "notifications.isDnd",
            ),
            (
                req("notifications", "toggleDnd", &[]),
                OmarchyCompatReply::ok("on"),
                "notifications.toggleDnd",
            ),
            (
                req("notifications", "setDnd", &["on"]),
                OmarchyCompatReply::ok("on"),
                "notifications.setDnd:true",
            ),
            (
                req("notifications", "dismiss", &["Update"]),
                OmarchyCompatReply::ok("ok"),
                "notifications.dismiss:Update",
            ),
            (
                req("notifications", "dismissOne", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.dismissOne",
            ),
            (
                req("notifications", "dismissAll", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.dismissAll",
            ),
            (
                req("notifications", "act", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.act",
            ),
            (
                req("notifications", "invokeLast", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.invokeLast",
            ),
            (
                req("notifications", "invokeAction", &["2"]),
                OmarchyCompatReply::ok("ok"),
                "notifications.invokeAction:2",
            ),
            (
                req("notifications", "keyboard", &[]),
                OmarchyCompatReply::ok("on"),
                "notifications.keyboard",
            ),
            (
                req("notifications", "showHistory", &[]),
                OmarchyCompatReply::ok("ok"),
                "notifications.showHistory",
            ),
            (
                req("notifications", "count", &[]),
                OmarchyCompatReply::ok("3"),
                "notifications.count",
            ),
            (
                req("notifications", "expand", &[]),
                OmarchyCompatReply::ok("expanded"),
                "notifications.expand",
            ),
            (
                req("notifications", "probe", &[]),
                OmarchyCompatReply::ok(r#"{"toasts":3,"doNotDisturb":false}"#),
                "notifications.probe",
            ),
            // nightlight
            (
                req("nightlight", "refresh", &[]),
                OmarchyCompatReply::ok_empty(),
                "nightlight.refresh",
            ),
            (
                req("nightlight", "toggle", &[]),
                OmarchyCompatReply::ok("enabled"),
                "nightlight.toggle",
            ),
            (
                req("nightlight", "enable", &[]),
                OmarchyCompatReply::ok("enabled"),
                "nightlight.enable",
            ),
            (
                req("nightlight", "disable", &[]),
                OmarchyCompatReply::ok("disabled"),
                "nightlight.disable",
            ),
            (
                req("nightlight", "status", &[]),
                OmarchyCompatReply::ok(r#"{"enabled":true,"temperature":4000}"#),
                "nightlight.status",
            ),
            // battery
            (
                req("battery", "refreshPowerProfile", &[]),
                OmarchyCompatReply::ok_empty(),
                "battery.refreshPowerProfile",
            ),
            (
                req("battery", "refreshChargeLimit", &[]),
                OmarchyCompatReply::ok_empty(),
                "battery.refreshChargeLimit",
            ),
            (
                req("battery", "screen", &["off"]),
                OmarchyCompatReply::ok_empty(),
                "battery.screen:false",
            ),
            // osd
            (
                req("osd", "show", &[r#"{"icon":"vol"}"#]),
                OmarchyCompatReply::ok("ok"),
                r#"osd.show:{"icon":"vol"}"#,
            ),
            (
                req("osd", "close", &[]),
                OmarchyCompatReply::ok("ok"),
                "osd.close",
            ),
            (
                req("osd", "state", &[]),
                OmarchyCompatReply::ok("open"),
                "osd.state",
            ),
            (
                req("osd", "ping", &[]),
                OmarchyCompatReply::ok("ok"),
                "osd.ping",
            ),
            // image-selector
            (
                req(
                    "image-selector",
                    "open",
                    &["/dirs", "rows", "sel", "/s", "/d", "1", "1"],
                ),
                OmarchyCompatReply::ok("ok"),
                "image-selector.open:/dirs:rows:sel:/s:/d:1:1",
            ),
            (
                req("image-selector", "preload", &["rows", "sel", "1", "0"]),
                OmarchyCompatReply::ok("ok"),
                "image-selector.preload:rows:sel:1:0",
            ),
            (
                req("image-selector", "cancel", &["/done"]),
                OmarchyCompatReply::ok("ok"),
                "image-selector.cancel:/done",
            ),
            (
                req("image-selector", "ping", &[]),
                OmarchyCompatReply::ok("ok"),
                "image-selector.ping",
            ),
        ];

        for (request, expected_reply, expected_record) in cases {
            let reply = router.dispatch(&request);
            assert_eq!(reply, expected_reply, "reply mismatch for {request:?}");
            assert_eq!(
                router.backend().take_calls(),
                vec![expected_record.to_owned()],
                "recorded call mismatch for {request:?}"
            );
        }
    }

    #[test]
    fn router_handles_dock_and_extension_aliasing_and_unknown_targets() {
        let router = OmarchyCompatRouter::new(RecordingBackend::default());

        // omarchy.dock apps routes to Start Menu `apps` route.
        assert_eq!(
            router.dispatch(&req("omarchy.dock", "apps", &[])),
            OmarchyCompatReply::ok_empty()
        );
        assert_eq!(
            router.backend().take_calls(),
            vec![format!(
                "shell.toggle:omarchy.menu:{START_MENU_APPS_PAYLOAD}"
            )]
        );

        // omarchy.dock refresh is a no-op returning Ok("").
        assert_eq!(
            router.dispatch(&req("omarchy.dock", "refresh", &[])),
            OmarchyCompatReply::ok_empty()
        );
        assert!(router.backend().take_calls().is_empty());

        // Unknown method on omarchy.dock returns Skip.
        assert_eq!(
            router.dispatch(&req("omarchy.dock", "unknownMethod", &[])),
            OmarchyCompatReply::Skip
        );

        // Legacy omarchy.* targets transparently alias to runeshell.*.
        for &(legacy, canonical) in LEGACY_EXTENSION_ALIASES {
            let reply = router.dispatch(&req(legacy, "open", &["arg1"]));
            assert_eq!(reply, OmarchyCompatReply::ok(format!("{canonical}.open")));
            assert_eq!(
                router.backend().take_calls(),
                vec![format!("ext:{canonical}:open:arg1")]
            );
        }

        // First-party omarchy.* bar/menu targets & arbitrary runeshell.*/omarchy.* forward cleanly.
        for target in [
            "omarchy.bar",
            "omarchy.indicators",
            "omarchy.clock",
            "omarchy.workspaces",
            "omarchy.system-update",
            "omarchy.menu",
            "omarchy.weather",
            "runeshell.custom",
        ] {
            let reply = router.dispatch(&req(target, "refresh", &[]));
            assert_eq!(reply, OmarchyCompatReply::ok(format!("{target}.refresh")));
            assert_eq!(
                router.backend().take_calls(),
                vec![format!("ext:{target}:refresh:")]
            );
        }

        // Unknown targets and invalid arities return Skip.
        let skipped_cases = [
            req("nonexistent", "ping", &[]),
            req("omarchy.", "ping", &[]),
            req("runeshell.", "ping", &[]),
            req("shell", "ping", &["unexpected-extra-arg"]),
            req("shell", "unknownMethod", &[]),
            req("shell", "summon", &["omarchy.menu"]),
            req("shell", "toggle", &["omarchy.clipboard"]),
            req("shell", "call", &["omarchy.menu", "ping"]),
            req("shell", "switchBackground", &["/bg.png"]),
            req("shell", "putBarWidget", &["omarchy.clock"]),
            req("shell", "moveBarWidget", &["omarchy.clock"]),
            req("shell", "setBarWidget", &["omarchy.clock", "fmt", "24"]),
            req("shell", "enablePlugin", &["omarchy.agents"]),
            req("lock", "isLocked", &["extra"]),
            req("lock", "hidePreview", &["extra"]),
            req("notifications", "invokeAction", &["not-a-number"]),
            req("notifications", "count", &["extra"]),
            req("image-selector", "open", &["too", "few"]),
            req("image-selector", "cancel", &[]),
        ];
        for skipped in skipped_cases {
            assert_eq!(
                router.dispatch(&skipped),
                OmarchyCompatReply::Skip,
                "expected Skip for {skipped:?}"
            );
        }
    }

    #[test]
    fn default_backend_returns_expected_baseline_values() {
        let router = OmarchyCompatRouter::new(DefaultBackend);
        assert_eq!(
            router.dispatch(&req("shell", "ping", &[])),
            OmarchyCompatReply::ok("ok")
        );
        assert_eq!(
            router.dispatch(&req("shell", "desktopReady", &[])),
            OmarchyCompatReply::ok("true")
        );
        assert_eq!(
            router.dispatch(&req("shell", "call", &["omarchy.menu", "ping", "{}"])),
            OmarchyCompatReply::ok("unknown")
        );
        assert_eq!(
            router.dispatch(&req("shell", "themeIntroBusy", &[])),
            OmarchyCompatReply::ok("ready")
        );
        assert_eq!(
            router.dispatch(&req("shell", "themeIntroStatus", &["tok"])),
            OmarchyCompatReply::ok("ready")
        );
        assert_eq!(
            router.dispatch(&req("shell", "showShutdownCover", &[])),
            OmarchyCompatReply::ok("0")
        );
        assert_eq!(
            router.dispatch(&req("shell", "hideShutdownCover", &[])),
            OmarchyCompatReply::ok_empty()
        );
        assert_eq!(
            router.dispatch(&req("lock", "isLocked", &[])),
            OmarchyCompatReply::ok("false")
        );
        assert_eq!(
            router.dispatch(&req("lock", "status", &[])),
            OmarchyCompatReply::ok(
                r#"{"locked":false,"requested":false,"pending":false,"sessionLocked":false,"secure":false}"#
            )
        );
        assert_eq!(
            router.dispatch(&req("lock", "hidePreview", &[])),
            OmarchyCompatReply::ok("ok")
        );
        assert_eq!(
            router.dispatch(&req("notifications", "count", &[])),
            OmarchyCompatReply::ok("0")
        );
        assert_eq!(
            router.dispatch(&req("notifications", "expand", &[])),
            OmarchyCompatReply::ok("collapsed")
        );
        assert_eq!(
            router.dispatch(&req("notifications", "probe", &[])),
            OmarchyCompatReply::ok(r#"{"toasts":0,"doNotDisturb":false}"#)
        );
        assert_eq!(
            router.dispatch(&req("omarchy.clock", "refresh", &[])),
            OmarchyCompatReply::Skip
        );
    }

    #[test]
    fn router_end_to_end_over_live_unix_socket() {
        use std::time::Duration;

        use runeshell_ipc::{OmarchyCompatClient, OmarchyCompatServer};

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("omarchy-shell-e2e.sock");
        let router = OmarchyCompatRouter::new(RecordingBackend::default());

        let server = OmarchyCompatServer::bind(&sock_path, router.into_handler())
            .expect("bind e2e compat server");

        let timeout = Duration::from_secs(2);
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "shell", "ping", &[], timeout)
                .expect("ping call"),
            OmarchyCompatReply::ok("ok")
        );
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "omarchy.audio", "open", &[], timeout)
                .expect("aliased extension call"),
            OmarchyCompatReply::ok("runeshell.audio.open")
        );
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "omarchy.dock", "refresh", &[], timeout)
                .expect("dock refresh call"),
            OmarchyCompatReply::ok_empty()
        );
        assert_eq!(
            OmarchyCompatClient::call(&sock_path, "unknown.target", "ping", &[], timeout)
                .expect("unknown target call"),
            OmarchyCompatReply::Skip
        );

        drop(server);
        assert!(!sock_path.exists());
    }

    #[test]
    fn notifications_alias_and_short_polkit_target_route_canonically() {
        assert_eq!(
            resolve_canonical_extension_id("omarchy.notifications"),
            "runeshell.notifications"
        );
        assert_eq!(
            legacy_extension_alias("runeshell.notifications"),
            Some("omarchy.notifications")
        );

        let router = OmarchyCompatRouter::new(RecordingBackend::default());
        assert_eq!(
            router.dispatch(&req("omarchy.notifications", "toggle", &[])),
            OmarchyCompatReply::ok("runeshell.notifications.toggle")
        );
        assert_eq!(
            router.dispatch(&req("polkit", "status", &[])),
            OmarchyCompatReply::ok("runeshell.polkit.status")
        );
        assert_eq!(
            router.dispatch(&req("polkit", "cancel", &["req-1"])),
            OmarchyCompatReply::ok("runeshell.polkit.cancel")
        );
    }
}

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mlua::{Lua, Value};
use runeshell_luau::{
    Align, BoxShadowSpec, Capability, ExtensionKind, ExtensionManager, ExtensionManifest,
    ExtensionStatus, HostBridge, HostResult, ImageAnchor, ImageFit, LinearGradientSpec,
    LinearGradientStop, LuauError, ManifestSource, ModalChrome, ModalCtx, ModalKeyPolicy,
    ModalOpenOutcome, ModalPlacement, ModalSpec, MonitorCtx, NodeProps, NodeStyle, NoopHostBridge,
    ServiceDomain, SpringSpec, SurfaceEffectsRole, TransitionSpec, UiCommand, ViewNode,
    register_ui_module,
};
use serde_json::{Value as JsonValue, json};
use tempfile::TempDir;

#[derive(Default)]
struct RecordingHostState {
    ui_commands: Vec<(String, UiCommand)>,
    service_calls: Vec<(String, ServiceDomain, String, JsonValue)>,
}

#[derive(Default)]
struct RecordingHost {
    state: Mutex<RecordingHostState>,
}

impl RecordingHost {
    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.state
            .lock()
            .expect("lock host state")
            .ui_commands
            .clone()
    }

    fn service_calls(&self) -> Vec<(String, ServiceDomain, String, JsonValue)> {
        self.state
            .lock()
            .expect("lock host state")
            .service_calls
            .clone()
    }
}

impl HostBridge for RecordingHost {
    fn theme_tokens(&self) -> HostResult<JsonValue> {
        Ok(json!({ "accent": "#89b4fa", "bg": "#1e1e2e" }))
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<JsonValue> {
        self.state
            .lock()
            .expect("lock host state")
            .ui_commands
            .push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: JsonValue,
    ) -> HostResult<JsonValue> {
        self.state
            .lock()
            .expect("lock host state")
            .service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));
        match (domain, method) {
            (ServiceDomain::Theme, "list") => Ok(json!([
                { "slug": "catppuccin", "name": "Catppuccin", "is_active": true }
            ])),
            (ServiceDomain::Theme, "current") => {
                Ok(json!({ "slug": "catppuccin", "name": "Catppuccin", "is_light": false }))
            }
            (ServiceDomain::Theme, "backgrounds") => {
                Ok(json!([{ "path": "/wallpapers/a.jpg", "theme_slug": "catppuccin" }]))
            }
            (ServiceDomain::Theme, "current_background") => Ok(json!("/wallpapers/a.jpg")),
            (ServiceDomain::Theme, _) => Ok(json!({ "method": method, "params": params })),
            _ => Ok(json!(true)),
        }
    }
}

fn write_ext(root: &Path, dir_name: &str, manifest_toml: &str, script: &str) -> std::path::PathBuf {
    let dir = root.join(dir_name);
    std::fs::create_dir_all(&dir).expect("create ext dir");
    std::fs::write(dir.join("manifest.toml"), manifest_toml).expect("write manifest");
    std::fs::write(dir.join("init.luau"), script).expect("write init.luau");
    dir
}

fn eval_view_node(expr: &str) -> Result<ViewNode, LuauError> {
    let lua = Lua::new();
    let ui = register_ui_module(&lua).expect("register ui");
    lua.globals().set("ui", ui).expect("set global ui");
    let value: Value = lua.load(expr).eval().expect("eval luau expr");
    ViewNode::from_lua_value(&lua, value)
}

// ============================================================================
// 1. Manifest [modal] Parsing, Aliases, Defaults, Validation & Resolution
// ============================================================================

#[test]
fn manifest_parses_full_modal_spec_and_aliases() {
    let toml_src = r#"
id = "omarchy.theme-picker"
name = "Theme Picker"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["theme", "hyprland", "ui", "ipc", "timer"]

[modal]
placement = "center"
width = 1120
height = 560
max_width_fraction = 0.92
max_height_fraction = 0.85
keys = "exclusive"
backdrop_dim = true
dismiss_on_outside_click = true
dismiss_on_escape = false
chrome = "frameless"
preload_on_start = true
commands = ["picker.theme", "theme-picker"]
"#;
    let manifest = ExtensionManifest::from_toml_str(toml_src, Path::new("manifest.toml"))
        .expect("parse valid modal manifest");
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert!(manifest.has_capability(Capability::Theme));
    assert_eq!(Capability::Theme.as_str(), "theme");

    let spec = manifest
        .effective_modal_spec()
        .expect("effective modal spec");
    assert_eq!(spec.placement, ModalPlacement::Center);
    assert_eq!(spec.width, Some(1120.0));
    assert_eq!(spec.height, Some(560.0));
    assert!((spec.max_width_fraction - 0.92).abs() < 1e-6);
    assert!((spec.max_height_fraction - 0.85).abs() < 1e-6);
    assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
    assert!(spec.backdrop_dim);
    assert!(spec.dismiss_on_outside_click);
    assert!(!spec.dismiss_on_escape);
    assert_eq!(spec.chrome, ModalChrome::Frameless);
    assert!(spec.preload_on_start);
    assert_eq!(spec.commands, vec!["picker.theme", "theme-picker"]);

    // Verify all kind aliases and placement/keys/chrome kebab-case variants
    for alias in ["modal", "Modal", "picker", "command_surface"] {
        let src = format!(
            r#"
id = "test.alias"
name = "Alias"
version = "1.0.0"
kinds = ["{alias}"]
[modal]
placement = "bottom-dock"
keys = "on-demand"
chrome = "card"
"#
        );
        let m = ExtensionManifest::from_toml_str(&src, Path::new("manifest.toml"))
            .unwrap_or_else(|e| panic!("alias '{alias}' failed: {e}"));
        assert!(m.has_kind(ExtensionKind::Modal));
        let ms = m.effective_modal_spec().expect("effective modal spec");
        assert_eq!(ms.placement, ModalPlacement::BottomDock);
        assert_eq!(ms.keys, ModalKeyPolicy::OnDemand);
        assert_eq!(ms.chrome, ModalChrome::Card);
        // Omitted fields in [modal] still receive ModalSpec::default() values
        assert!((ms.max_width_fraction - 0.92).abs() < 1e-6);
        assert!((ms.max_height_fraction - 0.85).abs() < 1e-6);
        assert!(ms.backdrop_dim);
        assert!(ms.dismiss_on_outside_click);
        assert!(ms.dismiss_on_escape);
        assert!(!ms.preload_on_start);
    }

    // Verify top-dock, fullscreen, and keys = "none"
    let top_src = r#"
id = "test.top"
name = "Top"
version = "1.0.0"
kinds = ["modal"]
[modal]
placement = "top-dock"
keys = "none"
"#;
    let top = ExtensionManifest::from_toml_str(top_src, Path::new("manifest.toml"))
        .expect("parse top-dock manifest");
    let top_spec = top.effective_modal_spec().expect("top-dock modal spec");
    assert_eq!(top_spec.placement, ModalPlacement::TopDock);
    assert_eq!(top_spec.keys, ModalKeyPolicy::None);

    let full_src = r#"
id = "test.full"
name = "Full"
version = "1.0.0"
kinds = ["modal"]
[modal]
placement = "fullscreen"
"#;
    let full = ExtensionManifest::from_toml_str(full_src, Path::new("manifest.toml"))
        .expect("parse fullscreen manifest");
    assert_eq!(
        full.effective_modal_spec()
            .expect("fullscreen modal spec")
            .placement,
        ModalPlacement::Fullscreen
    );
}

#[test]
fn manifest_effective_modal_spec_defaults_when_omitted_and_none_for_non_modal() {
    let modal_without_table = r#"
id = "test.default-modal"
name = "Default Modal"
version = "1.0.0"
kinds = ["modal"]
"#;
    let m = ExtensionManifest::from_toml_str(modal_without_table, Path::new("m.toml"))
        .expect("parse default modal manifest");
    assert!(m.modal.is_none());
    assert_eq!(m.effective_modal_spec(), Some(ModalSpec::default()));

    let bar_only = r#"
id = "test.bar"
name = "Bar Only"
version = "1.0.0"
kinds = ["bar-widget"]
"#;
    let b = ExtensionManifest::from_toml_str(bar_only, Path::new("b.toml"))
        .expect("parse bar-only manifest");
    assert_eq!(b.effective_modal_spec(), None);
}

#[test]
fn manifest_rejects_invalid_modal_spec_fields() {
    let cases = [
        ("max_width_fraction = 0.0", "max_width_fraction"),
        ("max_width_fraction = -0.1", "max_width_fraction"),
        ("max_width_fraction = 1.1", "max_width_fraction"),
        ("max_width_fraction = nan", "max_width_fraction"),
        ("max_width_fraction = inf", "max_width_fraction"),
        ("max_height_fraction = 0.0", "max_height_fraction"),
        ("max_height_fraction = 1.5", "max_height_fraction"),
        ("max_height_fraction = nan", "max_height_fraction"),
        ("width = 0.0", "width"),
        ("width = -100.0", "width"),
        ("width = nan", "width"),
        ("height = 0.0", "height"),
        ("height = inf", "height"),
        (r#"commands = [""]"#, "command alias"),
        (r#"commands = ["   "]"#, "command alias"),
        (r#"commands = ["picker theme"]"#, "command alias"),
        (r#"commands = ["dup", "dup"]"#, "duplicate modal command"),
    ];

    for (line, expected_substr) in cases {
        let src = format!(
            r#"
id = "test.invalid"
name = "Invalid"
version = "1.0.0"
kinds = ["modal"]
[modal]
{line}
"#
        );
        let err = ExtensionManifest::from_toml_str(&src, Path::new("manifest.toml"))
            .expect_err(&format!("expected failure for '{line}'"));
        assert!(
            err.to_string().contains(expected_substr),
            "error for '{line}' did not contain '{expected_substr}': {err}"
        );
    }
}

#[test]
fn manager_resolves_modal_commands_and_enforces_cross_extension_uniqueness() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(NoopHostBridge);

    let ext1_dir = write_ext(
        tmp.path(),
        "ext1",
        r#"
id = "omarchy.theme-picker"
name = "Theme Picker"
version = "1.0.0"
kinds = ["modal"]
[modal]
commands = ["picker.theme", "theme-picker"]
"#,
        "return {}",
    );
    let ext2_dir = write_ext(
        tmp.path(),
        "ext2",
        r#"
id = "omarchy.bg-picker"
name = "BG Picker"
version = "1.0.0"
kinds = ["modal"]
[modal]
commands = ["picker.bg", "bg-picker"]
"#,
        "return {}",
    );
    let colliding_dir = write_ext(
        tmp.path(),
        "ext3",
        r#"
id = "user.duplicate-picker"
name = "Dup"
version = "1.0.0"
kinds = ["modal"]
[modal]
commands = ["picker.theme"]
"#,
        "return {}",
    );
    let bar_dir = write_ext(
        tmp.path(),
        "bar",
        r#"
id = "omarchy.clock"
name = "Clock"
version = "1.0.0"
kinds = ["bar-widget"]
"#,
        "return {}",
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&ext1_dir, ManifestSource::Bundled)
        .expect("load ext1");
    mgr.load_extension_dir(&ext2_dir, ManifestSource::Bundled)
        .expect("load ext2");
    mgr.load_extension_dir(&bar_dir, ManifestSource::Bundled)
        .expect("load bar");

    // Direct ID & command alias resolution
    assert_eq!(
        mgr.resolve_modal_id("omarchy.theme-picker").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("theme-picker").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("picker.bg").as_deref(),
        Some("omarchy.bg-picker")
    );
    // Bar-only extension is NOT resolved as a modal
    assert_eq!(mgr.resolve_modal_id("omarchy.clock"), None);
    assert_eq!(mgr.resolve_modal_id("unknown"), None);
    assert_eq!(mgr.resolve_modal_id("   "), None);

    assert!(mgr.modal_spec("omarchy.theme-picker").is_some());
    assert!(mgr.modal_spec("omarchy.clock").is_none());

    // Duplicate command across different extension IDs is rejected
    let err = mgr
        .load_extension_dir(&colliding_dir, ManifestSource::User)
        .expect_err("duplicate command across extensions must fail");
    assert!(err.to_string().contains("already registered"));

    // Reloading the SAME extension with its own commands still succeeds
    mgr.load_extension_dir(&ext1_dir, ManifestSource::User)
        .expect("replacing same ext_id with same commands should succeed");
}

// ============================================================================
// 2. ViewNode Motion, Transform, Visual & Image Lowering + Guards
// ============================================================================

#[test]
fn lowers_all_motion_transform_visual_and_image_fields() {
    let node = eval_view_node(
        r##"
        return ui.box({
            key = "hero-card",
            x = 120,
            y = 40,
            translate_x = -240.5,
            translate_y = 10,
            scale = 0.84,
            rotate_deg = -4.5,
            origin = { 0.5, 0.25 },
            press_scale = 0.96,
            motion = { duration = 0.34, bounce = 2.5 },
            transition = {
                opacity = 0,
                scale = 0.92,
                offset_x = 0,
                offset_y = 18,
                blur = 6,
                enter_spring = "pop",
                exit_spring = { duration = 0.18, bounce = -2.0 },
                enter_in_instant = true,
            },
            matched_id = "carousel-active-dot",
            matched_in_place = true,
            enter_delay = 0.05,
            clip_fade = { 96, 0, 96, 0 },
            backdrop_blur = 14,
            gradient = {
                angle_deg = 135,
                stops = {
                    { pos = 0.0, color = "#1e1e2e" },
                    { pos = 1.0, color = "#313244" },
                },
            },
            shadow = {
                { x = 0, y = 12, blur = 32, spread = 2, color = "#00000088", inset = false },
                { x = 0, y = 1, blur = 0, spread = 0, color = "#ffffff22", inset = true },
            },
            surface_effects = "card",
            hover_bg = "#45475a",
            hover_border = "#89b4fa",
            raise = true,
            cache = true,
            z_index = 100,
            children = {
                ui.image({
                    key = "thumb",
                    source = "/wallpapers/forest.jpg",
                    width = 560,
                    height = 315,
                    fit = "cover",
                    decode_width = 768,
                    decode_height = 432,
                    placeholder_bg = "#1e1e2e",
                    anchor = "top-left",
                }),
                ui.image({
                    key = "thumb-default",
                    source = "/wallpapers/plain.jpg",
                }),
                ui.image({
                    key = "thumb-pair",
                    source = "/wallpapers/pair.jpg",
                    anchor = { "end", "start" },
                }),
            },
        })
        "##,
    )
    .expect("lower full motion/visual/image node");

    let ViewNode::Box { props, children } = &node else {
        panic!("expected ViewNode::Box");
    };
    let s = &props.style;
    assert_eq!(s.x, Some(120.0));
    assert_eq!(s.y, Some(40.0));
    assert_eq!(s.translate_x, Some(-240.5));
    assert_eq!(s.translate_y, Some(10.0));
    assert_eq!(s.scale, Some(0.84));
    assert_eq!(s.rotate_deg, Some(-4.5));
    assert_eq!(s.origin, Some([0.5, 0.25]));
    assert_eq!(s.press_scale, Some(0.96));
    assert_eq!(
        s.motion,
        Some(SpringSpec::Custom {
            duration: 0.34,
            bounce: 1.0, // clamped from 2.5
        })
    );
    assert_eq!(
        s.transition,
        Some(TransitionSpec {
            opacity: Some(0.0),
            scale: Some(0.92),
            offset_x: Some(0.0),
            offset_y: Some(18.0),
            blur: Some(6.0),
            enter_spring: Some(SpringSpec::Preset("pop".to_owned())),
            exit_spring: Some(SpringSpec::Custom {
                duration: 0.18,
                bounce: -1.0, // clamped from -2.0
            }),
            enter_in_instant: true,
        })
    );
    assert_eq!(s.matched_id.as_deref(), Some("carousel-active-dot"));
    assert!(s.matched_in_place);
    assert_eq!(s.enter_delay, Some(0.05));
    assert_eq!(s.clip_fade, Some([96.0, 0.0, 96.0, 0.0]));
    assert_eq!(s.backdrop_blur, Some(14.0));
    assert_eq!(
        s.gradient,
        Some(LinearGradientSpec {
            angle_deg: 135.0,
            stops: vec![
                LinearGradientStop {
                    pos: 0.0,
                    color: "#1e1e2e".to_owned(),
                },
                LinearGradientStop {
                    pos: 1.0,
                    color: "#313244".to_owned(),
                },
            ],
        })
    );
    assert_eq!(
        s.shadow,
        Some(vec![
            BoxShadowSpec {
                x: 0.0,
                y: 12.0,
                blur: 32.0,
                spread: 2.0,
                color: "#00000088".to_owned(),
                inset: false,
            },
            BoxShadowSpec {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: "#ffffff22".to_owned(),
                inset: true,
            },
        ])
    );
    assert_eq!(s.surface_effects, Some(SurfaceEffectsRole::Card));
    assert_eq!(s.hover_bg.as_deref(), Some("#45475a"));
    assert_eq!(s.hover_border.as_deref(), Some("#89b4fa"));
    assert!(s.raise);
    assert!(s.cache);
    assert_eq!(s.z_index, Some(100));

    assert_eq!(children.len(), 3);
    match &children[0] {
        ViewNode::Image {
            source,
            width,
            height,
            fit,
            decode_width,
            decode_height,
            placeholder_bg,
            anchor,
            ..
        } => {
            assert_eq!(source, "/wallpapers/forest.jpg");
            assert_eq!(*width, Some(560.0));
            assert_eq!(*height, Some(315.0));
            assert_eq!(*fit, ImageFit::Cover);
            assert_eq!(*decode_width, Some(768.0));
            assert_eq!(*decode_height, Some(432.0));
            assert_eq!(placeholder_bg.as_deref(), Some("#1e1e2e"));
            assert_eq!(*anchor, Some(ImageAnchor::TopLeft));
            assert_eq!(anchor.expect("anchor").as_factors(), (0.0, 0.0));
        }
        other => panic!("expected Image, got {other:?}"),
    }
    match &children[1] {
        ViewNode::Image {
            decode_width,
            decode_height,
            placeholder_bg,
            anchor,
            ..
        } => {
            assert_eq!(*decode_width, None);
            assert_eq!(*decode_height, None);
            assert_eq!(*placeholder_bg, None);
            assert_eq!(*anchor, None);
        }
        other => panic!("expected Image, got {other:?}"),
    }
    match &children[2] {
        ViewNode::Image { anchor, .. } => {
            assert_eq!(*anchor, Some(ImageAnchor::TopRight));
            assert_eq!(anchor.expect("anchor").as_factors(), (1.0, 0.0));
        }
        other => panic!("expected Image, got {other:?}"),
    }

    // Full JSON roundtrip preserves all new fields
    let serialized = serde_json::to_string(&node).expect("serialize ViewNode");
    let roundtripped: ViewNode = serde_json::from_str(&serialized).expect("deserialize ViewNode");
    assert_eq!(roundtripped, node);

    // Backwards-compatible legacy JSON without new fields deserializes cleanly
    let legacy_json = json!({
        "node": "image",
        "props": { "style": { "width": 64.0, "align": "center" } },
        "source": "legacy.png"
    });
    let legacy: ViewNode = serde_json::from_value(legacy_json).expect("deserialize legacy image");
    assert_eq!(
        legacy,
        ViewNode::Image {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(64.0),
                    align: Some(Align::Center),
                    ..NodeStyle::default()
                },
                ..Default::default()
            },
            source: "legacy.png".to_owned(),
            width: None,
            height: None,
            symbolic_tint: false,
            fit: ImageFit::Contain,
            decode_width: None,
            decode_height: None,
            placeholder_bg: None,
            anchor: None,
        }
    );
}

#[test]
fn lowers_all_spring_presets_and_shorthand_forms() {
    for preset in [
        "instant", "snap", "settle", "reflow", "glide", "morph", "pop", "drift", "none",
    ] {
        let node = eval_view_node(&format!(r#"return ui.box({{ motion = "{preset}" }})"#))
            .unwrap_or_else(|e| panic!("preset '{preset}' failed: {e}"));
        let ViewNode::Box { props, .. } = node else {
            panic!("expected Box");
        };
        assert_eq!(props.style.motion, Some(SpringSpec::Preset(preset.into())));
    }

    // Single shadow table shorthand + named origin + named clip_fade + nested style table
    let node = eval_view_node(
        r##"
        return ui.box({
            style = {
                origin = { x = 0.2, y = 0.8 },
                clip_fade = { left = 32, right = 48 },
                shadow = { y = 6, blur = 18, color = "#00000055" },
                surface_effects = "panel",
            },
        })
        "##,
    )
    .expect("lower shorthands");
    let ViewNode::Box { props, .. } = node else {
        panic!("expected Box");
    };
    assert_eq!(props.style.origin, Some([0.2, 0.8]));
    assert_eq!(props.style.clip_fade, Some([32.0, 0.0, 48.0, 0.0]));
    assert_eq!(props.style.surface_effects, Some(SurfaceEffectsRole::Panel));
    assert_eq!(
        props.style.shadow,
        Some(vec![BoxShadowSpec {
            x: 0.0,
            y: 6.0,
            blur: 18.0,
            spread: 0.0,
            color: "#00000055".to_owned(),
            inset: false,
        }])
    );
}

#[test]
fn view_node_lowering_rejects_nan_inf_and_invalid_values() {
    let invalid_exprs = [
        r#"return ui.box({ motion = "turbo" })"#,
        r#"return ui.box({ motion = { duration = -0.1 } })"#,
        r#"return ui.box({ motion = { duration = 0/0 } })"#,
        r#"return ui.box({ motion = { duration = 1/0 } })"#,
        r#"return ui.box({ motion = { duration = 0.3, bounce = 0/0 } })"#,
        r#"return ui.box({ scale = 0/0 })"#,
        r#"return ui.box({ x = 1/0 })"#,
        r#"return ui.box({ translate_x = -1/0 })"#,
        r#"return ui.box({ rotate_deg = 0/0 })"#,
        r#"return ui.box({ origin = { 0/0, 0.5 } })"#,
        r#"return ui.box({ press_scale = -0.2 })"#,
        r#"return ui.box({ enter_delay = -0.01 })"#,
        r#"return ui.box({ backdrop_blur = -1 })"#,
        r#"return ui.box({ clip_fade = { 10, 20 } })"#,
        r#"return ui.box({ clip_fade = { -4, 0, 0, 0 } })"#,
        r#"return ui.box({ transition = { blur = -2 } })"#,
        r#"return ui.box({ transition = { opacity = 0/0 } })"#,
        r##"return ui.box({ gradient = { stops = {} } })"##,
        r##"return ui.box({ gradient = { stops = { { pos = 1.5, color = "#fff" } } } })"##,
        r##"return ui.box({ gradient = { angle_deg = 0/0, stops = { { pos = 0, color = "#fff" } } } })"##,
        r##"return ui.box({ shadow = { blur = -1, color = "#000" } })"##,
        r#"return ui.box({ shadow = { y = 8, blur = 16 } })"#,
        r#"return ui.box({ shadow = { blur = -1 } })"#,
        r#"return ui.box({ shadow = { x = 2 } })"#,
        r#"return ui.box({ shadow = { inset = true } })"#,
        r#"return ui.box({ surface_effects = "frosted" })"#,
        r#"return ui.image({ source = "a.png", decode_width = 0 })"#,
        r#"return ui.image({ source = "a.png", decode_height = -10 })"#,
        r#"return ui.image({ source = "a.png", decode_width = 0/0 })"#,
        r#"return ui.image({ source = "a.png", anchor = "diagonal" })"#,
        r#"return ui.image({ source = "a.png", anchor = { "center" } })"#,
    ];

    for expr in invalid_exprs {
        let res = eval_view_node(expr);
        assert!(
            matches!(res, Err(LuauError::ViewNodeLowering { .. })),
            "expected ViewNodeLowering error for `{expr}`, got {res:?}"
        );
    }
}

#[test]
fn view_node_lowering_uses_raw_get_without_firing_metatable_traps() {
    let lua = Lua::new();
    let val: Value = lua
        .load(
            r#"
            local t = {
                __node = "box",
                scale = 0.9,
                motion = "snap",
            }
            setmetatable(t, {
                __index = function(_, key)
                    error("metatable __index trap triggered for " .. tostring(key))
                end,
            })
            return t
            "#,
        )
        .eval()
        .expect("eval table with trap metatable");

    let lowered = ViewNode::from_lua_value(&lua, val).expect("raw_get should bypass __index trap");
    let ViewNode::Box { props, .. } = lowered else {
        panic!("expected Box");
    };
    assert_eq!(props.style.scale, Some(0.9));
    assert_eq!(props.style.motion, Some(SpringSpec::Preset("snap".into())));
}

// ============================================================================
// 3. Capability::Theme Gating & shell.theme.* / shell.ui.*_modal APIs
// ============================================================================

#[test]
fn theme_capability_gates_service_methods_while_preserving_tokens_and_on_change() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(RecordingHost::default());

    let denied_dir = write_ext(
        tmp.path(),
        "no-theme-cap",
        r#"
id = "test.no-theme"
name = "No Theme Cap"
version = "1.0.0"
kinds = ["bar-widget"]
capabilities = []
"#,
        r##"
local M = {}
function M.init()
    -- Backwards-compatible ungated methods still work without Capability::Theme
    local tokens = shell.theme.tokens()
    assert(tokens.accent == "#89b4fa", "tokens() must remain ungated")
    shell.theme.on_change()

    local methods = {
        function() return shell.theme.list() end,
        function() return shell.theme.current() end,
        function() return shell.theme.backgrounds({ all_themes = true }) end,
        function() return shell.theme.current_background() end,
        function() return shell.theme.apply("nord") end,
        function() return shell.theme.preview_colors("nord") end,
        function() return shell.theme.set_background("/a.jpg") end,
        function() return shell.theme.next_background() end,
        function() return shell.theme.remove("custom") end,
        function() return shell.theme.install_prompt() end,
        function() return shell.theme.prefetch_thumbnails({ "/a.jpg" }, 768) end,
        function() return shell.theme.call("list") end,
    }
    for i, fn_call in ipairs(methods) do
        local ok, err = pcall(fn_call)
        assert(not ok, "method #" .. tostring(i) .. " must require Capability::Theme")
        assert(string.find(tostring(err), "capability denied", 1, true), "unexpected error: " .. tostring(err))
    end
    return { checked = true }
end
return M
"##,
    );

    let allowed_dir = write_ext(
        tmp.path(),
        "with-theme-cap",
        r#"
id = "test.with-theme"
name = "With Theme Cap"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["theme", "ui"]
"#,
        r#"
local M = {}
function M.init()
    local themes = shell.theme.list()
    assert(#themes == 1 and themes[1].slug == "catppuccin")
    local cur = shell.theme.current()
    assert(cur.slug == "catppuccin")
    local bgs = shell.theme.backgrounds({ theme = "catppuccin", all_themes = false })
    assert(#bgs == 1 and bgs[1].path == "/wallpapers/a.jpg")
    local cur_bg = shell.theme.current_background()
    assert(cur_bg == "/wallpapers/a.jpg")

    shell.theme.apply("everforest")
    shell.theme.preview_colors("gruvbox")
    shell.theme.preview_colors(nil)
    shell.theme.set_background("/wallpapers/b.jpg")
    shell.theme.next_background()
    shell.theme.remove("my-theme")
    shell.theme.install_prompt()
    shell.theme.prefetch_thumbnails({ "/wallpapers/a.jpg", "/wallpapers/b.jpg" }, 768)

    shell.ui.open_modal("omarchy.theme-picker", { filter = "cat" }, "DP-1")
    shell.ui.toggle_modal("omarchy.bg-picker", { all_themes = true })
    shell.ui.close_modal("omarchy.theme-picker", "apply")
    shell.ui.close_modal()
    return {}
end
return M
"#,
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&denied_dir, ManifestSource::User)
        .expect("denied_dir assertions should pass");
    mgr.load_extension_dir(&allowed_dir, ManifestSource::User)
        .expect("allowed_dir assertions should pass");

    let calls = host.service_calls();
    let expected_methods = [
        "list",
        "current",
        "backgrounds",
        "current_background",
        "apply",
        "preview_colors",
        "preview_colors",
        "set_background",
        "next_background",
        "remove",
        "install_prompt",
        "prefetch_thumbnails",
    ];
    assert_eq!(calls.len(), expected_methods.len());
    for (call, expected_method) in calls.iter().zip(expected_methods.iter()) {
        assert_eq!(call.0, "test.with-theme");
        assert_eq!(call.1, ServiceDomain::Theme);
        assert_eq!(call.2, *expected_method);
    }
    assert_eq!(calls[4].3, json!("everforest"));
    assert_eq!(calls[5].3, json!("gruvbox"));
    assert_eq!(calls[6].3, JsonValue::Null);
    assert_eq!(
        calls[11].3,
        json!([["/wallpapers/a.jpg", "/wallpapers/b.jpg"], 768])
    );

    let ui_cmds = host.ui_commands();
    assert_eq!(
        ui_cmds,
        vec![
            (
                "test.with-theme".to_owned(),
                UiCommand::OpenModal {
                    modal_id: "omarchy.theme-picker".to_owned(),
                    args: json!({ "filter": "cat" }),
                    monitor: Some("DP-1".to_owned()),
                },
            ),
            (
                "test.with-theme".to_owned(),
                UiCommand::ToggleModal {
                    modal_id: "omarchy.bg-picker".to_owned(),
                    args: json!({ "all_themes": true }),
                    monitor: None,
                },
            ),
            (
                "test.with-theme".to_owned(),
                UiCommand::CloseModal {
                    modal_id: Some("omarchy.theme-picker".to_owned()),
                    reason: Some("apply".to_owned()),
                },
            ),
            (
                "test.with-theme".to_owned(),
                UiCommand::CloseModal {
                    modal_id: None,
                    reason: None,
                },
            ),
        ]
    );
}

#[test]
fn ui_modal_commands_require_ui_capability() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(RecordingHost::default());

    let dir = write_ext(
        tmp.path(),
        "no-ui-cap",
        r#"
id = "test.no-ui"
name = "No UI"
version = "1.0.0"
kinds = ["modal"]
capabilities = []
"#,
        r#"
local M = {}
function M.init()
    for _, call_fn in ipairs({
        function() shell.ui.open_modal("a") end,
        function() shell.ui.toggle_modal("a") end,
        function() shell.ui.close_modal("a") end,
    }) do
        local ok, err = pcall(call_fn)
        assert(not ok, "modal UI command must require Capability::Ui")
        assert(string.find(tostring(err), "capability denied", 1, true))
    end
    return {}
end
return M
"#,
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&dir, ManifestSource::User)
        .expect("capability checks should pass");
    assert!(host.ui_commands().is_empty());
}

// ============================================================================
// 4. Full Modal Lifecycle: on_open (normal & cancel) -> render_modal -> on_key -> on_close
// ============================================================================

#[test]
fn full_modal_lifecycle_normal_cancel_keys_and_close() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(NoopHostBridge);

    let dir = write_ext(
        tmp.path(),
        "picker-modal",
        r#"
id = "omarchy.test-picker"
name = "Test Picker"
version = "1.0.0"
kinds = ["modal"]
[modal]
commands = ["picker.test"]
dismiss_on_escape = false
"#,
        r#"
local M = {}

function M.init()
    return {
        selected = 0,
        filter = "",
        last_close_reason = nil,
        open_gen = 0,
        is_light = false,
        corner_radius = 0,
    }
end

function M.on_open(state, args, ctx)
    if args and args.forbid then
        return { cancel = true, notify = "No items available" }
    end
    if args and args.forbid_bool then
        return false
    end
    state.filter = (args and args.filter) or ""
    state.selected = 0
    state.open_gen = ctx.open_generation
    state.is_light = ctx.is_light
    state.corner_radius = ctx.corner_radius
    return { cancel = false }
end

function M.render_modal(state, ctx)
    return ui.text(string.format(
        "gen=%d sel=%d filter=%s light=%s r=%d close=%s mon=%s",
        state.open_gen,
        state.selected,
        state.filter,
        tostring(state.is_light),
        math.floor(state.corner_radius),
        tostring(state.last_close_reason or "none"),
        ctx.monitor_name
    ))
end

function M.on_key(state, ev)
    if ev.key == "Right" then
        state.selected += 1
        return true
    elseif ev.key == "Left" then
        state.selected -= 1
        return true
    end
    return false
end

function M.on_close(state, reason)
    state.last_close_reason = reason
end

return M
"#,
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&dir, ManifestSource::Bundled)
        .expect("load picker modal");

    let ext_id = mgr
        .resolve_modal_id("picker.test")
        .expect("resolve picker.test");
    assert_eq!(ext_id, "omarchy.test-picker");

    let base_ctx = ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 2560,
        monitor_height: 1440,
        scale: 1.5,
        font_scale: 1.1,
        corner_radius: 14.0,
        reduce_motion: false,
        is_light: true,
        open_generation: 3,
        args: json!({ "filter": "ever" }),
    };

    // 1. Cancelled open with table outcome
    let cancelled = mgr
        .on_modal_open(&ext_id, json!({ "forbid": true }), &base_ctx)
        .expect("cancel outcome");
    assert_eq!(
        cancelled,
        ModalOpenOutcome {
            cancel: true,
            notify: Some("No items available".to_owned()),
        }
    );

    // 2. Cancelled open with boolean `false` shorthand
    let cancelled_bool = mgr
        .on_modal_open(&ext_id, json!({ "forbid_bool": true }), &base_ctx)
        .expect("bool cancel outcome");
    assert_eq!(
        cancelled_bool,
        ModalOpenOutcome {
            cancel: true,
            notify: None,
        }
    );

    // 3. Normal open
    let opened = mgr
        .on_modal_open(&ext_id, json!({ "filter": "ever" }), &base_ctx)
        .expect("normal open outcome");
    assert_eq!(opened, ModalOpenOutcome::default());

    // 4. Initial render_modal
    let node1 = mgr.render_modal(&ext_id, &base_ctx).expect("render modal");
    match node1 {
        ViewNode::Text { text, .. } => {
            assert_eq!(
                text,
                "gen=3 sel=0 filter=ever light=true r=14 close=none mon=DP-1"
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(
        mgr.extension_diagnostics(&ext_id)
            .expect("diagnostics")
            .modal_renders,
        1
    );

    // 5. Key events: Right consumed -> true, Escape unhandled -> false
    assert!(mgr.on_modal_key(
        &ext_id,
        json!({ "key": "Right", "text": null, "shift": false, "ctrl": false, "alt": false, "super": false, "repeat": false })
    ));
    assert!(!mgr.on_modal_key(
        &ext_id,
        json!({ "key": "Escape", "text": null, "shift": false, "ctrl": false, "alt": false, "super": false, "repeat": false })
    ));

    // 6. Close and verify state updated on next render
    mgr.on_modal_close(&ext_id, "escape");
    let node2 = mgr
        .render_modal(&ext_id, &base_ctx)
        .expect("render modal 2");
    match node2 {
        ViewNode::Text { text, .. } => {
            assert_eq!(
                text,
                "gen=3 sel=1 filter=ever light=true r=14 close=escape mon=DP-1"
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(
        mgr.extension_diagnostics(&ext_id)
            .expect("diagnostics")
            .modal_renders,
        2
    );

    // 7. Disabled extension does not open, render, or consume keys
    mgr.set_enabled(&ext_id, false).expect("disable extension");
    assert_eq!(mgr.on_modal_open(&ext_id, JsonValue::Null, &base_ctx), None);
    assert_eq!(mgr.render_modal(&ext_id, &base_ctx), None);
    assert!(!mgr.on_modal_key(&ext_id, json!({ "key": "Right" })));
}

#[test]
fn modal_with_omitted_optional_hooks_and_error_isolation() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(NoopHostBridge);

    let minimal_dir = write_ext(
        tmp.path(),
        "minimal-modal",
        r#"
id = "test.minimal-modal"
name = "Minimal Modal"
version = "1.0.0"
kinds = ["modal"]
"#,
        r#"
local M = {}
function M.render_modal()
    return ui.text("minimal")
end
return M
"#,
    );

    let broken_dir = write_ext(
        tmp.path(),
        "broken-modal",
        r#"
id = "test.broken-modal"
name = "Broken Modal"
version = "1.0.0"
kinds = ["modal"]
"#,
        r#"
local M = {}
function M.on_key()
    error("boom in on_key")
end
function M.render_modal()
    return ui.text("ok")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&minimal_dir, ManifestSource::User)
        .expect("load minimal modal");
    mgr.load_extension_dir(&broken_dir, ManifestSource::User)
        .expect("load broken modal");

    let ctx = ModalCtx::default();

    // Missing on_open/on_key/on_close behave cleanly
    assert_eq!(
        mgr.on_modal_open("test.minimal-modal", JsonValue::Null, &ctx),
        Some(ModalOpenOutcome::default())
    );
    assert!(!mgr.on_modal_key("test.minimal-modal", json!({ "key": "Enter" })));
    mgr.on_modal_close("test.minimal-modal", "outside-click");
    assert!(matches!(
        mgr.render_modal("test.minimal-modal", &ctx),
        Some(ViewNode::Text { ref text, .. }) if text == "minimal"
    ));

    // Error in broken modal's on_key isolates it without harming minimal modal
    assert!(!mgr.on_modal_key("test.broken-modal", json!({ "key": "Enter" })));
    assert!(matches!(
        mgr.extension_status("test.broken-modal"),
        Some(ExtensionStatus::Error { .. })
    ));
    assert_eq!(
        mgr.on_modal_open("test.broken-modal", JsonValue::Null, &ctx),
        None
    );
    assert!(matches!(
        mgr.render_modal("test.broken-modal", &ctx),
        Some(ViewNode::BarIconButton { .. }) // error_badge
    ));
    assert_eq!(
        mgr.extension_status("test.minimal-modal"),
        Some(&ExtensionStatus::Active)
    );
}

#[test]
fn runeshell_d_luau_type_definitions_parse_cleanly() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let d_luau_path = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("types/runeshell.d.luau");
    let raw = std::fs::read_to_string(&d_luau_path).expect("read types/runeshell.d.luau");

    // Verify all key new type definitions are documented
    for expected in [
        "export type SpringSpec",
        "export type TransitionSpec",
        "export type BoxShadowSpec",
        "export type LinearGradientSpec",
        "export type ImageOpts",
        "export type ModalCtx",
        "export type ModalKeyEvent",
        "open_modal:",
        "toggle_modal:",
        "close_modal:",
        "prefetch_thumbnails:",
        "preview_colors:",
    ] {
        assert!(
            raw.contains(expected),
            "types/runeshell.d.luau missing `{expected}`"
        );
    }

    // Strip ambient `declare` statements (supported only by luau-analyze, not the runtime parser)
    // and compile all `export type` declarations through mlua's Luau compiler.
    let without_declares: String = raw
        .lines()
        .filter(|line| !line.trim_start().starts_with("declare "))
        .collect::<Vec<_>>()
        .join("\n");
    let lua = Lua::new();
    lua.load(&without_declares)
        .set_name("@types/runeshell.d.luau")
        .exec()
        .expect("types/runeshell.d.luau export types must parse cleanly in Luau");
}

#[test]
fn non_modal_extensions_are_rejected_by_all_modal_lifecycle_methods() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(NoopHostBridge);

    let active_bar_dir = write_ext(
        tmp.path(),
        "bar-with-modal-hooks",
        r#"
id = "test.bar-only"
name = "Bar Only"
version = "1.0.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init()
    return { touched = false }
end
function M.render_bar(state)
    return ui.text(state.touched and "touched" or "clean")
end
function M.on_open(state)
    state.touched = true
    return { cancel = false }
end
function M.render_modal(state)
    state.touched = true
    return ui.text("should-never-render")
end
function M.on_key(state)
    state.touched = true
    return true
end
function M.on_close(state)
    state.touched = true
end
return M
"#,
    );

    let faulted_bar_dir = write_ext(
        tmp.path(),
        "faulted-bar",
        r#"
id = "test.faulted-bar"
name = "Faulted Bar"
version = "1.0.0"
kinds = ["bar-widget"]
"#,
        r#"
local M = {}
function M.init()
    error("init failure")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(&active_bar_dir, ManifestSource::User)
        .expect("load active bar-only extension");
    let _ = mgr.load_extension_dir(&faulted_bar_dir, ManifestSource::User);
    assert!(matches!(
        mgr.extension_status("test.faulted-bar"),
        Some(ExtensionStatus::Error { .. })
    ));

    // Populate bar render cache so we can verify modal calls do not invalidate bar_cache.
    let mon_ctx = MonitorCtx::default();
    assert!(matches!(
        mgr.render_bar("test.bar-only", &mon_ctx),
        Some(ViewNode::Text { ref text, .. }) if text == "clean"
    ));

    let modal_ctx = ModalCtx::default();
    assert_eq!(
        mgr.on_modal_open("test.bar-only", JsonValue::Null, &modal_ctx),
        None
    );
    assert_eq!(mgr.render_modal("test.bar-only", &modal_ctx), None);
    assert!(!mgr.on_modal_key("test.bar-only", json!({ "key": "Enter" })));
    mgr.on_modal_close("test.bar-only", "escape");

    // Faulted non-modal extension must also return None (not an error_badge) from render_modal.
    assert_eq!(
        mgr.on_modal_open("test.faulted-bar", JsonValue::Null, &modal_ctx),
        None
    );
    assert_eq!(mgr.render_modal("test.faulted-bar", &modal_ctx), None);
    assert!(!mgr.on_modal_key("test.faulted-bar", json!({ "key": "Enter" })));
    mgr.on_modal_close("test.faulted-bar", "escape");

    // Verify modal_renders was never incremented and bar cache remained warm (cache hit!).
    assert!(matches!(
        mgr.render_bar("test.bar-only", &mon_ctx),
        Some(ViewNode::Text { ref text, .. }) if text == "clean"
    ));
    let diag = mgr
        .extension_diagnostics("test.bar-only")
        .expect("bar diagnostics");
    assert_eq!(diag.modal_renders, 0);
    assert_eq!(diag.bar_renders, 1);
    assert_eq!(diag.bar_cache_hits, 1);
}

#[test]
fn reload_extension_on_modal_with_commands_does_not_self_collide() {
    let tmp = TempDir::new().expect("create tempdir");
    let bundled = tmp.path().join("bundled");
    let host = Arc::new(NoopHostBridge);

    write_ext(
        &bundled,
        "theme-picker",
        r#"
id = "omarchy.theme-picker"
name = "Theme Picker"
version = "1.0.0"
kinds = ["modal"]
[modal]
commands = ["picker.theme", "theme-picker"]
"#,
        r#"
local M = {}
function M.render_modal()
    return ui.text("v1")
end
return M
"#,
    );

    let mut mgr = ExtensionManager::with_dirs(host, Some(bundled.clone()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("omarchy.theme-picker")
    );

    // Update script on disk and reload the modal extension with the same commands
    std::fs::write(
        bundled.join("theme-picker/init.luau"),
        r#"
local M = {}
function M.render_modal()
    return ui.text("v2")
end
return M
"#,
    )
    .expect("update init.luau");

    mgr.reload_extension("omarchy.theme-picker")
        .expect("reload_extension must not self-collide on its own modal commands");
    assert_eq!(
        mgr.extension_diagnostics("omarchy.theme-picker")
            .expect("diagnostics")
            .reloads,
        1
    );
    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert!(matches!(
        mgr.render_modal("omarchy.theme-picker", &ModalCtx::default()),
        Some(ViewNode::Text { ref text, .. }) if text == "v2"
    ));
}

#[test]
fn modal_on_key_non_boolean_returns_false_and_interrupt_budget_aborts_runaway_hooks() {
    let tmp = TempDir::new().expect("create tempdir");
    let host = Arc::new(NoopHostBridge);

    let non_bool_dir = write_ext(
        tmp.path(),
        "non-bool-key",
        r#"
id = "test.non-bool-key"
name = "Non Bool Key"
version = "1.0.0"
kinds = ["modal"]
"#,
        r#"
local M = {}
function M.on_key(_, ev)
    if ev.key == "a" then
        return nil
    elseif ev.key == "b" then
        return "consumed"
    elseif ev.key == "c" then
        return 1
    end
    return true
end
return M
"#,
    );

    let runaway_dir = write_ext(
        tmp.path(),
        "runaway-modal",
        r#"
id = "test.runaway-modal"
name = "Runaway Modal"
version = "1.0.0"
kinds = ["modal"]
"#,
        r#"
local M = {}
function M.on_open()
    while true do end
end
return M
"#,
    );

    let mut mgr = ExtensionManager::new(host).with_interrupt_budget(Duration::from_millis(15));
    mgr.load_extension_dir(&non_bool_dir, ManifestSource::User)
        .expect("load non-bool-key modal");
    mgr.load_extension_dir(&runaway_dir, ManifestSource::User)
        .expect("load runaway modal");

    // Non-boolean returns (nil, string, number) return false without faulting
    assert!(!mgr.on_modal_key("test.non-bool-key", json!({ "key": "a" })));
    assert!(!mgr.on_modal_key("test.non-bool-key", json!({ "key": "b" })));
    assert!(!mgr.on_modal_key("test.non-bool-key", json!({ "key": "c" })));
    assert!(mgr.on_modal_key("test.non-bool-key", json!({ "key": "d" })));
    assert_eq!(
        mgr.extension_status("test.non-bool-key"),
        Some(&ExtensionStatus::Active)
    );

    // Runaway infinite loop in on_open hits the interrupt budget and isolates the extension
    assert_eq!(
        mgr.on_modal_open("test.runaway-modal", JsonValue::Null, &ModalCtx::default()),
        None
    );
    match mgr.extension_status("test.runaway-modal") {
        Some(ExtensionStatus::Error { message, .. }) => {
            assert!(
                message.contains("interrupt budget"),
                "expected interrupt budget error, got: {message}"
            );
        }
        other => panic!("expected Error status after timeout, got {other:?}"),
    }
}

#[test]
fn empty_shadow_table_lowers_to_empty_vec() {
    let node = eval_view_node(r#"return ui.box({ shadow = {} })"#).expect("empty shadow list");
    let ViewNode::Box { props, .. } = node else {
        panic!("expected Box");
    };
    assert_eq!(props.style.shadow, Some(Vec::new()));
}

#[test]
fn node_style_parses_and_clamps_declarative_animation_specs() {
    use runeshell_luau::{
        EffectSequencePreset, EffectSequenceSpec, LoopOpacitySpec, LoopRotateSpec,
    };

    let box_style = |node: ViewNode| match node {
        ViewNode::Box { props, .. } => props.style,
        other => panic!("expected Box, got {other:?}"),
    };

    // loop_opacity: defaults, explicit values, and defensive clamping
    let op_default = eval_view_node(r#"return ui.box({ loop_opacity = { period = 0.01 } })"#)
        .expect("loop_opacity defaults");
    assert_eq!(
        box_style(op_default).loop_opacity,
        Some(LoopOpacitySpec {
            period: 0.1,
            low: 0.5,
            high: 1.0,
            fps: None,
        })
    );

    let op_clamped = eval_view_node(
        r#"return ui.box({ loop_opacity = { period = 2.0, low = -0.5, high = 2.5, fps = 120 } })"#,
    )
    .expect("loop_opacity clamped");
    assert_eq!(
        box_style(op_clamped).loop_opacity,
        Some(LoopOpacitySpec {
            period: 2.0,
            low: 0.0,
            high: 1.0,
            fps: Some(60.0),
        })
    );

    // loop_rotate: clamping period >= 0.1 and fps in 1..=60
    let rot = eval_view_node(r#"return ui.box({ loop_rotate = { period = 0.05, fps = 0.2 } })"#)
        .expect("loop_rotate clamped");
    assert_eq!(
        box_style(rot).loop_rotate,
        Some(LoopRotateSpec {
            period: 0.1,
            fps: Some(1.0),
        })
    );

    // effect_sequence: string form & table form across all 4 presets (including `trigger`)
    for (lua_expr, expected) in [
        (
            r#""shake""#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::Shake,
                amplitude: None,
                trigger: None,
            },
        ),
        (
            r#""jitter""#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::Jitter,
                amplitude: None,
                trigger: None,
            },
        ),
        (
            r#""pop-up""#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::PopUp,
                amplitude: None,
                trigger: None,
            },
        ),
        (
            r#""none""#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::None,
                amplitude: None,
                trigger: None,
            },
        ),
        (
            r#"{ preset = "shake", amplitude = 4.2, trigger = 7 }"#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::Shake,
                amplitude: Some(4.2),
                trigger: Some(7),
            },
        ),
        (
            r#"{ preset = "shake", amplitude = 999, trigger = -3 }"#,
            EffectSequenceSpec {
                preset: EffectSequencePreset::Shake,
                amplitude: Some(32.0),
                trigger: Some(0),
            },
        ),
    ] {
        let src = format!("return ui.box({{ effect_sequence = {lua_expr} }})");
        let node = eval_view_node(&src).expect("effect_sequence valid");
        assert_eq!(box_style(node).effect_sequence, Some(expected));
    }

    // Invalid specs and non-finite opacity/trigger rejected cleanly
    assert!(eval_view_node(r#"return ui.box({ loop_opacity = {} })"#).is_err());
    assert!(eval_view_node(r#"return ui.box({ loop_rotate = "fast" })"#).is_err());
    assert!(eval_view_node(r#"return ui.box({ effect_sequence = "bounce" })"#).is_err());
    assert!(eval_view_node(r#"return ui.box({ effect_sequence = {} })"#).is_err());
    assert!(
        eval_view_node(
            r#"return ui.box({ effect_sequence = { preset = "shake", trigger = 0/0 } })"#
        )
        .is_err()
    );
    assert!(eval_view_node(r#"return ui.box({ opacity = 0/0 })"#).is_err());
    assert!(eval_view_node(r#"return ui.box({ opacity = math.huge })"#).is_err());
}

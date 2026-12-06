use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    BarSlotKind, CanvasOp, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    HttpRequest, HttpResponse, MonitorCtx, PanelCtx, ProcessRunOutput, ProcessRunRequest,
    ProcessSpawnRequest, SettingFieldKind, TimerSpec, UiCommand, ViewNode, XdgPaths,
};
use serde_json::{Value, json};

// ============================================================================
// Mock HostBridge for Weather & Elsewhen Headless Extension Tests
// ============================================================================

#[derive(Default)]
struct MockState {
    configs: HashMap<String, Value>,
    files: HashMap<String, Vec<u8>>,
    http_routes: Vec<(String, HttpResponse)>,
    http_requests: Vec<String>,
    downloaded_urls: Vec<(String, u64)>,
    ui_commands: Vec<(String, UiCommand)>,
    ipc_registered: Vec<(String, String)>,
    timers: Vec<(String, TimerSpec)>,
    process_runs: Vec<ProcessRunRequest>,
    process_spawns: Vec<ProcessSpawnRequest>,
    tz_queries: Vec<(String, Value)>,
    local_zone: String,
}

struct MockExtHost {
    state: Mutex<MockState>,
    extensions_root: PathBuf,
}

impl MockExtHost {
    fn new(extensions_root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockState {
                local_zone: "America/Chicago".to_owned(),
                ..MockState::default()
            }),
            extensions_root,
        })
    }

    fn set_file(&self, path: impl Into<String>, content: impl AsRef<[u8]>) {
        if let Ok(mut s) = self.state.lock() {
            s.files.insert(path.into(), content.as_ref().to_vec());
        }
    }

    fn set_http_route(
        &self,
        url_contains: impl Into<String>,
        status: u16,
        body: impl Into<String>,
    ) {
        if let Ok(mut s) = self.state.lock() {
            let needle = url_contains.into();
            let resp = HttpResponse {
                status,
                body: body.into(),
                headers: Default::default(),
            };
            if let Some(existing) = s.http_routes.iter_mut().find(|(k, _)| k == &needle) {
                existing.1 = resp;
            } else {
                s.http_routes.push((needle, resp));
            }
        }
    }

    fn http_requests(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|s| s.http_requests.clone())
            .unwrap_or_default()
    }

    fn downloaded_urls(&self) -> Vec<(String, u64)> {
        self.state
            .lock()
            .map(|s| s.downloaded_urls.clone())
            .unwrap_or_default()
    }

    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.state
            .lock()
            .map(|s| s.ui_commands.clone())
            .unwrap_or_default()
    }

    fn timers(&self) -> Vec<(String, TimerSpec)> {
        self.state
            .lock()
            .map(|s| s.timers.clone())
            .unwrap_or_default()
    }

    fn process_runs(&self) -> Vec<ProcessRunRequest> {
        self.state
            .lock()
            .map(|s| s.process_runs.clone())
            .unwrap_or_default()
    }

    fn process_spawns(&self) -> Vec<ProcessSpawnRequest> {
        self.state
            .lock()
            .map(|s| s.process_spawns.clone())
            .unwrap_or_default()
    }

    fn tz_queries(&self) -> Vec<(String, Value)> {
        self.state
            .lock()
            .map(|s| s.tz_queries.clone())
            .unwrap_or_default()
    }

    fn config_for(&self, ext_id: &str) -> Value {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.configs.get(ext_id).cloned())
            .unwrap_or_else(|| json!({}))
    }
}

impl HostBridge for MockExtHost {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(base), Some(patch_obj)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_obj {
                base.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ui_commands.push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.ipc_registered
            .push((ext_id.to_owned(), target.to_owned()));
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        let id = format!("timer-{}", s.timers.len() + 1);
        s.timers.push((ext_id.to_owned(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Ok(true)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        let virtual_hit = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?
            .files
            .get(path)
            .cloned();
        if let Some(bytes) = virtual_hit {
            return String::from_utf8(bytes).map_err(|e| HostError::OperationFailed(e.to_string()));
        }
        // Allow reading real bundled extension assets (world.json / cities.json)
        let candidate = PathBuf::from(path);
        if candidate.starts_with(&self.extensions_root) && candidate.is_file() {
            return std::fs::read_to_string(&candidate)
                .map_err(|e| HostError::OperationFailed(e.to_string()));
        }
        Err(HostError::NotFound(path.to_owned()))
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let exists_virtual = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?
            .files
            .contains_key(path);
        if exists_virtual {
            return Ok(true);
        }
        let candidate = PathBuf::from(path);
        Ok(candidate.starts_with(&self.extensions_root) && candidate.is_file())
    }

    fn fs_watch(&self, _ext_id: &str, path: &str, _topic: &str) -> HostResult<String> {
        Ok(format!("watch:{path}"))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/home/tester".to_owned(),
            config_home: "/home/tester/.config".to_owned(),
            state_home: "/home/tester/.local/state".to_owned(),
            cache_home: "/home/tester/.cache".to_owned(),
            data_home: "/home/tester/.local/share".to_owned(),
            runtime_dir: Some("/run/user/1000".to_owned()),
        })
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        if let Ok(mut s) = self.state.lock() {
            s.process_runs.push(request);
        }
        Ok(ProcessRunOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        if let Ok(mut s) = self.state.lock() {
            s.process_spawns.push(request);
        }
        Ok(1234)
    }

    fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.http_requests.push(request.url.clone());
        for (needle, resp) in s.http_routes.iter().rev() {
            if request.url.contains(needle) {
                return Ok(resp.clone());
            }
        }
        Err(HostError::OperationFailed(format!(
            "no mock HTTP route for {}",
            request.url
        )))
    }

    fn http_download_cached(&self, _ext_id: &str, url: &str, ttl_secs: u64) -> HostResult<String> {
        let mut s = self
            .state
            .lock()
            .map_err(|e| HostError::OperationFailed(e.to_string()))?;
        s.downloaded_urls.push((url.to_owned(), ttl_secs));
        Ok(format!(
            "/home/tester/.cache/avatars/{}.png",
            s.downloaded_urls.len()
        ))
    }

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        let local_zone = {
            let mut s = self
                .state
                .lock()
                .map_err(|e| HostError::OperationFailed(e.to_string()))?;
            s.tz_queries.push((action.to_owned(), params.clone()));
            s.local_zone.clone()
        };

        match action {
            "local_zone" => Ok(json!(local_zone)),
            "list_zones" => Ok(json!([
                "America/Chicago",
                "America/New_York",
                "America/Los_Angeles",
                "America/Sao_Paulo",
                "Europe/London",
                "Europe/Paris",
                "Europe/Berlin",
                "Asia/Dubai",
                "Asia/Tokyo",
                "Australia/Sydney",
                "UTC"
            ])),
            "zone_info" | "offset" => {
                let zone = params.get("zone").and_then(Value::as_str).unwrap_or("UTC");
                let (offset_secs, abbr) = match zone {
                    "America/Chicago" => (-18_000, "CDT"),
                    "America/New_York" => (-14_400, "EDT"),
                    "America/Los_Angeles" => (-25_200, "PDT"),
                    "America/Sao_Paulo" => (-10_800, "BRT"),
                    "Europe/London" => (3_600, "BST"),
                    "Europe/Paris" | "Europe/Berlin" => (7_200, "CEST"),
                    "Asia/Dubai" => (14_400, "GST"),
                    "Asia/Tokyo" => (32_400, "JST"),
                    "Australia/Sydney" => (36_000, "AEST"),
                    _ => (0, "UTC"),
                };
                Ok(json!({
                    "name": zone,
                    "utc_offset_secs": offset_secs,
                    "base_offset_secs": offset_secs,
                    "dst_offset_secs": 0,
                    "is_dst": false,
                    "abbreviation": abbr
                }))
            }
            "subsolar_point" => Ok(json!({ "lat": 15.0, "lon": -30.0 })),
            "solar_position" => {
                let lon = params.get("lon").and_then(Value::as_f64).unwrap_or(0.0);
                let alt = if (-100.0..=60.0).contains(&lon) {
                    35.0
                } else {
                    -20.0
                };
                Ok(json!({
                    "declination_deg": 15.0,
                    "subsolar_lon_deg": -30.0,
                    "equation_of_time_min": 0.0,
                    "altitude_deg": alt,
                    "azimuth_deg": 180.0
                }))
            }
            "daylight_times" => {
                let unix = params
                    .get("unix_secs")
                    .and_then(Value::as_i64)
                    .unwrap_or(1_700_000_000);
                let day_start = unix.div_euclid(86_400) * 86_400;
                Ok(json!({
                    "kind": "normal",
                    "solar_noon_unix": day_start + 43_200,
                    "sunrise_unix": day_start + 21_600,
                    "sunset_unix": day_start + 64_800,
                    "civil_dawn_unix": day_start + 19_800,
                    "civil_dusk_unix": day_start + 66_600,
                    "daylight_secs": 43_200
                }))
            }
            "lunar_phase" => Ok(json!({
                "phase": 0.25,
                "illumination": 0.5,
                "age_days": 7.38,
                "name": "first-quarter"
            })),
            _ => Err(HostError::Unsupported(format!("tz_query({action})"))),
        }
    }
}

fn workspace_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|root| root.join("extensions"))
        .expect("resolve workspace extensions directory")
}

// ============================================================================
// ViewNode Tree Inspection Helpers
// ============================================================================

fn collect_texts(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::MenuRow {
            label, subtitle, ..
        } => {
            out.push(label.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
        }
        ViewNode::PanelHero {
            title,
            subtitle,
            trailing,
            ..
        } => {
            out.push(title.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
            if let Some(t) = trailing {
                collect_texts(t, out);
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

fn collect_canvases<'a>(
    node: &'a ViewNode,
    out: &mut Vec<(&'a Option<String>, f32, f32, &'a [CanvasOp])>,
) {
    match node {
        ViewNode::Canvas {
            props,
            width,
            height,
            ops,
        } => out.push((&props.events.key, *width, *height, ops.as_slice())),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_canvases(child, out);
            }
        }
        _ => {}
    }
}

fn collect_images(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Image { source, .. } => out.push(source.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_images(child, out);
            }
        }
        _ => {}
    }
}

fn find_icon_by_key<'a>(
    node: &'a ViewNode,
    key: &str,
) -> Option<(Option<f32>, &'a runeshell_luau::IconSource)> {
    match node {
        ViewNode::Icon {
            props,
            size,
            source,
            ..
        } if props.events.key.as_deref() == Some(key) => Some((*size, source)),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_icon_by_key(child, key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn sample_open_meteo_json(wmo_code: i32, is_day: i32) -> String {
    json!({
        "current": {
            "temperature_2m": 20.0,
            "apparent_temperature": 19.0,
            "relative_humidity_2m": 55,
            "wind_speed_10m": 16.0,
            "weather_code": wmo_code,
            "is_day": is_day
        },
        "daily": {
            "time": ["2099-06-10", "2099-06-11", "2099-06-12", "2099-06-13"],
            "weather_code": [0, 2, 63, 95],
            "temperature_2m_max": [24.0, 26.0, 21.0, 19.0],
            "temperature_2m_min": [14.0, 15.0, 12.0, 11.0]
        }
    })
    .to_string()
}

fn sample_elsewhen_batch_weather_json() -> String {
    json!([
        { "current": { "temperature_2m": 22.0, "weather_code": 0, "is_day": 1 } },
        { "current": { "temperature_2m": 26.0, "weather_code": 2, "is_day": 1 } },
        { "current": { "temperature_2m": 17.0, "weather_code": 3, "is_day": 1 } },
        { "current": { "temperature_2m": 38.0, "weather_code": 0, "is_day": 1 } },
        { "current": { "temperature_2m": 19.0, "weather_code": 61, "is_day": 0 } }
    ])
    .to_string()
}

// ============================================================================
// 1. Discovery & Manifest Schema Validation Tests
// ============================================================================

#[test]
fn discover_loads_weather_and_elsewhen_manifests_and_schemas() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "geo.omarchy.org",
        200,
        json!({"name": "Chicago", "latitude": 41.85, "longitude": -87.65, "country": "US"})
            .to_string(),
    );
    host.set_http_route(
        "api.open-meteo.com/v1/forecast?latitude=41.85&longitude=-87.65",
        200,
        sample_open_meteo_json(0, 1),
    );
    host.set_http_route(
        "api.open-meteo.com/v1/forecast?latitude=41.85,-23.55",
        200,
        sample_elsewhen_batch_weather_json(),
    );

    let mut mgr = ExtensionManager::with_dirs(host, Some(ext_dir), None);
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "expected clean load, got: {errors:?}");

    assert_eq!(
        mgr.extension_status("omarchy.weather"),
        Some(&ExtensionStatus::Active)
    );
    assert_eq!(
        mgr.extension_status("omarchy.elsewhen"),
        Some(&ExtensionStatus::Active)
    );

    // Weather manifest schema assertions
    let w_manifest = mgr
        .extension_manifest("omarchy.weather")
        .expect("weather manifest loaded");
    assert_eq!(w_manifest.defaults.get("unit"), Some(&json!("auto")));
    assert_eq!(w_manifest.defaults.get("refreshMinutes"), Some(&json!(15)));
    assert_eq!(w_manifest.settings_schema.len(), 2);
    assert!(matches!(
        &w_manifest.settings_schema[0].kind,
        SettingFieldKind::Enum { options } if options.len() == 3
    ));
    assert!(matches!(
        &w_manifest.settings_schema[1].kind,
        SettingFieldKind::Int {
            min: Some(5),
            max: Some(180),
            unit: Some(u),
            ..
        } if u == "min"
    ));

    // Elsewhen manifest schema + 5 default cities assertions
    let e_manifest = mgr
        .extension_manifest("omarchy.elsewhen")
        .expect("elsewhen manifest loaded");
    let default_cities = e_manifest
        .defaults
        .get("cities")
        .and_then(Value::as_array)
        .expect("elsewhen default cities");
    let city_names: Vec<&str> = default_cities
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(
        city_names,
        vec!["Chicago", "Sao Paulo", "London", "Dubai", "Tokyo"]
    );
    assert!(e_manifest.settings_schema.iter().any(|f| {
        f.key == "cities"
            && matches!(&f.kind, SettingFieldKind::ObjectList { item_fields } if item_fields.len() == 6)
    }));
}

// ============================================================================
// 2. Weather Extension Tests (WI-16)
// ============================================================================

#[test]
fn weather_open_meteo_day_night_wmo_icons_panel_hero_and_3day_forecast() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "geo.omarchy.org",
        200,
        json!({"name": "Chicago", "latitude": 41.85, "longitude": -87.65, "country": "US"})
            .to_string(),
    );
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_open_meteo_json(0, 1),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load omarchy.weather");

    // Verify geo.omarchy.org auto-location was invoked because weather.json was missing
    assert!(
        host.http_requests()
            .iter()
            .any(|u| u.contains("geo.omarchy.org")),
        "expected geo.omarchy.org auto-location request"
    );

    // Day clear sky (WMO 0, is_day = 1) -> '\u{e30d}' in Status slot
    let bar = mgr
        .render_bar("omarchy.weather", &MonitorCtx::default())
        .expect("bar button rendered after load");
    match bar {
        ViewNode::BarIconButton { glyph, slot, .. } => {
            assert_eq!(slot, BarSlotKind::Status);
            assert_eq!(glyph.as_deref(), Some("\u{e30d}"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Panel renders 480px width with 64px hero icon, 56px temp, US °F auto-unit, location, stats & 3-day forecast
    let panel = mgr
        .render_panel(
            "omarchy.weather",
            &PanelCtx {
                width: 480.0,
                ..PanelCtx::default()
            },
        )
        .expect("weather panel rendered");
    let (hero_size, _) =
        find_icon_by_key(&panel, "weather-hero-icon").expect("64px weather-hero-icon");
    assert_eq!(hero_size, Some(64.0));

    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(texts.iter().any(|t| t == "68"), "20C -> 68F in {texts:?}");
    assert!(texts.iter().any(|t| t == "°F"), "auto unit US -> °F");
    assert!(
        texts.iter().any(|t| t.contains("CHICAGO")),
        "expected clickable CHICAGO location in {texts:?}"
    );
    assert!(texts.iter().any(|t| t.contains("Feels 66°F")));
    assert!(texts.iter().any(|t| t.contains("Wind 10 mph")));
    assert!(texts.iter().any(|t| t.contains("Humidity 55%")));

    // Verify 3-day future forecast days are rendered
    let forecast_ranges: Vec<&String> = texts.iter().filter(|t| t.contains("° / ")).collect();
    assert_eq!(
        forecast_ranges.len(),
        3,
        "expected 3 future forecast days, got {forecast_ranges:?}"
    );

    // Switch to Night Clear Sky (WMO 0, is_day = 0 -> '\u{e32b}')
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_open_meteo_json(0, 0),
    );
    mgr.on_event("weather.refresh", Value::Null);
    let night_bar = mgr
        .render_bar("omarchy.weather", &MonitorCtx::default())
        .expect("night bar rendered");
    assert!(matches!(
        night_bar,
        ViewNode::BarIconButton { glyph: Some(g), .. } if g == "\u{e32b}"
    ));

    // Switch to Night Partly Cloudy (WMO 2, is_day = 0 -> '\u{e32e}') and Thunderstorm (WMO 95 -> '\u{e31d}')
    for (code, is_day, expected_glyph) in [
        (2, 0, "\u{e32e}"),
        (63, 1, "\u{e318}"),
        (75, 1, "\u{e31a}"),
        (95, 1, "\u{e31d}"),
    ] {
        host.set_http_route(
            "api.open-meteo.com/v1/forecast",
            200,
            sample_open_meteo_json(code, is_day),
        );
        mgr.on_action("omarchy.weather", "refresh", Value::Null)
            .expect("refresh action");
        let bar_node = mgr
            .render_bar("omarchy.weather", &MonitorCtx::default())
            .expect("bar rendered");
        assert!(
            matches!(bar_node, ViewNode::BarIconButton { glyph: Some(ref g), .. } if g == expected_glyph),
            "code={code} is_day={is_day}: expected {expected_glyph}, got {bar_node:?}"
        );
    }
}

#[test]
fn weather_falls_back_to_wttr_in_when_open_meteo_fails() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_file(
        "/home/tester/.local/state/omarchy/settings/weather.json",
        json!({"name": "Paris", "latitude": 48.85, "longitude": 2.35, "country": "FR"}).to_string(),
    );
    host.set_http_route("api.open-meteo.com/v1/forecast", 503, "unavailable");
    host.set_http_route(
        "wttr.in/48.85,2.35?format=j1",
        200,
        json!({
            "current_condition": [{
                "temp_C": "18",
                "temp_F": "64",
                "FeelsLikeC": "17",
                "FeelsLikeF": "63",
                "windspeedKmph": "12",
                "windspeedMiles": "7",
                "humidity": "62",
                "weatherCode": "308",
                "weatherDesc": [{"value": "Heavy rain"}]
            }],
            "weather": [
                {"date": "2099-06-10", "maxtempC": "20", "mintempC": "13", "maxtempF": "68", "mintempF": "55", "hourly": [{"time": "1200", "weatherCode": "113"}]},
                {"date": "2099-06-11", "maxtempC": "22", "mintempC": "14", "maxtempF": "72", "mintempF": "57", "hourly": [{"time": "1200", "weatherCode": "116"}]},
                {"date": "2099-06-12", "maxtempC": "19", "mintempC": "12", "maxtempF": "66", "mintempF": "54", "hourly": [{"time": "1200", "weatherCode": "308"}]},
                {"date": "2099-06-13", "maxtempC": "21", "mintempC": "13", "maxtempF": "70", "mintempF": "55", "hourly": [{"time": "1200", "weatherCode": "119"}]}
            ]
        })
        .to_string(),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load omarchy.weather");

    assert!(
        host.http_requests()
            .iter()
            .any(|u| u.contains("wttr.in/48.85,2.35?format=j1")),
        "expected wttr.in fallback request"
    );

    let bar = mgr
        .render_bar("omarchy.weather", &MonitorCtx::default())
        .expect("wttr fallback renders bar");
    assert!(matches!(
        bar,
        ViewNode::BarIconButton { glyph: Some(g), .. } if g == "\u{e318}"
    ));

    let panel = mgr
        .render_panel("omarchy.weather", &PanelCtx::default())
        .expect("panel rendered");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(texts.iter().any(|t| t == "18"));
    assert!(texts.iter().any(|t| t == "°C"), "FR auto unit -> °C");
    assert!(texts.iter().any(|t| t.contains("PARIS")));
    assert!(texts.iter().any(|t| t == "Heavy rain"));
}

#[test]
fn weather_hidden_until_loaded_retries_and_recovers_on_connectivity_full() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_file(
        "/home/tester/.local/state/omarchy/settings/weather.json",
        json!({"name": "London", "latitude": 51.51, "longitude": -0.13, "country": "GB"})
            .to_string(),
    );
    host.set_http_route("api.open-meteo.com", 500, "err");
    host.set_http_route("wttr.in", 500, "err");

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load weather");

    // Bar must return None until data is loaded
    assert!(
        mgr.render_bar("omarchy.weather", &MonitorCtx::default())
            .is_none(),
        "bar should be nil until weather loads"
    );

    // Exhaust retries (3 total retry timers scheduled)
    mgr.on_event("weather.retry", Value::Null);
    mgr.on_event("weather.retry", Value::Null);
    mgr.on_event("weather.retry", Value::Null);
    let retry_timers = host
        .timers()
        .into_iter()
        .filter(|(_, spec)| matches!(spec, TimerSpec::AfterMs { topic, .. } if topic == "weather.retry"))
        .count();
    assert_eq!(retry_timers, 3, "should cap retries at 3");

    // Connectivity becomes Full -> recovers!
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_open_meteo_json(3, 1),
    );
    let notified = mgr.on_event("network.connectivity", json!("Full"));
    assert!(notified.contains(&"omarchy.weather".to_owned()));
    assert!(
        mgr.render_bar("omarchy.weather", &MonitorCtx::default())
            .is_some(),
        "bar should appear once connectivity Full triggers fetch"
    );
}

#[test]
fn weather_location_editor_geocoding_actions_and_ipc() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "geo.omarchy.org",
        200,
        json!({"name": "Chicago", "latitude": 41.85, "longitude": -87.65, "country": "US"})
            .to_string(),
    );
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_open_meteo_json(1, 1),
    );
    host.set_http_route(
        "geocoding-api.open-meteo.com/v1/search",
        200,
        json!({
            "results": [
                {"name": "Tokyo", "admin1": "Tokyo", "country": "Japan", "country_code": "JP", "latitude": 35.69, "longitude": 139.69},
                {"name": "Tokushima", "admin1": "Tokushima", "country": "Japan", "country_code": "JP", "latitude": 34.07, "longitude": 134.55}
            ]
        })
        .to_string(),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load weather");

    // Right click runs omarchy-notification-send "$(omarchy-weather-status)"
    mgr.on_action("omarchy.weather", "send_notification", Value::Null)
        .expect("send_notification");
    assert!(host.process_spawns().iter().any(|req| {
        req.args.iter().any(|a| {
            a.contains("omarchy-notification-send") && a.contains("omarchy-weather-status")
        })
    }));

    // IPC `edit` opens panel and starts location editor
    let edit_res = mgr
        .on_ipc("omarchy.weather", "edit", vec![])
        .expect("ipc edit");
    assert_eq!(edit_res.get("editing"), Some(&json!(true)));

    // Typing triggers debounced geocode; firing weather.geocode populates suggestions
    mgr.on_action("omarchy.weather", "search_input", json!("Tok"))
        .expect("search_input");
    mgr.on_event("weather.geocode", Value::Null);
    let panel = mgr
        .render_panel("omarchy.weather", &PanelCtx::default())
        .expect("editor panel");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(texts.iter().any(|t| t == "Tokyo"));
    assert!(texts.iter().any(|t| t == "Tokyo, Japan"));

    // Picking suggestion 1 runs `omarchy-weather-location --set Tokyo 35.69,139.69 --country JP`
    mgr.on_action("omarchy.weather", "pick_suggestion", json!(1))
        .expect("pick_suggestion");
    assert!(host.process_runs().iter().any(|r| {
        r.program == "omarchy-weather-location"
            && r.args.contains(&"--set".to_owned())
            && r.args.contains(&"Tokyo".to_owned())
            && r.args.contains(&"JP".to_owned())
    }));

    // Auto-location reset runs `omarchy-weather-location --clear`
    mgr.on_action("omarchy.weather", "reset_auto_location", Value::Null)
        .expect("reset_auto_location");
    assert!(host.process_runs().iter().any(|r| {
        r.program == "omarchy-weather-location" && r.args == vec!["--clear".to_owned()]
    }));

    // IPC open / close / show / hide / toggle / refresh
    assert_eq!(
        mgr.on_ipc("omarchy.weather", "close", vec![])
            .expect("ipc close")
            .get("open"),
        Some(&json!(false))
    );
    assert_eq!(
        mgr.on_ipc("omarchy.weather", "show", vec![])
            .expect("ipc show")
            .get("open"),
        Some(&json!(true))
    );
    assert_eq!(
        mgr.on_ipc("omarchy.weather", "toggle", vec![])
            .expect("ipc toggle")
            .get("open"),
        Some(&json!(false))
    );
    assert_eq!(
        mgr.on_ipc("omarchy.weather", "refresh", vec![])
            .expect("ipc refresh")
            .get("loaded"),
        Some(&json!(true))
    );
}

// ============================================================================
// 3. Elsewhen World Clock & 3D Globe Tests (WI-17)
// ============================================================================

#[test]
fn elsewhen_renders_bar_5_cities_daylight_strips_weather_greetings_and_avatars() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_elsewhen_batch_weather_json(),
    );
    host.set_http_route(
        "api.github.com/users/sarahdev",
        200,
        json!({
            "login": "sarahdev",
            "name": "Sarah Dev",
            "avatar_url": "https://avatars.githubusercontent.com/u/42"
        })
        .to_string(),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.elsewhen"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load omarchy.elsewhen");

    // Verify shell.tz queries were invoked (local_zone, list_zones, zone_info, solar_position, daylight_times, lunar_phase, subsolar_point)
    let tz_actions: Vec<String> = host.tz_queries().into_iter().map(|(a, _)| a).collect();
    for expected in [
        "local_zone",
        "list_zones",
        "zone_info",
        "solar_position",
        "daylight_times",
        "lunar_phase",
        "subsolar_point",
    ] {
        assert!(
            tz_actions.iter().any(|a| a == expected),
            "expected shell.tz action '{expected}', saw {tz_actions:?}"
        );
    }

    // Bar renders 󰇧 in Status slot with tooltip "World Clock"
    let bar = mgr
        .render_bar("omarchy.elsewhen", &MonitorCtx::default())
        .expect("elsewhen bar button");
    match bar {
        ViewNode::BarIconButton {
            glyph, slot, props, ..
        } => {
            assert_eq!(slot, BarSlotKind::Status);
            assert_eq!(glyph.as_deref(), Some("\u{f01e7}"));
            assert_eq!(props.events.tooltip.as_deref(), Some("World Clock"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Add GitHub person via IPC `who` so avatar is fetched & cached (96px, 7-day TTL)
    let who_res = mgr
        .on_ipc(
            "omarchy.elsewhen",
            "who",
            vec![json!("Tokyo"), json!("Emir, @sarahdev")],
        )
        .expect("ipc who");
    assert_eq!(who_res, json!(["Emir", "@sarahdev"]));
    assert!(
        host.downloaded_urls()
            .iter()
            .any(|(url, ttl)| url.contains("s=96") && *ttl == 7 * 86_400),
        "expected cached 96px GitHub avatar download"
    );

    // Hover Tokyo row (index 5) so its Japanese greeting morphs to romanization
    mgr.on_action("omarchy.elsewhen", "hover_city", json!(5))
        .expect("hover_city");

    // Render 340px panel
    let panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 340.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("elsewhen panel rendered");

    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    for city in ["Chicago", "Sao Paulo", "London", "Dubai", "Tokyo"] {
        assert!(
            texts.iter().any(|t| t == city),
            "expected city '{city}' in panel texts: {texts:?}"
        );
    }
    assert!(texts.iter().any(|t| t == "World"));
    assert!(texts.iter().any(|t| t == "Clock"));
    assert!(texts.iter().any(|t| t == "22°C"));
    assert!(texts.iter().any(|t| t == "Sarah Dev"));
    assert!(texts.iter().any(|t| t == "Emir"));

    // Verify cached avatar Image node rendered
    let mut images = Vec::new();
    collect_images(&panel, &mut images);
    assert!(
        images.iter().any(|src| src.contains("/avatars/")),
        "expected GitHub avatar Image node, got {images:?}"
    );

    // Verify MiniGlobe + 5 DaylightStrip ui.canvas nodes
    let mut canvases = Vec::new();
    collect_canvases(&panel, &mut canvases);
    assert!(
        canvases
            .iter()
            .any(|(k, _, _, ops)| k.as_deref() == Some("elsewhen-mini-globe") && !ops.is_empty()),
        "expected MiniGlobe canvas in header"
    );
    let strip_count = canvases
        .iter()
        .filter(|(k, _, _, ops)| {
            k.as_deref()
                .is_some_and(|s| s.starts_with("elsewhen-strip-"))
                && ops.iter().any(|op| matches!(op, CanvasOp::Rect { .. }))
                && ops.iter().any(|op| matches!(op, CanvasOp::Circle { .. }))
        })
        .count();
    assert_eq!(strip_count, 5, "expected 5 DaylightStrip canvases");

    // Toggle temperature units C -> F and verify persistence
    mgr.on_action("omarchy.elsewhen", "toggle_units", Value::Null)
        .expect("toggle_units");
    assert_eq!(
        host.config_for("omarchy.elsewhen").get("units"),
        Some(&json!("F"))
    );
    let panel_f = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel F");
    let mut texts_f = Vec::new();
    collect_texts(&panel_f, &mut texts_f);
    assert!(
        texts_f.iter().any(|t| t == "72°F"),
        "22C -> 72°F in {texts_f:?}"
    );
}

#[test]
fn elsewhen_time_scrubbing_snapback_and_keyboard_shortcuts() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_elsewhen_batch_weather_json(),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.elsewhen"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load elsewhen");

    let before_times = mgr
        .on_ipc("omarchy.elsewhen", "times", vec![])
        .expect("times before scrub");

    // Press 'l' to scrub +1h across all cities
    mgr.on_action("omarchy.elsewhen", "panel_key", json!({"key": "l"}))
        .expect("scrub +1h");
    let after_times = mgr
        .on_ipc("omarchy.elsewhen", "times", vec![])
        .expect("times after +1h scrub");
    assert_ne!(
        before_times, after_times,
        "scrubbing +1h must shift city times"
    );

    // Scrubbing banner appears in panel and snap-back timer is scheduled
    let panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("scrub panel");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(
        texts.iter().any(|t| t.contains("Scrubbing +1h")),
        "expected scrub banner in {texts:?}"
    );
    assert!(host.timers().iter().any(|(_, spec)| {
        matches!(spec, TimerSpec::AfterMs { topic, .. } if topic == "elsewhen.scrub_snapback")
    }));

    // Firing snap-back timer resets scrub offset back to live time
    mgr.on_event("elsewhen.scrub_snapback", Value::Null);
    let reset_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel after snapback");
    let mut reset_texts = Vec::new();
    collect_texts(&reset_panel, &mut reset_texts);
    assert!(!reset_texts.iter().any(|t| t.contains("Scrubbing")));

    // Dragging on DaylightStrip canvas also scrubs time
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"index": 1, "x": 210, "width": 280}),
    )
    .expect("scrub_drag");
    let drag_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel after scrub_drag");
    let mut drag_texts = Vec::new();
    collect_texts(&drag_panel, &mut drag_texts);
    assert!(drag_texts.iter().any(|t| t.contains("Scrubbing")));

    // Keyboard shortcuts: 't' toggles hour24, 'Alt+T' toggles offsetMode home <-> utc
    mgr.on_action("omarchy.elsewhen", "panel_key", json!({"key": "t"}))
        .expect("toggle hour24");
    assert_eq!(
        host.config_for("omarchy.elsewhen").get("hour24"),
        Some(&json!(false))
    );
    mgr.on_action(
        "omarchy.elsewhen",
        "panel_key",
        json!({"key": "t", "alt": true}),
    )
    .expect("toggle offsetMode");
    assert_eq!(
        host.config_for("omarchy.elsewhen").get("offsetMode"),
        Some(&json!("utc"))
    );
}

#[test]
fn elsewhen_3d_orthographic_globe_canvas_ops_drag_click_and_jump() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_elsewhen_batch_weather_json(),
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.elsewhen"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load elsewhen");

    // Enter 3D Globe Mode via IPC `globe`
    let mode = mgr
        .on_ipc("omarchy.elsewhen", "globe", vec![])
        .expect("ipc globe");
    assert_eq!(mode, json!("globe"));

    let panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 340.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("globe panel rendered");

    let mut canvases = Vec::new();
    collect_canvases(&panel, &mut canvases);
    let (_, w, h, ops) = canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
        .expect("3D orthographic globe canvas present");
    assert!(*w > 200.0 && *h > 200.0);

    let circle_count = ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Circle { .. }))
        .count();
    let polyline_count = ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Polyline { .. }))
        .count();
    let polygon_count = ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Polygon { .. }))
        .count();
    let text_count = ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Text { .. }))
        .count();

    assert!(
        circle_count >= 5,
        "expected ocean disc + city markers, got {circle_count}"
    );
    assert!(
        polyline_count >= 5,
        "expected graticule + terminator polylines, got {polyline_count}"
    );
    assert!(
        polygon_count >= 5,
        "expected clipped world.json coastline + night-side polygons, got {polygon_count}"
    );
    assert!(
        text_count >= 3,
        "expected decluttered city labels on globe, got {text_count}"
    );

    // Drag-spin the globe (with smoothMotion active -> labels temporarily dropped while dragging)
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"dx": 45.0, "dy": -10.0, "ended": false}),
    )
    .expect("globe_drag");
    let dragging_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("dragging globe panel");
    let mut drag_canvases = Vec::new();
    collect_canvases(&dragging_panel, &mut drag_canvases);
    let (_, _, _, drag_ops) = drag_canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
        .expect("globe canvas while dragging");
    let drag_texts = drag_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Text { .. }))
        .count();
    assert_eq!(drag_texts, 0, "smoothMotion drops labels while dragging");

    // Click & Jump to city search ("Sydney")
    mgr.on_action("omarchy.elsewhen", "open_jump_search", Value::Null)
        .expect("open_jump_search");
    mgr.on_action("omarchy.elsewhen", "jump_input", json!("Sydney"))
        .expect("jump_input");
    mgr.on_action("omarchy.elsewhen", "pick_jump_city", json!(1))
        .expect("pick_jump_city");
    mgr.on_action("omarchy.elsewhen", "add_selected_globe_city", Value::Null)
        .expect("add_selected_globe_city");

    let times = mgr
        .on_ipc("omarchy.elsewhen", "times", vec![])
        .expect("times after adding Sydney");
    let names: Vec<&str> = times
        .as_array()
        .expect("times array")
        .iter()
        .filter_map(|r| r.get("name").and_then(Value::as_str))
        .collect();
    assert!(
        names.contains(&"Sydney"),
        "expected Sydney added from globe: {names:?}"
    );
}

#[test]
fn elsewhen_city_add_remove_reorder_here_timezone_and_ipc() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_elsewhen_batch_weather_json(),
    );

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.elsewhen"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load elsewhen");

    // Add city via IPC `add`
    let after_add = mgr
        .on_ipc(
            "omarchy.elsewhen",
            "add",
            vec![json!("Europe/Paris"), json!("Paris")],
        )
        .expect("ipc add");
    assert_eq!(after_add.as_array().map(Vec::len), Some(6));

    // Reorder: move Tokyo (index 5) up by -1 -> swaps with Dubai (index 4)
    mgr.on_action(
        "omarchy.elsewhen",
        "move_city",
        json!({"index": 5, "delta": -1}),
    )
    .expect("move_city");
    let after_move = mgr
        .on_ipc("omarchy.elsewhen", "times", vec![])
        .expect("times after move");
    let moved_names: Vec<&str> = after_move
        .as_array()
        .expect("times array")
        .iter()
        .filter_map(|r| r.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(moved_names[3], "Tokyo");
    assert_eq!(moved_names[4], "Dubai");

    // Remove Paris via IPC `remove`
    let after_remove = mgr
        .on_ipc("omarchy.elsewhen", "remove", vec![json!("Europe/Paris")])
        .expect("ipc remove");
    assert_eq!(after_remove.as_array().map(Vec::len), Some(5));

    // "Where are you?" home picker invokes `sudo -n timedatectl set-timezone`
    mgr.on_action("omarchy.elsewhen", "open_here_picker", Value::Null)
        .expect("open_here_picker");
    mgr.on_action("omarchy.elsewhen", "here_input", json!("nyc"))
        .expect("here_input");
    mgr.on_action("omarchy.elsewhen", "pick_here_city", json!(1))
        .expect("pick_here_city");
    assert!(host.process_runs().iter().any(|r| {
        r.program == "sudo"
            && r.args == vec!["-n", "timedatectl", "set-timezone", "America/New_York"]
    }));

    // IPC `here` updates home city label
    let here = mgr
        .on_ipc("omarchy.elsewhen", "here", vec![json!("Fort Lauderdale")])
        .expect("ipc here");
    assert_eq!(here, json!("Fort Lauderdale"));

    // IPC open / close / show / hide / toggle / refresh
    assert_eq!(
        mgr.on_ipc("omarchy.elsewhen", "open", vec![])
            .expect("ipc open")
            .get("open"),
        Some(&json!(true))
    );
    assert_eq!(
        mgr.on_ipc("omarchy.elsewhen", "hide", vec![])
            .expect("ipc hide")
            .get("open"),
        Some(&json!(false))
    );
    assert_eq!(
        mgr.on_ipc("omarchy.elsewhen", "refresh", vec![])
            .expect("ipc refresh"),
        json!("ok")
    );
    assert!(
        host.ui_commands()
            .iter()
            .any(|(id, cmd)| id == "omarchy.elsewhen" && matches!(cmd, UiCommand::OpenPanel { .. }))
    );
}

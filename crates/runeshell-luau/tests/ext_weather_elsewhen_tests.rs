use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    BarSlotKind, CanvasOp, CanvasPoint, ExtensionManager, ExtensionStatus, HostBridge, HostError,
    HostResult, HttpRequest, HttpResponse, MonitorCtx, PanelCtx, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, SettingFieldKind, TimerSpec, UiCommand, ViewNode,
    XdgPaths,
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
    subsolar_override: Option<(f64, f64)>,
    daylight_override: Option<(i64, i64, i64, i64)>,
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

    fn set_subsolar(&self, lat: f64, lon: f64) {
        if let Ok(mut s) = self.state.lock() {
            s.subsolar_override = Some((lat, lon));
        }
    }

    fn set_daylight_offsets(&self, dawn_secs: i64, rise_secs: i64, set_secs: i64, dusk_secs: i64) {
        if let Ok(mut s) = self.state.lock() {
            s.daylight_override = Some((dawn_secs, rise_secs, set_secs, dusk_secs));
        }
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
        let (local_zone, subsolar_override, daylight_override) = {
            let mut s = self
                .state
                .lock()
                .map_err(|e| HostError::OperationFailed(e.to_string()))?;
            s.tz_queries.push((action.to_owned(), params.clone()));
            (
                s.local_zone.clone(),
                s.subsolar_override,
                s.daylight_override,
            )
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
            "subsolar_point" => {
                let (lat, lon) = subsolar_override.unwrap_or((15.0, -30.0));
                Ok(json!({ "lat": lat, "lon": lon }))
            }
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
                let (dawn_off, rise_off, set_off, dusk_off) =
                    daylight_override.unwrap_or((19_800, 21_600, 64_800, 66_600));
                Ok(json!({
                    "kind": "normal",
                    "solar_noon_unix": day_start + 43_200,
                    "sunrise_unix": day_start + rise_off,
                    "sunset_unix": day_start + set_off,
                    "civil_dawn_unix": day_start + dawn_off,
                    "civil_dusk_unix": day_start + dusk_off,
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

    // Hover Tokyo row (index 5) so its Japanese greeting morphs from Japanese script to Latin romanization
    let unhovered_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("unhovered panel");
    let mut unhovered_texts = Vec::new();
    collect_texts(&unhovered_panel, &mut unhovered_texts);
    let jp_native = [
        "おはようございます",
        "こんにちは",
        "こんばんは",
        "おやすみなさい",
    ];
    assert!(
        unhovered_texts
            .iter()
            .any(|t| jp_native.contains(&t.as_str())),
        "expected native Japanese greeting before hover: {unhovered_texts:?}"
    );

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
    let jp_roman = ["Ohayou gozaimasu", "Konnichiwa", "Konbanwa", "Oyasuminasai"];
    assert!(
        texts.iter().any(|t| jp_roman.contains(&t.as_str())),
        "expected romanized Japanese greeting after hover: {texts:?}"
    );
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

// ============================================================================
// 4. Review Regression Tests (Items 1-7 & LuauPanelSurface `key` compatibility)
// ============================================================================

#[test]
fn regression_weather_western_hemisphere_forecast_lowercase_connectivity_key_and_json_surrogates() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    // Weather location JSON uses UTF-16 surrogate pair for 🌍 (\uD83C\uDF0D) and lone surrogate (\uD800 -> U+FFFD)
    host.set_file(
        "/home/tester/.local/state/omarchy/settings/weather.json",
        r#"{"name":"Chicago \uD83C\uDF0D\uD800","latitude":41.85,"longitude":-87.65,"country":"US"}"#,
    );
    // Start offline to test lowercase "full" connectivity recovery
    host.set_http_route("api.open-meteo.com/v1/forecast", 503, "offline");
    host.set_http_route("wttr.in", 503, "offline");

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load weather");
    assert!(
        mgr.render_bar("omarchy.weather", &MonitorCtx::default())
            .is_none()
    );

    // Provider returns dates strictly earlier than UTC today_iso (simulating Western-Hemisphere evening after UTC midnight)
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        json!({
            "current": {
                "temperature_2m": 15.0,
                "apparent_temperature": 14.0,
                "relative_humidity_2m": 50,
                "wind_speed_10m": 10.0,
                "weather_code": 0,
                "is_day": 1
            },
            "daily": {
                "time": ["2000-01-01", "2000-01-02", "2000-01-03", "2000-01-04"],
                "weather_code": [0, 1, 2, 3],
                "temperature_2m_max": [20.0, 21.0, 22.0, 23.0],
                "temperature_2m_min": [10.0, 11.0, 12.0, 13.0]
            }
        })
        .to_string(),
    );

    // Lowercase "full" (ConnectivityState::Full serialization) must trigger recovery
    mgr.on_event("network.connectivity", json!({"connectivity": "full"}));
    assert!(
        mgr.render_bar("omarchy.weather", &MonitorCtx::default())
            .is_some(),
        "lowercase 'full' connectivity must recover weather"
    );

    let panel = mgr
        .render_panel("omarchy.weather", &PanelCtx::default())
        .expect("panel rendered");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);

    // Verify all 3 future days (2000-01-02, 03, 04 -> Sun, Mon, Tue) are present (no off-by-one skip)
    let forecast_ranges: Vec<&String> = texts.iter().filter(|t| t.contains("° / ")).collect();
    assert_eq!(
        forecast_ranges.len(),
        3,
        "Western-Hemisphere evening forecast must preserve all 3 future days: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("CHICAGO 🌍\u{fffd}")),
        "expected decoded surrogate pair 🌍 and U+FFFD replacement in {texts:?}"
    );

    // Verify invalid \uXXXX hex does not crash or corrupt parsing (falls back cleanly to wttr.in)
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        r#"{"current":{"temperature_2m":10},"bad":"\u12G4"}"#,
    );
    host.set_http_route(
        "wttr.in",
        200,
        json!({
            "current_condition": [{
                "temp_C": "12",
                "temp_F": "54",
                "FeelsLikeC": "11",
                "FeelsLikeF": "52",
                "windspeedKmph": "8",
                "windspeedMiles": "5",
                "humidity": "70",
                "weatherCode": "116"
            }],
            "weather": [
                {"date": "2000-01-01", "maxtempC": "15", "mintempC": "8", "hourly": [{"time": "1200", "weatherCode": "113"}]},
                {"date": "2000-01-02", "maxtempC": "16", "mintempC": "9", "hourly": [{"time": "1200", "weatherCode": "116"}]},
                {"date": "2000-01-03", "maxtempC": "17", "mintempC": "10", "hourly": [{"time": "1200", "weatherCode": "119"}]},
                {"date": "2000-01-04", "maxtempC": "18", "mintempC": "11", "hourly": [{"time": "1200", "weatherCode": "308"}]}
            ]
        })
        .to_string(),
    );
    mgr.on_action("omarchy.weather", "refresh", Value::Null)
        .expect("refresh falls back on malformed JSON");
    let wttr_panel = mgr
        .render_panel("omarchy.weather", &PanelCtx::default())
        .expect("wttr panel rendered");
    let mut wttr_texts = Vec::new();
    collect_texts(&wttr_panel, &mut wttr_texts);
    let wttr_ranges: Vec<&String> = wttr_texts.iter().filter(|t| t.contains("° / ")).collect();
    assert_eq!(
        wttr_ranges.len(),
        3,
        "wttr.in Western-Hemisphere evening must also keep all 3 future days"
    );

    // LuauPanelSurface `key` action compatibility: Enter opens location editor, Escape closes it
    mgr.on_action("omarchy.weather", "key", json!({"key": "Enter"}))
        .expect("key Enter opens editor");
    let editing_panel = mgr
        .render_panel("omarchy.weather", &PanelCtx::default())
        .expect("editing panel");
    let mut edit_texts = Vec::new();
    collect_texts(&editing_panel, &mut edit_texts);
    assert!(edit_texts.iter().any(|t| t == "✕"));
    mgr.on_action("omarchy.weather", "key", json!({"key": "Escape"}))
        .expect("key Escape exits editor");
}

#[test]
fn regression_elsewhen_inline_editor_guards_wrapped_daylight_globe_shading_click_and_json() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        sample_elsewhen_batch_weather_json(),
    );
    // GitHub profile JSON testing \uXXXX surrogate pair (🚀), lone surrogate, \b, and \f in greetings.luau decoder
    host.set_http_route(
        "api.github.com/users/astro",
        200,
        r#"{"login":"astro","name":"Ada \uD83D\uDE80\uD800\b\f","avatar_url":"https://avatars.githubusercontent.com/u/99"}"#,
    );
    // High-latitude summer midnight-wrapping daylight & twilight in Chicago local time (UTC-5, midnight = 05:00 UTC):
    // dawn = 02:30 local (07:30 UTC = 27_000s), sunrise = 03:00 local (08:00 UTC = 28_800s),
    // sunset = 00:30 local (05:30 UTC = 19_800s < sunrise), dusk = 01:00 local (06:00 UTC = 21_600s < dawn)
    host.set_daylight_offsets(27_000, 28_800, 19_800, 21_600);

    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.elsewhen"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load elsewhen");

    // 1. Verify midnight-wrapping DaylightStrip emits 2 twilight rects + 2 daylight rects per city
    let list_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("list panel");
    let mut canvases = Vec::new();
    collect_canvases(&list_panel, &mut canvases);
    let (_, _, _, first_strip_ops) = canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-strip-1"))
        .expect("first daylight strip");
    let daylight_rects = first_strip_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Rect { fill: Some(f), .. } if f == "#e5c73666"))
        .count();
    let twilight_rects = first_strip_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Rect { fill: Some(f), .. } if f == "#7aa2f733"))
        .count();
    assert_eq!(
        daylight_rects, 2,
        "midnight-wrapping daylight must render two rect spans"
    );
    assert_eq!(
        twilight_rects, 2,
        "midnight-wrapping twilight must render two rect spans"
    );

    // 2. Verify JSON surrogate pair + lone surrogate + \b/\f in greetings.luau via GitHub profile fetch
    mgr.on_ipc(
        "omarchy.elsewhen",
        "who",
        vec![json!("Chicago"), json!("@astro")],
    )
    .expect("ipc who @astro");
    let avatar_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel with @astro");
    let mut avatar_texts = Vec::new();
    collect_texts(&avatar_panel, &mut avatar_texts);
    assert!(
        avatar_texts
            .iter()
            .any(|t| t == "Ada 🚀\u{fffd}\u{0008}\u{000c}"),
        "expected decoded surrogate pair + \\b/\\f in {avatar_texts:?}"
    );

    // 3. Verify destructive shortcuts (Backspace/Delete/t/l/Space) do NOT run while inline editors/pickers are open
    for open_action in [
        ("edit_people", json!(1)),
        ("open_add_search", Value::Null),
        ("open_here_picker", Value::Null),
    ] {
        mgr.on_action("omarchy.elsewhen", open_action.0, open_action.1)
            .expect("open inline editor");
        for (act, k) in [
            ("panel_key", "Backspace"),
            ("key", "Delete"),
            ("key", "t"),
            ("panel_key", "l"),
            ("key", "Space"),
        ] {
            mgr.on_action("omarchy.elsewhen", act, json!({"key": k}))
                .expect("guarded key");
        }
        let times = mgr
            .on_ipc("omarchy.elsewhen", "times", vec![])
            .expect("times unchanged");
        assert_eq!(
            times.as_array().map(Vec::len),
            Some(5),
            "editor {} must prevent Delete/Backspace from removing cities",
            open_action.0
        );
        assert_ne!(
            host.config_for("omarchy.elsewhen").get("hour24"),
            Some(&json!(false)),
            "editor {} must prevent 't' from toggling hour24",
            open_action.0
        );
        mgr.on_action("omarchy.elsewhen", "key", json!({"key": "Escape"}))
            .expect("Escape closes editor");
    }

    // After closing inline editors, `key` action (LuauPanelSurface) works normally
    mgr.on_action("omarchy.elsewhen", "key", json!({"key": "t"}))
        .expect("key 't' toggles hour24");
    assert_eq!(
        host.config_for("omarchy.elsewhen").get("hour24"),
        Some(&json!(false))
    );

    // 4. Globe night-side terminator polygon: exactly ONE unbroken terminator + night shading polygon
    // Choose a subsolar point where terminator[1] is on the visible hemisphere
    host.set_subsolar(15.0, -30.0);
    mgr.on_ipc("omarchy.elsewhen", "globe", vec![])
        .expect("enter globe mode");
    let globe_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("globe panel");
    let mut globe_canvases = Vec::new();
    collect_canvases(&globe_panel, &mut globe_canvases);
    let (_, _, _, globe_ops) = globe_canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
        .expect("globe canvas");
    let night_polys = globe_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Polygon { fill: Some(f), .. } if f == "#080c1878"))
        .count();
    let term_lines = globe_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Polyline { stroke, .. } if stroke == "#e5c736aa"))
        .count();
    assert_eq!(
        night_polys, 1,
        "rotated terminator must emit exactly 1 unbroken night shading polygon"
    );
    assert_eq!(
        term_lines, 1,
        "rotated terminator must emit exactly 1 unbroken terminator polyline"
    );

    // 5. Full-night hemisphere shading: subsolar point directly opposite Chicago (41.85, -87.65) -> (-41.85, 92.35)
    host.set_subsolar(-41.85, 92.35);
    mgr.on_action("omarchy.elsewhen", "refresh", Value::Null)
        .expect("refresh subsolar");
    let dark_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("full-night globe panel");
    let mut dark_canvases = Vec::new();
    collect_canvases(&dark_panel, &mut dark_canvases);
    let (_, _, _, dark_ops) = dark_canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
        .expect("full-night globe canvas");
    let full_night_circles = dark_ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Circle { fill: Some(f), .. } if f == "#080c1878"))
        .count();
    assert_eq!(
        full_night_circles, 1,
        "full-night visible hemisphere must render a full-disc night shading circle"
    );

    // 6. globe_click marker deduplication: move focus to Dubai (index 4), fly home to Chicago,
    // click center of globe (156, 135) where both home and tracked Chicago sit -> must update focused_index to 1!
    mgr.on_action("omarchy.elsewhen", "focus_city", json!(4))
        .expect("focus Dubai");
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("fly home to Chicago");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_click",
        json!({"x": 156.0, "y": 135.0, "width": 312.0, "height": 270.0}),
    )
    .expect("globe_click Chicago");
    // Pressing 'j' from focused_index == 1 advances focus to index 2 (Sao Paulo); if home had shadowed Chicago,
    // focused_index would still be 4 and 'j' would advance to index 5 (Tokyo) instead!
    mgr.on_action("omarchy.elsewhen", "panel_key", json!({"key": "j"}))
        .expect("press j after clicking Chicago");
    let after_j_panel = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("globe panel after j");
    let mut after_j_texts = Vec::new();
    collect_texts(&after_j_panel, &mut after_j_texts);
    assert!(
        after_j_texts.iter().any(|t| t == "Sao Paulo"),
        "clicking Chicago must update focused_index to 1 so 'j' selects Sao Paulo (index 2): {after_j_texts:?}"
    );
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props.events.key.as_deref(),
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => trailing
            .as_deref()
            .and_then(|t| find_node_by_key(t, target_key)),
        _ => None,
    }
}

#[test]
fn regression_weather_negative_zero_normalization_and_panel_width_bounds() {
    let ext_dir = workspace_extensions_dir();
    let host = MockExtHost::new(ext_dir.clone());
    host.set_file(
        "/home/tester/.local/state/omarchy/settings/weather.json",
        json!({"name": "Pilot Point", "latitude": 33.4, "longitude": -96.96, "country": "DE"})
            .to_string(),
    );
    // Negative fractional values in (-0.5, 0) previously rounded via math.ceil(v - 0.5) to -0.0 -> "-0°"
    host.set_http_route(
        "api.open-meteo.com/v1/forecast",
        200,
        json!({
            "current": {
                "temperature_2m": -0.2,
                "apparent_temperature": -0.4,
                "relative_humidity_2m": 67,
                "wind_speed_10m": 31.0,
                "weather_code": 1,
                "is_day": 1
            },
            "daily": {
                "time": ["2099-06-10", "2099-06-11", "2099-06-12", "2099-06-13"],
                "weather_code": [0, 1, 2, 3],
                "temperature_2m_max": [11.0, 11.2, 13.0, 16.0],
                "temperature_2m_min": [1.0, 2.0, -0.3, -0.01]
            }
        })
        .to_string(),
    );

    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(
        &ext_dir.join("omarchy.weather"),
        runeshell_luau::ManifestSource::Bundled,
    )
    .expect("load omarchy.weather");

    for panel_w in [452.0_f32, 360.0_f32] {
        let panel = mgr
            .render_panel(
                "omarchy.weather",
                &PanelCtx {
                    width: panel_w,
                    ..PanelCtx::default()
                },
            )
            .expect("weather panel rendered");

        // 1. Negative zero regression: never emit "-0" anywhere in hero or forecast
        let mut texts = Vec::new();
        collect_texts(&panel, &mut texts);
        assert!(
            !texts.iter().any(|t| t.contains("-0")),
            "weather panel must never format negative zero (-0°), got {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "0"),
            "hero temperature -0.2°C should normalize to '0', got {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Feels 0°C"),
            "feels-like -0.4°C should normalize to 'Feels 0°C', got {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "13° / 0°"),
            "forecast low -0.3°C should render '13° / 0°', got {texts:?}"
        );

        // 2. Root container respects panel_ctx.width with NO redundant outer padding
        match &panel {
            ViewNode::Col { props, .. } => {
                assert_eq!(props.style.width, Some(panel_w));
                assert!(
                    props.style.padding.is_none(),
                    "root panel should not add redundant outer padding inside panel_card_frame"
                );
            }
            other => panic!("expected root Col, got {other:?}"),
        }

        // 3. Location bar and condition are strictly bounded inside right hero column
        let right_col_w = (panel_w - 80.0).max(180.0);
        let loc_max = match find_node_by_key(&panel, "weather-location-btn") {
            Some(ViewNode::Button { props, .. }) => props.style.max_width.expect("loc max_width"),
            other => panic!("expected weather-location-btn, got {other:?}"),
        };
        let cond_max = match find_node_by_key(&panel, "weather-condition") {
            Some(ViewNode::Text { props, .. }) => {
                assert!(props.style.ellipsize, "condition text should ellipsize");
                props.style.max_width.expect("cond max_width")
            }
            other => panic!("expected weather-condition, got {other:?}"),
        };
        assert!(
            loc_max + cond_max + 8.0 <= right_col_w + 0.01,
            "location ({loc_max}) + gap (8) + condition ({cond_max}) must fit within right column ({right_col_w})"
        );

        // 4. Forecast row spans panel_w with 3 equal flex=1 centered columns
        match find_node_by_key(&panel, "weather-forecast-row") {
            Some(ViewNode::Row { props, children }) => {
                assert_eq!(props.style.width, Some(panel_w));
                assert_eq!(children.len(), 3);
                for child in children {
                    match child {
                        ViewNode::Col { props: cprops, .. } => {
                            assert_eq!(cprops.style.flex, Some(1.0));
                            assert_eq!(cprops.style.min_width, Some(0.0));
                        }
                        other => panic!("expected forecast day Col, got {other:?}"),
                    }
                }
            }
            other => panic!("expected weather-forecast-row, got {other:?}"),
        }
    }

    // 5. Location editor input + action buttons fit strictly within right column width
    mgr.on_action("omarchy.weather", "start_edit_location", Value::Null)
        .expect("open location editor");
    let edit_panel = mgr
        .render_panel(
            "omarchy.weather",
            &PanelCtx {
                width: 452.0,
                ..PanelCtx::default()
            },
        )
        .expect("editing panel");
    let input_w = match find_node_by_key(&edit_panel, "weather-location-input") {
        Some(ViewNode::TextField { props, .. }) => props.style.width.expect("input width"),
        other => panic!("expected weather-location-input, got {other:?}"),
    };
    let reset_w = match find_node_by_key(&edit_panel, "weather-auto-reset") {
        Some(ViewNode::Button { props, .. }) => props.style.width.expect("reset width"),
        other => panic!("expected weather-auto-reset, got {other:?}"),
    };
    let cancel_w = match find_node_by_key(&edit_panel, "weather-edit-cancel") {
        Some(ViewNode::Button { props, .. }) => props.style.width.expect("cancel width"),
        other => panic!("expected weather-edit-cancel, got {other:?}"),
    };
    assert!(
        input_w + reset_w + cancel_w + 12.0 <= (452.0 - 80.0) + 0.01,
        "location editor controls must fit within right hero column"
    );
}

#[test]
fn regression_elsewhen_globe_and_list_layout_fit_strictly_within_panel_width() {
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

    // Enter 3D Globe mode and validate across common inner card widths (312, 330, 360)
    mgr.on_ipc("omarchy.elsewhen", "globe", vec![])
        .expect("enter globe mode");

    for panel_w in [312.0_f32, 330.0_f32, 360.0_f32] {
        let panel = mgr
            .render_panel(
                "omarchy.elsewhen",
                &PanelCtx {
                    width: panel_w,
                    max_height: 680.0,
                    ..PanelCtx::default()
                },
            )
            .expect("globe panel");

        // 1. Root matches panel_ctx.width with NO double outer padding
        match &panel {
            ViewNode::Col { props, .. } => {
                assert_eq!(props.style.width, Some(panel_w));
                assert!(
                    props.style.padding.is_none(),
                    "elsewhen root should not add redundant outer padding inside panel_card_frame"
                );
            }
            other => panic!("expected root Col, got {other:?}"),
        }

        // 2. Globe canvas width <= panel_w and all decluttered city labels stay inside canvas bounds
        let mut canvases = Vec::new();
        collect_canvases(&panel, &mut canvases);
        let (_, gw, gh, ops) = canvases
            .iter()
            .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
            .expect("globe canvas present");
        assert!(
            *gw <= panel_w && *gw >= 220.0,
            "globe width {gw} must fit cleanly inside panel_w {panel_w}"
        );
        assert!(*gh >= 200.0 && *gh <= 270.0);
        for op in *ops {
            if let CanvasOp::Text { x, y, text, .. } = op {
                assert!(
                    *x >= 0.0 && *x < *gw,
                    "globe label '{text}' x={x} overflows canvas width {gw}"
                );
                assert!(
                    *y >= 0.0 && *y < *gh,
                    "globe label '{text}' y={y} overflows canvas height {gh}"
                );
            }
        }

        // 3. Globe bottom toolbar buttons (List + Jump to city + Home) fit strictly inside panel_w
        let footer = find_node_by_key(&panel, "elsewhen-globe-footer").expect("globe footer");
        match footer {
            ViewNode::Row { props, children } => {
                assert_eq!(props.style.width, Some(panel_w));
                let gap = props.style.gap.unwrap_or(0.0);
                let mut total_w = 0.0_f32;
                for (idx, child) in children.iter().enumerate() {
                    if idx > 0 {
                        total_w += gap;
                    }
                    match child {
                        ViewNode::Button { props: bprops, .. } => {
                            let bw = bprops.style.width.expect(
                                "globe footer buttons must declare bounded widths to avoid w_full overflow",
                            );
                            assert!(bw > 0.0 && bw < panel_w);
                            total_w += bw;
                        }
                        other => panic!("expected Button in globe footer, got {other:?}"),
                    }
                }
                assert!(
                    total_w <= panel_w + 0.01,
                    "globe footer width {total_w} must not overflow panel_w {panel_w}"
                );
            }
            other => panic!("expected Row for elsewhen-globe-footer, got {other:?}"),
        }
    }

    // 4. Jump search box and "+ Track" button for untracked city stay bounded within panel_w
    mgr.on_action("omarchy.elsewhen", "open_jump_search", Value::Null)
        .expect("open jump search");
    let jump_panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 312.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("jump panel");
    let jump_in_w = match find_node_by_key(&jump_panel, "elsewhen-jump-input") {
        Some(ViewNode::TextField { props, .. }) => props.style.width.expect("jump input width"),
        other => panic!("expected elsewhen-jump-input, got {other:?}"),
    };
    let jump_cancel_w = match find_node_by_key(&jump_panel, "elsewhen-jump-cancel") {
        Some(ViewNode::Button { props, .. }) => props.style.width.expect("jump cancel width"),
        other => panic!("expected elsewhen-jump-cancel, got {other:?}"),
    };
    assert!(
        jump_in_w + jump_cancel_w + 6.0 <= 312.0 - 16.0,
        "jump search row must fit inside padded search box"
    );

    mgr.on_action("omarchy.elsewhen", "jump_input", json!("Sydney"))
        .expect("jump input");
    mgr.on_action("omarchy.elsewhen", "pick_jump_city", json!(1))
        .expect("pick Sydney");
    let track_panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 312.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("track panel");
    match find_node_by_key(&track_panel, "elsewhen-globe-add-selected") {
        Some(ViewNode::Button { props, .. }) => {
            let tw = props
                .style
                .width
                .expect("+ Track button must have explicit bounded width");
            assert!(tw <= 84.0, "+ Track width {tw} must stay compact");
        }
        other => panic!("expected + Track button, got {other:?}"),
    }

    // 5. List view footer (+ Add city + refresh) & danger remove buttons stay bounded within panel_w
    mgr.on_ipc("omarchy.elsewhen", "globe", vec![])
        .expect("return to list mode");
    let list_panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 312.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("list panel");
    let add_w = match find_node_by_key(&list_panel, "elsewhen-add-btn") {
        Some(ViewNode::Button { props, .. }) => props.style.width.expect("add button width"),
        other => panic!("expected elsewhen-add-btn, got {other:?}"),
    };
    let refresh_w = match find_node_by_key(&list_panel, "elsewhen-refresh-btn") {
        Some(ViewNode::Button { props, .. }) => props.style.width.expect("refresh button width"),
        other => panic!("expected elsewhen-refresh-btn, got {other:?}"),
    };
    assert!(
        add_w + refresh_w + 8.0 <= 312.01,
        "list footer buttons ({add_w} + 8 + {refresh_w}) must fit inside 312px"
    );
    match find_node_by_key(&list_panel, "elsewhen-remove-1") {
        Some(ViewNode::Button { props, .. }) => {
            let rw = props
                .style
                .width
                .expect("remove danger button must have compact explicit width");
            assert!(rw <= 28.0, "remove button width {rw} must stay compact");
        }
        other => panic!("expected elsewhen-remove-1, got {other:?}"),
    }

    // 6. Inline people editor + 8px row gap + 102px action buttons fit strictly within inner_w (290px)
    mgr.on_action("omarchy.elsewhen", "edit_people", json!(1))
        .expect("open inline people editor on row 1");
    let people_panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 312.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("list panel with people editor open");
    let inner_w = 312.0_f32 - 22.0; // card padding (2 * 10) + border (2 * 1) = 290px
    let action_col_w = 4.0 * 24.0 + 3.0 * 2.0; // 4 compact 24px action buttons + 3x2px gaps = 102px
    let row_gap = 8.0_f32;
    let editor = find_node_by_key(&people_panel, "elsewhen-people-editor-1")
        .expect("elsewhen-people-editor-1 present");
    match editor {
        ViewNode::Row { props, children } => {
            let editor_w = props
                .style
                .width
                .expect("people editor row must have explicit bounded width");
            let gap = props.style.gap.unwrap_or(0.0);
            assert!(
                editor_w + row_gap + action_col_w <= inner_w + 0.01,
                "people editor ({editor_w}) + gap ({row_gap}) + actions ({action_col_w}) overflows inner_w ({inner_w})"
            );
            assert_eq!(children.len(), 3, "expected field + Save + Cancel");
            let mut sum_w = 0.0_f32;
            for (idx, child) in children.iter().enumerate() {
                if idx > 0 {
                    sum_w += gap;
                }
                let cw = match child {
                    ViewNode::TextField { props: fp, .. } => {
                        assert_eq!(fp.events.key.as_deref(), Some("elsewhen-people-field"));
                        fp.style.width.expect("people field width")
                    }
                    ViewNode::Button { props: bp, .. } => {
                        bp.style.width.expect("people editor button width")
                    }
                    other => panic!("unexpected child in people editor: {other:?}"),
                };
                sum_w += cw;
            }
            assert!(
                sum_w <= editor_w + 0.01,
                "people editor children sum ({sum_w}) must fit within editor_w ({editor_w})"
            );
            assert!(
                sum_w + row_gap + action_col_w <= inner_w + 0.01,
                "people editor children ({sum_w}) + gap ({row_gap}) + actions ({action_col_w}) overflows inner_w ({inner_w})"
            );
        }
        other => panic!("expected Row for elsewhen-people-editor-1, got {other:?}"),
    }
}

fn selected_globe_marker_and_label_count(mgr: &mut ExtensionManager) -> ((f32, f32), usize) {
    let panel = mgr
        .render_panel(
            "omarchy.elsewhen",
            &PanelCtx {
                width: 312.0,
                max_height: 680.0,
                ..PanelCtx::default()
            },
        )
        .expect("globe panel rendered");
    let mut canvases = Vec::new();
    collect_canvases(&panel, &mut canvases);
    let (_, _, _, ops) = canvases
        .iter()
        .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
        .expect("elsewhen-globe-canvas present");
    let marker = ops
        .iter()
        .find_map(|op| match op {
            CanvasOp::Circle {
                cx,
                cy,
                fill: Some(f),
                ..
            } if f == "#f7768e" => Some((*cx, *cy)),
            _ => None,
        })
        .expect("selected city marker (#f7768e) visible on globe");
    let label_count = ops
        .iter()
        .filter(|op| matches!(op, CanvasOp::Text { .. }))
        .count();
    (marker, label_count)
}

#[test]
fn regression_elsewhen_globe_drag_cumulative_multiframe_direction_and_cancel() {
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

    // Enter globe mode centered on Chicago (focused_index = 1)
    assert_eq!(
        mgr.on_ipc("omarchy.elsewhen", "globe", vec![])
            .expect("enter globe mode"),
        json!("globe")
    );

    // At panel width 312, globe canvas is 312x262 -> center is (156, 131)
    let ((cx0, cy0), initial_labels) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        (cx0 - 156.0).abs() < 0.25,
        "expected center x≈156, got {cx0}"
    );
    assert!(
        (cy0 - 131.0).abs() < 0.25,
        "expected center y≈131, got {cy0}"
    );
    assert!(initial_labels >= 3, "expected city labels before drag");

    // 1. Multi-frame Rune drag: down -> 10 cumulative move frames (+20px right, +10px down) -> up
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({
            "phase": "down",
            "x": 156.0, "y": 131.0,
            "w": 312.0, "h": 262.0,
            "start_x": 156.0, "start_y": 131.0,
            "dx": 0.0, "dy": 0.0,
            "cancelled": false
        }),
    )
    .expect("globe_drag down");
    let ((down_x, down_y), down_labels) = selected_globe_marker_and_label_count(&mut mgr);
    assert_eq!(down_labels, 0, "dragging_globe must be true on phase=down");
    assert!((down_x - cx0).abs() < 0.01 && (down_y - cy0).abs() < 0.01);

    let mut prev_x = down_x;
    let mut prev_y = down_y;
    for step in 1..=10 {
        let dx = 2.0 * step as f64;
        let dy = 1.0 * step as f64;
        mgr.on_action(
            "omarchy.elsewhen",
            "globe_drag",
            json!({
                "phase": "move",
                "x": 156.0 + dx, "y": 131.0 + dy,
                "w": 312.0, "h": 262.0,
                "start_x": 156.0, "start_y": 131.0,
                "dx": dx, "dy": dy,
                "cancelled": false
            }),
        )
        .expect("globe_drag move");
        let ((mx, my), labels) = selected_globe_marker_and_label_count(&mut mgr);
        assert_eq!(labels, 0, "dragging_globe must stay true during move");
        assert!(
            mx > prev_x && my > prev_y,
            "step {step}: expected marker to move right & down monotonically, prev=({prev_x},{prev_y}) cur=({mx},{my})"
        );
        prev_x = mx;
        prev_y = my;
    }
    let (multiframe_x, multiframe_y) = (prev_x, prev_y);

    // Holding pointer stationary at (dx=20, dy=10) for 20 additional move frames must NOT drift or spin
    for _ in 0..20 {
        mgr.on_action(
            "omarchy.elsewhen",
            "globe_drag",
            json!({
                "phase": "move",
                "x": 176.0, "y": 141.0,
                "w": 312.0, "h": 262.0,
                "start_x": 156.0, "start_y": 131.0,
                "dx": 20.0, "dy": 10.0,
                "cancelled": false
            }),
        )
        .expect("stationary globe_drag move");
    }
    let ((held_x, held_y), held_labels) = selected_globe_marker_and_label_count(&mut mgr);
    assert_eq!(held_labels, 0);
    assert!(
        (held_x - multiframe_x).abs() < 0.001 && (held_y - multiframe_y).abs() < 0.001,
        "stationary drag must not accumulate spin or drift to the pole: before=({multiframe_x},{multiframe_y}) after=({held_x},{held_y})"
    );

    // Releasing (phase=up) ends dragging_globe cleanly so labels reappear
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({
            "phase": "up",
            "x": 176.0, "y": 141.0,
            "w": 312.0, "h": 262.0,
            "start_x": 156.0, "start_y": 131.0,
            "dx": 20.0, "dy": 10.0,
            "cancelled": false
        }),
    )
    .expect("globe_drag up");
    let ((up_x, up_y), up_labels) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        up_labels >= 3,
        "dragging_globe must reset to false on phase=up"
    );
    assert!((up_x - multiframe_x).abs() < 0.001 && (up_y - multiframe_y).abs() < 0.001);

    // 2. Compare against a single-frame drag of the same total (dx=20, dy=10): MUST be identical (zero runaway!)
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("reset to Chicago");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "down", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("single down");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "move", "w": 312.0, "h": 262.0, "dx": 20.0, "dy": 10.0, "cancelled": false}),
    )
    .expect("single move");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": 20.0, "dy": 10.0, "cancelled": false}),
    )
    .expect("single up");
    let ((single_x, single_y), _) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        (single_x - multiframe_x).abs() < 0.01 && (single_y - multiframe_y).abs() < 0.01,
        "10-frame drag ({multiframe_x},{multiframe_y}) must match 1-frame drag ({single_x},{single_y})"
    );

    // 3. Verify natural grab-the-globe direction and ~1:1 cursor tracking on all 4 cardinal axes
    for (label, dx, dy) in [
        ("right", 20.0_f64, 0.0_f64),
        ("left", -20.0_f64, 0.0_f64),
        ("down", 0.0_f64, 20.0_f64),
        ("up", 0.0_f64, -20.0_f64),
    ] {
        mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
            .expect("fly_home");
        mgr.on_action(
            "omarchy.elsewhen",
            "globe_drag",
            json!({"phase": "down", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": false}),
        )
        .expect("cardinal down");
        mgr.on_action(
            "omarchy.elsewhen",
            "globe_drag",
            json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": dx, "dy": dy, "cancelled": false}),
        )
        .expect("cardinal up");
        let ((px, py), labels) = selected_globe_marker_and_label_count(&mut mgr);
        assert!(labels >= 3, "{label}: labels must be restored after up");
        let moved_x = px - cx0;
        let moved_y = py - cy0;
        assert!(
            (moved_x - dx as f32).abs() < 2.5,
            "{label}: expected grabbed marker Δx≈{dx}, got {moved_x} (px={px})"
        );
        assert!(
            (moved_y - dy as f32).abs() < 2.5,
            "{label}: expected grabbed marker Δy≈{dy}, got {moved_y} (py={py})"
        );
    }

    // 4. Cancelled drag restores the exact pre-drag globe orientation
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("fly_home before cancel");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "down", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("cancel down");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "move", "w": 312.0, "h": 262.0, "dx": 60.0, "dy": 45.0, "cancelled": false}),
    )
    .expect("cancel move");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": 60.0, "dy": 45.0, "cancelled": true}),
    )
    .expect("cancel up");
    let ((restored_x, restored_y), restored_labels) =
        selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        restored_labels >= 3,
        "cancelled drag must clear dragging_globe"
    );
    assert!(
        (restored_x - cx0).abs() < 0.01 && (restored_y - cy0).abs() < 0.01,
        "cancelled drag must restore exact start position: expected ({cx0},{cy0}), got ({restored_x},{restored_y})"
    );

    // 5. Synthetic move without prior down lazily snapshots start orientation (no runaway)
    for step in 1..=5 {
        mgr.on_action(
            "omarchy.elsewhen",
            "globe_drag",
            json!({"phase": "move", "w": 312.0, "h": 262.0, "dx": 4.0 * step as f64, "dy": 0.0, "cancelled": false}),
        )
        .expect("lazy move");
    }
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": 20.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("lazy up");
    let ((lazy_x, _), lazy_labels) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(lazy_labels >= 3);
    assert!(
        ((lazy_x - cx0) - 20.0).abs() < 2.5,
        "lazy move sequence must rotate by 20px equivalent, got Δx={}",
        lazy_x - cx0
    );

    // 6. Consecutive drag starts cleanly from previous resting orientation (does not snap back to Chicago)
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "down", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("second down");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": 20.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("second up");
    let ((second_x, _), _) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        second_x > lazy_x + 12.0,
        "second drag must continue from first resting point: first={lazy_x}, second={second_x}"
    );

    // 7. Legacy payload without `phase`: `{dx, dy, ended: false}` followed by `{dx: 0, dy: 0, ended: true}`
    // must preserve the rotated orientation and restore city labels (never snap back to start).
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("fly_home before legacy drag");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"dx": 25.0, "dy": -12.0, "ended": false}),
    )
    .expect("legacy globe_drag active");
    let ((legacy_mid_x, legacy_mid_y), legacy_mid_labels) =
        selected_globe_marker_and_label_count(&mut mgr);
    assert_eq!(
        legacy_mid_labels, 0,
        "legacy drag with ended=false must keep dragging_globe=true"
    );
    assert!(
        legacy_mid_x > cx0 + 10.0 && legacy_mid_y < cy0 - 5.0,
        "legacy drag must rotate globe from center ({cx0},{cy0}), got ({legacy_mid_x},{legacy_mid_y})"
    );
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"dx": 0.0, "dy": 0.0, "ended": true}),
    )
    .expect("legacy globe_drag ended");
    let ((legacy_end_x, legacy_end_y), legacy_end_labels) =
        selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        legacy_end_labels >= 3,
        "legacy ended=true must restore city labels"
    );
    assert!(
        (legacy_end_x - legacy_mid_x).abs() < 0.01 && (legacy_end_y - legacy_mid_y).abs() < 0.01,
        "legacy ended=true with dx=0,dy=0 must preserve rotation: mid=({legacy_mid_x},{legacy_mid_y}) end=({legacy_end_x},{legacy_end_y})"
    );

    // 8. Wheel rotation clears any active drag snapshot so a subsequent cancelled up cannot snap back
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("fly_home before wheel");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "down", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("drag down before wheel");
    mgr.on_action("omarchy.elsewhen", "globe_wheel", json!({"dy": 1.0}))
        .expect("globe_wheel");
    let ((after_wheel_x, after_wheel_y), after_wheel_labels) =
        selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        after_wheel_labels >= 3,
        "globe_wheel must clear dragging_globe"
    );
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "w": 312.0, "h": 262.0, "dx": 0.0, "dy": 0.0, "cancelled": true}),
    )
    .expect("stale cancelled up after wheel");
    let ((post_stale_x, post_stale_y), _) = selected_globe_marker_and_label_count(&mut mgr);
    assert!(
        (post_stale_x - after_wheel_x).abs() < 0.01 && (post_stale_y - after_wheel_y).abs() < 0.01,
        "stale cancelled drag after wheel must not snap back"
    );
}

#[test]
fn regression_elsewhen_scrub_drag_and_drag_reorder_cumulative_multiframe_and_cancel() {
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

    // 1. Multi-frame cumulative dx-only scrub_drag: 10 frames reaching dx=70 on w=280 -> +6h (NOT +33h!)
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "down", "index": 1, "w": 280.0, "dx": 0.0, "cancelled": false}),
    )
    .expect("scrub down");
    for step in 1..=10 {
        mgr.on_action(
            "omarchy.elsewhen",
            "scrub_drag",
            json!({"phase": "move", "index": 1, "w": 280.0, "dx": 7.0 * step as f64, "cancelled": false}),
        )
        .expect("scrub move");
    }
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "up", "index": 1, "w": 280.0, "dx": 70.0, "cancelled": false}),
    )
    .expect("scrub up");

    let panel_6h = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel after +6h scrub");
    let mut texts_6h = Vec::new();
    collect_texts(&panel_6h, &mut texts_6h);
    assert!(
        texts_6h.iter().any(|t| t == "Scrubbing +6h"),
        "10-frame cumulative dx=70/280 must scrub exactly +6h, got {texts_6h:?}"
    );

    // Cancelled scrub_drag restores the pre-drag +6h scrub offset
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "down", "index": 1, "w": 280.0, "dx": 0.0, "cancelled": false}),
    )
    .expect("scrub cancel down");
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "move", "index": 1, "w": 280.0, "dx": -70.0, "cancelled": false}),
    )
    .expect("scrub cancel move");
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "up", "index": 1, "w": 280.0, "dx": -70.0, "cancelled": true}),
    )
    .expect("scrub cancel up");
    let panel_restored = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel after cancelled scrub");
    let mut texts_restored = Vec::new();
    collect_texts(&panel_restored, &mut texts_restored);
    assert!(
        texts_restored.iter().any(|t| t == "Scrubbing +6h"),
        "cancelled scrub_drag must restore +6h offset, got {texts_restored:?}"
    );

    // 2. Multi-frame cumulative drag_reorder on an UNFOCUSED city (London, index 3 while Chicago=1 is focused)
    let city_order = |m: &mut ExtensionManager| -> Vec<String> {
        m.on_ipc("omarchy.elsewhen", "times", vec![])
            .expect("ipc times")
            .as_array()
            .expect("times array")
            .iter()
            .filter_map(|r| r.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect()
    };
    assert_eq!(
        city_order(&mut mgr),
        vec!["Chicago", "Sao Paulo", "London", "Dubai", "Tokyo"]
    );

    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "down", "index": 3, "h": 80.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("reorder down");
    for dy in [45.0, 50.0, 60.0, 70.0, 80.0, 80.0, 80.0] {
        mgr.on_action(
            "omarchy.elsewhen",
            "drag_reorder",
            json!({"phase": "move", "index": 3, "h": 80.0, "dy": dy, "cancelled": false}),
        )
        .expect("reorder move");
        assert_eq!(
            city_order(&mut mgr),
            vec!["Chicago", "Sao Paulo", "Dubai", "London", "Tokyo"],
            "cumulative dy={dy} must keep London cleanly at slot 4 without oscillating or teleporting"
        );
    }
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "up", "index": 3, "h": 80.0, "dy": 80.0, "cancelled": false}),
    )
    .expect("reorder up");
    assert_eq!(
        city_order(&mut mgr),
        vec!["Chicago", "Sao Paulo", "Dubai", "London", "Tokyo"]
    );
    let persisted_cfg = host.config_for("omarchy.elsewhen");
    let persisted_names: Vec<&str> = persisted_cfg
        .get("cities")
        .and_then(Value::as_array)
        .expect("persisted cities")
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(
        persisted_names,
        vec!["Chicago", "Sao Paulo", "Dubai", "London", "Tokyo"]
    );

    // Cancelled drag_reorder (also verifying scalar `context` fallback) restores original order
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "down", "context": 1, "h": 80.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("reorder cancel down");
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "move", "context": 1, "h": 80.0, "dy": 160.0, "cancelled": false}),
    )
    .expect("reorder cancel move");
    assert_eq!(
        city_order(&mut mgr),
        vec!["Sao Paulo", "Dubai", "Chicago", "London", "Tokyo"]
    );
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "up", "context": 1, "h": 80.0, "dy": 160.0, "cancelled": true}),
    )
    .expect("reorder cancel up");
    assert_eq!(
        city_order(&mut mgr),
        vec!["Chicago", "Sao Paulo", "Dubai", "London", "Tokyo"]
    );

    // 3. scrub_drag with w = 0 and negative width falls back cleanly to 280px (dx = 70 -> +6h)
    mgr.on_action("omarchy.elsewhen", "reset_scrub", Value::Null)
        .expect("reset_scrub before fallback width test");
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "down", "index": 1, "w": 0.0, "width": -50.0, "dx": 0.0, "cancelled": false}),
    )
    .expect("scrub fallback down");
    mgr.on_action(
        "omarchy.elsewhen",
        "scrub_drag",
        json!({"phase": "up", "index": 1, "w": 0.0, "width": -50.0, "dx": 70.0, "cancelled": false}),
    )
    .expect("scrub fallback up");
    let panel_fb = mgr
        .render_panel("omarchy.elsewhen", &PanelCtx::default())
        .expect("panel after fallback width scrub");
    let mut texts_fb = Vec::new();
    collect_texts(&panel_fb, &mut texts_fb);
    assert!(
        texts_fb.iter().any(|t| t == "Scrubbing +6h"),
        "w=0 / negative width must fall back to 280 so dx=70 scrubs +6h, got {texts_fb:?}"
    );

    // 4. Stale reorder_drag snapshot invalidation when move_city / remove_city / on_config_changed mutate mid-drag
    // (a) move_city mid-drag invalidates snapshot so a trailing cancelled up does NOT revert the list
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "down", "index": 1, "h": 80.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("stale reorder down (move_city)");
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "move", "index": 1, "h": 80.0, "dy": 80.0, "cancelled": false}),
    )
    .expect("stale reorder move (move_city)");
    mgr.on_action(
        "omarchy.elsewhen",
        "move_city",
        json!({"index": 5, "delta": -1}),
    )
    .expect("move_city mid-drag");
    let after_move_mid = city_order(&mut mgr);
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "up", "index": 1, "h": 80.0, "dy": 80.0, "cancelled": true}),
    )
    .expect("trailing cancelled up after move_city");
    assert_eq!(
        city_order(&mut mgr),
        after_move_mid,
        "move_city must invalidate active reorder_drag snapshot"
    );

    // (b) remove_city mid-drag invalidates snapshot so a trailing up does NOT move a different city
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "down", "index": 1, "h": 80.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("stale reorder down (remove_city)");
    mgr.on_action("omarchy.elsewhen", "remove_city", json!(5))
        .expect("remove_city mid-drag");
    let after_remove_mid = city_order(&mut mgr);
    assert_eq!(after_remove_mid.len(), 4);
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "up", "index": 1, "h": 80.0, "dy": 160.0, "cancelled": false}),
    )
    .expect("trailing up after remove_city");
    assert_eq!(
        city_order(&mut mgr),
        after_remove_mid,
        "remove_city must invalidate active reorder_drag snapshot"
    );

    // (c) on_config_changed mid-drag invalidates snapshot so a trailing cancelled up does NOT corrupt new cities
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "down", "index": 1, "h": 80.0, "dy": 0.0, "cancelled": false}),
    )
    .expect("stale reorder down (on_config_changed)");
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "move", "index": 1, "h": 80.0, "dy": 80.0, "cancelled": false}),
    )
    .expect("stale reorder move (on_config_changed)");
    mgr.on_config_changed(
        "omarchy.elsewhen",
        json!({
            "cities": [
                {"name": "Paris", "zone": "Europe/Paris", "lat": 48.85, "lon": 2.35, "people": []},
                {"name": "Berlin", "zone": "Europe/Berlin", "lat": 52.52, "lon": 13.41, "people": []}
            ]
        }),
    )
    .expect("on_config_changed mid-drag");
    assert_eq!(city_order(&mut mgr), vec!["Paris", "Berlin"]);
    mgr.on_action(
        "omarchy.elsewhen",
        "drag_reorder",
        json!({"phase": "up", "index": 1, "h": 80.0, "dy": 80.0, "cancelled": true}),
    )
    .expect("trailing cancelled up after on_config_changed");
    assert_eq!(
        city_order(&mut mgr),
        vec!["Paris", "Berlin"],
        "on_config_changed must invalidate active reorder_drag snapshot"
    );
}

fn segments_strictly_intersect(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> bool {
    let ccw = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| -> f64 {
        (r.1 - p.1) * (q.0 - p.0) - (q.1 - p.1) * (r.0 - p.0)
    };
    let d1 = ccw(c, d, a);
    let d2 = ccw(c, d, b);
    let d3 = ccw(a, b, c);
    let d4 = ccw(a, b, d);
    let eps = 1e-6;
    ((d1 > eps && d2 < -eps) || (d1 < -eps && d2 > eps))
        && ((d3 > eps && d4 < -eps) || (d3 < -eps && d4 > eps))
}

fn polygon_has_self_intersection(poly: &[(f64, f64)]) -> bool {
    let n = poly.len();
    for i in 0..n {
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            if segments_strictly_intersect(poly[i], poly[(i + 1) % n], poly[j], poly[(j + 1) % n]) {
                return true;
            }
        }
    }
    false
}

fn point_in_polygon(px: f64, py: f64, poly: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > py) != (yj > py) {
            let x_cross = (xj - xi) * (py - yi) / (yj - yi) + xi;
            if px < x_cross {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn point_to_polyline_dist(px: f64, py: f64, line: &[(f64, f64)]) -> f64 {
    let mut best = f64::INFINITY;
    for seg in line.windows(2) {
        let (ax, ay) = seg[0];
        let (bx, by) = seg[1];
        let dx = bx - ax;
        let dy = by - ay;
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 1e-12 {
            (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let d = (px - (ax + t * dx)).hypot(py - (ay + t * dy));
        if d < best {
            best = d;
        }
    }
    best
}

fn extract_canvas_terminator_ops(
    ops: &[CanvasOp],
) -> (Option<&[CanvasPoint]>, Option<&[CanvasPoint]>, bool) {
    let mut term_line: Option<&[CanvasPoint]> = None;
    let mut night_poly: Option<&[CanvasPoint]> = None;
    let mut full_night = false;
    for op in ops {
        match op {
            CanvasOp::Polyline { points, stroke, .. } if stroke == "#e5c736aa" => {
                assert!(
                    term_line.is_none(),
                    "expected at most 1 terminator polyline, got duplicate"
                );
                term_line = Some(points.as_slice());
            }
            CanvasOp::Polygon {
                points,
                fill: Some(f),
                ..
            } if f == "#080c1878" => {
                assert!(
                    night_poly.is_none(),
                    "expected at most 1 night shading polygon, got duplicate"
                );
                night_poly = Some(points.as_slice());
            }
            CanvasOp::Circle { fill: Some(f), .. } if f == "#080c1878" => {
                full_night = true;
            }
            _ => {}
        }
    }
    (term_line, night_poly, full_night)
}

#[test]
fn elsewhen_globe_terminator_spherical_accuracy_and_simple_night_polygon() {
    let globe_path = workspace_extensions_dir().join("omarchy.elsewhen/globe.luau");
    let source = std::fs::read_to_string(&globe_path).expect("read globe.luau");

    let lua = mlua::Lua::new();
    let globe: mlua::Table = lua
        .load(&source)
        .set_name("globe.luau")
        .eval()
        .expect("eval globe.luau");

    let terminator_fn: mlua::Function = globe.get("terminator").expect("Globe.terminator");
    let solar_elev_fn: mlua::Function =
        globe.get("solar_elevation").expect("Globe.solar_elevation");
    let is_daylight_fn: mlua::Function = globe.get("is_daylight").expect("Globe.is_daylight");
    let project_fn: mlua::Function = globe.get("project").expect("Globe.project");
    let term_geom_fn: mlua::Function = globe
        .get("terminator_geometry")
        .expect("Globe.terminator_geometry");
    let visible_segs_fn: mlua::Function = globe
        .get("visible_segments")
        .expect("Globe.visible_segments");

    let make_sub = |lat: f64, lon: f64| -> mlua::Table {
        let t = lua.create_table().expect("subsolar table");
        t.set("lat", lat).expect("set lat");
        t.set("lon", lon).expect("set lon");
        t
    };

    // 1. Every point returned by Globe.terminator(subsolar) has solar elevation ~0 deg (< 0.1 deg)
    // across equinox, June solstice, December solstice, and multiple longitudes (incl. antimeridian).
    let seasons = [
        ("equinox", 0.0_f64),
        ("june_solstice", 23.44_f64),
        ("december_solstice", -23.44_f64),
        ("mid_north", 15.0_f64),
        ("mid_south", -15.0_f64),
    ];
    let sub_lons = [-179.0_f64, -90.0, -30.0, 0.0, 45.0, 90.0, 175.0];

    for (label, sub_lat) in seasons {
        for sub_lon in sub_lons {
            let sub = make_sub(sub_lat, sub_lon);
            let pts: mlua::Table = terminator_fn
                .call((sub.clone(), 72_i64))
                .expect("Globe.terminator");
            assert_eq!(
                pts.raw_len(),
                73,
                "{label} lon={sub_lon} should emit 73 points"
            );
            for i in 1..=pts.raw_len() {
                let pt: mlua::Table = pts.raw_get(i).expect("terminator point");
                let lat: f64 = pt.raw_get(1).expect("lat");
                let lon: f64 = pt.raw_get(2).expect("lon");
                let elev: f64 = solar_elev_fn
                    .call((lat, lon, sub.clone()))
                    .expect("solar_elevation");
                assert!(
                    elev.abs() < 0.1,
                    "terminator point ({lat:.3}, {lon:.3}) for {label} ({sub_lat}, {sub_lon}) has elevation {elev:.4} deg"
                );
            }
        }
    }

    // 2. Across spins (0, 90, 180, -90, plus tilted/day-crescent orientations) and view_lat tilts:
    // - Endpoints sit cleanly on the exact globe limb (radius r)
    // - Projected terminator matches Globe.project of every visible Globe.terminator point
    // - No limb-crossing chord jumps
    // - Night-side shading polygon is strictly simple (zero self-intersections)
    // - Night-side polygon agrees with Globe.is_daylight across a global lat/lon sample grid
    let r = 110.0_f64;
    let cx = 156.0_f64;
    let cy = 131.0_f64;
    let test_subs = [
        (0.0_f64, 0.0_f64),
        (23.44, -77.0),
        (-23.44, -77.0),
        (-22.6, 175.0),
        (15.0, -30.0),
    ];
    let spins = [
        -180.0_f64, -135.0, -90.0, -75.0, -30.0, 0.0, 45.0, 90.0, 135.0, 180.0,
    ];
    let view_lats = [-45.0_f64, 0.0, 20.0, 41.85, 60.0];

    for (sub_lat, sub_lon) in test_subs {
        let sub = make_sub(sub_lat, sub_lon);
        let term_pts: mlua::Table = terminator_fn
            .call((sub.clone(), 72_i64))
            .expect("Globe.terminator");
        for view_lat in view_lats {
            for spin in spins {
                let geom: mlua::Table = term_geom_fn
                    .call((spin, view_lat, sub.clone(), r, cx, cy, 48_i64))
                    .expect("terminator_geometry");
                let mode: String = geom.get("mode").expect("mode");
                if mode != "split" {
                    let center_elev: f64 = solar_elev_fn
                        .call((view_lat, spin, sub.clone()))
                        .expect("center solar_elevation");
                    if mode == "full-night" {
                        assert!(
                            center_elev <= -88.5,
                            "unexpected full-night at center_elev={center_elev}"
                        );
                    } else {
                        assert_eq!(mode, "full-day");
                        assert!(
                            center_elev >= 88.5,
                            "unexpected full-day at center_elev={center_elev}"
                        );
                    }
                    continue;
                }

                let line_tbl: mlua::Table = geom.get("line_points").expect("line_points");
                let poly_tbl: mlua::Table = geom.get("night_polygon").expect("night_polygon");
                let mut line = Vec::with_capacity(line_tbl.raw_len());
                for i in 1..=line_tbl.raw_len() {
                    let p: mlua::Table = line_tbl.raw_get(i).expect("line pt");
                    line.push((p.get::<f64>("x").expect("x"), p.get::<f64>("y").expect("y")));
                }
                let mut poly = Vec::with_capacity(poly_tbl.raw_len());
                for i in 1..=poly_tbl.raw_len() {
                    let p: mlua::Table = poly_tbl.raw_get(i).expect("poly pt");
                    poly.push((p.get::<f64>("x").expect("x"), p.get::<f64>("y").expect("y")));
                }

                // Exact limb endpoints
                let r_start = (line[0].0 - cx).hypot(line[0].1 - cy);
                let r_end = (line[line.len() - 1].0 - cx).hypot(line[line.len() - 1].1 - cy);
                assert!(
                    (r_start - r).abs() < 1e-4 && (r_end - r).abs() < 1e-4,
                    "terminator endpoints must lie on exact limb r={r}, got r_start={r_start:.4}, r_end={r_end:.4} at sub=({sub_lat},{sub_lon}) view=({view_lat},{spin})"
                );

                // Smooth polyline with no limb-crossing chord jumps
                let max_step = line
                    .windows(2)
                    .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
                    .fold(0.0_f64, f64::max);
                assert!(
                    max_step < r * 0.12,
                    "terminator polyline must not have chord jumps (max_step={max_step:.2}, r={r}) at sub=({sub_lat},{sub_lon}) view=({view_lat},{spin})"
                );

                // Strictly simple (non-self-intersecting) night polygon
                assert!(
                    !polygon_has_self_intersection(&poly),
                    "night_polygon self-intersects at sub=({sub_lat},{sub_lon}) view=({view_lat},{spin})"
                );

                // Every visible point on Globe.terminator(sub) must project directly onto line_points
                for i in 1..=term_pts.raw_len() {
                    let pt: mlua::Table = term_pts.raw_get(i).expect("term pt");
                    let lat: f64 = pt.raw_get(1).expect("lat");
                    let lon: f64 = pt.raw_get(2).expect("lon");
                    let pr: mlua::Table = project_fn
                        .call((lat, lon, spin, view_lat, r))
                        .expect("Globe.project");
                    let vis: bool = pr.get("visible").expect("visible");
                    if vis {
                        let px = cx + pr.get::<f64>("x").expect("x");
                        let py = cy + pr.get::<f64>("y").expect("y");
                        let dist = point_to_polyline_dist(px, py, &line);
                        assert!(
                            dist < 0.6,
                            "visible terminator city ({lat:.2},{lon:.2}) projected to ({px:.2},{py:.2}) is {dist:.3}px off terminator polyline at sub=({sub_lat},{sub_lon}) view=({view_lat},{spin})"
                        );
                    }
                }

                // Sample grid of cities inside the visible disc agrees with Globe.is_daylight
                for lat in [-60.0_f64, -30.0, 0.0, 30.0, 60.0] {
                    for lon in [-150.0_f64, -90.0, -30.0, 30.0, 90.0, 150.0] {
                        let pr: mlua::Table = project_fn
                            .call((lat, lon, spin, view_lat, r))
                            .expect("project");
                        let cosc: f64 = pr.get("cosc").expect("cosc");
                        if cosc > 0.08 {
                            let elev: f64 = solar_elev_fn
                                .call((lat, lon, sub.clone()))
                                .expect("solar_elevation");
                            if elev.abs() > 2.0 {
                                let is_day: bool = is_daylight_fn
                                    .call((lat, lon, sub.clone()))
                                    .expect("is_daylight");
                                let px = cx + pr.get::<f64>("x").expect("x");
                                let py = cy + pr.get::<f64>("y").expect("y");
                                let in_night = point_in_polygon(px, py, &poly);
                                assert_eq!(
                                    in_night, !is_day,
                                    "night polygon mismatch for ({lat},{lon}) at sub=({sub_lat},{sub_lon}) view=({view_lat},{spin}): elev={elev:.2} is_day={is_day} in_night={in_night}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Antimeridian limb crossing via Globe.visible_segments clips cleanly to exact radius r
    let anti_pts = lua.create_table().expect("antimeridian polyline");
    for (idx, (lat, lon)) in [(0.0_f64, 175.0_f64), (0.0, -175.0)].iter().enumerate() {
        let pair = lua.create_table().expect("pair");
        pair.raw_set(1, *lat).expect("lat");
        pair.raw_set(2, *lon).expect("lon");
        anti_pts.raw_set(idx + 1, pair).expect("push");
    }
    // At spin = 90 deg, (0, 175) has cosc = cos(85 deg) > 0 (visible) and (0, -175) has cosc = cos(-265 deg) = -cos(85 deg) < 0 (invisible)
    let segs: mlua::Table = visible_segs_fn
        .call((anti_pts, 90.0_f64, 0.0_f64, r))
        .expect("visible_segments across antimeridian");
    assert_eq!(
        segs.raw_len(),
        1,
        "antimeridian crossing must emit 1 clipped segment"
    );
    let seg: mlua::Table = segs.raw_get(1).expect("seg 1");
    assert_eq!(
        seg.raw_len(),
        2,
        "antimeridian crossing must include limb exit point"
    );
    let exit_pt: mlua::Table = seg.raw_get(2).expect("exit pt");
    let exit_r = exit_pt
        .get::<f64>("x")
        .expect("x")
        .hypot(exit_pt.get::<f64>("y").expect("y"));
    assert!(
        (exit_r - r).abs() < 1e-4,
        "antimeridian limb crossing must sit at exact radius r={r}, got {exit_r:.4}"
    );
}

#[test]
fn elsewhen_terminator_tracks_globe_rotation_on_full_and_mini_globe() {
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

    // Set December solstice subsolar point near Chicago's midday longitude (-77 deg)
    // so dragging across spin exercises both day-crescent (previously self-intersecting!)
    // and night-gibbous views.
    let sub_lat = -22.6_f64;
    let sub_lon = -77.0_f64;
    host.set_subsolar(sub_lat, sub_lon);
    mgr.on_ipc("omarchy.elsewhen", "globe", vec![])
        .expect("enter globe mode");

    let panel_ctx = PanelCtx {
        width: 312.0,
        max_height: 680.0,
        ..PanelCtx::default()
    };

    struct GlobeTerminatorSnapshot {
        cx: f64,
        cy: f64,
        r: f64,
        line: Vec<(f64, f64)>,
        poly: Vec<(f64, f64)>,
        full_night: bool,
    }

    let render_both = |m: &mut ExtensionManager| -> (
        GlobeTerminatorSnapshot,
        GlobeTerminatorSnapshot,
        Vec<(f64, f64, String)>,
    ) {
        let view = m
            .render_panel("omarchy.elsewhen", &panel_ctx)
            .expect("render globe panel");
        let mut canvases = Vec::new();
        collect_canvases(&view, &mut canvases);

        let extract = |key: &str| {
            let (_, w, h, ops) = canvases
                .iter()
                .find(|(k, _, _, _)| k.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing canvas {key}"));
            let (line_opt, poly_opt, full_night) = extract_canvas_terminator_ops(ops);
            let line: Vec<(f64, f64)> = line_opt
                .unwrap_or(&[])
                .iter()
                .map(|p| (f64::from(p.x), f64::from(p.y)))
                .collect();
            let poly: Vec<(f64, f64)> = poly_opt
                .unwrap_or(&[])
                .iter()
                .map(|p| (f64::from(p.x), f64::from(p.y)))
                .collect();
            let r = if key == "elsewhen-mini-globe" {
                f64::from(*w) * 0.44
            } else {
                f64::from(w.min(*h)) * 0.42
            };
            GlobeTerminatorSnapshot {
                cx: f64::from(*w) * 0.5,
                cy: f64::from(*h) * 0.5,
                r,
                line,
                poly,
                full_night,
            }
        };

        let full = extract("elsewhen-globe-canvas");
        let mini = extract("elsewhen-mini-globe");

        // Also capture tracked city marker dots (gold=#e5c736 daylight, green=#9ece6a night)
        let (_, _, _, full_ops) = canvases
            .iter()
            .find(|(k, _, _, _)| k.as_deref() == Some("elsewhen-globe-canvas"))
            .expect("full globe canvas");
        let markers: Vec<(f64, f64, String)> = full_ops
            .iter()
            .filter_map(|op| match op {
                CanvasOp::Circle {
                    cx,
                    cy,
                    radius,
                    fill: Some(f),
                    ..
                } if (*radius - 3.5).abs() < 0.01 && (f == "#e5c736" || f == "#9ece6a") => {
                    Some((f64::from(*cx), f64::from(*cy), f.clone()))
                }
                _ => None,
            })
            .collect();

        (full, mini, markers)
    };

    let mut full_midpoints = Vec::new();
    let mut mini_midpoints = Vec::new();

    // Rotate 180+ degrees in 15 wheel increments (12 deg each) and verify every frame
    for step in 0..16 {
        let (full, mini, tracked_markers) = render_both(&mut mgr);
        for (label, snap) in [("full", &full), ("mini", &mini)] {
            assert!(
                !snap.full_night,
                "{label} globe should show split terminator at step {step}"
            );
            assert!(
                snap.line.len() >= 13 && snap.poly.len() >= 24,
                "{label} globe must emit smooth terminator + night polygon at step {step}"
            );
            let r0 = (snap.line[0].0 - snap.cx).hypot(snap.line[0].1 - snap.cy);
            let r1 = (snap.line[snap.line.len() - 1].0 - snap.cx)
                .hypot(snap.line[snap.line.len() - 1].1 - snap.cy);
            assert!(
                (r0 - snap.r).abs() < 0.15 && (r1 - snap.r).abs() < 0.15,
                "{label} terminator endpoints must touch exact limb r={:.2} at step {step}, got {r0:.2}, {r1:.2}",
                snap.r
            );
            assert!(
                !polygon_has_self_intersection(&snap.poly),
                "{label} night shading polygon must never self-intersect at step {step}"
            );
        }

        // Full and mini globe terminators must agree in normalized disc coordinates
        let full_mid = full.line[full.line.len() / 2];
        let mini_mid = mini.line[mini.line.len() / 2];
        let full_norm = (
            (full_mid.0 - full.cx) / full.r,
            (full_mid.1 - full.cy) / full.r,
        );
        let mini_norm = (
            (mini_mid.0 - mini.cx) / mini.r,
            (mini_mid.1 - mini.cy) / mini.r,
        );
        assert!(
            (full_norm.0 - mini_norm.0).hypot(full_norm.1 - mini_norm.1) < 0.03,
            "full and mini globe terminators must move in lockstep at step {step}: full={full_norm:?} mini={mini_norm:?}"
        );

        // Every visible tracked city marker's daylight color (#e5c736 vs #9ece6a) must match
        // whether its projected position lies outside vs inside BOTH full and mini night polygons!
        for (mx, my, col) in &tracked_markers {
            let dist_to_term = point_to_polyline_dist(*mx, *my, &full.line);
            if dist_to_term > 3.0 {
                let expected_night = col == "#9ece6a";
                let in_full_night = point_in_polygon(*mx, *my, &full.poly);
                assert_eq!(
                    in_full_night, expected_night,
                    "full globe night polygon disagrees with is_daylight marker {col} at ({mx:.1},{my:.1}) step {step}"
                );
                // Map the same normalized disc coordinate onto the mini globe
                let mini_x = mini.cx + (*mx - full.cx) / full.r * mini.r;
                let mini_y = mini.cy + (*my - full.cy) / full.r * mini.r;
                let in_mini_night = point_in_polygon(mini_x, mini_y, &mini.poly);
                assert_eq!(
                    in_mini_night, expected_night,
                    "mini globe night polygon disagrees with is_daylight marker {col} at step {step}"
                );
            }
        }

        full_midpoints.push(full_norm);
        mini_midpoints.push(mini_norm);

        mgr.on_action("omarchy.elsewhen", "globe_wheel", json!({"dy": 1.0}))
            .expect("spin globe by wheel");
    }

    // Verify terminator actually moved substantially across the rotation (not frozen!)
    let mut moved_steps = 0;
    for pair in full_midpoints.windows(2) {
        let delta = (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        if delta > 0.02 {
            moved_steps += 1;
        }
        assert!(
            delta < 0.65,
            "terminator must move smoothly between adjacent 12-deg steps without jumping, got delta={delta:.3}"
        );
    }
    assert!(
        moved_steps >= 12,
        "terminator midpoint must move continuously as globe rotates (moved_steps={moved_steps}, pts={full_midpoints:?})"
    );
    let mini_moved = mini_midpoints
        .windows(2)
        .filter(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) > 0.02)
        .count();
    assert!(
        mini_moved >= 12,
        "mini globe terminator must also rotate continuously (mini_moved={mini_moved})"
    );

    // Dragging the globe (both horizontal spin and vertical view_lat tilt) must also move
    // both terminators cleanly and keep night polygons simple
    let (before_drag_full, before_drag_mini, _) = render_both(&mut mgr);
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "down", "dx": 0.0, "dy": 0.0, "w": 312.0, "h": 262.0}),
    )
    .expect("drag down");
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "move", "dx": 90.0, "dy": -45.0, "w": 312.0, "h": 262.0}),
    )
    .expect("drag move");
    let (after_drag_full, after_drag_mini, _) = render_both(&mut mgr);
    assert!(!polygon_has_self_intersection(&after_drag_full.poly));
    assert!(!polygon_has_self_intersection(&after_drag_mini.poly));
    let before_mid = before_drag_full.line[before_drag_full.line.len() / 2];
    let after_mid = after_drag_full.line[after_drag_full.line.len() / 2];
    assert!(
        (after_mid.0 - before_mid.0).hypot(after_mid.1 - before_mid.1) > 8.0,
        "dragging globe must move full terminator curve"
    );
    let before_m = before_drag_mini.line[before_drag_mini.line.len() / 2];
    let after_m = after_drag_mini.line[after_drag_mini.line.len() / 2];
    assert!(
        (after_m.0 - before_m.0).hypot(after_m.1 - before_m.1) > 0.8,
        "dragging globe must move mini globe terminator curve"
    );
    mgr.on_action(
        "omarchy.elsewhen",
        "globe_drag",
        json!({"phase": "up", "dx": 90.0, "dy": -45.0, "w": 312.0, "h": 262.0}),
    )
    .expect("drag up");

    // Time scrubbing (`l` key) must refresh subsolar and move both terminators cleanly
    host.set_subsolar(15.0, 45.0);
    mgr.on_action("omarchy.elsewhen", "panel_key", json!({"key": "l"}))
        .expect("scrub +1h in globe mode");
    let (after_scrub_full, after_scrub_mini, _) = render_both(&mut mgr);
    assert!(!polygon_has_self_intersection(&after_scrub_full.poly));
    assert!(!polygon_has_self_intersection(&after_scrub_mini.poly));
    let scrub_mid = after_scrub_full.line[after_scrub_full.line.len() / 2];
    assert!(
        (scrub_mid.0 - after_mid.0).hypot(scrub_mid.1 - after_mid.1) > 10.0,
        "time scrubbing must move full globe terminator"
    );
    let scrub_mini_mid = after_scrub_mini.line[after_scrub_mini.line.len() / 2];
    assert!(
        (scrub_mini_mid.0 - after_m.0).hypot(scrub_mini_mid.1 - after_m.1) > 1.0,
        "time scrubbing must move mini globe terminator"
    );

    // Full-night check on BOTH full globe and mini globe (opposite Chicago)
    mgr.on_action("omarchy.elsewhen", "fly_home", Value::Null)
        .expect("fly home");
    host.set_subsolar(-41.85, 92.35);
    mgr.on_action("omarchy.elsewhen", "refresh", Value::Null)
        .expect("refresh full-night subsolar");
    let (dark_full, dark_mini, _) = render_both(&mut mgr);
    assert!(
        dark_full.full_night,
        "full globe must render full-night disc"
    );
    assert!(
        dark_mini.full_night,
        "mini globe must render full-night disc"
    );
}

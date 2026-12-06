//! Display cutout / notch metadata loader (`/usr/share/omarchy-platform/display-cutouts.json`).
//!
//! On laptops with a top-center camera notch (e.g. Apple Silicon / notched panels), Omarchy raises
//! the top bar thickness to at least the notch floor (`max(bar_size, notch_floor)`) and shifts the
//! center widget cluster beside the `right` zone so widgets never collide with the hardware cutout.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::surface::BarEdge;

/// Default Omarchy platform path containing per-connector display cutout definitions.
pub const DEFAULT_CUTOUTS_PATH: &str = "/usr/share/omarchy-platform/display-cutouts.json";

/// Hardware cutout / notch specification for a single display connector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotchSpec {
    /// Display connector name (e.g. `"eDP-1"`), or `"*"` for a wildcard fallback.
    #[serde(default)]
    pub connector: String,
    /// Height (thickness) of the display cutout in logical pixels.
    #[serde(default, alias = "notch_height", alias = "bar_floor", alias = "top")]
    pub height: f32,
    /// Optional width of the display cutout in logical pixels.
    #[serde(default, alias = "notch_width")]
    pub width: f32,
    /// Screen edge where the cutout is located (defaults to [`BarEdge::Top`]).
    #[serde(default)]
    pub edge: BarEdge,
    /// Optional explicit minimum bar thickness; defaults to [`Self::height`] when unset.
    #[serde(default, alias = "min_bar_height", alias = "floor")]
    pub notch_floor: Option<f32>,
}

impl NotchSpec {
    /// Returns the effective minimum bar thickness (in logical pixels) required to clear the
    /// hardware cutout.
    #[must_use]
    pub fn effective_floor(&self) -> f32 {
        let raw = self.notch_floor.unwrap_or(self.height);
        if raw.is_finite() && raw > 0.0 {
            raw
        } else {
            0.0
        }
    }

    /// Raises `bar_size` to `max(bar_size, notch_floor)` when the bar occupies the same edge as
    /// the display cutout.
    #[must_use]
    pub fn effective_bar_size(&self, bar_edge: BarEdge, bar_size: f32) -> f32 {
        let base = if bar_size.is_finite() && bar_size > 0.0 {
            bar_size
        } else {
            0.0
        };
        if self.edge == bar_edge {
            base.max(self.effective_floor())
        } else {
            base
        }
    }

    /// Returns `true` when a bar placed along `bar_edge` at `bar_size` should shift its center
    /// cluster beside the `right` zone to avoid overlapping a top-center hardware notch.
    #[must_use]
    pub fn center_beside_right(&self, bar_edge: BarEdge, bar_size: f32) -> bool {
        bar_edge == BarEdge::Top
            && self.edge == BarEdge::Top
            && self.effective_floor() > 0.0
            && bar_size.is_finite()
            && bar_size > 0.0
    }
}

/// Collection of per-connector hardware display cutout specs loaded from Omarchy platform metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayCutouts {
    by_connector: BTreeMap<String, NotchSpec>,
}

impl DisplayCutouts {
    /// Creates an empty cutout map (no notched displays).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads cutouts from [`DEFAULT_CUTOUTS_PATH`], gracefully returning an empty table if the
    /// file does not exist or cannot be parsed.
    #[must_use]
    pub fn load_default() -> Self {
        let path = Path::new(DEFAULT_CUTOUTS_PATH);
        if !path.is_file() {
            return Self::empty();
        }
        match Self::from_path(path) {
            Ok(cutouts) => cutouts,
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "ignoring unreadable display cutouts file"
                );
                Self::empty()
            }
        }
    }

    /// Loads and parses display cutouts from an arbitrary JSON file path.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or contains invalid JSON.
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
        Self::from_json(&raw)
    }

    /// Parses display cutouts JSON supporting:
    /// - Object map keyed by connector name: `{ "eDP-1": { "height": 37, "width": 200 } }`
    /// - Wrapped object: `{ "cutouts": [...] }` or `{ "displays": { ... } }`
    /// - Top-level array: `[ { "connector": "eDP-1", "height": 37 } ]`
    ///
    /// # Errors
    /// Returns an error if `raw` is not valid JSON or has an unsupported top-level type.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(raw).map_err(|err| format!("invalid cutouts JSON: {err}"))?;
        let mut by_connector = BTreeMap::new();
        parse_value_into(&value, &mut by_connector)?;
        Ok(Self { by_connector })
    }

    /// Inserts or replaces a cutout specification for its connector name.
    pub fn insert(&mut self, spec: NotchSpec) {
        if !spec.connector.is_empty() {
            self.by_connector.insert(spec.connector.clone(), spec);
        }
    }

    /// Returns `true` if no display cutouts are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_connector.is_empty()
    }

    /// Returns the number of configured connector cutout specs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_connector.len()
    }

    /// Looks up the [`NotchSpec`] for `connector`, falling back to a `"*"` wildcard entry if set.
    #[must_use]
    pub fn get(&self, connector: &str) -> Option<&NotchSpec> {
        self.by_connector
            .get(connector)
            .or_else(|| self.by_connector.get("*"))
    }

    /// Computes the effective bar thickness for `connector` along `bar_edge`, raising `bar_size`
    /// to at least the connector's notch floor when present.
    #[must_use]
    pub fn effective_bar_size(&self, connector: &str, bar_edge: BarEdge, bar_size: f32) -> f32 {
        self.get(connector)
            .map_or(bar_size, |spec| spec.effective_bar_size(bar_edge, bar_size))
    }

    /// Returns `true` when `connector` has a top hardware notch requiring the center bar cluster
    /// to be shifted beside the `right` zone.
    #[must_use]
    pub fn center_beside_right(&self, connector: &str, bar_edge: BarEdge, bar_size: f32) -> bool {
        self.get(connector)
            .is_some_and(|spec| spec.center_beside_right(bar_edge, bar_size))
    }
}

fn parse_value_into(value: &Value, out: &mut BTreeMap<String, NotchSpec>) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            for item in items {
                parse_entry(None, item, out)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            if let Some(inner) = map.get("cutouts").or_else(|| map.get("displays"))
                && (inner.is_array() || inner.is_object())
            {
                return parse_value_into(inner, out);
            }
            for (connector, entry) in map {
                if entry.is_object() || entry.is_number() {
                    parse_entry(Some(connector), entry, out)?;
                }
            }
            Ok(())
        }
        _ => Err("display cutouts JSON must be an object or array".to_owned()),
    }
}

fn parse_entry(
    key_connector: Option<&str>,
    entry: &Value,
    out: &mut BTreeMap<String, NotchSpec>,
) -> Result<(), String> {
    let mut spec = if let Some(height) = entry.as_f64() {
        NotchSpec {
            connector: key_connector.unwrap_or_default().to_owned(),
            height: height as f32,
            width: 0.0,
            edge: BarEdge::Top,
            notch_floor: None,
        }
    } else if let Some(obj) = entry.as_object() {
        let mut parsed: NotchSpec = serde_json::from_value(entry.clone())
            .map_err(|err| format!("invalid notch spec: {err}"))?;
        if parsed.connector.is_empty() {
            if let Some(name) = obj
                .get("connector")
                .or_else(|| obj.get("output"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
            {
                parsed.connector = name.to_owned();
            } else if let Some(key) = key_connector {
                parsed.connector = key.to_owned();
            }
        }
        parsed
    } else {
        return Err("each cutout entry must be an object or number".to_owned());
    };

    if spec.connector.is_empty()
        && let Some(key) = key_connector
    {
        spec.connector = key.to_owned();
    }

    if !spec.connector.is_empty() {
        out.insert(spec.connector.clone(), spec);
    }
    Ok(())
}

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};

use crate::error::LuauError;

/// Declarative action reference attached to interactive `ViewNode` events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRef {
    /// Action handler identifier passed to the extension's `on_action(state, action_id, payload)`.
    pub handler: String,
    /// Optional structured payload forwarded alongside the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

impl ActionRef {
    /// Creates an [`ActionRef`] with no payload.
    #[must_use]
    pub fn new(handler: impl Into<String>) -> Self {
        Self {
            handler: handler.into(),
            payload: None,
        }
    }

    /// Creates an [`ActionRef`] with a JSON payload.
    #[must_use]
    pub fn with_payload(handler: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            handler: handler.into(),
            payload: Some(payload),
        }
    }
}

/// Interactive event bindings and metadata shared across `ViewNode` variants.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionBinding {
    /// Optional stable reconciliation key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional tooltip string displayed by `TooltipHost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// Marks this node's layout bounds as an interactive hit region (for `OverlayInput::Regions`).
    #[serde(default)]
    pub hit_region: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_secondary_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_middle_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_double_press: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_wheel: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_hover_change: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_drag: Option<ActionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_key: Option<ActionRef>,
}

/// Four-sided padding or margin in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeInsets {
    /// Uniform insets on all four sides.
    #[must_use]
    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Symmetric vertical/horizontal insets.
    #[must_use]
    pub const fn symmetric(vertical: f32, horizontal: f32) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }
}

/// Cross-axis alignment for layout containers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

/// Main-axis distribution for layout containers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Scroll direction for [`ViewNode::Scroll`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollAxis {
    #[default]
    Vertical,
    Horizontal,
    Both,
}

/// Font weight hint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontWeight {
    Thin,
    Light,
    #[default]
    Normal,
    Medium,
    SemiBold,
    Bold,
    ExtraBold,
}

/// Horizontal text alignment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Image scaling fit mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
    None,
}

/// Optical slot sizing for [`ViewNode::BarIconButton`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarSlotKind {
    /// Standard 27px icon slot.
    #[default]
    Icon,
    /// Compact 21px status indicator slot.
    Status,
}

/// Visual button emphasis variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ButtonVariant {
    #[default]
    Default,
    Primary,
    Ghost,
    Danger,
    Pill,
}

/// Icon content source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum IconSource {
    /// Unicode glyph rendered with a font (e.g. Nerd Font or `"omarchy"`).
    Glyph(String),
    /// Raw SVG markup or asset path.
    Svg(String),
    /// Named icon token (e.g. Lucide or Catppuccin icon name).
    Named(String),
}

/// Styling properties applicable to any `ViewNode`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flex: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<EdgeInsets>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<EdgeInsets>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justify: Option<Justify>,
    #[serde(default)]
    pub clip: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    /// Theme color token (e.g. `"bar.bg"`, `"popup.bg"`, `"accent"`) or `#rrggbb[aa]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f32>,
    /// Foreground / text color token or hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<FontWeight>,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub wrap: bool,
    #[serde(default)]
    pub ellipsize: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_index: Option<i32>,
}

/// Common style + event bindings carried by every `ViewNode`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeProps {
    #[serde(default)]
    pub style: NodeStyle,
    #[serde(default)]
    pub events: ActionBinding,
}

/// Option entry for [`ViewNode::Dropdown`] and [`ViewNode::Segmented`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

/// Tick mark rendered along a [`ViewNode::Slider`] track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliderTick {
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 2D point for vector canvas primitives.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CanvasPoint {
    pub x: f32,
    pub y: f32,
}

/// 2D drawing operations for [`ViewNode::Canvas`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CanvasOp {
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f32>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Arc {
        cx: f32,
        cy: f32,
        radius: f32,
        start_angle: f32,
        end_angle: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Polyline {
        points: Vec<CanvasPoint>,
        stroke: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default)]
        closed: bool,
    },
    Polygon {
        points: Vec<CanvasPoint>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default)]
        align: TextAlign,
    },
    Pixels {
        x: f32,
        y: f32,
        width: u32,
        height: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draw_height: Option<f32>,
        /// Raw RGBA8 pixel data (`width * height * 4` bytes).
        rgba: Vec<u8>,
    },
}

/// Pure-Rust declarative UI intermediate representation lowered from Luau `ui.*` constructors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum ViewNode {
    // --- Layout ---
    Row {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Col {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Stack {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Spacer {
        #[serde(default)]
        props: NodeProps,
        #[serde(default = "default_flex")]
        flex: f32,
    },
    Scroll {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        axis: ScrollAxis,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Grid {
        #[serde(default)]
        props: NodeProps,
        columns: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_gap: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        col_gap: Option<f32>,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Box {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        children: Vec<ViewNode>,
    },

    // --- Bar & Display ---
    BarIconButton {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glyph: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default)]
        slot: BarSlotKind,
        #[serde(default)]
        active: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opacity: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Text {
        #[serde(default)]
        props: NodeProps,
        text: String,
        #[serde(default)]
        align: TextAlign,
    },
    Icon {
        #[serde(default)]
        props: NodeProps,
        source: IconSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_family: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Marquee {
        #[serde(default)]
        props: NodeProps,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_px_per_sec: Option<f32>,
        #[serde(default)]
        paused: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<f32>,
    },
    Image {
        #[serde(default)]
        props: NodeProps,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        #[serde(default)]
        symbolic_tint: bool,
        #[serde(default)]
        fit: ImageFit,
    },
    Dot {
        #[serde(default)]
        props: NodeProps,
        diameter: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border_width: Option<f32>,
    },

    // --- Panel Controls ---
    Button {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default)]
        variant: ButtonVariant,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        active: bool,
    },
    Toggle {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        checked: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    Slider {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        min: f64,
        max: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default)]
        ticks: Vec<SliderTick>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    Dropdown {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        options: Vec<ChoiceOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    Segmented {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
        options: Vec<ChoiceOption>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
    },
    TextField {
        #[serde(default)]
        props: NodeProps,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        secret: bool,
        #[serde(default)]
        autofocus: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_submit: Option<ActionRef>,
    },
    NumberField {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        #[serde(default)]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<ActionRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_commit: Option<ActionRef>,
    },
    Progress {
        #[serde(default)]
        props: NodeProps,
        fraction: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tick: Option<f32>,
        #[serde(default)]
        pulsing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_color: Option<String>,
    },
    PanelHero {
        #[serde(default)]
        props: NodeProps,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_font_family: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon_size: Option<f32>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    SectionHeader {
        #[serde(default)]
        props: NodeProps,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<Box<ViewNode>>,
    },
    Separator {
        #[serde(default)]
        props: NodeProps,
        #[serde(default)]
        vertical: bool,
    },
    MenuRow {
        #[serde(default)]
        props: NodeProps,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing_text: Option<String>,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        has_submenu: bool,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        danger: bool,
    },

    // --- 2D Vector Canvas ---
    Canvas {
        #[serde(default)]
        props: NodeProps,
        width: f32,
        height: f32,
        #[serde(default)]
        ops: Vec<CanvasOp>,
    },
}

const fn default_flex() -> f32 {
    1.0
}

impl ViewNode {
    /// Builds an isolated urgent error badge rendered when an extension throws a runtime error.
    #[must_use]
    pub fn error_badge(extension_id: &str, message: &str) -> Self {
        Self::BarIconButton {
            props: NodeProps {
                style: NodeStyle {
                    color: Some("urgent".to_owned()),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some(format!("error:{extension_id}")),
                    tooltip: Some(format!("Extension '{extension_id}' error: {message}")),
                    ..ActionBinding::default()
                },
            },
            glyph: Some("\u{f071}".to_owned()),
            svg: None,
            font_family: None,
            slot: BarSlotKind::Status,
            active: true,
            opacity: Some(1.0),
            color: Some("urgent".to_owned()),
            label: None,
        }
    }

    /// Lowers an optional Luau return value (`nil` -> `Ok(None)`, table -> `Ok(Some(ViewNode))`).
    pub fn from_lua_optional(lua: &Lua, value: Value) -> Result<Option<Self>, LuauError> {
        match value {
            Value::Nil => Ok(None),
            other => Self::from_lua_value(lua, other).map(Some),
        }
    }

    /// Lowers a Luau value produced by `ui.*` (or a plain declarative table) into a [`ViewNode`].
    pub fn from_lua_value(lua: &Lua, value: Value) -> Result<Self, LuauError> {
        lower_node(lua, value, "root")
    }
}

/// Registers the ergonomic `ui` table of declarative node constructors in a Luau VM.
pub fn register_ui_module(lua: &Lua) -> mlua::Result<Table> {
    let ui = lua.create_table()?;

    // Container constructors supporting (props?, children?) or ({ child1, child2, ... })
    for (name, kind) in [
        ("row", "row"),
        ("col", "col"),
        ("stack", "stack"),
        ("scroll", "scroll"),
        ("grid", "grid"),
        ("box", "box"),
    ] {
        let kind_str = kind.to_owned();
        let f = lua.create_function(
            move |lua, (first, second): (Option<Value>, Option<Value>)| {
                build_container_table(lua, &kind_str, first, second)
            },
        )?;
        ui.set(name, f)?;
    }

    // Spacer: ui.spacer() | ui.spacer(flex) | ui.spacer({ flex = ... })
    ui.set(
        "spacer",
        lua.create_function(|lua, arg: Option<Value>| {
            let t = match arg {
                None | Some(Value::Nil) => lua.create_table()?,
                Some(Value::Number(n)) => {
                    let t = lua.create_table()?;
                    t.set("flex", n)?;
                    t
                }
                Some(Value::Integer(n)) => {
                    let t = lua.create_table()?;
                    t.set("flex", n as f64)?;
                    t
                }
                Some(Value::Table(t)) => clone_shallow(lua, &t)?,
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "ui.spacer expects number or table, got {}",
                        other.type_name()
                    )));
                }
            };
            t.set("__node", "spacer")?;
            Ok(t)
        })?,
    )?;

    // Text: ui.text("hi") | ui.text("hi", { color = "accent" }) | ui.text({ text = "hi" })
    ui.set(
        "text",
        lua.create_function(|lua, (first, second): (Value, Option<Table>)| {
            let t = match first {
                Value::String(s) => {
                    let t = match second {
                        Some(props) => clone_shallow(lua, &props)?,
                        None => lua.create_table()?,
                    };
                    t.set("text", s)?;
                    t
                }
                Value::Table(props) => clone_shallow(lua, &props)?,
                other => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "ui.text expects string or table, got {}",
                        other.type_name()
                    )));
                }
            };
            t.set("__node", "text")?;
            Ok(t)
        })?,
    )?;

    // Separator: ui.separator() | ui.separator({ vertical = true })
    ui.set(
        "separator",
        lua.create_function(|lua, arg: Option<Table>| {
            let t = match arg {
                Some(props) => clone_shallow(lua, &props)?,
                None => lua.create_table()?,
            };
            t.set("__node", "separator")?;
            Ok(t)
        })?,
    )?;

    // Standard single-table constructors
    for (name, kind) in [
        ("bar_icon_button", "bar_icon_button"),
        ("icon", "icon"),
        ("marquee", "marquee"),
        ("image", "image"),
        ("dot", "dot"),
        ("button", "button"),
        ("toggle", "toggle"),
        ("slider", "slider"),
        ("dropdown", "dropdown"),
        ("segmented", "segmented"),
        ("text_field", "text_field"),
        ("number_field", "number_field"),
        ("progress", "progress"),
        ("panel_hero", "panel_hero"),
        ("section_header", "section_header"),
        ("menu_row", "menu_row"),
        ("canvas", "canvas"),
    ] {
        let kind_str = kind.to_owned();
        let f = lua.create_function(move |lua, props: Option<Table>| {
            let t = match props {
                Some(p) => clone_shallow(lua, &p)?,
                None => lua.create_table()?,
            };
            t.set("__node", kind_str.as_str())?;
            Ok(t)
        })?;
        ui.set(name, f)?;
    }

    // Helper: ui.action(handler, payload?) -> { handler = ..., payload = ... }
    ui.set(
        "action",
        lua.create_function(|lua, (handler, payload): (String, Option<Value>)| {
            let t = lua.create_table()?;
            t.set("handler", handler)?;
            if let Some(p) = payload {
                t.set("payload", p)?;
            }
            Ok(t)
        })?,
    )?;

    // Helper namespace: ui.draw.{rect, circle, arc, line, polyline, polygon, text, pixels}
    let draw = lua.create_table()?;
    for op_name in [
        "rect", "circle", "arc", "line", "polyline", "polygon", "text", "pixels",
    ] {
        let op_owned = op_name.to_owned();
        let f = lua.create_function(move |lua, props: Table| {
            let t = clone_shallow(lua, &props)?;
            t.set("op", op_owned.as_str())?;
            Ok(t)
        })?;
        draw.set(op_name, f)?;
    }
    ui.set("draw", draw)?;

    Ok(ui)
}

fn clone_shallow(lua: &Lua, src: &Table) -> mlua::Result<Table> {
    let dst = lua.create_table()?;
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        dst.set(k, v)?;
    }
    Ok(dst)
}

fn build_container_table(
    lua: &Lua,
    kind: &str,
    first: Option<Value>,
    second: Option<Value>,
) -> mlua::Result<Table> {
    let table = match first {
        None | Some(Value::Nil) => lua.create_table()?,
        Some(Value::Table(t)) => clone_shallow(lua, &t)?,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "ui.{kind} expects a table, got {}",
                other.type_name()
            )));
        }
    };

    if let Some(Value::Table(children)) = second {
        table.set("children", children)?;
    } else if let Some(other) = second
        && !matches!(other, Value::Nil)
    {
        return Err(mlua::Error::RuntimeError(format!(
            "ui.{kind} second argument (children) must be a table, got {}",
            other.type_name()
        )));
    }

    table.set("__node", kind)?;
    Ok(table)
}

// ============================================================================
// Luau -> Rust ViewNode Lowering
// ============================================================================

fn err(path: &str, message: impl Into<String>) -> LuauError {
    LuauError::ViewNodeLowering {
        path: path.to_owned(),
        message: message.into(),
    }
}

fn lower_node(lua: &Lua, value: Value, path: &str) -> Result<ViewNode, LuauError> {
    let table = match value {
        Value::Table(t) => t,
        other => {
            return Err(err(
                path,
                format!("expected a ViewNode table, got {}", other.type_name()),
            ));
        }
    };

    let kind: String = get_opt_string(&table, "__node", path)?
        .or(get_opt_string(&table, "node", path)?)
        .or(get_opt_string(&table, "type", path)?)
        .ok_or_else(|| {
            err(
                path,
                "missing node kind ('__node' / 'node' / 'type'); construct nodes via ui.*",
            )
        })?;

    let node_path = format!("{path}.{kind}");
    let props = lower_props(lua, &table, &node_path, kind.as_str())?;

    match kind.as_str() {
        "row" => Ok(ViewNode::Row {
            props,
            children: lower_children(lua, &table, &node_path)?,
        }),
        "col" => Ok(ViewNode::Col {
            props,
            children: lower_children(lua, &table, &node_path)?,
        }),
        "stack" => Ok(ViewNode::Stack {
            props,
            children: lower_children(lua, &table, &node_path)?,
        }),
        "box" => Ok(ViewNode::Box {
            props,
            children: lower_children(lua, &table, &node_path)?,
        }),
        "spacer" => Ok(ViewNode::Spacer {
            flex: get_opt_f32(&table, "flex", &node_path)?.unwrap_or(1.0),
            props,
        }),
        "scroll" => {
            let axis = match get_opt_string(&table, "axis", &node_path)?.as_deref() {
                None | Some("vertical") => ScrollAxis::Vertical,
                Some("horizontal") => ScrollAxis::Horizontal,
                Some("both") => ScrollAxis::Both,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.axis"),
                        format!("invalid scroll axis '{other}'"),
                    ));
                }
            };
            Ok(ViewNode::Scroll {
                props,
                axis,
                children: lower_children(lua, &table, &node_path)?,
            })
        }
        "grid" => {
            let columns = get_opt_u32(&table, "columns", &node_path)?.unwrap_or(2);
            if columns == 0 {
                return Err(err(&format!("{node_path}.columns"), "columns must be >= 1"));
            }
            Ok(ViewNode::Grid {
                props,
                columns,
                row_gap: get_opt_f32(&table, "row_gap", &node_path)?,
                col_gap: get_opt_f32(&table, "col_gap", &node_path)?,
                children: lower_children(lua, &table, &node_path)?,
            })
        }
        "bar_icon_button" => {
            let slot = match get_opt_string(&table, "slot", &node_path)?.as_deref() {
                None | Some("icon") => BarSlotKind::Icon,
                Some("status") => BarSlotKind::Status,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.slot"),
                        format!("invalid bar slot '{other}', expected 'icon' or 'status'"),
                    ));
                }
            };
            let opacity = get_opt_f32(&table, "opacity", &node_path)?;
            let color = get_opt_string(&table, "color", &node_path)?;
            Ok(ViewNode::BarIconButton {
                props,
                glyph: get_opt_string(&table, "glyph", &node_path)?,
                svg: get_opt_string(&table, "svg", &node_path)?,
                font_family: get_opt_string(&table, "font_family", &node_path)?,
                slot,
                active: get_opt_bool(&table, "active", &node_path)?.unwrap_or(false),
                opacity,
                color,
                label: get_opt_string(&table, "label", &node_path)?,
            })
        }
        "text" => {
            let text = get_req_string(&table, "text", &node_path)?;
            let align = parse_text_align(
                get_opt_string(&table, "align", &node_path)?.as_deref(),
                &format!("{node_path}.align"),
            )?;
            Ok(ViewNode::Text { props, text, align })
        }
        "icon" => {
            let source = if let Some(glyph) = get_opt_string(&table, "glyph", &node_path)? {
                IconSource::Glyph(glyph)
            } else if let Some(svg) = get_opt_string(&table, "svg", &node_path)? {
                IconSource::Svg(svg)
            } else if let Some(named) = get_opt_string(&table, "name", &node_path)? {
                IconSource::Named(named)
            } else {
                return Err(err(
                    &node_path,
                    "icon requires one of 'glyph', 'svg', or 'name'",
                ));
            };
            Ok(ViewNode::Icon {
                props,
                source,
                size: get_opt_f32(&table, "size", &node_path)?,
                font_family: get_opt_string(&table, "font_family", &node_path)?,
                color: get_opt_string(&table, "color", &node_path)?,
            })
        }
        "marquee" => Ok(ViewNode::Marquee {
            props,
            text: get_req_string(&table, "text", &node_path)?,
            max_width: get_opt_f32(&table, "max_width", &node_path)?,
            speed_px_per_sec: get_opt_f32(&table, "speed_px_per_sec", &node_path)?,
            paused: get_opt_bool(&table, "paused", &node_path)?.unwrap_or(false),
            gap: get_opt_f32(&table, "gap", &node_path)?,
        }),
        "image" => {
            let fit = match get_opt_string(&table, "fit", &node_path)?.as_deref() {
                None | Some("contain") => ImageFit::Contain,
                Some("cover") => ImageFit::Cover,
                Some("fill") => ImageFit::Fill,
                Some("none") => ImageFit::None,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.fit"),
                        format!("invalid image fit '{other}'"),
                    ));
                }
            };
            Ok(ViewNode::Image {
                props,
                source: get_req_string(&table, "source", &node_path)?,
                width: get_opt_f32(&table, "width", &node_path)?,
                height: get_opt_f32(&table, "height", &node_path)?,
                symbolic_tint: get_opt_bool(&table, "symbolic_tint", &node_path)?.unwrap_or(false),
                fit,
            })
        }
        "dot" => Ok(ViewNode::Dot {
            props,
            diameter: get_opt_f32(&table, "diameter", &node_path)?.unwrap_or(10.0),
            fill: get_opt_string(&table, "fill", &node_path)?,
            border_color: get_opt_string(&table, "border_color", &node_path)?,
            border_width: get_opt_f32(&table, "border_width", &node_path)?,
        }),
        "button" => {
            let variant = match get_opt_string(&table, "variant", &node_path)?.as_deref() {
                None | Some("default") => ButtonVariant::Default,
                Some("primary") => ButtonVariant::Primary,
                Some("ghost") => ButtonVariant::Ghost,
                Some("danger") => ButtonVariant::Danger,
                Some("pill") => ButtonVariant::Pill,
                Some(other) => {
                    return Err(err(
                        &format!("{node_path}.variant"),
                        format!("invalid button variant '{other}'"),
                    ));
                }
            };
            Ok(ViewNode::Button {
                props,
                label: get_req_string(&table, "label", &node_path)?,
                icon: get_opt_string(&table, "icon", &node_path)?,
                variant,
                disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
                active: get_opt_bool(&table, "active", &node_path)?.unwrap_or(false),
            })
        }
        "toggle" => Ok(ViewNode::Toggle {
            props,
            label: get_req_string(&table, "label", &node_path)?,
            description: get_opt_string(&table, "description", &node_path)?,
            checked: get_opt_bool(&table, "checked", &node_path)?.unwrap_or(false),
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
        }),
        "slider" => {
            let min = get_opt_f64(&table, "min", &node_path)?.unwrap_or(0.0);
            let max = get_opt_f64(&table, "max", &node_path)?.unwrap_or(100.0);
            if min > max {
                return Err(err(
                    &node_path,
                    format!("slider min ({min}) must be <= max ({max})"),
                ));
            }
            let value = get_opt_f64(&table, "value", &node_path)?.unwrap_or(min);
            let ticks = lower_slider_ticks(&table, &node_path)?;
            Ok(ViewNode::Slider {
                props,
                label: get_opt_string(&table, "label", &node_path)?,
                min,
                max,
                step: get_opt_f64(&table, "step", &node_path)?,
                value,
                unit: get_opt_string(&table, "unit", &node_path)?,
                ticks,
                disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
                on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
                on_commit: lower_opt_action(lua, &table, "on_commit", &node_path)?,
            })
        }
        "dropdown" => Ok(ViewNode::Dropdown {
            props,
            label: get_opt_string(&table, "label", &node_path)?,
            selected: get_opt_string(&table, "selected", &node_path)?,
            options: lower_choice_options(&table, &node_path)?,
            placeholder: get_opt_string(&table, "placeholder", &node_path)?,
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
        }),
        "segmented" => Ok(ViewNode::Segmented {
            props,
            selected: get_opt_string(&table, "selected", &node_path)?,
            options: lower_choice_options(&table, &node_path)?,
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
        }),
        "text_field" => Ok(ViewNode::TextField {
            props,
            value: get_opt_string(&table, "value", &node_path)?.unwrap_or_default(),
            placeholder: get_opt_string(&table, "placeholder", &node_path)?,
            secret: get_opt_bool(&table, "secret", &node_path)?.unwrap_or(false),
            autofocus: get_opt_bool(&table, "autofocus", &node_path)?.unwrap_or(false),
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
            on_submit: lower_opt_action(lua, &table, "on_submit", &node_path)?,
        }),
        "number_field" => Ok(ViewNode::NumberField {
            props,
            label: get_opt_string(&table, "label", &node_path)?,
            value: get_opt_f64(&table, "value", &node_path)?.unwrap_or(0.0),
            min: get_opt_f64(&table, "min", &node_path)?,
            max: get_opt_f64(&table, "max", &node_path)?,
            step: get_opt_f64(&table, "step", &node_path)?,
            unit: get_opt_string(&table, "unit", &node_path)?,
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            on_change: lower_opt_action(lua, &table, "on_change", &node_path)?,
            on_commit: lower_opt_action(lua, &table, "on_commit", &node_path)?,
        }),
        "progress" => Ok(ViewNode::Progress {
            props,
            fraction: get_opt_f32(&table, "fraction", &node_path)?
                .unwrap_or(0.0)
                .clamp(0.0, 1.0),
            tick: get_opt_f32(&table, "tick", &node_path)?,
            pulsing: get_opt_bool(&table, "pulsing", &node_path)?.unwrap_or(false),
            height: get_opt_f32(&table, "height", &node_path)?,
            color: get_opt_string(&table, "color", &node_path)?,
            track_color: get_opt_string(&table, "track_color", &node_path)?,
        }),
        "panel_hero" => {
            let trailing = lower_opt_child(lua, &table, "trailing", &node_path)?;
            Ok(ViewNode::PanelHero {
                props,
                icon: get_opt_string(&table, "icon", &node_path)?,
                icon_font_family: get_opt_string(&table, "icon_font_family", &node_path)?,
                icon_size: get_opt_f32(&table, "icon_size", &node_path)?,
                title: get_req_string(&table, "title", &node_path)?,
                subtitle: get_opt_string(&table, "subtitle", &node_path)?,
                trailing: trailing.map(Box::new),
            })
        }
        "section_header" => {
            let trailing = lower_opt_child(lua, &table, "trailing", &node_path)?;
            Ok(ViewNode::SectionHeader {
                props,
                title: get_req_string(&table, "title", &node_path)?,
                trailing: trailing.map(Box::new),
            })
        }
        "separator" => Ok(ViewNode::Separator {
            props,
            vertical: get_opt_bool(&table, "vertical", &node_path)?.unwrap_or(false),
        }),
        "menu_row" => Ok(ViewNode::MenuRow {
            props,
            label: get_req_string(&table, "label", &node_path)?,
            subtitle: get_opt_string(&table, "subtitle", &node_path)?,
            icon: get_opt_string(&table, "icon", &node_path)?,
            trailing_text: get_opt_string(&table, "trailing_text", &node_path)?,
            checked: get_opt_bool(&table, "checked", &node_path)?.unwrap_or(false),
            has_submenu: get_opt_bool(&table, "has_submenu", &node_path)?.unwrap_or(false),
            disabled: get_opt_bool(&table, "disabled", &node_path)?.unwrap_or(false),
            danger: get_opt_bool(&table, "danger", &node_path)?.unwrap_or(false),
        }),
        "canvas" => {
            let width = get_req_f32(&table, "width", &node_path)?;
            let height = get_req_f32(&table, "height", &node_path)?;
            let ops = lower_canvas_ops(&table, &node_path)?;
            Ok(ViewNode::Canvas {
                props,
                width,
                height,
                ops,
            })
        }
        unknown => Err(err(path, format!("unknown ViewNode kind '{unknown}'"))),
    }
}

fn lower_props(lua: &Lua, table: &Table, path: &str, kind: &str) -> Result<NodeProps, LuauError> {
    let style_table = match get_raw(table, "style", path)? {
        Value::Table(t) => Some(t),
        Value::Nil => None,
        other => {
            return Err(err(
                &format!("{path}.style"),
                format!("expected table, got {}", other.type_name()),
            ));
        }
    };
    let s = style_table.as_ref().unwrap_or(table);
    let align = if style_table.is_none() && kind == "text" {
        None
    } else {
        lower_opt_align(s, "align", path)?
    };

    let style = NodeStyle {
        width: get_opt_f32(s, "width", path)?,
        height: get_opt_f32(s, "height", path)?,
        min_width: get_opt_f32(s, "min_width", path)?,
        max_width: get_opt_f32(s, "max_width", path)?,
        min_height: get_opt_f32(s, "min_height", path)?,
        max_height: get_opt_f32(s, "max_height", path)?,
        flex: get_opt_f32(s, "flex", path)?,
        padding: lower_opt_insets(s, "padding", path)?,
        margin: lower_opt_insets(s, "margin", path)?,
        gap: get_opt_f32(s, "gap", path)?,
        align,
        justify: lower_opt_justify(s, "justify", path)?,
        clip: get_opt_bool(s, "clip", path)?.unwrap_or(false),
        opacity: get_opt_f32(s, "opacity", path)?,
        bg: get_opt_string(s, "bg", path)?,
        border_color: get_opt_string(s, "border_color", path)?,
        border_width: get_opt_f32(s, "border_width", path)?,
        radius: get_opt_f32(s, "radius", path)?,
        color: get_opt_string(s, "color", path)?,
        font_family: get_opt_string(s, "font_family", path)?,
        font_size: get_opt_f32(s, "font_size", path)?,
        font_weight: lower_opt_font_weight(s, "font_weight", path)?,
        italic: get_opt_bool(s, "italic", path)?.unwrap_or(false),
        wrap: get_opt_bool(s, "wrap", path)?.unwrap_or(false),
        ellipsize: get_opt_bool(s, "ellipsize", path)?.unwrap_or(false),
        z_index: get_opt_i32(s, "z_index", path)?,
    };

    let events = ActionBinding {
        key: get_opt_string(table, "key", path)?,
        tooltip: get_opt_string(table, "tooltip", path)?,
        hit_region: get_opt_bool(table, "hit_region", path)?.unwrap_or(false),
        on_press: lower_opt_action(lua, table, "on_press", path)?,
        on_secondary_press: lower_opt_action(lua, table, "on_secondary_press", path)?,
        on_middle_press: lower_opt_action(lua, table, "on_middle_press", path)?,
        on_double_press: lower_opt_action(lua, table, "on_double_press", path)?,
        on_wheel: lower_opt_action(lua, table, "on_wheel", path)?,
        on_hover_change: lower_opt_action(lua, table, "on_hover_change", path)?,
        on_drag: lower_opt_action(lua, table, "on_drag", path)?,
        on_key: lower_opt_action(lua, table, "on_key", path)?,
    };

    Ok(NodeProps { style, events })
}

fn lower_children(lua: &Lua, table: &Table, path: &str) -> Result<Vec<ViewNode>, LuauError> {
    let mut out = Vec::new();
    match get_raw(table, "children", path)? {
        Value::Table(list) => {
            let len = list.raw_len();
            for i in 1..=len {
                let child_val: Value = list
                    .raw_get(i)
                    .map_err(|e| err(&format!("{path}.children[{i}]"), e.to_string()))?;
                if matches!(child_val, Value::Nil) {
                    continue;
                }
                out.push(lower_node(
                    lua,
                    child_val,
                    &format!("{path}.children[{i}]"),
                )?);
            }
            return Ok(out);
        }
        Value::Nil => {}
        other => {
            return Err(err(
                &format!("{path}.children"),
                format!("expected table of child nodes, got {}", other.type_name()),
            ));
        }
    }

    // Fallback: check single `child` field or positional array entries 1..=#table
    if let Some(child) = lower_opt_child(lua, table, "child", path)? {
        out.push(child);
        return Ok(out);
    }

    let len = table.raw_len();
    for i in 1..=len {
        let child_val: Value = table
            .raw_get(i)
            .map_err(|e| err(&format!("{path}[{i}]"), e.to_string()))?;
        if matches!(child_val, Value::Nil) {
            continue;
        }
        out.push(lower_node(lua, child_val, &format!("{path}[{i}]"))?);
    }
    Ok(out)
}

fn lower_opt_child(
    lua: &Lua,
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<ViewNode>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        val => lower_node(lua, val, &format!("{path}.{key}")).map(Some),
    }
}

fn lower_opt_action(
    lua: &Lua,
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<ActionRef>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let handler = s
                .to_str()
                .map_err(|e| err(&field_path, e.to_string()))?
                .to_owned();
            Ok(Some(ActionRef {
                handler,
                payload: None,
            }))
        }
        Value::Table(t) => {
            let handler = get_opt_string(&t, "handler", &field_path)?
                .or(get_opt_string(&t, "action", &field_path)?)
                .ok_or_else(|| {
                    err(
                        &field_path,
                        "action binding table requires a 'handler' string",
                    )
                })?;
            let payload = match get_raw(&t, "payload", &field_path)? {
                Value::Nil => None,
                val => Some(
                    lua.from_value::<serde_json::Value>(val)
                        .map_err(|e| err(&format!("{field_path}.payload"), e.to_string()))?,
                ),
            };
            Ok(Some(ActionRef { handler, payload }))
        }
        other => Err(err(
            &field_path,
            format!(
                "action binding must be a handler string or {{ handler, payload }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_insets(table: &Table, key: &str, path: &str) -> Result<Option<EdgeInsets>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Integer(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Table(t) => {
            if let Some(v) =
                get_opt_f32(&t, "v", &field_path)?.or(get_opt_f32(&t, "vertical", &field_path)?)
            {
                let h = get_opt_f32(&t, "h", &field_path)?
                    .or(get_opt_f32(&t, "horizontal", &field_path)?)
                    .unwrap_or(0.0);
                return Ok(Some(EdgeInsets::symmetric(v, h)));
            }
            if let Some(h) =
                get_opt_f32(&t, "h", &field_path)?.or(get_opt_f32(&t, "horizontal", &field_path)?)
            {
                return Ok(Some(EdgeInsets::symmetric(0.0, h)));
            }
            let top = get_opt_f32(&t, "top", &field_path)?.unwrap_or(0.0);
            let right = get_opt_f32(&t, "right", &field_path)?.unwrap_or(0.0);
            let bottom = get_opt_f32(&t, "bottom", &field_path)?.unwrap_or(0.0);
            let left = get_opt_f32(&t, "left", &field_path)?.unwrap_or(0.0);
            Ok(Some(EdgeInsets {
                top,
                right,
                bottom,
                left,
            }))
        }
        other => Err(err(
            &field_path,
            format!("expected number or insets table, got {}", other.type_name()),
        )),
    }
}

fn lower_opt_align(table: &Table, key: &str, path: &str) -> Result<Option<Align>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Align::Start)),
        Some("center") => Ok(Some(Align::Center)),
        Some("end") => Ok(Some(Align::End)),
        Some("stretch") => Ok(Some(Align::Stretch)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid align '{other}'"),
        )),
    }
}

fn lower_opt_justify(table: &Table, key: &str, path: &str) -> Result<Option<Justify>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Justify::Start)),
        Some("center") => Ok(Some(Justify::Center)),
        Some("end") => Ok(Some(Justify::End)),
        Some("space-between" | "space_between" | "between") => Ok(Some(Justify::SpaceBetween)),
        Some("space-around" | "space_around" | "around") => Ok(Some(Justify::SpaceAround)),
        Some("space-evenly" | "space_evenly" | "evenly") => Ok(Some(Justify::SpaceEvenly)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid justify '{other}'"),
        )),
    }
}

fn lower_opt_font_weight(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<FontWeight>, LuauError> {
    match get_opt_string(table, key, path)?.as_deref() {
        None => Ok(None),
        Some("thin") => Ok(Some(FontWeight::Thin)),
        Some("light") => Ok(Some(FontWeight::Light)),
        Some("normal" | "regular") => Ok(Some(FontWeight::Normal)),
        Some("medium") => Ok(Some(FontWeight::Medium)),
        Some("semibold" | "semi-bold" | "semi_bold") => Ok(Some(FontWeight::SemiBold)),
        Some("bold") => Ok(Some(FontWeight::Bold)),
        Some("extrabold" | "extra-bold" | "extra_bold") => Ok(Some(FontWeight::ExtraBold)),
        Some(other) => Err(err(
            &format!("{path}.{key}"),
            format!("invalid font_weight '{other}'"),
        )),
    }
}

fn parse_text_align(raw: Option<&str>, path: &str) -> Result<TextAlign, LuauError> {
    match raw {
        None | Some("left" | "start") => Ok(TextAlign::Left),
        Some("center") => Ok(TextAlign::Center),
        Some("right" | "end") => Ok(TextAlign::Right),
        Some(other) => Err(err(path, format!("invalid text align '{other}'"))),
    }
}

fn lower_choice_options(table: &Table, path: &str) -> Result<Vec<ChoiceOption>, LuauError> {
    let field_path = format!("{path}.options");
    let list = match get_raw(table, "options", path)? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected options table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::String(s) => {
                let text = s
                    .to_str()
                    .map_err(|e| err(&item_path, e.to_string()))?
                    .to_owned();
                out.push(ChoiceOption {
                    value: text.clone(),
                    label: text,
                    icon: None,
                    disabled: false,
                });
            }
            Value::Table(t) => {
                let value = get_req_string(&t, "value", &item_path)?;
                let label =
                    get_opt_string(&t, "label", &item_path)?.unwrap_or_else(|| value.clone());
                out.push(ChoiceOption {
                    value,
                    label,
                    icon: get_opt_string(&t, "icon", &item_path)?,
                    disabled: get_opt_bool(&t, "disabled", &item_path)?.unwrap_or(false),
                });
            }
            other => {
                return Err(err(
                    &item_path,
                    format!("expected string or option table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}

fn lower_slider_ticks(table: &Table, path: &str) -> Result<Vec<SliderTick>, LuauError> {
    let field_path = format!("{path}.ticks");
    let list = match get_raw(table, "ticks", path)? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected ticks table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::Number(v) => out.push(SliderTick {
                value: v,
                label: None,
            }),
            Value::Integer(v) => out.push(SliderTick {
                value: v as f64,
                label: None,
            }),
            Value::Table(t) => out.push(SliderTick {
                value: get_req_f64(&t, "value", &item_path)?,
                label: get_opt_string(&t, "label", &item_path)?,
            }),
            other => {
                return Err(err(
                    &item_path,
                    format!("expected number or tick table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}

fn lower_canvas_ops(table: &Table, path: &str) -> Result<Vec<CanvasOp>, LuauError> {
    let ops_val = match get_raw(table, "ops", path)? {
        Value::Nil => get_raw(table, "draw", path)?,
        val => val,
    };
    let list = match ops_val {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &format!("{path}.ops"),
                format!(
                    "expected array table of draw ops, got {}",
                    other.type_name()
                ),
            ));
        }
    };

    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let op_path = format!("{path}.ops[{i}]");
        let item = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&op_path, e.to_string()))?
        {
            Value::Table(t) => t,
            Value::Nil => continue,
            other => {
                return Err(err(
                    &op_path,
                    format!("canvas op must be a table, got {}", other.type_name()),
                ));
            }
        };

        let op_kind = get_opt_string(&item, "op", &op_path)?
            .or(get_opt_string(&item, "kind", &op_path)?)
            .or(get_opt_string(&item, "type", &op_path)?)
            .or_else(|| match item.raw_get::<Value>(1) {
                Ok(Value::String(s)) => s.to_str().ok().map(|v| v.to_owned()),
                _ => None,
            })
            .ok_or_else(|| {
                err(
                    &op_path,
                    "canvas op missing kind ('op', 'kind', or positional [1])",
                )
            })?;

        let parsed = match op_kind.as_str() {
            "rect" => CanvasOp::Rect {
                x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                width: get_req_f32(&item, "width", &op_path)?,
                height: get_req_f32(&item, "height", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
                radius: get_opt_f32(&item, "radius", &op_path)?,
            },
            "circle" => CanvasOp::Circle {
                cx: get_opt_f32(&item, "cx", &op_path)?
                    .or(get_opt_f32(&item, "x", &op_path)?)
                    .unwrap_or(0.0),
                cy: get_opt_f32(&item, "cy", &op_path)?
                    .or(get_opt_f32(&item, "y", &op_path)?)
                    .unwrap_or(0.0),
                radius: get_req_f32(&item, "radius", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "arc" => CanvasOp::Arc {
                cx: get_opt_f32(&item, "cx", &op_path)?
                    .or(get_opt_f32(&item, "x", &op_path)?)
                    .unwrap_or(0.0),
                cy: get_opt_f32(&item, "cy", &op_path)?
                    .or(get_opt_f32(&item, "y", &op_path)?)
                    .unwrap_or(0.0),
                radius: get_req_f32(&item, "radius", &op_path)?,
                start_angle: get_req_f32(&item, "start_angle", &op_path)?,
                end_angle: get_req_f32(&item, "end_angle", &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "line" => CanvasOp::Line {
                x1: get_req_f32(&item, "x1", &op_path)?,
                y1: get_req_f32(&item, "y1", &op_path)?,
                x2: get_req_f32(&item, "x2", &op_path)?,
                y2: get_req_f32(&item, "y2", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?
                    .unwrap_or_else(|| "bar.fg".to_owned()),
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "polyline" => CanvasOp::Polyline {
                points: lower_canvas_points(&item, &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?
                    .unwrap_or_else(|| "bar.fg".to_owned()),
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
                closed: get_opt_bool(&item, "closed", &op_path)?.unwrap_or(false),
            },
            "polygon" | "poly" => CanvasOp::Polygon {
                points: lower_canvas_points(&item, &op_path)?,
                fill: get_opt_string(&item, "fill", &op_path)?,
                stroke: get_opt_string(&item, "stroke", &op_path)?,
                stroke_width: get_opt_f32(&item, "stroke_width", &op_path)?,
            },
            "text" => CanvasOp::Text {
                x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                text: get_req_string(&item, "text", &op_path)?,
                color: get_opt_string(&item, "color", &op_path)?,
                font_size: get_opt_f32(&item, "font_size", &op_path)?,
                font_family: get_opt_string(&item, "font_family", &op_path)?,
                align: parse_text_align(
                    get_opt_string(&item, "align", &op_path)?.as_deref(),
                    &format!("{op_path}.align"),
                )?,
            },
            "pixels" => {
                let width = get_req_u32(&item, "width", &op_path)?;
                let height = get_req_u32(&item, "height", &op_path)?;
                let rgba = lower_bytes(&item, "rgba", &op_path)?;
                let expected = (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4);
                if rgba.len() != expected {
                    return Err(err(
                        &format!("{op_path}.rgba"),
                        format!(
                            "pixels rgba length {} does not match {width}x{height}x4 ({expected})",
                            rgba.len()
                        ),
                    ));
                }
                CanvasOp::Pixels {
                    x: get_opt_f32(&item, "x", &op_path)?.unwrap_or(0.0),
                    y: get_opt_f32(&item, "y", &op_path)?.unwrap_or(0.0),
                    width,
                    height,
                    draw_width: get_opt_f32(&item, "draw_width", &op_path)?,
                    draw_height: get_opt_f32(&item, "draw_height", &op_path)?,
                    rgba,
                }
            }
            unknown => {
                return Err(err(&op_path, format!("unknown canvas op '{unknown}'")));
            }
        };
        out.push(parsed);
    }
    Ok(out)
}

fn lower_canvas_points(table: &Table, path: &str) -> Result<Vec<CanvasPoint>, LuauError> {
    let field_path = format!("{path}.points");
    let list = match get_raw(table, "points", path)? {
        Value::Table(t) => t,
        Value::Nil => return Ok(Vec::new()),
        other => {
            return Err(err(
                &field_path,
                format!("expected points array table, got {}", other.type_name()),
            ));
        }
    };
    let mut points = Vec::new();
    for i in 1..=list.raw_len() {
        let pt_path = format!("{field_path}[{i}]");
        let pt_table = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&pt_path, e.to_string()))?
        {
            Value::Table(t) => t,
            other => {
                return Err(err(
                    &pt_path,
                    format!(
                        "point must be {{ x, y }} or {{ x = .., y = .. }}, got {}",
                        other.type_name()
                    ),
                ));
            }
        };
        let x = match get_opt_f32(&pt_table, "x", &pt_path)? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 1, &pt_path)?,
        };
        let y = match get_opt_f32(&pt_table, "y", &pt_path)? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 2, &pt_path)?,
        };
        points.push(CanvasPoint { x, y });
    }
    Ok(points)
}

fn lower_bytes(table: &Table, key: &str, path: &str) -> Result<Vec<u8>, LuauError> {
    let field_path = format!("{path}.{key}");
    match get_raw(table, key, path)? {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Table(t) => {
            let len = t.raw_len();
            let mut bytes = Vec::with_capacity(len);
            for i in 1..=len {
                let val: Value = t
                    .raw_get(i)
                    .map_err(|e| err(&format!("{field_path}[{i}]"), e.to_string()))?;
                let byte = match val {
                    Value::Integer(n) if (0..=255).contains(&n) => n as u8,
                    Value::Number(n) if (0.0..=255.0).contains(&n) => n as u8,
                    other => {
                        return Err(err(
                            &format!("{field_path}[{i}]"),
                            format!("expected byte 0..=255, got {}", other.type_name()),
                        ));
                    }
                };
                bytes.push(byte);
            }
            Ok(bytes)
        }
        other => Err(err(
            &field_path,
            format!(
                "expected buffer, string, or byte array, got {}",
                other.type_name()
            ),
        )),
    }
}

// ============================================================================
// Primitive Field Extractors
// ============================================================================

fn get_raw(table: &Table, key: &str, path: &str) -> Result<Value, LuauError> {
    table
        .raw_get::<Value>(key)
        .map_err(|e| err(&format!("{path}.{key}"), e.to_string()))
}

fn get_opt_string(table: &Table, key: &str, path: &str) -> Result<Option<String>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::String(s) => s
            .to_str()
            .map(|v| Some(v.to_owned()))
            .map_err(|e| err(&format!("{path}.{key}"), e.to_string())),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected string, got {}", other.type_name()),
        )),
    }
}

fn get_req_string(table: &Table, key: &str, path: &str) -> Result<String, LuauError> {
    get_opt_string(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

fn get_opt_bool(table: &Table, key: &str, path: &str) -> Result<Option<bool>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Boolean(b) => Ok(Some(b)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected boolean, got {}", other.type_name()),
        )),
    }
}

fn get_opt_f64(table: &Table, key: &str, path: &str) -> Result<Option<f64>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(n)),
        Value::Integer(n) => Ok(Some(n as f64)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected number, got {}", other.type_name()),
        )),
    }
}

fn get_req_f64(table: &Table, key: &str, path: &str) -> Result<f64, LuauError> {
    get_opt_f64(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

fn get_opt_f32(table: &Table, key: &str, path: &str) -> Result<Option<f32>, LuauError> {
    Ok(get_opt_f64(table, key, path)?.map(|v| v as f32))
}

fn get_req_f32(table: &Table, key: &str, path: &str) -> Result<f32, LuauError> {
    Ok(get_req_f64(table, key, path)? as f32)
}

fn get_pos_f32(table: &Table, index: usize, path: &str) -> Result<f32, LuauError> {
    match table
        .raw_get::<Value>(index)
        .map_err(|e| err(path, e.to_string()))?
    {
        Value::Number(n) => Ok(n as f32),
        Value::Integer(n) => Ok(n as f32),
        other => Err(err(
            path,
            format!(
                "expected number at index {index}, got {}",
                other.type_name()
            ),
        )),
    }
}

fn get_opt_i32(table: &Table, key: &str, path: &str) -> Result<Option<i32>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Integer(n) => i32::try_from(n).map(Some).map_err(|_| {
            err(
                &format!("{path}.{key}"),
                format!("integer {n} out of i32 range"),
            )
        }),
        Value::Number(n) => Ok(Some(n as i32)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected integer, got {}", other.type_name()),
        )),
    }
}

fn get_opt_u32(table: &Table, key: &str, path: &str) -> Result<Option<u32>, LuauError> {
    match get_raw(table, key, path)? {
        Value::Nil => Ok(None),
        Value::Integer(n) if n >= 0 => Ok(Some(n as u32)),
        Value::Number(n) if n >= 0.0 => Ok(Some(n as u32)),
        other => Err(err(
            &format!("{path}.{key}"),
            format!("expected non-negative integer, got {}", other.type_name()),
        )),
    }
}

fn get_req_u32(table: &Table, key: &str, path: &str) -> Result<u32, LuauError> {
    get_opt_u32(table, key, path)?.ok_or_else(|| {
        err(
            &format!("{path}.{key}"),
            format!("missing required field '{key}'"),
        )
    })
}

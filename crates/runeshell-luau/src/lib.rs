//! Sandboxed Luau extension runtime, declarative [`ViewNode`] IR, and [`HostBridge`] API
//! for `runeshell`.
//!
//! This crate powers all `.luau` bar widgets, panels, and HUD overlays while preserving
//! `unsafe_code = "deny"` across the workspace.

pub mod api;
pub mod error;
pub mod host_bridge;
pub mod manifest;
pub mod runtime;
pub mod view_node;
pub mod watcher;

pub use api::ExtensionBindings;
pub use error::{HostError, HostResult, LuauError};
pub use host_bridge::{
    HostBridge, HttpRequest, HttpResponse, NoopHostBridge, OverlayInputMode, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
};
pub use manifest::{
    Capability, EnumOption, ExtensionKind, ExtensionManifest, ManifestSource, SettingFieldKind,
    SettingFieldSchema,
};
pub use runtime::{
    DEFAULT_INTERRUPT_BUDGET, ExtensionDiagnostics, ExtensionManager, ExtensionStatus,
    ExtensionSummary, MonitorCtx, OverlayCtx, PanelCtx,
};
pub use view_node::{
    ActionBinding, ActionRef, Align, BarSlotKind, ButtonVariant, CanvasOp, CanvasPoint,
    ChoiceOption, EdgeInsets, FontWeight, IconSource, ImageFit, Justify, NodeProps, NodeStyle,
    ScrollAxis, SliderTick, TextAlign, ViewNode, register_ui_module,
};
pub use watcher::{ExtensionWatcher, ReloadEvent};

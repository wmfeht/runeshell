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
    HostBridge, HttpRequest, HttpResponse, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, MIN_AFTER_MS,
    MIN_EVERY_MS, MIN_WALL_CLOCK_MS, NoopHostBridge, OverlayInputMode, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
};
pub use manifest::{
    Capability, EnumOption, ExtensionKind, ExtensionManifest, ManifestSource, ModalChrome,
    ModalKeyPolicy, ModalPlacement, ModalSpec, SettingFieldKind, SettingFieldSchema,
};
pub use runtime::{
    DEFAULT_INTERRUPT_BUDGET, ExtensionDiagnostics, ExtensionManager, ExtensionStatus,
    ExtensionSummary, ModalCtx, ModalOpenOutcome, MonitorCtx, OverlayCtx, PanelCtx,
};
pub use view_node::{
    ActionBinding, ActionRef, Align, BarSlotKind, BoxShadowSpec, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, EffectSequencePreset, EffectSequenceSpec, FontWeight,
    IconSource, ImageAnchor, ImageFit, Justify, LinearGradientSpec, LinearGradientStop,
    LoopOpacitySpec, LoopRotateSpec, NodeProps, NodeStyle, ScrollAxis, SliderTick, SpringSpec,
    SurfaceEffectsRole, TextAlign, TransitionSpec, ViewNode, register_ui_module,
};
pub use watcher::{ExtensionWatcher, ReloadEvent};

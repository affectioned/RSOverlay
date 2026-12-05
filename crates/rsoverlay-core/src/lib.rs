//! Shared types and lifecycle primitives used across RSOverlay crates.

pub mod bindings;
pub mod config;
pub mod crop;
pub mod dj;
pub mod headset;
pub mod kbfav;
pub mod layouts;
pub mod os_theme;
pub mod panel;
pub mod perf;
pub mod perflog;
pub mod runtime;
pub mod session;
pub mod steamvr;
pub mod sync;
pub mod sync_schema;
pub mod update;
pub mod vrcwatch;
pub mod xso_import;

pub use config::{Appearance, Config, Macro, Macros, Notify, Placement, PlacementAnchor, Preview, Render};
pub use panel::{Anchor, Panel, PanelId, PanelKind};
pub use runtime::RuntimeMode;

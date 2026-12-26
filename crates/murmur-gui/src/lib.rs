#![forbid(unsafe_code)]
//! Murmur GUI crate.
//!
//! UI ARCHITECTURE RULE (STRICT): Every view, tab, modal, inspector, and new feature UI
//! (including ACP and web/WASM views) MUST be built exclusively with `rust-glass`.
//! Do NOT add alternate UI toolkits or separate HTML/JS/React frontends.

#[cfg(target_arch = "wasm32")]
extern crate rust_glass_web as rust_glass;

pub mod agents;
pub mod app;
pub mod brands;
pub mod charts;
#[cfg(not(target_arch = "wasm32"))]
pub mod cli;
pub mod client;
pub mod fleet_strip;
pub mod platform;
pub mod requests;
pub mod tabs;
pub mod theme;
pub mod wizard;

pub use app::MurmurApp;
pub use brands::{BrandIconKey, BrandTextureAtlas};
pub use client::{ClientCommand, DaemonClientHandle, LiveDataState, NodeTarget};
pub use theme::AccentPreset;
pub use wizard::decode_murmur_logo_rgba;

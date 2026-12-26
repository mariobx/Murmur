#![forbid(unsafe_code)]
// UI ARCHITECTURE RULE (STRICT): Every tab module under `tabs/` (existing or new, including ACP)
// MUST be implemented strictly in `rust-glass` using `crate::theme` components and materials.
// Never add non-`rust-glass` widgets, alternate GUI frameworks, or separate web DOM UIs.

pub mod swarm;
pub mod models_settings;
pub mod performance;
pub mod slots;
pub mod token_peek;
pub mod traces;

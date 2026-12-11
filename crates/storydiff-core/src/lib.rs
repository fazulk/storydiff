//! Pure storydiff domain: ids, Storybook index parsing, config, verdicts, and review folding.

pub mod build;
pub mod config;
pub mod fold;
pub mod id;
pub mod result;
pub mod review;
pub mod storybook;

pub use build::*;
pub use config::*;
pub use fold::*;
pub use id::*;
pub use result::*;
pub use review::*;
pub use storybook::*;

/// Version stamped as `schema` on every persisted JSON document.
pub const SCHEMA_VERSION: u32 = 1;

/// Largest image, diff canvas, or screenshot accepted, checked before any pixel buffer exists.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

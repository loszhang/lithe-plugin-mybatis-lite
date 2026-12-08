//! MyBatis Lite — the mapper ↔ XML index behind the Lithe plugin.
//!
//! The binary in `main.rs` hosts the plugin backend; this library holds the
//! parts worth testing on their own: the workspace listing and the index.

pub mod files;
pub mod index;
pub mod paths;

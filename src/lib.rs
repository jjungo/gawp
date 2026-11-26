//! gawp: a fast, read-only, vim-flavoured git browser.

/// The version in `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod app;
pub mod config;
pub mod editor;
pub mod find;
pub mod fuzzy;
pub mod git;
pub mod highlight;
pub mod keymap;
pub mod layout;
pub mod list;
pub mod source;
pub mod theme;
pub mod ui;

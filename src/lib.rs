//! gawp: a fast, read-only, vim-flavoured git browser.

/// `git describe --tags --always --dirty` at build time.
pub const VERSION: &str = env!("GAWP_VERSION");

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

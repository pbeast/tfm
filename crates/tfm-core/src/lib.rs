//! Everything in tfm that doesn't draw: panels, masks, file operations, the viewer model,
//! previews, archives, themes, the configuration file, and the platform interface.

pub mod apple_double;
pub mod archive;
pub mod certificate;
pub mod config;
pub mod files;
pub mod git;
pub mod highlight;
pub mod markdown;
pub mod mask;
pub mod ops;
pub mod pack;
pub mod panel;
pub mod platform;
pub mod preview;
pub mod render;
pub mod secrets;
pub mod sftp;
pub mod store;
pub mod svg;
pub mod theme;
pub mod update;
pub mod viewer;

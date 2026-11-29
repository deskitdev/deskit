//! Engine behind Deskit.
//!
//! Everything here is UI-free: the CLI, the MCP server and the desktop app all
//! call into this crate and render the returned data themselves. Every public
//! result type implements `serde::Serialize` so it can be emitted as JSON
//! unchanged.

pub mod analyze;
pub mod clean;
pub mod cloud;
pub mod doctor;
pub mod env;
pub mod error;
pub mod format;
mod fsutil;
pub mod held;
pub mod install;
pub mod installers;
mod plist;
mod program;
pub mod purge;
pub mod remove;
pub mod status;
pub mod uninstall;
pub mod update;

pub use env::Env;
pub use error::{Error, Result};

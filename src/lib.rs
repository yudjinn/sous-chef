//! sous-chef: Yocto / BitBake layers from the command line and over MCP. Module declarations only; see
//! `docs/architecture.md` for the layout and the contracts.

pub mod audit;
pub mod bitbake;
pub mod complete;
pub mod config;
pub mod diff;
pub mod error;
pub mod eval;
pub mod gitcmd;
pub mod handles;
pub mod hints;
pub mod hook;
pub mod index;
pub mod lint;
pub mod mcp;
pub mod parse;
pub mod query_cli;
pub mod release;
pub mod render;
pub mod scaffold;
pub mod shadow;
pub mod term;
pub mod types;
pub mod workspace;

pub use error::{Error, Result};

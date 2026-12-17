//! One file per MCP tool, each with `pub struct Args` and
//! `pub async fn run(ctx: &Ctx, args: Args) -> Result<String>`.
//!
//! Tool tasks fill in their own file only. The registry table is `mcp::TOOLS`.

pub mod audit;
pub mod bitbake;
pub mod class;
pub mod compare;
pub mod deps;
pub mod devicetree;
pub mod diff;
pub mod image;
pub mod impact;
pub mod item;
pub mod kconfig;
pub mod layers;
pub mod lint;
pub mod log;
pub mod overrides;
pub mod pkgdata;
pub mod recipe;
pub mod scaffold;
pub mod search;
pub mod sigs;
pub mod slice;
pub mod status;
pub mod taskfuncs;
pub mod var;
pub mod var_authoritative;

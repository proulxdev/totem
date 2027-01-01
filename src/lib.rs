//! Build-time `.rbxm` prefab hydration, dehydration, promotion, and validation for
//! [Fully Managed Rojo](https://create.roblox.com/docs/projects/rojo/fully-managed)
//! projects.
//!
//! Totem provides package-style model links in Git without Roblox Packages,
//! runtime marker-swapping scripts, or duplicated copies in map `.rbxm` files.
//!
//! `totem` is primarily a CLI tool (`cargo install totem --locked`). The
//! library entry points below back the CLI and integration tests; the Rust
//! API may change between `0.x` releases.

#[doc(hidden)]
pub mod catalog;
#[doc(hidden)]
pub mod cframe;
#[doc(hidden)]
pub mod config;
#[doc(hidden)]
pub mod dehydrate;
#[doc(hidden)]
pub mod diagnostics;
#[doc(hidden)]
pub mod dom;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod hash;
#[doc(hidden)]
pub mod hydrate;
#[doc(hidden)]
pub mod promote;
#[doc(hidden)]
pub mod validate;

pub use crate::config::{DEFAULT_CONFIG_PATH, InitOptions, TotemConfig, init};
pub use crate::dehydrate::{DehydrateOptions, dehydrate};
pub use crate::diagnostics::{
    CommandOutcome, CommandReport, Diagnostic, EXIT_DIRTY_CHILD, EXIT_FAILURE, EXIT_OK,
    OutputFormat, Severity,
};
pub use crate::dom::WriteStatus;
pub use crate::error::TotemError;
pub use crate::hydrate::{HydrateOptions, hydrate};
pub use crate::promote::{PromoteOptions, promote};
pub use crate::validate::{ValidateOptions, validate, validate_dom_in_memory};

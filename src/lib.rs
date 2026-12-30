pub mod catalog;
pub mod cframe;
pub mod config;
pub mod dehydrate;
pub mod diagnostics;
pub mod dom;
pub mod error;
pub mod hash;
pub mod hydrate;
pub mod promote;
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

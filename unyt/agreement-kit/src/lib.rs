//! Tool 5, second half: check and run Smart Agreement templates.
//!
//! A template is a directory in the layout of Unyt's `smart_agreement_library`. The
//! checks turn the rules in `docs/smart_agreement_rules.md` into findings that cite
//! their section, and leave JSON Schema validation to `rave_engine`. A run uses the
//! engine that the network uses, at the revision this toolkit pins.
//!
//! The server is given one directory of templates when it starts. A caller names a
//! template in it and never a path.

mod ops;
mod rules;
mod template;
#[cfg(test)]
mod tests;

pub use ops::register;
pub use rules::{check, Finding, Severity};
pub use template::Template;

//! Tool 4: typed tools for any hApp, from a YAML manifest.
//!
//! A manifest is checked, locked into a [`Bundle`], and served through the same
//! registry as the built-in tools. There is no generated code.
//!
//! A write tool never writes. It leaves a record that a person approves with
//! `hctk approve`, and this crate has no way to use that record.

mod bundle;
mod manifest;
mod ops;
mod schema;
mod tools;
mod wire;

pub use bundle::Bundle;
pub use manifest::{Prepared, Tool};
pub use ops::register_files;
pub use tools::{check_launch, register};

#[cfg(test)]
mod tests;

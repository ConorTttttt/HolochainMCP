//! The only crate that names `rave_engine`, so a Unyt release changes one crate.
//!
//! Only the crates in `unyt/` and the tests may use it; `cargo xtask check-pins`
//! refuses it to every other one. It also keeps the seeded `rave_engine`, HDK and HDI
//! versions in `Cargo.lock`.

/// The engine that runs Smart Agreement code, and the checks on its schemas. The
/// agreement kit runs templates with the same code that the network runs.
pub use rave_engine::prelude::json_schema_validator as schema;
pub use rave_engine::prelude::{RhaiEngine, RhaiEngineOutput};
/// The types that Unyt's zomes send and receive.
pub use rave_engine::types as engine;
/// Exact decimals. Never convert an amount to a float.
pub use zfuel::{fraction::Fraction, fuel::ZFuel};

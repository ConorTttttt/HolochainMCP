//! Setting up credentials. Needs the admin port, so only a person runs it.

mod client;
mod ops;
mod store;

pub use client::{AdminClient, ChainState};
pub use ops::register;

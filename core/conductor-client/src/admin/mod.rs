//! Setting up credentials. Needs the admin port, so only a person runs it.

mod client;
mod ops;
mod store;
mod write_key;

pub use client::{AdminClient, ChainState};
pub use ops::register;
pub use write_key::{default_write_path, AskPassphrase, BundlePin, PinBundle, WriteKey};

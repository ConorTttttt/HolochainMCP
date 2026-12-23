//! Runs the fixture hApp in a throwaway conductor. For tests only.
//!
//! Needs `hc` and `holochain` on the path, so run the tests inside `nix develop`.

mod conductors;
mod fixture;
mod sandbox;

pub use conductors::Conductors;
pub use fixture::{fixture_dir, fixture_happ};
pub use sandbox::{LocalNetwork, Sandbox, APP_ID, ROLE};

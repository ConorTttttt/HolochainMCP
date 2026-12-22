//! Connects to a conductor and signs with a scoped key.
//!
//! The crate has two halves that do not mix:
//!
//! - [`AppClient`] and [`Credentials`] are all that a server needs to read. Neither
//!   has a field for an admin port, an admin connection or the agent's own key.
//! - `admin` sets the credentials up. It exists only with the `admin` feature,
//!   which `cargo xtask check-pins` refuses to the MCP server.
//!
//! The conductor enforces the scope. Nothing here checks a function name before a
//! call, because such a check would hide a grant that is too wide.

#[cfg(feature = "admin")]
pub mod admin;
mod app;
mod credentials;
mod error;

pub use app::AppClient;
pub use credentials::{default_path, Credentials};
pub use error::conductor_error;

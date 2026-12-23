//! Tool 5, first half: `unyt.payment.draft` and `unyt.draft_match`.
//!
//! A draft is a Unyt app link. A person opens it in Unyt, reads the filled-in form and
//! submits it, and Unyt signs with its own keystore. Nothing here holds a key that can
//! spend, and `cargo xtask check-pins` keeps it from gaining one: the toolkit's keys
//! cannot call `create_commitment`, `create_proposal`, `create_parked_spend` or
//! `execute_rave`. The limits in a profile stop unsuitable drafts early. They are not a
//! spending control, because anyone can edit a link.

mod agreement;
mod draft;
pub mod link;
mod matching;

pub use draft::register;

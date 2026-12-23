//! Reads the bundles that a new write key is for.

use hctk_conductor_client::admin::{BundlePin, PinBundle};
use hctk_happ_manifest::Bundle;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use std::path::Path;

pub struct Bundles;

impl PinBundle for Bundles {
    fn pin(&self, cx: &Ctx, directory: &Path, dna_hash: &str) -> Result<BundlePin, ToolError> {
        let bundle = Bundle::load(directory)?;
        bundle.check_profile(cx)?;
        if !bundle.dna_hashes().iter().any(|hash| hash == dna_hash) {
            return Err(ToolError::new(
                ErrorCode::DnaHashMismatch,
                format!(
                    "the bundle in {} is not for DNA {dna_hash}",
                    directory.display()
                ),
            ));
        }
        if !bundle.tools().iter().any(|tool| tool.writes()) {
            return Err(ToolError::invalid_input(format!(
                "the bundle in {} has no tool that writes",
                directory.display()
            )));
        }
        Ok(BundlePin {
            name: bundle.name().to_owned(),
            sha256: bundle.sha256().to_owned(),
        })
    }
}

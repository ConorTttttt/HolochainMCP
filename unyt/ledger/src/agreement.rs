//! An agreement with every version of it that can be found, for deciding whether an app
//! link may name it.

use crate::reader::Source;
use hctk_ops::{Ctx, ToolError};
use hctk_unyt_types::engine::entries::{CodeTemplateExt, SmartAgreementExt};
use holo_hash::ActionHash;

pub struct Agreement {
    /// Newest first, and never empty.
    pub versions: Vec<SmartAgreementExt>,
    /// Whether Unyt lists it in a folder. An agreement without a tag is in none, and then
    /// `versions` has only the one that was named and older ones.
    pub listed: bool,
    /// The template of the newest version.
    pub template: CodeTemplateExt,
    /// Whether the newest version runs once, and has run.
    pub has_run: bool,
}

impl Agreement {
    pub fn newest(&self) -> &SmartAgreementExt {
        &self.versions[0]
    }
}

impl Source {
    /// An agreement, by the hash of any version of it. A recording holds none.
    pub async fn agreement(&self, cx: &Ctx, id: &ActionHash) -> Result<Agreement, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => crate::reader::agreement(session, cx, id).await,
            Self::Recording(_) => Err(ToolError::invalid_input(
                "a recording holds no agreements, so an agreement needs a conductor",
            )),
        }
    }
}

//! `hctk approval verify`: checks the receipts of the writes that a person approved.

use async_trait::async_trait;
use hctk_approval::{Receipt, Store};
use hctk_conductor_client::admin::{default_write_path, AskPassphrase, WriteKey};
use hctk_ops::{Ctx, Effect, OpMeta, Operation, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// A full check waits for a person to type.
const ATTENDED: Duration = Duration::from_secs(15 * 60);

pub struct Verify(pub Arc<dyn AskPassphrase>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyIn {
    /// Ask for the passphrase too, which proves that the public key is the right one
    #[serde(default)]
    full: bool,
    /// The sealed write key, if not in the default place
    write_key: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Check {
    /// Each receipt fits the public key in the write-key file. Whoever can write to that
    /// file and to the receipts could have replaced both.
    Quick,
    /// The passphrase also proved that the public key is the one it was sealed with.
    Full,
}

#[derive(Serialize, JsonSchema)]
pub struct VerifyOut {
    check: Check,
    /// How many writes were approved with this key. Receipts missing from the end cannot
    /// be detected, so compare this with what you remember.
    receipts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    last: Option<Receipt>,
    /// The file that holds the chain.
    file: String,
    /// Chains of write keys that were replaced. They are not checked, but an approval
    /// that one of them names stays used.
    earlier: Vec<String>,
}

#[async_trait]
impl Operation for Verify {
    type In = VerifyIn;
    type Out = VerifyOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "approval.verify",
            "Check the chain of signed receipts, and name the first entry that was changed, \
             moved or taken out. Sends nothing. Add --full to check the public key too.",
            Effect::ReadLocal,
            ATTENDED,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: VerifyIn) -> Result<VerifyOut, ToolError> {
        let path = match input.write_key {
            Some(path) => path.into(),
            None => default_write_path(cx)?,
        };
        let key = WriteKey::read(&path, cx)?;
        let check = if input.full {
            let review = format!(
                "Checking the receipts of the write key in {}. This sends nothing.",
                path.display()
            );
            key.authenticate(&self.0.ask(&review, false).await?)?;
            Check::Full
        } else {
            Check::Quick
        };
        let public = key.receipt_key()?;
        let store = Store::new(cx)?;
        let chain = store.read_receipts(&public)?;
        let earlier = store.earlier_receipts(&public)?;
        Ok(VerifyOut {
            check,
            receipts: chain.len(),
            last: chain.last().cloned(),
            file: store.receipts_file(&public).display().to_string(),
            earlier: earlier.iter().map(|p| p.display().to_string()).collect(),
        })
    }
}

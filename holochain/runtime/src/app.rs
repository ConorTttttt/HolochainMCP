//! `runtime.app`.

use crate::{Nothing, OPERATION};
use async_trait::async_trait;
use hctk_conductor_client::Session;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, ToolError};
use holochain_client::{AppInfo, CellId, CellInfo};
use holochain_types::app::{AppStatus, DisabledAppReason};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) struct App(pub(crate) Arc<Session>);

#[derive(Serialize, JsonSchema)]
pub(crate) struct AppOut {
    app_id: String,
    agent: String,
    installed_at: String,
    status: Status,
    /// Why the app cannot be called, if it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    status_reason: Option<String>,
    /// Cells by role name. Network seeds are left out, because a private network has
    /// no other secret.
    roles: BTreeMap<String, Vec<Cell>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Status {
    Enabled,
    Disabled,
    AwaitingMemproofs,
    AwaitingRestore,
    Unrecoverable,
}

#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Provisioned,
    Cloned,
    /// Declared by the app and not created yet.
    Stem,
}

#[derive(Serialize, JsonSchema)]
struct Cell {
    kind: Kind,
    dna_hash: String,
    /// Set for a clone only.
    #[serde(skip_serializing_if = "Option::is_none")]
    clone_id: Option<String>,
    enabled: bool,
    /// Whether this is the cell that `runtime.call` calls.
    callable: bool,
}

#[async_trait]
impl Operation for App {
    type In = Nothing;
    type Out = AppOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "runtime.app",
            "Show the app that this profile's credentials are for, as the running conductor \
             sees it: its status, agent, roles and cells.",
            Effect::ReadNetwork,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: Nothing) -> Result<AppOut, ToolError> {
        let ours = self.0.credentials(cx)?.cell_id().clone();
        let info = self
            .0
            .read(cx, |client| async move { client.app_info().await })
            .await?;
        Ok(describe(info, &ours))
    }
}

fn describe(info: AppInfo, ours: &CellId) -> AppOut {
    let enabled = info.status == AppStatus::Enabled;
    let (status, status_reason) = status(info.status);
    let cell = |cell: CellInfo| match cell {
        CellInfo::Provisioned(cell) => Cell {
            kind: Kind::Provisioned,
            dna_hash: cell.cell_id.dna_hash().to_string(),
            clone_id: None,
            enabled,
            callable: enabled && cell.cell_id == *ours,
        },
        CellInfo::Cloned(cell) => Cell {
            kind: Kind::Cloned,
            dna_hash: cell.cell_id.dna_hash().to_string(),
            clone_id: Some(cell.clone_id.to_string()),
            enabled: enabled && cell.enabled,
            callable: enabled && cell.enabled && cell.cell_id == *ours,
        },
        CellInfo::Stem(cell) => Cell {
            kind: Kind::Stem,
            dna_hash: cell.original_dna_hash.to_string(),
            clone_id: None,
            enabled: false,
            callable: false,
        },
    };
    AppOut {
        app_id: info.installed_app_id,
        agent: info.agent_pub_key.to_string(),
        installed_at: info.installed_at.to_string(),
        status,
        status_reason,
        roles: info
            .cell_info
            .into_iter()
            .map(|(role, cells)| (role, cells.into_iter().map(cell).collect()))
            .collect(),
    }
}

fn status(status: AppStatus) -> (Status, Option<String>) {
    let because = |text: &str| Some(text.to_owned());
    match status {
        AppStatus::Enabled => (Status::Enabled, None),
        AppStatus::Disabled(reason) => {
            let reason = match reason {
                DisabledAppReason::NeverStarted => because("it was never enabled"),
                DisabledAppReason::NotStartedAfterProvidingMemproofs => {
                    because("it has its membrane proofs, but was not enabled")
                }
                DisabledAppReason::User => because("a person disabled it"),
                DisabledAppReason::Error(error) => Some(format!("it failed: {error}")),
            };
            (Status::Disabled, reason)
        }
        AppStatus::AwaitingMemproofs => (
            Status::AwaitingMemproofs,
            because("it needs membrane proofs"),
        ),
        AppStatus::AwaitingRestore => (
            Status::AwaitingRestore,
            because("its cells are being restored"),
        ),
        AppStatus::Unrecoverable(cell, _) => (
            Status::Unrecoverable,
            Some(format!(
                "peers hold a warrant against its agent in DNA {}, so it must be uninstalled",
                cell.dna_hash()
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_enabled_app_has_no_reason() {
        assert_eq!(status(AppStatus::Enabled), (Status::Enabled, None));
        for other in [
            AppStatus::Disabled(DisabledAppReason::User),
            AppStatus::Disabled(DisabledAppReason::Error("no space".into())),
            AppStatus::AwaitingMemproofs,
            AppStatus::AwaitingRestore,
        ] {
            assert!(status(other).1.is_some());
        }
    }
}

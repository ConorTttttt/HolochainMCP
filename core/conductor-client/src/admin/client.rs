//! The admin interface, limited to what the set-up needs.

use crate::{conductor_error, error::timed_out};
use hctk_ops::{Effect, ErrorCode, ToolError};
use holo_hash::AgentPubKey;
use holochain_client::{
    AdminWebsocket, AppStatusFilter, AuthorizeSigningCredentialsPayload, CellInfo,
    ConductorApiError, GrantedFunctions, IssueAppAuthenticationTokenPayload, SigningCredentials,
    WebsocketConfig,
};
use holochain_conductor_api::{JsonDump, SourceChainCursor};
use holochain_zome_types::prelude::{ActionData, CellId, FunctionName, ZomeName};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

const READ: Effect = Effect::ReadNetwork;
/// Source-chain records per request.
const PAGE: u32 = 200;

/// A connection to the admin interface, which can change anything in the conductor.
pub struct AdminClient {
    ws: AdminWebsocket,
}

impl fmt::Debug for AdminClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminClient").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Assigned {
    assignees: Option<Vec<AgentPubKey>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainState {
    /// Number of records.
    pub length: usize,
    /// Whether the chain has a `CloseChain` action. Peers warrant an agent that
    /// writes anything after one.
    pub closed: bool,
}

impl AdminClient {
    /// Connects to a conductor on this machine.
    pub async fn connect(port: u16, timeout: Duration) -> Result<Self, ToolError> {
        let mut config = WebsocketConfig::CLIENT_DEFAULT;
        config.default_request_timeout = timeout;
        let connecting = AdminWebsocket::connect_with_config(
            (Ipv4Addr::LOCALHOST, port),
            Arc::new(config),
            None,
        );
        let action = "connecting to the admin interface";
        match tokio::time::timeout(timeout, connecting).await {
            Err(_) => Err(timed_out(READ, action, timeout)),
            Ok(result) => Ok(Self {
                ws: result.map_err(|e| conductor_error(e, READ, action))?,
            }),
        }
    }

    /// The provisioned cell that fills a role in an enabled app.
    pub async fn cell(&self, app_id: &str, role: &str) -> Result<CellId, ToolError> {
        let apps = self.ws.list_apps(Some(AppStatusFilter::Enabled));
        let apps = read("listing the apps", apps).await?;
        let Some(app) = apps.iter().find(|app| app.installed_app_id == app_id) else {
            let ids: Vec<&str> = apps.iter().map(|a| a.installed_app_id.as_str()).collect();
            return Err(ToolError::invalid_input(format!(
                "no app `{app_id}` is installed and enabled"
            ))
            .with_hint(format!("Enabled apps: {}.", ids.join(", "))));
        };
        let cells = app.cell_info.get(role).ok_or_else(|| {
            let roles: Vec<&str> = app.cell_info.keys().map(String::as_str).collect();
            ToolError::invalid_input(format!("app `{app_id}` has no role `{role}`"))
                .with_hint(format!("Roles: {}.", roles.join(", ")))
        })?;
        cells
            .iter()
            .find_map(|info| match info {
                CellInfo::Provisioned(cell) => Some(cell.cell_id.clone()),
                _ => None,
            })
            .ok_or_else(|| {
                ToolError::invalid_input(format!("role `{role}` of `{app_id}` has no cell yet"))
            })
    }

    /// The app ports that accept connections for an app.
    pub async fn app_ports(&self, app_id: &str) -> Result<Vec<u16>, ToolError> {
        let interfaces = read("listing the app ports", self.ws.list_app_interfaces()).await?;
        let mut ports: Vec<u16> = interfaces
            .into_iter()
            .filter(|i| i.installed_app_id.as_deref().is_none_or(|id| id == app_id))
            .map(|i| i.port)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        Ok(ports)
    }

    /// Reads the whole source chain.
    pub async fn chain(&self, cell_id: &CellId) -> Result<ChainState, ToolError> {
        let action = "reading the source chain";
        let mut state = ChainState {
            length: 0,
            closed: false,
        };
        let mut cursor = None;
        loop {
            let page = self.ws.dump_state(cell_id.clone(), cursor, Some(PAGE));
            let page = read(action, page).await?;
            let (dump, _summary): (JsonDump, String) =
                serde_json::from_str(&page).map_err(|e| {
                    let message = format!("cannot read the source chain dump: {e}");
                    ToolError::new(ErrorCode::DecodeError, message)
                })?;
            let records = dump.source_chain_dump.records;
            state.length += records.len();
            state.closed |= records
                .iter()
                .any(|r| matches!(r.action.data, ActionData::CloseChain(_)));
            match records.last() {
                Some(last) if records.len() == PAGE as usize => {
                    cursor = Some(SourceChainCursor::ActionHash(last.action_address.clone()));
                }
                _ => break,
            }
        }
        // Genesis writes three records, so an empty chain means a failed read.
        if state.length == 0 {
            return Err(ToolError::new(
                ErrorCode::DecodeError,
                "the conductor returned an empty source chain",
            ));
        }
        Ok(state)
    }

    /// Commits a grant for exactly these functions, and returns its new key.
    ///
    /// This writes to the source chain. Check [`AdminClient::chain`] first.
    pub async fn authorise(
        &self,
        cell_id: &CellId,
        functions: &BTreeMap<String, Vec<String>>,
    ) -> Result<SigningCredentials, ToolError> {
        let listed: HashSet<(ZomeName, FunctionName)> = functions
            .iter()
            .flat_map(|(zome, functions)| {
                functions.iter().map(|function| {
                    let zome = ZomeName::from(zome.clone());
                    (zome, FunctionName::from(function.clone()))
                })
            })
            .collect();
        if listed.is_empty() {
            return Err(ToolError::invalid_input("no functions to grant"));
        }
        self.ws
            .authorize_signing_credentials(AuthorizeSigningCredentialsPayload {
                cell_id: cell_id.clone(),
                // Never `None`, which means every function.
                functions: Some(GrantedFunctions::Listed(listed)),
            })
            .await
            .map_err(|e| conductor_error(e, Effect::Write, "committing the grant"))
    }

    /// Public keys that hold a grant on this cell which has not been revoked.
    pub async fn granted_keys(
        &self,
        app_id: &str,
        cell_id: &CellId,
    ) -> Result<Vec<AgentPubKey>, ToolError> {
        let grants = self.ws.list_capability_grants(app_id.to_owned(), false);
        let grants = read("listing the grants", grants).await?;
        let mut keys = Vec::new();
        for (cell, grants) in grants.0 {
            if cell != *cell_id {
                continue;
            }
            for grant in grants.into_iter().filter(|g| g.revoked_at.is_none()) {
                // The type keeps this field private, but it is part of the wire format.
                let assigned: Assigned = serde_json::to_value(&grant.cap_grant.constraint)
                    .and_then(serde_json::from_value)
                    .map_err(|e| {
                        let message = format!("cannot read who holds a grant: {e}");
                        ToolError::new(ErrorCode::DecodeError, message)
                    })?;
                keys.extend(assigned.assignees.unwrap_or_default());
            }
        }
        Ok(keys)
    }

    /// Issues a token that lasts until the conductor stops. It opens a connection
    /// and grants no calls. Those need the scoped key.
    pub async fn issue_token(&self, app_id: &str) -> Result<Vec<u8>, ToolError> {
        let request = IssueAppAuthenticationTokenPayload::for_installed_app_id(app_id.to_owned())
            .expiry_seconds(0)
            .single_use(false);
        let issued = self.ws.issue_app_auth_token(request);
        Ok(read("issuing an app token", issued).await?.token)
    }

    pub async fn revoke_token(&self, token: Vec<u8>) -> Result<(), ToolError> {
        let revoked = self.ws.revoke_app_authentication_token(token);
        read("revoking the old app token", revoked).await
    }
}

/// Awaits a request that changes nothing on the source chain.
async fn read<T>(
    action: &str,
    request: impl Future<Output = Result<T, ConductorApiError>>,
) -> Result<T, ToolError> {
    request.await.map_err(|e| conductor_error(e, READ, action))
}

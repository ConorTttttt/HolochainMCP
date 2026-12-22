//! The client that a server holds.

use crate::{conductor_error, error::timed_out, Credentials};
use hctk_ops::{Effect, ErrorCode, Retry, ToolError};
use holochain_client::{
    AppWebsocket, CallZomeOptions, CellInfo, ConductorApiError, ExternIO, WebsocketConfig,
    ZomeCallTarget,
};
use holochain_websocket::WebsocketError;
use holochain_zome_types::prelude::{CellId, FunctionName, ZomeName};
use serde::{de::DeserializeOwned, Serialize};
use std::fmt;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;

/// A connection to one app, signing with one scoped key.
///
/// It is built from [`Credentials`] alone, and has no way to reach the admin
/// interface.
#[derive(Clone)]
pub struct AppClient {
    ws: AppWebsocket,
    cell_id: CellId,
}

impl fmt::Debug for AppClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppClient")
            .field("cell_id", &self.cell_id)
            .finish_non_exhaustive()
    }
}

impl AppClient {
    /// Connects, and checks that the app still runs the cell that the grant is for.
    pub async fn connect(credentials: &Credentials, timeout: Duration) -> Result<Self, ToolError> {
        let address = (Ipv4Addr::LOCALHOST, credentials.app_port);
        let mut config = WebsocketConfig::CLIENT_DEFAULT;
        config.default_request_timeout = timeout;
        let connecting = AppWebsocket::connect_with_config(
            address,
            Arc::new(config),
            credentials.app_token.clone(),
            credentials.signer().into(),
            None,
        );
        let action = "connecting to the app interface";
        let ws = match tokio::time::timeout(timeout, connecting).await {
            Err(_) => return Err(timed_out(Effect::ReadNetwork, action, timeout)),
            Ok(Ok(ws)) => ws,
            Ok(Err(error)) => {
                // The conductor gives no reason when it rejects a token: it just
                // closes the connection. If the port still answers, that is why.
                let dropped = matches!(
                    &error,
                    ConductorApiError::WebsocketError(
                        WebsocketError::Close(_)
                            | WebsocketError::Websocket(_)
                            | WebsocketError::Io(_)
                            | WebsocketError::Other(_)
                    )
                );
                if dropped && TcpStream::connect(address).await.is_ok() {
                    return Err(token_rejected());
                }
                return Err(conductor_error(error, Effect::ReadNetwork, action));
            }
        };
        let running = ws.cached_app_info().cell_info.values().flatten();
        let found = running.into_iter().any(|info| match info {
            CellInfo::Provisioned(cell) => cell.cell_id == credentials.cell_id,
            CellInfo::Cloned(cell) => cell.cell_id == credentials.cell_id,
            CellInfo::Stem(_) => false,
        });
        if !found {
            return Err(ToolError::new(
                ErrorCode::DnaHashMismatch,
                format!(
                    "app `{}` no longer runs the cell that these credentials are for",
                    credentials.app_id
                ),
            )
            .with_hint("The app was reinstalled. Create a new grant."));
        }
        Ok(Self {
            ws,
            cell_id: credentials.cell_id.clone(),
        })
    }

    /// Calls a zome function. The conductor decides whether this key may.
    ///
    /// `effect` is what the function could change; see [`conductor_error`].
    pub async fn call<I, O>(
        &self,
        zome: &str,
        function: &str,
        effect: Effect,
        input: I,
        timeout: Duration,
    ) -> Result<O, ToolError>
    where
        I: Serialize + fmt::Debug,
        O: DeserializeOwned + fmt::Debug,
    {
        let input = ExternIO::encode(input)
            .map_err(|e| ToolError::invalid_input(format!("cannot encode the input: {e}")))?;
        let output = self
            .call_raw(zome, function, effect, input, timeout)
            .await?;
        output.decode().map_err(|e| {
            ToolError::new(
                ErrorCode::DecodeError,
                format!("{zome}.{function} returned an unexpected type: {e}"),
            )
        })
    }

    /// Like [`AppClient::call`], with MessagePack in and out.
    pub async fn call_raw(
        &self,
        zome: &str,
        function: &str,
        effect: Effect,
        input: ExternIO,
        timeout: Duration,
    ) -> Result<ExternIO, ToolError> {
        self.ws
            .call_zome_with_options(
                ZomeCallTarget::CellId(self.cell_id.clone()),
                ZomeName::from(zome.to_owned()),
                FunctionName::from(function.to_owned()),
                input,
                CallZomeOptions::new().with_timeout(timeout),
            )
            .await
            .map_err(|error| {
                conductor_error(error, effect, &format!("calling {zome}.{function}"))
                    .with_context("zome", zome)
                    .with_context("function", function)
            })
    }
}

fn token_rejected() -> ToolError {
    let mut error = ToolError::new(
        ErrorCode::ConductorUnavailable,
        "the conductor is running, but closed the connection without accepting the app token",
    )
    .with_hint(
        "Tokens end when the conductor restarts. A person must run `hctk token refresh` with \
         the admin port. The grant is still valid, so do not create another.",
    )
    .with_context("reason", "app_token_rejected");
    // Waiting does not help. Only a new token does.
    error.retry = Retry::AfterChange;
    error
}

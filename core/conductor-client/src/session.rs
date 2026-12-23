//! Keeps one connection for a server that outlives its conductor.

use crate::error::is_starting;
use crate::{default_path, AppClient, Credentials};
use hctk_ops::{Ctx, ErrorCode, Retry, ToolError};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// To connect, and for each request that has no limit of its own.
const REQUEST: Duration = Duration::from_secs(20);
/// Enough for a conductor that is just opening its port. A longer wait is for the
/// caller, who is told to back off.
const ATTEMPTS: u32 = 3;
const BACKOFF: ham::BackoffConfig = ham::BackoffConfig {
    initial_ms: 200,
    max_ms: 1_000,
    escalate_after: ATTEMPTS,
};

/// How long to wait for a conductor that answers but has not started the cell, and how
/// often to ask.
const STARTING: Duration = Duration::from_secs(5);
const ASK_AGAIN: Duration = Duration::from_millis(100);

/// A connection that is opened when it is needed, and again when it is lost.
///
/// The credentials file is read, and checked against the profile, before every
/// request. A server therefore picks up a refreshed token without a restart, and
/// stops using a key as soon as its file is replaced or removed.
pub struct Session {
    path: Option<PathBuf>,
    open: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    /// Counts connections, so that a caller can only discard the one that failed.
    count: u64,
    connection: Option<(Credentials, AppClient)>,
}

struct Lease {
    number: u64,
    client: AppClient,
    reused: bool,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Uses this credentials file, or the profile's default one. Does not connect.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            open: Mutex::default(),
        }
    }

    /// Reads and checks the credentials, without connecting.
    pub fn credentials(&self, cx: &Ctx) -> Result<Credentials, ToolError> {
        match &self.path {
            Some(path) => Credentials::load(path, cx),
            None => Credentials::load(&default_path(cx)?, cx),
        }
    }

    /// Makes a request that changes nothing.
    ///
    /// Never pass a write. If a connection kept from an earlier request turns out to
    /// be lost, the request is sent again on a new one. So is one that the conductor refuses
    /// because it is still starting the cell.
    pub async fn read<T, F>(
        &self,
        cx: &Ctx,
        request: impl Fn(AppClient) -> F,
    ) -> Result<T, ToolError>
    where
        F: Future<Output = Result<T, ToolError>>,
    {
        let mut retried = false;
        loop {
            let lease = self.lease(cx).await?;
            let error = match once_started(STARTING, || request(lease.client.clone())).await {
                Err(error) if error.code == ErrorCode::ConductorUnavailable => error,
                // A timeout is one of these. The connection may well be healthy, and
                // replacing it would hide a slow conductor.
                answered => return answered,
            };
            self.discard(lease.number).await;
            if !lease.reused || retried {
                return Err(error);
            }
            retried = true;
        }
    }

    async fn lease(&self, cx: &Ctx) -> Result<Lease, ToolError> {
        let credentials = self.credentials(cx)?;
        // Held while connecting, so that concurrent requests share one connection.
        let mut slot = self.open.lock().await;
        if let Some((current, client)) = &slot.connection {
            if *current == credentials {
                return Ok(Lease {
                    number: slot.count,
                    client: client.clone(),
                    reused: true,
                });
            }
        }
        slot.connection = None;
        let client = connect(&credentials).await?;
        slot.count += 1;
        slot.connection = Some((credentials, client.clone()));
        Ok(Lease {
            number: slot.count,
            client,
            reused: false,
        })
    }

    async fn discard(&self, number: u64) {
        let mut slot = self.open.lock().await;
        if slot.count == number {
            slot.connection = None;
        }
    }
}

/// Repeats a request for as long as the cell is starting, up to `limit`.
async fn once_started<T, F>(limit: Duration, request: impl Fn() -> F) -> Result<T, ToolError>
where
    F: Future<Output = Result<T, ToolError>>,
{
    let deadline = Instant::now() + limit;
    loop {
        match request().await {
            Err(error) if is_starting(&error) && Instant::now() < deadline => {
                tokio::time::sleep(ASK_AGAIN).await;
            }
            answered => return answered,
        }
    }
}

async fn connect(credentials: &Credentials) -> Result<AppClient, ToolError> {
    let mut attempt = 0;
    loop {
        let error = match AppClient::connect(credentials, REQUEST).await {
            Ok(client) => return Ok(client),
            Err(error) => error,
        };
        attempt += 1;
        // A rejected token also counts as unavailable, but waiting cannot fix it.
        let transient =
            error.code == ErrorCode::ConductorUnavailable && error.retry == Retry::AfterBackoff;
        if !transient || attempt == ATTEMPTS {
            return Err(error);
        }
        let delay = ham::compute_delay_ms(attempt - 1, &BACKOFF);
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn a_read_waits_for_the_cell_but_not_for_ever() {
        let starting = || {
            ToolError::new(ErrorCode::ConductorUnavailable, "starting")
                .with_context("reason", "cell_starting")
        };
        let asked = Cell::new(0);
        let third = || async {
            asked.set(asked.get() + 1);
            if asked.get() < 3 {
                return Err(starting());
            }
            Ok("pong")
        };
        assert_eq!(once_started(STARTING, third).await.unwrap(), "pong");
        assert_eq!(asked.get(), 3);

        let never = || async { Err::<(), _>(starting()) };
        let error = once_started(ASK_AGAIN, never).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ConductorUnavailable);

        // Any other error ends it at once.
        asked.set(0);
        let other = || async {
            asked.set(asked.get() + 1);
            Err::<(), _>(ToolError::new(ErrorCode::ZomeError, "no"))
        };
        once_started(STARTING, other).await.unwrap_err();
        assert_eq!(asked.get(), 1);
    }
}

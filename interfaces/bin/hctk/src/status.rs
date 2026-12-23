//! `hctk status`: which profiles are set up, and whether the conductor takes their tokens.

use async_trait::async_trait;
use hctk_conductor_client::{default_path, AppClient, Credentials};
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, ToolError};
use hctk_profile::Profile;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// For each profile. Everything is on this machine.
const CONNECT: Duration = Duration::from_secs(5);

pub struct Status;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusIn {
    /// The credentials file of the profile that --profile names, if not in the default
    /// place
    credentials: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct StatusOut {
    /// The one that --profile names is first
    profiles: Vec<Line>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Token {
    /// The conductor let this token in
    Accepted,
    /// The conductor runs, and does not know this token. `hctk token refresh` makes another
    Rejected,
    /// Nothing answers, so the token was not tested
    ConductorUnavailable,
    /// No grant was made for this profile here
    NoCredentials,
    /// The profile, its credentials or its app is not as it should be
    Unusable,
}

#[derive(Serialize, JsonSchema)]
struct Line {
    profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<String>,
    /// The agent's public key
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_id: Option<String>,
    token: Token,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[async_trait]
impl Operation for Status {
    type In = StatusIn;
    type Out = StatusOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "status",
            "List each profile, its agent, and whether the conductor accepts its app token. \
             Writes nothing.",
            Effect::ReadNetwork,
            Duration::from_secs(120),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: StatusIn) -> Result<StatusOut, ToolError> {
        let given = input.credentials.map(PathBuf::from);
        let mut profiles = vec![line(cx, given).await];
        for (name, path) in hctk_profile::configured()? {
            let line = match Profile::load(&path) {
                Ok(profile) if profile.name() == cx.profile.name() => continue,
                Ok(profile) => line(&Ctx::new(profile), None).await,
                // One bad file must not hide the others.
                Err(error) => Line {
                    profile: name,
                    environment: None,
                    agent: None,
                    app_id: None,
                    token: Token::Unusable,
                    detail: Some(error.to_string()),
                },
            };
            profiles.push(line);
        }
        Ok(StatusOut { profiles })
    }
}

async fn line(cx: &Ctx, path: Option<PathBuf>) -> Line {
    let mut line = Line {
        profile: cx.profile.name().to_owned(),
        environment: Some(cx.profile.environment().to_string()),
        agent: None,
        app_id: None,
        token: Token::NoCredentials,
        detail: None,
    };
    let path = match path.map_or_else(|| default_path(cx), Ok) {
        Ok(path) => path,
        Err(error) => {
            line.detail = Some(error.message);
            return line;
        }
    };
    if std::fs::metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        line.detail = Some(format!("{} does not exist", path.display()));
        return line;
    }
    let credentials = match Credentials::load(&path, cx) {
        Ok(credentials) => credentials,
        Err(error) => {
            line.token = Token::Unusable;
            line.detail = Some(error.message);
            return line;
        }
    };
    line.agent = Some(credentials.cell_id().agent_pubkey().to_string());
    line.app_id = Some(credentials.app_id().to_owned());
    // Connecting reads the app's state, and calls no zome.
    match AppClient::connect(&credentials, CONNECT).await {
        Ok(_) => line.token = Token::Accepted,
        Err(error) => {
            line.token = judge(&error);
            line.detail = Some(match error.hint {
                Some(hint) => format!("{}. {hint}", error.message),
                None => error.message,
            });
        }
    }
    line
}

fn judge(error: &ToolError) -> Token {
    let rejected = error
        .context
        .get("reason")
        .is_some_and(|reason| reason == "app_token_rejected");
    match error.code {
        _ if rejected => Token::Rejected,
        ErrorCode::ConductorUnavailable | ErrorCode::RequestTimeout => Token::ConductorUnavailable,
        _ => Token::Unusable,
    }
}

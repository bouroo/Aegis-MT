//! Transport-independent command dispatch.
//!
//! The command set is addressed by name, so the WebSocket adapter can expose
//! exactly the same commands as gRPC and REST. The gRPC adapter uses
//! protobuf messages and the REST adapter uses paths; both map onto the same
//! [`ControlService`] calls, and this module gives the WebSocket adapter the
//! same coverage.

use serde::{Deserialize, Serialize};

use crate::model::{AuditQuery, RiskConfigPatch};
use crate::service::{ControlError, ControlService};

/// A command request over a JSON transport.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRequest {
    /// The command name, e.g. `GetStatus`.
    pub command: String,
    /// Command-specific parameters.
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A command response over a JSON transport.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResponse {
    /// The command this responds to.
    pub command: String,
    /// Whether the command succeeded.
    pub ok: bool,
    /// The result payload, when the command succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// The error message, when the command failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CommandResponse {
    /// A successful response.
    #[must_use]
    pub fn ok(command: &str, result: serde_json::Value) -> Self {
        Self {
            command: command.to_string(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// A failed response.
    #[must_use]
    pub fn err(command: &str, error: impl std::fmt::Display) -> Self {
        Self {
            command: command.to_string(),
            ok: false,
            result: None,
            error: Some(error.to_string()),
        }
    }
}

/// The names of every command in the M1 set.
pub const COMMAND_NAMES: &[&str] = &[
    "GetStatus",
    "Pause",
    "Resume",
    "FlattenAll",
    "GetConfig",
    "PatchRiskConfig",
    "RunBacktest",
    "ValidateStrategy",
    "ArmLive",
    "DisarmLive",
    "GetAudit",
];

/// Runs a command against the control service.
pub async fn dispatch(service: &dyn ControlService, request: &CommandRequest) -> CommandResponse {
    let command = request.command.as_str();
    let params = &request.params;

    let result = match command {
        "GetStatus" => service
            .get_status()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
        "Pause" => service
            .pause()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
        "Resume" => service
            .resume()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
        "FlattenAll" => service
            .flatten_all()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
        "GetConfig" => service.get_config().await.map(serde_json::Value::String),
        "PatchRiskConfig" => match serde_json::from_value::<RiskConfigPatch>(params.clone()) {
            Ok(patch) => service
                .patch_risk_config(patch)
                .await
                .map(serde_json::Value::String),
            Err(e) => Err(ControlError::Invalid(e.to_string())),
        },
        "RunBacktest" => {
            let strategy_path = params
                .get("strategy_path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let tick_source = params
                .get("tick_source")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let seed = params
                .get("seed")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default();
            service
                .run_backtest(strategy_path, tick_source, seed)
                .await
                .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))
        }
        "ValidateStrategy" => {
            let strategy_path = params
                .get("strategy_path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            service
                .validate_strategy(strategy_path)
                .await
                .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))
        }
        "ArmLive" => {
            let confirm_token = params
                .get("confirm_token")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            service
                .arm_live(confirm_token)
                .await
                .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))
        }
        "DisarmLive" => service
            .disarm_live()
            .await
            .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
        "GetAudit" => match serde_json::from_value::<AuditQuery>(params.clone()) {
            Ok(query) => service
                .get_audit(query)
                .await
                .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
            Err(e) => Err(ControlError::Invalid(e.to_string())),
        },
        other => Err(ControlError::Invalid(format!("unknown command {other:?}"))),
    };

    match result {
        Ok(value) => CommandResponse::ok(command, value),
        Err(e) => CommandResponse::err(command, e),
    }
}

#[cfg(test)]
mod tests {
    use super::CommandRequest;

    #[test]
    fn parses_a_command_request() {
        let request: CommandRequest =
            serde_json::from_str(r#"{"command":"GetStatus","params":{"unused":true}}"#).unwrap();
        assert_eq!(request.command, "GetStatus");
        assert!(request.params.get("unused").is_some());
    }

    #[test]
    fn parses_a_command_request_without_params() {
        let request: CommandRequest = serde_json::from_str(r#"{"command":"Pause"}"#).unwrap();
        assert_eq!(request.command, "Pause");
        assert!(request.params.is_null());
    }
}

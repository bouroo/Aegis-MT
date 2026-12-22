//! Configuration loading.
//!
//! `aegis.toml` holds non-secret settings; secrets (API token, HMAC keys) come
//! from the environment only, with the `AEGIS__section__key` override form
//! applied to every field and top-level `AEGIS__mode` / `AEGIS__arm_ttl_ms`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Failure while loading configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot parse TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

/// The trading mode the daemon runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    DryRun,
    Replay,
    Live,
}

impl Mode {
    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Replay => "replay",
            Self::Live => "live",
        }
    }
}

/// Server configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Address the HTTP/WebSocket API binds to.
    pub bind: String,
    /// Address the gRPC API binds to.
    pub grpc_bind: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8080".to_string(),
            grpc_bind: "127.0.0.1:8081".to_string(),
        }
    }
}

/// Risk limits, mirroring `risk-engine`'s configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RiskConfig {
    pub min_confidence: f64,
    pub max_order_lots: f64,
    pub max_symbol_lots: f64,
    pub max_total_lots: f64,
    pub max_drawdown_pct: f64,
    pub max_daily_loss: f64,
    pub max_orders_per_window: u32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.5,
            max_order_lots: 1.0,
            max_symbol_lots: 5.0,
            max_total_lots: 10.0,
            max_drawdown_pct: 0.2,
            max_daily_loss: 5_000.0,
            max_orders_per_window: 20,
        }
    }
}

/// Strategy configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrategyConfig {
    /// Path to the strategy source file.
    pub path: String,
    /// Symbols the strategy subscribes to, if declared in config.
    #[serde(default)]
    pub symbols: Vec<String>,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            path: "strategies/samples/ema_cross.ts".to_string(),
            symbols: Vec::new(),
        }
    }
}

/// Backend configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackendConfig {
    /// Seed for the deterministic RNG used by the dry-run backend.
    pub seed: u64,
    /// SQLite file holding recorded ticks for replay.
    pub replay_source: String,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            replay_source: "data/aegis.db".to_string(),
        }
    }
}

/// Audit store configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditConfig {
    /// SQLite database path.
    pub path: String,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            path: "data/aegis.db".to_string(),
        }
    }
}

/// MT5 bridge listener configuration.
///
/// The two 32-byte HMAC keys come from the environment
/// (`AEGIS_BRIDGE_SESSION_KEY`, `AEGIS_BRIDGE_FRAME_KEY`), never from TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeConfig {
    /// Whether the bridge listener starts with the daemon.
    pub enabled: bool,
    /// Address the authenticated bridge listener binds to.
    pub bind: String,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1:8090".to_string(),
        }
    }
}

impl BridgeConfig {
    /// Reads the bridge keys from the environment.
    ///
    /// # Errors
    /// Returns an error when either key is missing or is not 64 hex chars.
    pub fn keys(&self) -> Result<mt5_gateway::bridge::BridgeKeys, ConfigError> {
        let session = std::env::var("AEGIS_BRIDGE_SESSION_KEY").map_err(|_| {
            ConfigError::Invalid("AEGIS_BRIDGE_SESSION_KEY must be set to run the bridge".into())
        })?;
        let frame = std::env::var("AEGIS_BRIDGE_FRAME_KEY").map_err(|_| {
            ConfigError::Invalid("AEGIS_BRIDGE_FRAME_KEY must be set to run the bridge".into())
        })?;
        let session_key = mt5_gateway::parse_key(session.trim()).map_err(|e| {
            ConfigError::Invalid(format!("AEGIS_BRIDGE_SESSION_KEY is invalid: {e}"))
        })?;
        let frame_key = mt5_gateway::parse_key(frame.trim())
            .map_err(|e| ConfigError::Invalid(format!("AEGIS_BRIDGE_FRAME_KEY is invalid: {e}")))?;
        Ok(mt5_gateway::bridge::BridgeKeys::new(session_key, frame_key))
    }
}

/// Decision-model configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionConfig {
    /// Whether the ONNX decision models score each tick.
    pub enabled: bool,
    /// Directory holding `manifest.json` and the versioned `.onnx` files.
    pub models_dir: String,
}

impl Default for DecisionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            models_dir: "models".to_string(),
        }
    }
}

/// LLM router configuration. Secrets (the API key) are environment-only
/// (`AEGIS_LLM_API_KEY`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// Whether advisory calls are made at all.
    pub enabled: bool,
    /// `ollama` or `openai`.
    pub provider: String,
    /// Base URL of the provider.
    pub base_url: String,
    /// Model name.
    pub model: String,
    /// Per-call timeout, in milliseconds.
    pub timeout_ms: u64,
    /// Lifetime call budget; zero means unlimited.
    pub max_calls: u64,
    /// Consecutive failures that open the circuit breaker.
    pub failure_threshold: u32,
    /// Breaker cooldown, in milliseconds.
    pub cooldown_ms: u64,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
            model: "aegis-advisor".to_string(),
            timeout_ms: 10_000,
            max_calls: 1_000,
            failure_threshold: 3,
            cooldown_ms: 30_000,
        }
    }
}

impl LlmConfig {
    /// Reads the provider API key from the environment.
    #[must_use]
    pub fn api_key(&self) -> Option<String> {
        std::env::var("AEGIS_LLM_API_KEY")
            .ok()
            .filter(|key| !key.is_empty())
    }

    /// The router budget this configuration describes.
    #[must_use]
    pub fn budget(&self) -> llm_router::RouterBudget {
        llm_router::RouterBudget {
            timeout: std::time::Duration::from_millis(self.timeout_ms),
            max_calls: (self.max_calls > 0).then_some(self.max_calls),
            failure_threshold: self.failure_threshold.max(1),
            cooldown: std::time::Duration::from_millis(self.cooldown_ms),
        }
    }
}

/// Weights for the arbiter's weighted confidence score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScoringConfig {
    /// Weight of the EA's own confidence.
    pub ea_weight: f64,
    /// Weight of the decision-model score.
    pub model_weight: f64,
    /// Weight of the LLM advisory confidence.
    pub llm_weight: f64,
}

impl Default for ScoringConfig {
    fn default() -> Self {
        Self {
            ea_weight: 0.6,
            model_weight: 0.3,
            llm_weight: 0.1,
        }
    }
}

/// The daemon's full configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AegisConfig {
    /// Trading mode. Defaults to dry-run.
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub strategy: StrategyConfig,
    #[serde(default)]
    pub backend: BackendConfig,
    #[serde(default)]
    pub audit: AuditConfig,
    #[serde(default)]
    pub risk: RiskConfig,
    #[serde(default)]
    pub bridge: BridgeConfig,
    #[serde(default)]
    pub decision: DecisionConfig,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub scoring: ScoringConfig,
    /// How long an arming stays valid, in milliseconds.
    #[serde(default = "default_arm_ttl_ms")]
    pub arm_ttl_ms: i64,
}

fn default_arm_ttl_ms() -> i64 {
    300_000
}

impl Default for AegisConfig {
    fn default() -> Self {
        Self {
            mode: Mode::DryRun,
            server: ServerConfig::default(),
            strategy: StrategyConfig::default(),
            backend: BackendConfig::default(),
            audit: AuditConfig::default(),
            risk: RiskConfig::default(),
            bridge: BridgeConfig::default(),
            decision: DecisionConfig::default(),
            llm: LlmConfig::default(),
            scoring: ScoringConfig::default(),
            arm_ttl_ms: default_arm_ttl_ms(),
        }
    }
}

impl AegisConfig {
    /// Loads configuration from a TOML file, applying environment overrides.
    ///
    /// # Errors
    /// Returns [`ConfigError`] when the file cannot be read or parsed, or when
    /// an override is malformed.
    pub fn load(path: &str) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_string(),
                    source,
                });
            }
        };
        let mut config: Self = toml::from_str(&text)?;
        config.apply_env_overrides()?;
        config.validate()?;
        Ok(config)
    }

    /// Applies `AEGIS__section__key=value` overrides.
    ///
    /// # Errors
    /// Returns [`ConfigError`] when an override targets an unknown key or has
    /// an unparsable value.
    pub fn apply_env_overrides(&mut self) -> Result<(), ConfigError> {
        for (key, value) in std::env::vars() {
            let Some(rest) = key.strip_prefix("AEGIS__") else {
                continue;
            };
            let mut parts = rest.split("__");
            let Some(section) = parts.next() else {
                continue;
            };
            let Some(field) = parts.next() else {
                match section {
                    "mode" => {
                        self.mode = parse_mode(&value, key.as_str())?;
                    }
                    "arm_ttl_ms" => {
                        self.arm_ttl_ms = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("arm_ttl_ms must be a number in {key}"))
                        })?;
                    }
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown configuration key {other:?} in {key}"
                        )));
                    }
                }
                continue;
            };
            if parts.next().is_some() {
                return Err(ConfigError::Invalid(format!(
                    "environment override {key} has too many sections"
                )));
            }
            match section {
                "mode" => {
                    self.mode = parse_mode(&value, key.as_str())?;
                }
                "server" => match field {
                    "bind" => self.server.bind = value,
                    "grpc_bind" => self.server.grpc_bind = value,
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown server option {other:?} in {key}"
                        )));
                    }
                },
                "strategy" => match field {
                    "path" => self.strategy.path = value,
                    "symbols" => {
                        self.strategy.symbols = value
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown strategy option {other:?} in {key}"
                        )));
                    }
                },
                "backend" => match field {
                    "seed" => {
                        self.backend.seed = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("backend.seed must be a number in {key}"))
                        })?;
                    }
                    "replay_source" => self.backend.replay_source = value,
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown backend option {other:?} in {key}"
                        )));
                    }
                },
                "audit" => match field {
                    "path" => self.audit.path = value,
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown audit option {other:?} in {key}"
                        )));
                    }
                },
                "bridge" => match field {
                    "enabled" => {
                        self.bridge.enabled = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("bridge.enabled must be a bool in {key}"))
                        })?;
                    }
                    "bind" => self.bridge.bind = value,
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown bridge option {other:?} in {key}"
                        )));
                    }
                },
                "decision" => match field {
                    "enabled" => {
                        self.decision.enabled = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!(
                                "decision.enabled must be a bool in {key}"
                            ))
                        })?;
                    }
                    "models_dir" => self.decision.models_dir = value,
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown decision option {other:?} in {key}"
                        )));
                    }
                },
                "llm" => match field {
                    "enabled" => {
                        self.llm.enabled = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("llm.enabled must be a bool in {key}"))
                        })?;
                    }
                    "provider" => self.llm.provider = value,
                    "base_url" => self.llm.base_url = value,
                    "model" => self.llm.model = value,
                    "timeout_ms" => {
                        self.llm.timeout_ms = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!(
                                "llm.timeout_ms must be a number in {key}"
                            ))
                        })?;
                    }
                    "max_calls" => {
                        self.llm.max_calls = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("llm.max_calls must be a number in {key}"))
                        })?;
                    }
                    "failure_threshold" => {
                        self.llm.failure_threshold = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!(
                                "llm.failure_threshold must be a number in {key}"
                            ))
                        })?;
                    }
                    "cooldown_ms" => {
                        self.llm.cooldown_ms = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!(
                                "llm.cooldown_ms must be a number in {key}"
                            ))
                        })?;
                    }
                    other => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown llm option {other:?} in {key}"
                        )));
                    }
                },
                "scoring" => {
                    let parsed: f64 = value.parse().map_err(|_| {
                        ConfigError::Invalid(format!("scoring.{field} must be a number in {key}"))
                    })?;
                    match field {
                        "ea_weight" => self.scoring.ea_weight = parsed,
                        "model_weight" => self.scoring.model_weight = parsed,
                        "llm_weight" => self.scoring.llm_weight = parsed,
                        other => {
                            return Err(ConfigError::Invalid(format!(
                                "unknown scoring option {other:?} in {key}"
                            )));
                        }
                    }
                }
                "risk" => {
                    if field == "max_orders_per_window" {
                        self.risk.max_orders_per_window = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!(
                                "risk.max_orders_per_window must be a positive integer in {key}"
                            ))
                        })?;
                    } else {
                        let parsed: f64 = value.parse().map_err(|_| {
                            ConfigError::Invalid(format!("risk.{field} must be a number in {key}"))
                        })?;
                        match field {
                            "min_confidence" => self.risk.min_confidence = parsed,
                            "max_order_lots" => self.risk.max_order_lots = parsed,
                            "max_symbol_lots" => self.risk.max_symbol_lots = parsed,
                            "max_total_lots" => self.risk.max_total_lots = parsed,
                            "max_drawdown_pct" => self.risk.max_drawdown_pct = parsed,
                            "max_daily_loss" => self.risk.max_daily_loss = parsed,
                            other => {
                                return Err(ConfigError::Invalid(format!(
                                    "unknown risk option {other:?} in {key}"
                                )));
                            }
                        }
                    }
                }
                "arm_ttl_ms" => {
                    self.arm_ttl_ms = value.parse().map_err(|_| {
                        ConfigError::Invalid(format!("arm_ttl_ms must be a number in {key}"))
                    })?;
                }
                other => {
                    return Err(ConfigError::Invalid(format!(
                        "unknown configuration section {other:?} in {key}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Rejects configurations that would be unsafe or incoherent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] when a limit is not positive or the mode is
    /// unsupported.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.server.bind.parse::<std::net::SocketAddr>().is_err() {
            return Err(ConfigError::Invalid(format!(
                "server.bind {:?} is not a socket address",
                self.server.bind
            )));
        }
        if self
            .server
            .grpc_bind
            .parse::<std::net::SocketAddr>()
            .is_err()
        {
            return Err(ConfigError::Invalid(format!(
                "server.grpc_bind {:?} is not a socket address",
                self.server.grpc_bind
            )));
        }
        if !self.risk.max_order_lots.is_finite() || self.risk.max_order_lots <= 0.0 {
            return Err(ConfigError::Invalid(
                "risk.max_order_lots must be positive".into(),
            ));
        }
        if !self.risk.max_symbol_lots.is_finite() || self.risk.max_symbol_lots <= 0.0 {
            return Err(ConfigError::Invalid(
                "risk.max_symbol_lots must be positive".into(),
            ));
        }
        if !self.risk.max_total_lots.is_finite() || self.risk.max_total_lots <= 0.0 {
            return Err(ConfigError::Invalid(
                "risk.max_total_lots must be positive".into(),
            ));
        }
        if !self.risk.max_daily_loss.is_finite() || self.risk.max_daily_loss <= 0.0 {
            return Err(ConfigError::Invalid(
                "risk.max_daily_loss must be positive".into(),
            ));
        }
        if !self.risk.max_drawdown_pct.is_finite()
            || !(0.0..=1.0).contains(&self.risk.max_drawdown_pct)
        {
            return Err(ConfigError::Invalid(
                "risk.max_drawdown_pct must be between 0 and 1".into(),
            ));
        }
        if self.risk.max_orders_per_window == 0 {
            return Err(ConfigError::Invalid(
                "risk.max_orders_per_window must be positive".into(),
            ));
        }
        if !self.risk.min_confidence.is_finite() || !(0.0..=1.0).contains(&self.risk.min_confidence)
        {
            return Err(ConfigError::Invalid(
                "risk.min_confidence must be between 0 and 1".into(),
            ));
        }
        if self.arm_ttl_ms <= 0 {
            return Err(ConfigError::Invalid("arm_ttl_ms must be positive".into()));
        }
        if self.decision.enabled && self.decision.models_dir.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "decision.models_dir must not be empty when decision models are enabled".into(),
            ));
        }
        if self.llm.enabled && !matches!(self.llm.provider.as_str(), "ollama" | "openai") {
            return Err(ConfigError::Invalid(format!(
                "llm.provider {:?} is not supported (expected ollama or openai)",
                self.llm.provider
            )));
        }
        if self.llm.enabled && self.llm.timeout_ms == 0 {
            return Err(ConfigError::Invalid(
                "llm.timeout_ms must be positive when the LLM router is enabled".into(),
            ));
        }
        if !self.scoring.ea_weight.is_finite()
            || !self.scoring.model_weight.is_finite()
            || !self.scoring.llm_weight.is_finite()
            || self.scoring.ea_weight < 0.0
            || self.scoring.model_weight < 0.0
            || self.scoring.llm_weight < 0.0
        {
            return Err(ConfigError::Invalid(
                "scoring weights must be finite and not negative".into(),
            ));
        }
        if self.scoring.ea_weight == 0.0
            && self.scoring.model_weight == 0.0
            && self.scoring.llm_weight == 0.0
        {
            return Err(ConfigError::Invalid(
                "at least one scoring weight must be positive".into(),
            ));
        }
        if self.bridge.enabled && self.bridge.bind.parse::<std::net::SocketAddr>().is_err() {
            return Err(ConfigError::Invalid(format!(
                "bridge.bind {:?} is not a socket address",
                self.bridge.bind
            )));
        }
        Ok(())
    }

    /// The risk limits in the shape the risk engine expects.
    #[must_use]
    pub fn risk_limits(&self) -> risk_engine::RiskConfig {
        risk_engine::RiskConfig {
            min_confidence: self.risk.min_confidence,
            max_order_lots: self.risk.max_order_lots,
            max_symbol_lots: self.risk.max_symbol_lots,
            max_total_lots: self.risk.max_total_lots,
            max_drawdown_pct: self.risk.max_drawdown_pct,
            max_daily_loss: self.risk.max_daily_loss,
            max_spread: Vec::new(),
            max_orders_per_window: self.risk.max_orders_per_window,
        }
    }
}

/// Parses a top-level `AEGIS__mode` override.
fn parse_mode(value: &str, key: &str) -> Result<Mode, ConfigError> {
    match value {
        "dry_run" => Ok(Mode::DryRun),
        "replay" => Ok(Mode::Replay),
        "live" => Ok(Mode::Live),
        other => Err(ConfigError::Invalid(format!(
            "unknown mode {other:?} in {key}"
        ))),
    }
}

/// The API bearer token, read from the environment.
///
/// Secrets never live in `aegis.toml`.
#[must_use]
pub fn api_token() -> Option<String> {
    std::env::var("AEGIS_API_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The token used to confirm live arming.
#[must_use]
pub fn arm_confirm_token() -> Option<String> {
    std::env::var("AEGIS_ARM_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{AegisConfig, ConfigError, Mode};

    #[test]
    fn defaults_are_dry_run() {
        let config = AegisConfig::default();
        assert_eq!(config.mode, Mode::DryRun);
    }

    #[test]
    fn parses_a_toml_file() {
        let dir = std::env::temp_dir().join("aegis-config-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aegis.toml");
        std::fs::write(
            &path,
            r#"
mode = "replay"

[server]
bind = "0.0.0.0:9000"

[risk]
max_order_lots = 2.5
"#,
        )
        .unwrap();
        let config = AegisConfig::load(path.to_str().unwrap()).unwrap();
        assert_eq!(config.mode, Mode::Replay);
        assert_eq!(config.server.bind, "0.0.0.0:9000");
        assert!((config.risk.max_order_lots - 2.5).abs() < f64::EPSILON);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn missing_file_yields_defaults() {
        let config = AegisConfig::load("/nonexistent/aegis.toml").unwrap();
        assert_eq!(config.mode, Mode::DryRun);
    }

    #[test]
    fn bridge_defaults_to_disabled() {
        let config = AegisConfig::default();
        assert!(!config.bridge.enabled);
        assert_eq!(config.bridge.bind, "127.0.0.1:8090");
    }

    #[test]
    fn rejects_a_malformed_bridge_bind_when_enabled() {
        let mut config = AegisConfig::default();
        config.bridge.enabled = true;
        config.bridge.bind = "not-an-address".into();
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn decision_and_llm_default_to_disabled() {
        let config = AegisConfig::default();
        assert!(!config.decision.enabled);
        assert_eq!(config.decision.models_dir, "models");
        assert!(!config.llm.enabled);
        assert_eq!(config.llm.provider, "ollama");
        assert!((config.scoring.ea_weight - 0.6).abs() < f64::EPSILON);
    }

    #[test]
    fn rejects_an_unknown_llm_provider() {
        let mut config = AegisConfig::default();
        config.llm.enabled = true;
        config.llm.provider = "unknown".into();
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn rejects_all_zero_scoring_weights() {
        let mut config = AegisConfig::default();
        config.scoring.ea_weight = 0.0;
        config.scoring.model_weight = 0.0;
        config.scoring.llm_weight = 0.0;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn rejects_negative_limits() {
        let mut config = AegisConfig::default();
        config.risk.max_order_lots = 0.0;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn rejects_nan_and_out_of_range_risk_and_bind_limits() {
        let mut config = AegisConfig::default();
        config.risk.max_order_lots = f64::NAN;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.risk.max_daily_loss = 0.0;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.risk.max_drawdown_pct = 1.5;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.risk.max_orders_per_window = 0;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.scoring.ea_weight = f64::NAN;
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.server.bind = "not-an-address".into();
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));

        let mut config = AegisConfig::default();
        config.server.grpc_bind = "not-an-address".into();
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }
}

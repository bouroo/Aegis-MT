//! The daemon's implementation of [`ControlService`].
//!
//! This is the single place where control commands turn into state changes.
//! Both the gRPC and the REST/WebSocket adapters call into it, so the three
//! transports cannot drift apart.

use std::sync::Arc;
use std::time::Instant;

use control_api::model::{
    ArmReport, ArmStateSnapshot, AuditQuery, AuditRow as ApiAuditRow, BacktestReport,
    FlattenReport, LogLine, ModeSnapshot, PausedSnapshot, PositionView, ResumedSnapshot,
    RiskConfigPatch, StatusSnapshot, StrategyValidation, StreamEvent,
};
use control_api::service::{ControlError, ControlService};
use tokio::sync::broadcast;

use crate::arm::{ArmOutcome, ArmState, ArmStateMachine};
use crate::audit::AuditStore;
use crate::orchestrator::Orchestrator;
use js_ea_runtime::loader::ScriptLoader;

/// A daemon event published to API subscribers.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DaemonEvent {
    pub stage: String,
    pub trace_id: String,
    pub ts: i64,
    pub payload_json: String,
}

/// Everything the control service needs.
pub struct DaemonControlService {
    orchestrator: Arc<Orchestrator>,
    audit: Arc<AuditStore>,
    arm: Arc<ArmStateMachine>,
    loader: Arc<ScriptLoader>,
    arm_token: Option<String>,
    events: broadcast::Sender<StreamEvent>,
    logs: broadcast::Sender<LogLine>,
    started: Instant,
    version: String,
    bridge_enabled: bool,
    bridge_bind: String,
    decision_enabled: bool,
    decision_models_dir: String,
    llm_enabled: bool,
    llm_provider: String,
    scoring: crate::config::ScoringConfig,
}

impl DaemonControlService {
    /// Builds the control service.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        orchestrator: Arc<Orchestrator>,
        audit: Arc<AuditStore>,
        arm: Arc<ArmStateMachine>,
        loader: Arc<ScriptLoader>,
        arm_token: Option<String>,
        bridge_enabled: bool,
        bridge_bind: String,
        decision_enabled: bool,
        decision_models_dir: String,
        llm_enabled: bool,
        llm_provider: String,
        scoring: crate::config::ScoringConfig,
    ) -> Arc<Self> {
        let (events, _) = broadcast::channel(1024);
        let (logs, _) = broadcast::channel(1024);
        Arc::new(Self {
            orchestrator,
            audit,
            arm,
            loader,
            arm_token,
            events,
            logs,
            started: Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            bridge_enabled,
            bridge_bind,
            decision_enabled,
            decision_models_dir,
            llm_enabled,
            llm_provider,
            scoring,
        })
    }

    /// Publishes a pipeline event to API subscribers.
    pub fn publish_event(&self, event: StreamEvent) {
        let _ = self.events.send(event);
    }

    /// Publishes a log line to API subscribers.
    pub fn publish_log(&self, line: LogLine) {
        let _ = self.logs.send(line);
    }

    /// The effective configuration, as JSON.
    fn config_json(&self) -> String {
        let risk = self.orchestrator.risk_config();
        serde_json::json!({
            "mode": self.arm.mode().as_str(),
            "arm_state": match self.arm.state() {
                ArmState::Armed => "armed",
                ArmState::Disarmed => "disarmed",
            },
            "bridge": {
                "enabled": self.bridge_enabled,
                "bind": self.bridge_bind,
            },
            "decision": {
                "enabled": self.decision_enabled,
                "models_dir": self.decision_models_dir,
                "llm_provider": self.orchestrator
                    .scoring()
                    .and_then(|s| s.llm_provider().map(str::to_string)),
                "llm_enabled": self.llm_enabled,
                "llm_provider_config": self.llm_provider,
                "model_loaded": self.orchestrator
                    .scoring()
                    .is_some_and(|s| s.has_models()),
                "scoring": {
                    "ea_weight": self.scoring.ea_weight,
                    "model_weight": self.scoring.model_weight,
                    "llm_weight": self.scoring.llm_weight,
                },
            },
            "risk": {
                "min_confidence": risk.min_confidence,
                "max_order_lots": risk.max_order_lots,
                "max_symbol_lots": risk.max_symbol_lots,
                "max_total_lots": risk.max_total_lots,
                "max_drawdown_pct": risk.max_drawdown_pct,
                "max_daily_loss": risk.max_daily_loss,
                "max_orders_per_window": risk.max_orders_per_window,
            }
        })
        .to_string()
    }
}

#[async_trait::async_trait]
impl ControlService for DaemonControlService {
    async fn get_status(&self) -> Result<StatusSnapshot, ControlError> {
        let counters = self.orchestrator.counters().snapshot();
        let mode = match self.arm.mode() {
            crate::config::Mode::DryRun => ModeSnapshot::DryRun,
            crate::config::Mode::Replay => ModeSnapshot::Replay,
            crate::config::Mode::Live => ModeSnapshot::Live,
        };
        Ok(StatusSnapshot {
            mode,
            arm_state: match self.arm.state() {
                ArmState::Armed => ArmStateSnapshot::Armed,
                ArmState::Disarmed => ArmStateSnapshot::Disarmed,
            },
            paused: self.orchestrator.is_paused(),
            locked: self.orchestrator.is_locked(),
            equity: self.orchestrator.risk_context().equity,
            tick_count: counters.ticks,
            signal_count: counters.signals,
            order_count: counters.orders,
            fill_count: counters.fills,
            veto_count: counters.vetoes,
            backend: self.orchestrator_backend_name(),
            loaded_eas: self.loader.names(),
            positions: self
                .orchestrator
                .positions()
                .into_iter()
                .map(|p| PositionView {
                    symbol: p.symbol,
                    side: p.side.as_str().to_string(),
                    volume: p.volume,
                    avg_price: p.avg_price,
                    sl: p.sl,
                    tp: p.tp,
                })
                .collect(),
            uptime_ms: i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX),
            version: self.version.clone(),
        })
    }

    async fn pause(&self) -> Result<PausedSnapshot, ControlError> {
        self.orchestrator.pause();
        self.orchestrator.audit_arm_event("pause", "control-api", 0);
        self.emit_control_event("pause", &serde_json::json!({ "paused": true }));
        Ok(PausedSnapshot {
            paused: true,
            detail: "pipeline paused; existing positions keep their stops".to_string(),
        })
    }

    async fn resume(&self) -> Result<ResumedSnapshot, ControlError> {
        self.orchestrator.resume();
        self.orchestrator
            .audit_arm_event("resume", "control-api", 0);
        self.emit_control_event(
            "resume",
            &serde_json::json!({ "paused": false, "locked": false }),
        );
        Ok(ResumedSnapshot {
            paused: false,
            locked: false,
            detail: "pipeline resumed".to_string(),
        })
    }

    async fn flatten_all(&self) -> Result<FlattenReport, ControlError> {
        let closed = self.orchestrator.flatten_all().await;
        self.orchestrator
            .audit_arm_event("flatten", "control-api", 0);
        self.emit_control_event("flatten", &serde_json::json!({ "closed": closed }));
        Ok(FlattenReport {
            closed,
            detail: format!("flattened {closed} positions and paused the pipeline"),
        })
    }

    async fn get_config(&self) -> Result<String, ControlError> {
        Ok(self.config_json())
    }

    async fn patch_risk_config(&self, patch: RiskConfigPatch) -> Result<String, ControlError> {
        validate_risk_patch(&patch)?;
        self.orchestrator.patch_risk(&crate::control::RiskPatch {
            min_confidence: patch.min_confidence,
            max_order_lots: patch.max_order_lots,
            max_symbol_lots: patch.max_symbol_lots,
            max_total_lots: patch.max_total_lots,
            max_drawdown_pct: patch.max_drawdown_pct,
            max_daily_loss: patch.max_daily_loss,
            max_orders_per_window: patch.max_orders_per_window,
        });
        self.orchestrator
            .audit_arm_event("patch_risk_config", "control-api", 0);
        self.emit_control_event("patch_risk_config", &serde_json::json!({ "updated": true }));
        Ok(self.config_json())
    }

    async fn run_backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        _seed: i64,
    ) -> Result<BacktestReport, ControlError> {
        let path = std::path::Path::new(strategy_path);
        if !path.exists() {
            return Err(ControlError::NotFound(format!(
                "strategy {strategy_path} does not exist"
            )));
        }
        let ticks = self
            .audit
            .read_ticks(if tick_source.is_empty() {
                None
            } else {
                Some(tick_source)
            })
            .map_err(|e| ControlError::Internal(e.to_string()))?;
        if ticks.is_empty() {
            return Err(ControlError::Invalid(
                "no recorded ticks available for the backtest".to_string(),
            ));
        }

        let script = js_ea_runtime::loader::load_script(path)
            .map_err(|e| ControlError::Invalid(format!("cannot load strategy: {e}")))?;
        let name = path.file_stem().map_or_else(
            || "backtest".to_string(),
            |s| s.to_string_lossy().to_string(),
        );
        let runtime = js_ea_runtime::runtime::EaRuntime::new(
            &name,
            &script.javascript,
            js_ea_runtime::runtime::RuntimeLimits::default(),
        )
        .map_err(|e| ControlError::Invalid(format!("cannot initialize strategy: {e}")))?;

        let tick_count = ticks.len();
        let backend = std::sync::Arc::new(mt5_gateway::ReplayBackend::new(ticks));
        let temp_db = std::env::temp_dir().join(format!(
            "aegis-backtest-{}-{}.db",
            std::process::id(),
            domain::TraceId::new()
        ));
        let _cleanup = TempDbGuard(temp_db.clone());
        let audit =
            AuditStore::open(&temp_db).map_err(|e| ControlError::Internal(e.to_string()))?;
        let orchestrator = Orchestrator::new(
            std::sync::Arc::clone(&backend) as std::sync::Arc<dyn mt5_gateway::backend::Backend>,
            audit,
            self.orchestrator.risk_config(),
        );

        while let Ok(Some(tick)) = mt5_gateway::backend::Backend::next_tick(backend.as_ref()).await
        {
            let mut signals = Vec::new();
            if let Ok(events) = runtime.call_on_tick(&tick) {
                for event in events {
                    if let js_ea_runtime::host::HostEvent::Signal(signal) = event {
                        signals.push(signal);
                    }
                }
            }
            orchestrator.process_tick(&tick, signals).await;
        }

        let counters = orchestrator.counters().snapshot();
        Ok(BacktestReport {
            signals: counters.signals,
            orders: counters.orders,
            fills: counters.fills,
            vetoes: counters.vetoes,
            detail: format!("replayed {tick_count} ticks in isolated backtest harness"),
        })
    }

    async fn validate_strategy(
        &self,
        strategy_path: &str,
    ) -> Result<StrategyValidation, ControlError> {
        let path = std::path::Path::new(strategy_path);
        if !path.exists() {
            return Ok(StrategyValidation {
                valid: false,
                errors: vec![format!("strategy {strategy_path} does not exist")],
                subscriptions: Vec::new(),
            });
        }
        match js_ea_runtime::loader::load_script(path) {
            Ok(script) => match js_ea_runtime::runtime::EaRuntime::new(
                "validate",
                &script.javascript,
                js_ea_runtime::runtime::RuntimeLimits::default(),
            ) {
                Ok(runtime) => Ok(StrategyValidation {
                    valid: true,
                    errors: Vec::new(),
                    subscriptions: runtime.subscriptions(),
                }),
                Err(e) => Ok(StrategyValidation {
                    valid: false,
                    errors: vec![e.to_string()],
                    subscriptions: Vec::new(),
                }),
            },
            Err(e) => Ok(StrategyValidation {
                valid: false,
                errors: vec![e.to_string()],
                subscriptions: Vec::new(),
            }),
        }
    }

    async fn arm_live(&self, confirm_token: &str) -> Result<ArmReport, ControlError> {
        let expected = self.arm_token.as_deref().unwrap_or("");
        let outcome: ArmOutcome = self.arm.arm(confirm_token, expected);
        self.orchestrator.audit_arm_event(
            match outcome.state {
                ArmState::Armed => "arm",
                ArmState::Disarmed => "arm_rejected",
            },
            "control-api",
            outcome.ttl_ms,
        );
        self.emit_control_event(
            match outcome.state {
                ArmState::Armed => "arm",
                ArmState::Disarmed => "arm_rejected",
            },
            &serde_json::json!({
                "arm_state": match outcome.state {
                    ArmState::Armed => "armed",
                    ArmState::Disarmed => "disarmed",
                },
                "ttl_ms": outcome.ttl_ms,
            }),
        );
        if outcome.state == ArmState::Disarmed {
            return Err(ControlError::NotPermitted(outcome.detail));
        }
        Ok(ArmReport {
            arm_state: ArmStateSnapshot::Armed,
            ttl_ms: outcome.ttl_ms,
            detail: outcome.detail,
        })
    }

    async fn disarm_live(&self) -> Result<ArmReport, ControlError> {
        let outcome = self.arm.disarm();
        self.orchestrator
            .audit_arm_event("disarm", "control-api", 0);
        self.emit_control_event("disarm", &serde_json::json!({ "arm_state": "disarmed" }));
        Ok(ArmReport {
            arm_state: ArmStateSnapshot::Disarmed,
            ttl_ms: 0,
            detail: outcome.detail,
        })
    }

    async fn get_audit(&self, query: AuditQuery) -> Result<Vec<ApiAuditRow>, ControlError> {
        let rows = self
            .audit
            .query(
                query.table.as_deref(),
                query.limit,
                query.trace_id.as_deref(),
            )
            .map_err(|e| ControlError::Internal(e.to_string()))?;
        Ok(rows
            .into_iter()
            .map(|r| ApiAuditRow {
                table: r.table,
                json: r.json,
            })
            .collect())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<StreamEvent> {
        self.events.subscribe()
    }

    fn subscribe_logs(&self) -> broadcast::Receiver<LogLine> {
        self.logs.subscribe()
    }

    fn mode(&self) -> ModeSnapshot {
        match self.arm.mode() {
            crate::config::Mode::DryRun => ModeSnapshot::DryRun,
            crate::config::Mode::Replay => ModeSnapshot::Replay,
            crate::config::Mode::Live => ModeSnapshot::Live,
        }
    }

    fn arm_state(&self) -> ArmStateSnapshot {
        match self.arm.state() {
            ArmState::Armed => ArmStateSnapshot::Armed,
            ArmState::Disarmed => ArmStateSnapshot::Disarmed,
        }
    }
}

impl DaemonControlService {
    /// The name of the backend in use.
    fn orchestrator_backend_name(&self) -> String {
        self.orchestrator.backend_name().to_string()
    }

    fn emit_control_event(&self, stage: &str, payload: &serde_json::Value) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        self.publish_event(StreamEvent {
            stage: stage.to_string(),
            trace_id: domain::TraceId::new().to_string(),
            ts,
            payload_json: payload.to_string(),
        });
    }
}

/// Validates a risk-config patch before mutating live limits.
fn validate_risk_patch(patch: &RiskConfigPatch) -> Result<(), ControlError> {
    if let Some(v) = patch.min_confidence {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(ControlError::Invalid(
                "min_confidence must be finite and between 0 and 1".to_string(),
            ));
        }
    }
    for (name, value) in [
        ("max_order_lots", patch.max_order_lots),
        ("max_symbol_lots", patch.max_symbol_lots),
        ("max_total_lots", patch.max_total_lots),
        ("max_daily_loss", patch.max_daily_loss),
    ] {
        if let Some(v) = value {
            if !v.is_finite() || v <= 0.0 {
                return Err(ControlError::Invalid(format!(
                    "{name} must be finite and positive"
                )));
            }
        }
    }
    if let Some(v) = patch.max_drawdown_pct {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(ControlError::Invalid(
                "max_drawdown_pct must be finite and between 0 and 1".to_string(),
            ));
        }
    }
    if let Some(v) = patch.max_orders_per_window {
        if v == 0 {
            return Err(ControlError::Invalid(
                "max_orders_per_window must be positive".to_string(),
            ));
        }
    }
    Ok(())
}

/// Removes an isolated backtest SQLite file (and WAL sidecars) on drop.
struct TempDbGuard(std::path::PathBuf);

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        let base = self.0.to_string_lossy();
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{base}-wal"));
        let _ = std::fs::remove_file(format!("{base}-shm"));
    }
}

/// A risk-config patch in the shape the orchestrator expects.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct RiskPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_order_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbol_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_drawdown_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_loss: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_orders_per_window: Option<u32>,
}

//! The daemon: wires the pieces together and drives the pipeline.

use std::path::Path;
use std::sync::Arc;

use control_api::model::{LogLine, StreamEvent};
use domain::Tick;
use js_ea_runtime::host::HostEvent;
use js_ea_runtime::loader::ScriptLoader;
use js_ea_runtime::runtime::RuntimeLimits;
use mt5_gateway::backend::Backend;
use tokio::sync::broadcast;

use crate::arm::ArmStateMachine;
use crate::audit::AuditStore;
use crate::bridge;
use crate::config::AegisConfig;
use crate::control::DaemonControlService;
use crate::orchestrator::Orchestrator;
use crate::scoring::{ScoringEngine, ScoringWeights};

/// Builds the scoring engine described by the configuration.
///
/// A configured-but-unloadable decision model or LLM provider is a startup
/// error: the daemon must not silently run without a component the operator
/// enabled. With both disabled, the engine reduces to the EA confidence.
fn build_scoring(
    config: &AegisConfig,
    audit: Arc<AuditStore>,
) -> anyhow::Result<Arc<ScoringEngine>> {
    let models = if config.decision.enabled {
        let dir = Path::new(&config.decision.models_dir);
        Some(
            decision_models::load(dir)
                .map_err(|e| anyhow::anyhow!("cannot load decision models: {e}"))?,
        )
    } else {
        None
    };

    let llm = if config.llm.enabled {
        let budget = config.llm.budget();
        let provider: Arc<dyn llm_router::LlmProvider> = match config.llm.provider.as_str() {
            "ollama" => Arc::new(llm_router::OllamaProvider::new(
                config.llm.base_url.clone(),
                config.llm.model.clone(),
                budget.timeout,
            )),
            "openai" => Arc::new(llm_router::OpenAiProvider::new(
                config.llm.base_url.clone(),
                config.llm.model.clone(),
                config.llm.api_key(),
                budget.timeout,
            )),
            other => {
                return Err(anyhow::anyhow!(
                    "unsupported llm.provider {other:?} (expected ollama or openai)"
                ));
            }
        };
        Some(Arc::new(llm_router::LlmRouter::new(provider, budget)))
    } else {
        None
    };

    Ok(Arc::new(ScoringEngine::new(
        models,
        llm,
        ScoringWeights::from(&config.scoring),
        audit,
    )))
}

/// The running daemon.
pub struct Daemon {
    pub config: AegisConfig,
    pub orchestrator: Arc<Orchestrator>,
    pub audit: Arc<AuditStore>,
    pub arm: Arc<ArmStateMachine>,
    pub control: Arc<DaemonControlService>,
    pub loader: Arc<ScriptLoader>,
    pub backend: Arc<dyn Backend>,
    /// Live executor shared with the authenticated bridge peer.
    pub bridge_live: Arc<crate::bridge::BridgeLiveExecutor>,
    events: broadcast::Sender<StreamEvent>,
}

impl Daemon {
    /// Builds a daemon from a configuration.
    ///
    /// # Errors
    /// Returns an error when the audit store or the strategy cannot be opened.
    pub fn new(config: AegisConfig) -> anyhow::Result<Self> {
        let audit = AuditStore::open(Path::new(&config.audit.path))
            .map_err(|e| anyhow::anyhow!("cannot open the audit store: {e}"))?;

        let replay_ticks = if config.mode == crate::config::Mode::Replay {
            audit
                .read_ticks(None)
                .map_err(|e| anyhow::anyhow!("cannot read recorded ticks: {e}"))?
        } else {
            Vec::new()
        };

        let arm = Arc::new(ArmStateMachine::new(
            config.mode,
            std::time::Duration::from_millis(config.arm_ttl_ms.unsigned_abs()),
        ));

        let bridge_live = Arc::new(crate::bridge::BridgeLiveExecutor::new());
        let live_executor = if config.mode == crate::config::Mode::Live {
            Some(Arc::clone(&bridge_live) as Arc<dyn mt5_gateway::LiveExecutor>)
        } else {
            None
        };
        let backend = crate::backend_factory::build_backend_with_live(
            config.mode,
            config.backend.seed,
            replay_ticks,
            Box::new(mt5_gateway::clock::SystemClock),
            live_executor,
        );

        let scoring = build_scoring(&config, Arc::clone(&audit))?;
        let orchestrator = Arc::new(
            Orchestrator::new(
                Arc::clone(&backend),
                Arc::clone(&audit),
                config.risk_limits(),
            )
            .with_scoring(scoring)
            .with_live_arm(Arc::clone(&arm)),
        );

        let (events, _) = broadcast::channel(1024);
        let loader = Arc::new(ScriptLoader::new(RuntimeLimits::default()));

        let control = DaemonControlService::new(
            Arc::clone(&orchestrator),
            Arc::clone(&audit),
            Arc::clone(&arm),
            Arc::clone(&loader),
            crate::config::arm_confirm_token(),
            config.bridge.enabled,
            config.bridge.bind.clone(),
            config.decision.enabled,
            config.decision.models_dir.clone(),
            config.llm.enabled,
            config.llm.provider.clone(),
            config.scoring.clone(),
        );

        Ok(Self {
            config,
            orchestrator,
            audit,
            arm,
            control,
            loader,
            backend,
            bridge_live,
            events,
        })
    }

    /// Loads the configured strategy into the runtime.
    ///
    /// # Errors
    /// Returns an error when the strategy file cannot be loaded.
    pub fn load_strategy(&self) -> anyhow::Result<()> {
        let path = Path::new(&self.config.strategy.path);
        let name = path.file_stem().map_or_else(
            || "strategy".to_string(),
            |s| s.to_string_lossy().to_string(),
        );
        self.loader
            .load(&name, path)
            .map_err(|e| anyhow::anyhow!("cannot load strategy {}: {e}", path.display()))?;
        Ok(())
    }

    /// Runs one tick through every loaded EA and the rest of the pipeline.
    ///
    /// Returns the signals the EAs produced.
    pub async fn process_tick(&self, tick: &Tick) -> Vec<domain::Signal> {
        let mut signals = Vec::new();
        for name in self.loader.names() {
            let Some(runtime) = self.loader.get(&name) else {
                continue;
            };
            let events = match runtime.call_on_tick(tick) {
                Ok(events) => events,
                Err(e) => {
                    tracing::warn!(ea = %name, error = %e, "EA call failed");
                    continue;
                }
            };
            for event in events {
                match event {
                    HostEvent::Signal(signal) => signals.push(signal),
                    HostEvent::Log { level, message } => {
                        let line = LogLine {
                            level: level.as_str().to_string(),
                            target: name.clone(),
                            message,
                            ts: tick.ts,
                        };
                        self.control.publish_log(line);
                    }
                    HostEvent::Subscribed { .. } => {}
                }
            }
        }

        let dispatched = self.orchestrator.process_tick(tick, signals).await;
        let trace_id = domain::TraceId::new().to_string();
        let payload = serde_json::json!({
            "symbol": tick.symbol,
            "dispatched": dispatched.len(),
        });
        let _ = self.events.send(StreamEvent {
            stage: "tick".to_string(),
            trace_id,
            ts: tick.ts,
            payload_json: payload.to_string(),
        });
        dispatched
    }

    /// Drains the backend's tick stream, driving the pipeline.
    ///
    /// Returns the number of ticks processed.
    pub async fn run_replay(&self, max_ticks: Option<u64>) -> u64 {
        let mut processed = 0_u64;
        while let Ok(Some(tick)) = self.backend.next_tick().await {
            self.process_tick(&tick).await;
            processed += 1;
            if let Some(max) = max_ticks {
                if processed >= max {
                    break;
                }
            }
        }
        processed
    }

    /// Processes one quote received from the M2 bridge: updates the backend's
    /// quote, runs loaded EAs, and feeds the orchestrator (which records the
    /// tick into the replay source).
    pub async fn ingest_bridge_tick(&self, tick: &Tick) -> anyhow::Result<Vec<domain::Signal>> {
        self.backend.publish_tick(tick);
        Ok(self.process_tick(tick).await)
    }

    /// Last quote recorded for a symbol.
    #[must_use]
    pub fn latest_tick(&self, symbol: &str) -> Option<Tick> {
        self.orchestrator.latest_tick(symbol)
    }

    /// Serves the M2 bridge listener when `[bridge].enabled` is set.
    ///
    /// # Errors
    /// Returns an error when the bridge is enabled but its bind address or
    /// keys are invalid.
    pub async fn serve_bridge(
        self: &Arc<Self>,
        shutdown: impl std::future::Future<Output = ()> + Send,
    ) -> anyhow::Result<()> {
        if !self.config.bridge.enabled {
            std::future::pending::<()>().await;
            return Ok(());
        }
        let listener = bridge::bind_from_config(&self.config.bridge).await?;
        let addr = listener.local_addr();
        tracing::info!(%addr, "bridge listener ready");
        bridge::serve_listener(listener, Arc::clone(self), shutdown).await;
        Ok(())
    }

    /// Publishes a log line to API subscribers.
    pub fn publish_log(&self, line: LogLine) {
        self.control.publish_log(line);
    }
}

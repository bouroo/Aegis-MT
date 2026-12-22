//! The pipeline orchestrator.
//!
//! Per tick: backend stream → normalizer → fan-out to subscribed EA instances
//! → `Signal` candidates → arbiter (confidence gate + dedup) → `OrderRequest`
//! → risk engine → dispatch → `Fill` → position tracker, with every stage
//! audited under one `TraceId`.
//!
//! Backpressure is handled by bounded channels: ticks are dropped oldest-first
//! and the drop is audited. The risk and dispatch stages never block on a slow
//! consumer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use domain::{
    Fill, OrderRequest, OrderSide, OrderStatus, Position, RiskDecision, Signal, SignalKind, Tick,
    TraceId,
};
use mt5_gateway::backend::{Backend, BackendKind};
use risk_engine::{Quote, RiskConfig, RiskContext};
use serde::Serialize;

use crate::audit::{AuditRow, AuditStore};
use crate::scoring::{ScoreContext, ScoringEngine, SignalProvenance};

/// Counters describing pipeline throughput.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PipelineCounters {
    pub ticks: u64,
    pub signals: u64,
    pub orders: u64,
    pub fills: u64,
    pub vetoes: u64,
    pub dropped_ticks: u64,
    pub rejected_signals: u64,
}

/// Shared, lock-free counters.
#[derive(Debug, Default)]
pub struct Counters {
    ticks: AtomicU64,
    signals: AtomicU64,
    orders: AtomicU64,
    fills: AtomicU64,
    vetoes: AtomicU64,
    dropped_ticks: AtomicU64,
    rejected_signals: AtomicU64,
}

impl Counters {
    /// A snapshot of the counters.
    #[must_use]
    pub fn snapshot(&self) -> PipelineCounters {
        PipelineCounters {
            ticks: self.ticks.load(Ordering::Relaxed),
            signals: self.signals.load(Ordering::Relaxed),
            orders: self.orders.load(Ordering::Relaxed),
            fills: self.fills.load(Ordering::Relaxed),
            vetoes: self.vetoes.load(Ordering::Relaxed),
            dropped_ticks: self.dropped_ticks.load(Ordering::Relaxed),
            rejected_signals: self.rejected_signals.load(Ordering::Relaxed),
        }
    }

    fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// The orchestrator's mutable state.
#[derive(Debug, Default)]
pub struct OrchestratorState {
    pub paused: bool,
    pub locked: bool,
    pub positions: HashMap<String, Position>,
    pub equity: f64,
    pub equity_high_water: f64,
    pub daily_pnl: f64,
    pub orders_in_window: u64,
}

/// The pipeline orchestrator.
pub struct Orchestrator {
    backend: Arc<dyn Backend>,
    audit: Arc<AuditStore>,
    counters: Arc<Counters>,
    state: Mutex<OrchestratorState>,
    risk: Mutex<RiskConfig>,
    min_confidence: Mutex<f64>,
    /// Last quote seen per symbol, shared so late bridge signals can be priced.
    latest_ticks: Mutex<HashMap<String, Tick>>,
    /// Recent tick history per symbol, feeding the decision-model features.
    tick_history: Mutex<HashMap<String, Vec<Tick>>>,
    /// Decision-model and LLM scoring, with provenance.
    scoring: Option<Arc<ScoringEngine>>,
    /// Live-arming gate; live dispatch is refused unless this is armed.
    live_arm: Option<Arc<crate::arm::ArmStateMachine>>,
}

/// How many ticks per symbol the decision-model feature pipeline keeps.
pub const TICK_HISTORY_LEN: usize = 40;

impl Orchestrator {
    /// Builds an orchestrator.
    #[must_use]
    pub fn new(backend: Arc<dyn Backend>, audit: Arc<AuditStore>, risk: RiskConfig) -> Self {
        Self {
            backend,
            audit,
            counters: Arc::new(Counters::default()),
            state: Mutex::new(OrchestratorState {
                equity: 100_000.0,
                equity_high_water: 100_000.0,
                ..OrchestratorState::default()
            }),
            min_confidence: Mutex::new(risk.min_confidence),
            risk: Mutex::new(risk),
            latest_ticks: Mutex::new(HashMap::new()),
            tick_history: Mutex::new(HashMap::new()),
            scoring: None,
            live_arm: None,
        }
    }

    /// Attaches the live-arming gate. Required for live dispatch; without it a
    /// live backend fails closed.
    #[must_use]
    pub fn with_live_arm(mut self, arm: Arc<crate::arm::ArmStateMachine>) -> Self {
        self.live_arm = Some(arm);
        self
    }

    /// Whether a live dispatch is currently permitted.
    #[must_use]
    pub fn live_dispatch_armed(&self) -> bool {
        self.live_arm
            .as_ref()
            .is_some_and(|arm| arm.may_dispatch_live())
    }

    /// Attaches the decision-model/LLM scoring engine.
    #[must_use]
    pub fn with_scoring(mut self, scoring: Arc<ScoringEngine>) -> Self {
        self.scoring = Some(scoring);
        self
    }

    /// The scoring engine, if one is attached.
    #[must_use]
    pub fn scoring(&self) -> Option<&Arc<ScoringEngine>> {
        self.scoring.as_ref()
    }

    /// Recent tick history for a symbol, oldest first.
    #[must_use]
    pub fn tick_history(&self, symbol: &str) -> Vec<Tick> {
        self.tick_history
            .lock()
            .expect("history lock poisoned")
            .get(symbol)
            .cloned()
            .unwrap_or_default()
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> Arc<Counters> {
        Arc::clone(&self.counters)
    }

    /// The name of the backend in use.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        self.backend.kind().as_str()
    }

    /// The current risk configuration.
    #[must_use]
    pub fn risk_config(&self) -> RiskConfig {
        self.risk.lock().expect("risk lock poisoned").clone()
    }

    /// Patches the risk configuration.
    pub fn patch_risk(&self, patch: &crate::control::RiskPatch) {
        let mut risk = self.risk.lock().expect("risk lock poisoned");
        if let Some(v) = patch.min_confidence {
            risk.min_confidence = v;
            *self
                .min_confidence
                .lock()
                .expect("confidence lock poisoned") = v;
        }
        if let Some(v) = patch.max_order_lots {
            risk.max_order_lots = v;
        }
        if let Some(v) = patch.max_symbol_lots {
            risk.max_symbol_lots = v;
        }
        if let Some(v) = patch.max_total_lots {
            risk.max_total_lots = v;
        }
        if let Some(v) = patch.max_drawdown_pct {
            risk.max_drawdown_pct = v;
        }
        if let Some(v) = patch.max_daily_loss {
            risk.max_daily_loss = v;
        }
        if let Some(v) = patch.max_orders_per_window {
            risk.max_orders_per_window = v;
        }
    }

    /// The current positions.
    #[must_use]
    pub fn positions(&self) -> Vec<Position> {
        let state = self.state.lock().expect("state poisoned");
        let mut out: Vec<Position> = state.positions.values().cloned().collect();
        out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        out
    }

    /// Last quote seen for a symbol, if any.
    #[must_use]
    pub fn latest_tick(&self, symbol: &str) -> Option<Tick> {
        self.latest_ticks
            .lock()
            .expect("latest tick lock poisoned")
            .get(symbol)
            .cloned()
    }

    /// Whether the pipeline is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.state.lock().expect("state poisoned").paused
    }

    /// Whether the kill-switch is engaged.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.state.lock().expect("state poisoned").locked
    }

    /// Pauses the pipeline.
    pub fn pause(&self) {
        self.state.lock().expect("state poisoned").paused = true;
    }

    /// Resumes the pipeline, clearing the kill-switch.
    pub fn resume(&self) {
        let mut state = self.state.lock().expect("state poisoned");
        state.paused = false;
        state.locked = false;
    }

    /// Flattens every position and pauses the pipeline.
    ///
    /// Each open position is closed through the backend with an opposing
    /// market order evaluated by [`risk_engine::evaluate_close`]. A failed
    /// close leaves the local position visible rather than reporting a false
    /// flat.
    pub async fn flatten_all(&self) -> u32 {
        // Stop new entries before closing; evaluate_close still permits the
        // risk-reducing closes while the pipeline is paused.
        self.pause();
        let positions = self.positions();
        let trace_id = TraceId::new();
        let mut closed = 0_u32;

        for position in positions {
            let request = Self::close_request(
                &position,
                trace_id,
                Some("flatten".to_string()),
                Some("flatten all positions".to_string()),
            );
            let decision = self.close_risk_decision(&request);
            self.audit_risk(trace_id, &decision, &request, wall_clock_ms());
            match decision {
                RiskDecision::Veto { .. } => {
                    Counters::bump(&self.counters.vetoes);
                }
                RiskDecision::Allow | RiskDecision::ReduceTo(_) => {
                    match self.dispatch(request, trace_id).await {
                        Ok(_) => {
                            if self.position_for(&position.symbol).is_none() {
                                closed += 1;
                            } else {
                                tracing::warn!(
                                    symbol = %position.symbol,
                                    "flatten close left a residual position"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                symbol = %position.symbol,
                                error = %error,
                                "flatten close failed"
                            );
                        }
                    }
                }
            }
        }

        closed
    }

    /// Builds the risk context from the current state.
    #[must_use]
    pub fn risk_context(&self) -> RiskContext {
        let state = self.state.lock().expect("state poisoned");
        RiskContext {
            equity: state.equity,
            equity_high_water: state.equity_high_water,
            daily_pnl: state.daily_pnl,
            open_volume_by_symbol: state
                .positions
                .iter()
                .map(|(symbol, position)| (symbol.clone(), position.volume))
                .collect(),
            total_open_volume: state.positions.values().map(|p| p.volume).sum(),
            orders_in_window: u32::try_from(state.orders_in_window).unwrap_or(u32::MAX),
            paused: state.paused,
            locked: state.locked,
        }
    }

    /// Runs one tick through the pipeline.
    ///
    /// `signals` are the candidates the EAs produced for this tick. The
    /// orchestrator gates them, dedups them, asks the risk engine, and
    /// dispatches whatever survives.
    pub async fn process_tick(&self, tick: &Tick, signals: Vec<Signal>) -> Vec<Signal> {
        let trace_id = TraceId::new();
        Counters::bump(&self.counters.ticks);
        self.audit_event(trace_id, "tick", &tick_json(tick));
        // The tick table doubles as the replay source: recording every tick
        // lets a later session replay the exact same series.
        self.audit.record(AuditRow {
            table: "ticks".into(),
            json: tick_json(tick).to_string(),
        });
        self.latest_ticks
            .lock()
            .expect("latest tick lock poisoned")
            .insert(tick.symbol.clone(), tick.clone());
        {
            let mut history = self.tick_history.lock().expect("history lock poisoned");
            let entries = history.entry(tick.symbol.clone()).or_default();
            entries.push(tick.clone());
            if entries.len() > TICK_HISTORY_LEN {
                let excess = entries.len() - TICK_HISTORY_LEN;
                entries.drain(..excess);
            }
        }

        self.dispatch_signals(tick, signals, trace_id).await
    }

    /// Gates signals against the latest quote without recording a new tick.
    ///
    /// Used by the M2 bridge, whose signals arrive between ticks: the tick was
    /// already recorded when the bridge sent it, so only the signal side of
    /// the pipeline runs.
    pub async fn process_signals(&self, tick: &Tick, signals: Vec<Signal>) -> Vec<Signal> {
        let trace_id = TraceId::new();
        self.dispatch_signals(tick, signals, trace_id).await
    }

    async fn dispatch_signals(
        &self,
        tick: &Tick,
        signals: Vec<Signal>,
        trace_id: TraceId,
    ) -> Vec<Signal> {
        let accepted = self.arbitrate(&signals, trace_id, tick).await;
        let mut dispatched = Vec::new();

        for (signal, provenance) in accepted {
            let request = if signal.kind == SignalKind::Exit {
                let Some(position) = self.position_for(&signal.symbol) else {
                    continue;
                };
                Self::close_request(
                    &position,
                    trace_id,
                    Some(signal.ea.clone()),
                    signal.rationale.clone(),
                )
            } else {
                let Some(request) = Self::to_order_request(&signal, trace_id) else {
                    continue;
                };
                request
            };
            let decision = if self.backend.kind() == BackendKind::Live
                && !self.live_dispatch_armed()
            {
                RiskDecision::Veto {
                    rule: "live_not_armed".into(),
                    detail: "live trading is not armed; arm with the operator confirmation token"
                        .into(),
                }
            } else if signal.kind == SignalKind::Exit {
                self.evaluate_close(&request)
            } else {
                self.evaluate_risk(&request, tick)
            };
            self.audit_risk(trace_id, &decision, &request, tick.ts);
            match decision {
                RiskDecision::Veto { .. } => {
                    Counters::bump(&self.counters.vetoes);
                }
                RiskDecision::Allow | RiskDecision::ReduceTo(_) => {
                    let mut request = request;
                    if let RiskDecision::ReduceTo(lots) = decision {
                        request.lots = lots;
                    }
                    if self.dispatch(request, trace_id).await.is_ok() {
                        dispatched.push(signal);
                    }
                }
            }
            let _ = provenance;
        }

        dispatched
    }

    /// Gates signals on confidence and removes duplicates.
    ///
    /// The arbiter is the only component that creates order requests; EAs and
    /// LLMs never do.
    async fn arbitrate(
        &self,
        signals: &[Signal],
        trace_id: TraceId,
        tick: &Tick,
    ) -> Vec<(Signal, Option<SignalProvenance>)> {
        let min_confidence = *self
            .min_confidence
            .lock()
            .expect("confidence lock poisoned");
        let mut seen: Vec<(String, SignalKind)> = Vec::new();
        let mut out = Vec::new();
        for signal in signals {
            if !signal.confidence_is_valid() {
                Counters::bump(&self.counters.rejected_signals);
                continue;
            }
            let provenance = if let Some(scoring) = &self.scoring {
                let history = self.tick_history(&signal.symbol);
                let context = ScoreContext {
                    trace_id,
                    ts: tick.ts,
                    symbol: &signal.symbol,
                    kind: signal.kind,
                    ea_confidence: signal.confidence,
                    tick: Some(tick),
                    history: &history,
                };
                Some(scoring.score(&context).await)
            } else {
                None
            };
            let effective_confidence = provenance.as_ref().map_or(
                signal.confidence,
                crate::scoring::SignalProvenance::effective_confidence,
            );
            if effective_confidence < min_confidence {
                Counters::bump(&self.counters.rejected_signals);
                if let Some(provenance) = &provenance {
                    self.audit_signal(trace_id, signal, tick.ts, Some(provenance), false);
                }
                continue;
            }
            let key = (signal.symbol.clone(), signal.kind);
            if seen.contains(&key) {
                Counters::bump(&self.counters.rejected_signals);
                continue;
            }
            seen.push(key);
            Counters::bump(&self.counters.signals);
            self.audit_signal(trace_id, signal, tick.ts, provenance.as_ref(), true);
            out.push((signal.clone(), provenance));
        }
        out
    }

    /// Turns an entry signal into a concrete order request.
    fn to_order_request(signal: &Signal, trace_id: TraceId) -> Option<OrderRequest> {
        let side = match signal.kind {
            SignalKind::EnterLong => OrderSide::Buy,
            SignalKind::EnterShort => OrderSide::Sell,
            SignalKind::Exit => return None,
        };
        Some(OrderRequest {
            trace_id,
            symbol: signal.symbol.clone(),
            side,
            lots: 1.0,
            order_type: domain::OrderType::Market,
            price: None,
            sl: signal.sl,
            tp: signal.tp,
            strategy: Some(signal.ea.clone()),
            rationale: signal.rationale.clone(),
        })
    }

    /// Builds the opposing market order that closes one tracked position.
    fn close_request(
        position: &Position,
        trace_id: TraceId,
        strategy: Option<String>,
        rationale: Option<String>,
    ) -> OrderRequest {
        OrderRequest {
            trace_id,
            symbol: position.symbol.clone(),
            side: position.side.opposite(),
            lots: position.volume,
            order_type: domain::OrderType::Market,
            price: None,
            sl: None,
            tp: None,
            strategy,
            rationale,
        }
    }

    /// Tracks the current position for a symbol, if any.
    fn position_for(&self, symbol: &str) -> Option<Position> {
        self.state
            .lock()
            .expect("state poisoned")
            .positions
            .get(symbol)
            .cloned()
    }

    /// Asks the risk engine about an opening request.
    fn evaluate_risk(&self, request: &OrderRequest, tick: &Tick) -> RiskDecision {
        let ctx = self.risk_context();
        let config = self.risk_config();
        let quote = Quote {
            bid: tick.bid,
            ask: tick.ask,
        };
        risk_engine::evaluate(&ctx, request, &config, Some(quote))
    }

    /// Gate for close orders: paused pipelines may still close exposure, while
    /// the kill-switch remains absolute.
    fn evaluate_close(&self, request: &OrderRequest) -> RiskDecision {
        let ctx = self.risk_context();
        let config = self.risk_config();
        risk_engine::evaluate_close(&ctx, &request.symbol, request.side, request.lots, &config)
    }

    /// Live-armed gate is shared by opening and closing dispatches.
    fn close_risk_decision(&self, request: &OrderRequest) -> RiskDecision {
        if self.backend.kind() == BackendKind::Live && !self.live_dispatch_armed() {
            return RiskDecision::Veto {
                rule: "live_not_armed".into(),
                detail: "live trading is not armed; arm with the operator confirmation token"
                    .into(),
            };
        }
        self.evaluate_close(request)
    }

    /// Submits an approved request to the backend.
    pub async fn dispatch(&self, request: OrderRequest, trace_id: TraceId) -> Result<Fill, String> {
        if self.backend.kind() == BackendKind::Live && !self.live_dispatch_armed() {
            return Err("live trading is not armed".to_string());
        }
        let report = self
            .backend
            .submit_order(request.clone())
            .await
            .map_err(|e| e.to_string())?;

        Counters::bump(&self.counters.orders);
        self.audit_order(trace_id, &report.order);

        let mut state = self.state.lock().expect("state poisoned");
        state.orders_in_window += 1;

        let Some(fill) = report.fill else {
            return Err("backend filled no order".to_string());
        };
        Counters::bump(&self.counters.fills);
        self.audit_fill(trace_id, &fill);
        Self::apply_fill(&mut state, &fill);
        Ok(fill)
    }

    /// Applies a fill to the position tracker.
    fn apply_fill(state: &mut OrchestratorState, fill: &Fill) {
        let position = state
            .positions
            .entry(fill.symbol.clone())
            .or_insert_with(|| Position {
                symbol: fill.symbol.clone(),
                side: fill.side,
                volume: 0.0,
                avg_price: fill.price,
                sl: None,
                tp: None,
                opened_at: Some(fill.ts),
            });
        if position.side == fill.side {
            let total = position.volume + fill.volume;
            position.avg_price =
                (position.avg_price * position.volume + fill.price * fill.volume) / total;
            position.volume = total;
        } else {
            let remaining = position.volume - fill.volume;
            if remaining <= f64::EPSILON {
                state.positions.remove(&fill.symbol);
            } else {
                position.volume = remaining;
            }
        }
    }

    /// Records a dropped tick (backpressure).
    pub fn record_dropped_tick(&self, tick: &Tick) {
        Counters::bump(&self.counters.dropped_ticks);
        let trace_id = TraceId::new();
        self.audit_event(trace_id, "tick_dropped", &tick_json(tick));
    }

    /// Audits a signal, with its scoring provenance when present.
    pub fn audit_signal(
        &self,
        trace_id: TraceId,
        signal: &Signal,
        ts: i64,
        provenance: Option<&SignalProvenance>,
        accepted: bool,
    ) {
        let mut json = serde_json::json!({
            "trace_id": trace_id.to_string(),
            "ts": ts,
            "ea": signal.ea,
            "symbol": signal.symbol,
            "kind": format!("{:?}", signal.kind).to_lowercase(),
            "confidence": signal.confidence,
            "sl": signal.sl,
            "tp": signal.tp,
            "rationale": signal.rationale,
            "accepted": accepted,
        });
        if let Some(provenance) = provenance {
            if let Some(obj) = json.as_object_mut() {
                obj.insert(
                    "provenance".to_string(),
                    serde_json::to_value(provenance).unwrap_or(serde_json::Value::Null),
                );
                obj.insert(
                    "effective_confidence".to_string(),
                    serde_json::json!(provenance.effective_confidence()),
                );
            }
        }
        self.audit.record(AuditRow {
            table: "signals".into(),
            json: json.to_string(),
        });
    }

    /// Audits a risk decision.
    pub fn audit_risk(
        &self,
        trace_id: TraceId,
        decision: &RiskDecision,
        request: &OrderRequest,
        ts: i64,
    ) {
        let (rule, kind, detail) = match decision {
            RiskDecision::Allow => ("allow", "allow", String::new()),
            RiskDecision::ReduceTo(lots) => {
                ("reduce_to", "reduce_to", format!("reduced to {lots} lots"))
            }
            RiskDecision::Veto { rule, detail } => (rule.as_str(), "veto", detail.clone()),
        };
        let json = serde_json::json!({
            "trace_id": trace_id.to_string(),
            "ts": ts,
            "rule": rule,
            "decision": kind,
            "detail": detail,
            "symbol": request.symbol,
            "lots": request.lots,
        });
        self.audit.record(AuditRow {
            table: "risk_decisions".into(),
            json: json.to_string(),
        });
    }

    /// Audits an order.
    pub fn audit_order(&self, trace_id: TraceId, order: &domain::Order) {
        let json = serde_json::json!({
            "trace_id": trace_id.to_string(),
            "ts": order.ts,
            "order_id": order.id,
            "status": format!("{:?}", order.status).to_lowercase(),
            "symbol": order.request.symbol,
            "side": order.request.side.as_str(),
            "lots": order.request.lots,
            "price": order.request.price,
        });
        self.audit.record(AuditRow {
            table: "orders".into(),
            json: json.to_string(),
        });
    }

    /// Audits a fill.
    pub fn audit_fill(&self, trace_id: TraceId, fill: &Fill) {
        let json = serde_json::json!({
            "trace_id": trace_id.to_string(),
            "ts": fill.ts,
            "order_id": fill.order_id,
            "symbol": fill.symbol,
            "side": fill.side.as_str(),
            "price": fill.price,
            "volume": fill.volume,
        });
        self.audit.record(AuditRow {
            table: "fills".into(),
            json: json.to_string(),
        });
    }

    /// Audits a pipeline event.
    pub fn audit_event(&self, trace_id: TraceId, stage: &str, payload: &serde_json::Value) {
        let json = serde_json::json!({
            "trace_id": trace_id.to_string(),
            "ts": payload.get("ts").and_then(serde_json::Value::as_i64).unwrap_or(0),
            "stage": stage,
            "payload": payload,
        });
        self.audit.record(AuditRow {
            table: "events".into(),
            json: json.to_string(),
        });
    }

    /// Audits an arm-state change.
    pub fn audit_arm_event(&self, action: &str, actor: &str, ttl_ms: i64) {
        let json = serde_json::json!({
            "ts": wall_clock_ms(),
            "action": action,
            "actor": actor,
            "ttl_ms": ttl_ms,
        });
        self.audit.record(AuditRow {
            table: "arm_events".into(),
            json: json.to_string(),
        });
    }
}

/// Current wall-clock timestamp in milliseconds since the Unix epoch.
///
/// Used only for operator control/arm events; tick-driven pipeline rows always
/// carry `tick.ts` so replay remains deterministic.
fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn tick_json(tick: &Tick) -> serde_json::Value {
    serde_json::json!({
        "ts": tick.ts,
        "symbol": tick.symbol,
        "bid": tick.bid,
        "ask": tick.ask,
        "volume": tick.volume,
    })
}

/// The status of an order as the orchestrator records it.
#[must_use]
pub fn order_status_name(status: OrderStatus) -> &'static str {
    match status {
        OrderStatus::Accepted => "accepted",
        OrderStatus::Filled => "filled",
        OrderStatus::Rejected => "rejected",
    }
}

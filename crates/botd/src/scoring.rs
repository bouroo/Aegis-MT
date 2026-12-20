//! Weighted signal scoring with provenance.
//!
//! The arbiter's confidence gate uses a weighted score over the inputs that
//! are available for a signal:
//!
//! - the EA's own confidence (always present),
//! - the ONNX decision-model score (when `[decision].enabled`),
//! - the LLM advisory confidence (when `[llm].enabled` and the provider
//!   returned a valid advisory).
//!
//! Weights are renormalized over the present inputs, so disabling a component
//! never zeroes out a signal. Every input and its weight is returned in
//! [`SignalProvenance`] and recorded on the signal's audit row; advisories also
//! get their own row in the `advisories` table. Neither input can create an
//! order or bypass the risk engine.

use std::sync::Arc;

use domain::{LlmAdvisory, SignalKind, Tick, TraceId};
use llm_router::{AdvisoryRequest, LlmRouter, RouterError, TradeMemory, TradeMemoryEntry};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::audit::{AuditRow, AuditStore};
use crate::config::ScoringConfig;

/// Effective scoring weights.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScoringWeights {
    pub ea: f64,
    pub model: f64,
    pub llm: f64,
}

impl From<&ScoringConfig> for ScoringWeights {
    fn from(config: &ScoringConfig) -> Self {
        Self {
            ea: config.ea_weight,
            model: config.model_weight,
            llm: config.llm_weight,
        }
    }
}

/// Provenance of the decision-model input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelProvenance {
    pub version: String,
    pub regime: String,
    pub regime_label: String,
    pub setup: f64,
    pub confidence: f64,
    pub trending_up: f64,
    pub trending_down: f64,
    pub ranging: f64,
}

/// Provenance of the LLM advisory input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmProvenance {
    pub model: String,
    pub side: Option<String>,
    pub confidence: Option<f64>,
    pub rationale: Option<String>,
}

/// The complete scoring provenance for one signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalProvenance {
    pub ea_confidence: f64,
    pub model: Option<ModelProvenance>,
    pub llm: Option<LlmProvenance>,
    pub weights: ScoringWeights,
    /// Weighted confidence over the present inputs, in `0..=1`.
    pub weighted_confidence: f64,
    /// Which inputs contributed to the weighted score.
    pub components: Vec<String>,
}

impl SignalProvenance {
    /// The score the arbiter gates against `min_confidence`.
    #[must_use]
    pub fn effective_confidence(&self) -> f64 {
        self.weighted_confidence
    }
}

/// The scoring inputs for one signal.
pub struct ScoreContext<'a> {
    pub trace_id: TraceId,
    pub ts: i64,
    pub symbol: &'a str,
    pub kind: SignalKind,
    pub ea_confidence: f64,
    pub tick: Option<&'a Tick>,
    pub history: &'a [Tick],
}

/// The decision-model + LLM scoring engine.
pub struct ScoringEngine {
    models: Option<Mutex<decision_models::DecisionModels>>,
    llm: Option<Arc<LlmRouter>>,
    weights: ScoringWeights,
    audit: Arc<AuditStore>,
}

impl ScoringEngine {
    /// Builds an engine. `models` and `llm` are both optional; with neither
    /// the engine reduces to the EA confidence alone.
    #[must_use]
    pub fn new(
        models: Option<decision_models::DecisionModels>,
        llm: Option<Arc<LlmRouter>>,
        weights: ScoringWeights,
        audit: Arc<AuditStore>,
    ) -> Self {
        Self {
            models: models.map(Mutex::new),
            llm,
            weights,
            audit,
        }
    }

    /// Whether the ONNX decision models are active.
    #[must_use]
    pub fn has_models(&self) -> bool {
        self.models.is_some()
    }

    /// Whether the LLM router is active.
    #[must_use]
    pub fn has_llm(&self) -> bool {
        self.llm.is_some()
    }

    /// The LLM provider name, when configured.
    #[must_use]
    pub fn llm_provider(&self) -> Option<&str> {
        self.llm.as_deref().map(LlmRouter::provider_name)
    }

    /// Scores one signal and records its provenance in the audit trail.
    pub async fn score(&self, context: &ScoreContext<'_>) -> SignalProvenance {
        let model = self.model_score(context).await;

        if let Some(score) = &model {
            self.audit.record(AuditRow {
                table: "events".into(),
                json: serde_json::json!({
                    "trace_id": context.trace_id.to_string(),
                    "ts": context.ts,
                    "stage": "decision_model",
                    "payload": score,
                })
                .to_string(),
            });
        }

        let advisory = self.advisory(context, model.as_ref()).await;
        if let Some(advisory) = &advisory {
            self.audit.record(AuditRow {
                table: "advisories".into(),
                json: serde_json::json!({
                    "trace_id": context.trace_id.to_string(),
                    "ts": context.ts,
                    "model": advisory.model,
                    "symbol": advisory.symbol,
                    "side": advisory.side.map(domain::OrderSide::as_str),
                    "confidence": advisory.confidence,
                    "rationale": advisory.rationale,
                })
                .to_string(),
            });
        }

        self.combine(context.ea_confidence, model, advisory)
    }

    async fn model_score(&self, context: &ScoreContext<'_>) -> Option<ModelProvenance> {
        let models = self.models.as_ref()?;
        if context.history.is_empty() {
            return None;
        }
        let score = {
            let mut models = models.lock().await;
            decision_models::score_ticks(&mut models, context.history)
        };
        match score {
            Ok(score) => Some(ModelProvenance {
                version: score.model_version,
                regime: score.regime_label.clone(),
                regime_label: score.regime_label,
                setup: score.setup,
                confidence: score.confidence,
                trending_up: score.regime.trending_up,
                trending_down: score.regime.trending_down,
                ranging: score.regime.ranging,
            }),
            Err(error) => {
                tracing::warn!(error = %error, symbol = context.symbol, "decision model scoring failed");
                None
            }
        }
    }

    async fn advisory(
        &self,
        context: &ScoreContext<'_>,
        model: Option<&ModelProvenance>,
    ) -> Option<LlmAdvisory> {
        let router = self.llm.as_ref()?;
        let memory = self.trade_memory(context.symbol);
        let request = AdvisoryRequest {
            symbol: context.symbol.to_string(),
            kind: context.kind,
            confidence: context.ea_confidence,
            tick: context.tick.cloned(),
            regime: model.map(|m| m.regime_label.clone()),
            setup_score: model.map(|m| m.setup),
            memory,
        };
        match router.advise(&request).await {
            Ok(advisory) => Some(advisory),
            Err(error) => {
                let reason = match &error {
                    RouterError::Disabled => "disabled",
                    RouterError::BudgetExhausted { .. } => "budget_exhausted",
                    RouterError::CircuitOpen => "circuit_open",
                    RouterError::Timeout(_) => "timeout",
                    RouterError::Provider(_) => "provider_error",
                    RouterError::InvalidOutput(_) => "invalid_output",
                };
                tracing::warn!(
                    error = %error,
                    reason,
                    symbol = context.symbol,
                    provider = router.provider_name(),
                    "llm advisory unavailable"
                );
                None
            }
        }
    }

    fn trade_memory(&self, symbol: &str) -> TradeMemory {
        match self.audit.recent_trade_memory(symbol, 10) {
            Ok(entries) => TradeMemory {
                symbol: symbol.to_string(),
                entries: entries
                    .into_iter()
                    .map(|(ts, kind, summary)| TradeMemoryEntry { ts, kind, summary })
                    .collect(),
            },
            Err(error) => {
                tracing::warn!(error = %error, symbol, "cannot read trade memory");
                TradeMemory {
                    symbol: symbol.to_string(),
                    entries: Vec::new(),
                }
            }
        }
    }

    fn combine(
        &self,
        ea_confidence: f64,
        model: Option<ModelProvenance>,
        advisory: Option<LlmAdvisory>,
    ) -> SignalProvenance {
        let mut weighted_sum = ea_confidence * self.weights.ea;
        let mut weight_total = self.weights.ea;
        let mut components = vec!["ea".to_string()];

        if let Some(model) = &model {
            weighted_sum += model.confidence * self.weights.model;
            weight_total += self.weights.model;
            components.push("model".to_string());
        }

        let llm = advisory.map(|advisory| LlmProvenance {
            model: advisory.model,
            side: advisory.side.map(|side| side.as_str().to_string()),
            confidence: advisory.confidence,
            rationale: advisory.rationale,
        });
        if let Some(llm) = &llm {
            if let Some(confidence) = llm.confidence {
                weighted_sum += confidence * self.weights.llm;
                weight_total += self.weights.llm;
                components.push("llm".to_string());
            }
        }

        let weighted_confidence = if weight_total > 0.0 {
            (weighted_sum / weight_total).clamp(0.0, 1.0)
        } else {
            ea_confidence
        };

        SignalProvenance {
            ea_confidence,
            model,
            llm,
            weights: self.weights,
            weighted_confidence,
            components,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    use async_trait::async_trait;
    use llm_router::{Completion, LlmProvider, Prompt, RouterBudget};

    struct FixedProvider(StdMutex<Option<String>>);

    #[async_trait]
    #[allow(clippy::unnecessary_literal_bound)]
    impl LlmProvider for FixedProvider {
        fn name(&self) -> &str {
            "fixed"
        }
        async fn complete(&self, _prompt: &Prompt) -> Result<Completion, RouterError> {
            let text = self.0.lock().unwrap().take().unwrap_or_else(|| "{}".into());
            Ok(Completion { text })
        }
    }

    fn temp_store(name: &str) -> (Arc<AuditStore>, String) {
        let path = std::env::temp_dir().join(format!("aegis-scoring-{name}.db"));
        let _ = std::fs::remove_file(&path);
        let store = AuditStore::open(&path).unwrap();
        (store, path.to_string_lossy().to_string())
    }

    #[tokio::test]
    async fn ea_only_scoring_is_the_ea_confidence() {
        let (audit, path) = temp_store("ea_only");
        let engine = ScoringEngine::new(
            None,
            None,
            ScoringWeights {
                ea: 0.6,
                model: 0.3,
                llm: 0.6,
            },
            audit,
        );
        let context = ScoreContext {
            trace_id: TraceId::new(),
            ts: 1,
            symbol: "EURUSD",
            kind: SignalKind::EnterLong,
            ea_confidence: 0.8,
            tick: None,
            history: &[],
        };
        let provenance = engine.score(&context).await;
        assert!((provenance.weighted_confidence - 0.8).abs() < 1e-9);
        assert_eq!(provenance.components, vec!["ea"]);
        assert!(provenance.model.is_none());
        assert!(provenance.llm.is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn weights_are_renormalized_over_present_inputs() {
        let (audit, path) = temp_store("renormalize");
        let provider = Arc::new(FixedProvider(StdMutex::new(Some(
            r#"{"side":"buy","confidence":1.0,"rationale":"ok"}"#.into(),
        ))));
        let router = Arc::new(LlmRouter::new(provider, RouterBudget::default()));
        let engine = ScoringEngine::new(
            None,
            Some(router),
            ScoringWeights {
                ea: 0.6,
                model: 0.3,
                llm: 0.1,
            },
            audit,
        );
        let context = ScoreContext {
            trace_id: TraceId::new(),
            ts: 1,
            symbol: "EURUSD",
            kind: SignalKind::EnterLong,
            ea_confidence: 0.5,
            tick: None,
            history: &[],
        };
        let provenance = engine.score(&context).await;
        assert_eq!(provenance.components, vec!["ea", "llm"]);
        let expected = (0.5 * 0.6 + 1.0 * 0.1) / 0.7;
        assert!((provenance.weighted_confidence - expected).abs() < 1e-9);
        let _ = std::fs::remove_file(&path);
    }
}

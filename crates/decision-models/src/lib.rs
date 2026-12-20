//! Decision models: the shared feature pipeline, versioned ONNX inference, and
//! a combined decision score.
//!
//! The crate is pure with respect to the pipeline: it reads a tick history and
//! returns a [`DecisionScore`]. It never creates orders or changes risk state.
//! The arbiter treats the score as one weighted input alongside EA confidence
//! and the optional LLM advisory.

pub mod features;
pub mod model;

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use features::{FEATURE_COUNT, FeatureVector, extract};
pub use model::{
    DecisionModels, MODEL_VERSION, ModelError, ModelFile, ModelManifest, REGIMES, RegimeScore,
};

/// Failure of the decision score path.
#[derive(Debug, Error)]
pub enum DecisionError {
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("no ticks available to score")]
    NoTicks,
}

/// The full decision-model output for one symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionScore {
    /// Manifest version of the models that produced this score.
    pub model_version: String,
    /// Class probabilities over the regime classes.
    pub regime: RegimeScore,
    /// Highest-probability regime label.
    pub regime_label: String,
    /// Setup quality score in `0..1`.
    pub setup: f64,
    /// Combined directional confidence in `0..1`, derived from the regime
    /// distribution and the setup score.
    pub confidence: f64,
}

/// Computes a score from the model outputs.
#[must_use]
pub fn combine(version: &str, regime: RegimeScore, setup: f64) -> DecisionScore {
    let directional = regime.trending_up.max(regime.trending_down);
    let confidence = (directional * setup.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    DecisionScore {
        model_version: version.to_string(),
        regime,
        regime_label: regime.label().to_string(),
        setup: setup.clamp(0.0, 1.0),
        confidence,
    }
}

/// Scores one symbol from its tick history (oldest first).
///
/// # Errors
/// Returns [`DecisionError::NoTicks`] when the history is empty, or a model
/// failure when inference fails.
pub fn score_ticks(
    models: &mut DecisionModels,
    ticks: &[domain::Tick],
) -> Result<DecisionScore, DecisionError> {
    if ticks.is_empty() {
        return Err(DecisionError::NoTicks);
    }
    let features = extract(ticks);
    let regime = models.regime(features.as_slice())?;
    let setup = models.setup(features.as_slice())?;
    Ok(combine(models.version(), regime, setup))
}

/// Scores one symbol from an explicit feature vector.
///
/// # Errors
/// Returns [`DecisionError`] when inference fails.
pub fn score_features(
    models: &mut DecisionModels,
    features: &FeatureVector,
) -> Result<DecisionScore, DecisionError> {
    let regime = models.regime(features.as_slice())?;
    let setup = models.setup(features.as_slice())?;
    Ok(combine(models.version(), regime, setup))
}

/// Convenience constructor: loads models from a directory.
///
/// # Errors
/// Returns [`DecisionError`] when the models cannot be loaded.
pub fn load(models_dir: &Path) -> Result<DecisionModels, DecisionError> {
    Ok(DecisionModels::load(models_dir)?)
}

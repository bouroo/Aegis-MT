//! Integration tests for the decision models crate: manifest/versioning,
//! feature pipeline, and real ONNX inference against the committed models.

use std::path::PathBuf;

use decision_models::{
    DecisionError, DecisionModels, FeatureVector, ModelManifest, combine, extract, score_features,
    score_ticks,
};
use domain::Tick;

fn models_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("models")
}

fn tick(ts: i64, mid: f64, volume: f64) -> Tick {
    Tick {
        ts,
        symbol: "EURUSD".into(),
        bid: mid - 0.0001,
        ask: mid + 0.0001,
        volume,
    }
}

fn rising_ticks(n: usize) -> Vec<Tick> {
    (0..n)
        .enumerate()
        .map(|(i, _)| tick(i64::try_from(i).unwrap(), 1.1000 + i as f64 * 0.0002, 1.0))
        .collect()
}

fn falling_ticks(n: usize) -> Vec<Tick> {
    (0..n)
        .enumerate()
        .map(|(i, _)| tick(i64::try_from(i).unwrap(), 1.1000 - i as f64 * 0.0002, 1.0))
        .collect()
}

fn flat_ticks(n: usize) -> Vec<Tick> {
    (0..n)
        .map(|i| tick(i64::try_from(i).unwrap(), 1.1000, 1.0))
        .collect()
}

#[test]
fn manifest_matches_compiled_contract() {
    let manifest = ModelManifest::load(&models_dir().join("manifest.json")).unwrap();
    assert_eq!(manifest.version, decision_models::MODEL_VERSION);
    assert_eq!(manifest.features.len(), decision_models::FEATURE_COUNT);
    assert_eq!(manifest.regimes, decision_models::REGIMES);
    assert!(manifest.models.contains_key("regime"));
    assert!(manifest.models.contains_key("setup"));
}

#[test]
fn models_load_and_expose_their_version() {
    let models = DecisionModels::load(&models_dir()).unwrap();
    assert_eq!(models.version(), decision_models::MODEL_VERSION);
}

#[test]
fn rising_market_scores_as_trending_up_with_high_setup() {
    let mut models = DecisionModels::load(&models_dir()).unwrap();
    let score = score_ticks(&mut models, &rising_ticks(30)).unwrap();
    assert_eq!(score.regime_label, "trending_up");
    assert!(score.regime.trending_up > 0.8, "score: {score:?}");
    assert!(score.setup > 0.5, "setup: {score:?}");
    assert!(score.confidence > 0.5, "confidence: {score:?}");
    assert_eq!(score.model_version, "1.0.0");
}

#[test]
fn falling_market_scores_as_trending_down() {
    let mut models = DecisionModels::load(&models_dir()).unwrap();
    let score = score_ticks(&mut models, &falling_ticks(30)).unwrap();
    assert_eq!(score.regime_label, "trending_down");
    assert!(score.regime.trending_down > 0.8, "score: {score:?}");
}

#[test]
fn flat_market_is_ranging_with_low_setup() {
    let mut models = DecisionModels::load(&models_dir()).unwrap();
    let score = score_ticks(&mut models, &flat_ticks(30)).unwrap();
    assert_eq!(score.regime_label, "ranging");
    assert!(score.setup < 0.5, "flat setup should be weak: {score:?}");
}

#[test]
fn scoring_is_deterministic() {
    let mut a = DecisionModels::load(&models_dir()).unwrap();
    let mut b = DecisionModels::load(&models_dir()).unwrap();
    let ticks = rising_ticks(30);
    assert_eq!(
        score_ticks(&mut a, &ticks).unwrap(),
        score_ticks(&mut b, &ticks).unwrap()
    );
}

#[test]
fn empty_history_is_rejected() {
    let mut models = DecisionModels::load(&models_dir()).unwrap();
    let err = score_ticks(&mut models, &[]).unwrap_err();
    assert!(matches!(err, DecisionError::NoTicks));
}

#[test]
fn features_from_rising_and_falling_differ() {
    let up = extract(&rising_ticks(30));
    let down = extract(&falling_ticks(30));
    assert!(up.values[0] > 0.0);
    assert!(down.values[0] < 0.0);
    assert_ne!(up, down);
}

#[test]
fn missing_models_are_an_error() {
    let missing = std::env::temp_dir().join("aegis-no-models-here");
    let _ = std::fs::remove_dir_all(&missing);
    let err = decision_models::load(&missing).unwrap_err();
    assert!(matches!(err, DecisionError::Model(_)));
}

#[test]
fn combine_requires_both_directional_regime_and_setup() {
    let ranging = decision_models::RegimeScore {
        trending_up: 0.1,
        trending_down: 0.1,
        ranging: 0.8,
    };
    assert_eq!(combine("1.0.0", ranging, 1.0).confidence, 0.1);
    let trending = decision_models::RegimeScore {
        trending_up: 0.9,
        trending_down: 0.05,
        ranging: 0.05,
    };
    assert!((combine("1.0.0", trending, 0.5).confidence - 0.45).abs() < 1e-9);
}

#[test]
fn score_features_accepts_a_precomputed_vector() {
    let mut models = DecisionModels::load(&models_dir()).unwrap();
    let features = extract(&rising_ticks(30));
    let from_vector = score_features(&mut models, &features).unwrap();
    let from_ticks = score_ticks(&mut models, &rising_ticks(30)).unwrap();
    assert_eq!(from_vector, from_ticks);
}

#[test]
fn feature_vector_roundtrips_through_json() {
    let features = FeatureVector::zeros();
    let json = serde_json::to_string(&features).unwrap();
    let parsed: FeatureVector = serde_json::from_str(&json).unwrap();
    assert_eq!(features, parsed);
}

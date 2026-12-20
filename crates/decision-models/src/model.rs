//! ONNX model loading, versioning, and inference.
//!
//! Two models exist, loaded from an immutable file each at a versioned path:
//!
//! - **regime classifier** — softmax over `[trending_up, trending_down, ranging]`
//! - **setup scorer** — sigmoid score in `0..1` for the current setup
//!
//! The version is part of the model file name and manifest, so an audit row
//! can name the exact model that produced a score. A model that fails to load
//! is a startup error, never a silent fallback; a model that fails at
//! inference yields no decision so the arbiter falls back to EA confidence.

use std::path::Path;

use ort::session::Session;
use serde::{Deserialize, Serialize};

use crate::features::FEATURE_COUNT;

/// Current model version, matching `models/manifest.json`.
pub const MODEL_VERSION: &str = "1.0.0";

/// Names of the regime classes in output order.
pub const REGIMES: [&str; 3] = ["trending_up", "trending_down", "ranging"];

/// Failure while loading or running a decision model.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("cannot read the model manifest {path}: {source}")]
    ManifestIo {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot parse the model manifest: {0}")]
    ManifestParse(String),
    #[error("model manifest is invalid: {0}")]
    InvalidManifest(String),
    #[error("cannot load the {name} model {path}: {source}")]
    Load {
        name: String,
        path: String,
        #[source]
        source: ort::Error,
    },
    #[error("the {name} model failed at inference: {source}")]
    Inference {
        name: String,
        #[source]
        source: ort::Error,
    },
    #[error("the {name} model returned {got} outputs, expected 1")]
    OutputCount { name: String, got: usize },
    #[error("the {name} model returned {got} values, expected {expected}")]
    OutputLen {
        name: String,
        got: usize,
        expected: usize,
    },
}

/// The process-wide ONNX Runtime environment.
///
/// `ort` allows one environment per process, so it is created once and cloned
/// by every model loader.
fn environment(models_dir: &Path) -> Result<ort::environment::Environment, ModelError> {
    static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    let slot = ENV.get_or_init(|| {
        ort::init()
            .with_name("aegis-decision-models")
            .build()
            .map_err(|e| e.to_string())
    });
    match slot {
        Ok(env) => Ok(env.clone()),
        Err(message) => Err(ModelError::InvalidManifest(format!(
            "cannot initialise the ONNX Runtime environment for {}: {message}",
            models_dir.display()
        ))),
    }
}

/// A loaded manifest entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelFile {
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
}

/// The parsed `models/manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelManifest {
    pub version: String,
    pub features: Vec<String>,
    pub regimes: Vec<String>,
    pub models: std::collections::BTreeMap<String, ModelFile>,
}

impl ModelManifest {
    /// Reads and validates a manifest.
    ///
    /// # Errors
    /// Returns [`ModelError`] when the file cannot be read, parsed, or does
    /// not match the compiled feature/model contract.
    pub fn load(path: &Path) -> Result<Self, ModelError> {
        let text = std::fs::read_to_string(path).map_err(|source| ModelError::ManifestIo {
            path: path.display().to_string(),
            source,
        })?;
        let manifest: Self =
            serde_json::from_str(&text).map_err(|e| ModelError::ManifestParse(e.to_string()))?;
        if manifest.features.len() != FEATURE_COUNT {
            return Err(ModelError::InvalidManifest(format!(
                "manifest lists {} features, the pipeline produces {FEATURE_COUNT}",
                manifest.features.len()
            )));
        }
        if manifest.regimes != REGIMES {
            return Err(ModelError::InvalidManifest(format!(
                "manifest regimes {:?} do not match the compiled order {REGIMES:?}",
                manifest.regimes
            )));
        }
        for model in ["regime", "setup"] {
            if !manifest.models.contains_key(model) {
                return Err(ModelError::InvalidManifest(format!(
                    "manifest is missing the {model} model"
                )));
            }
        }
        Ok(manifest)
    }
}

/// A regime distribution: three class probabilities summing to one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RegimeScore {
    pub trending_up: f64,
    pub trending_down: f64,
    pub ranging: f64,
}

impl RegimeScore {
    /// The highest-probability regime name.
    #[must_use]
    pub fn label(&self) -> &'static str {
        let values = [
            (self.trending_up, REGIMES[0]),
            (self.trending_down, REGIMES[1]),
            (self.ranging, REGIMES[2]),
        ];
        values
            .into_iter()
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(REGIMES[2], |(_, name)| name)
    }
}

/// The two models loaded together.
#[derive(Debug)]
pub struct DecisionModels {
    regime: Session,
    setup: Session,
    version: String,
}

impl DecisionModels {
    /// Loads the models described by `models/` (manifest plus the `.onnx`
    /// files, resolved relative to the manifest).
    ///
    /// # Errors
    /// Returns [`ModelError`] when the manifest is invalid or a model fails
    /// to load.
    pub fn load(models_dir: &Path) -> Result<Self, ModelError> {
        let manifest = ModelManifest::load(&models_dir.join("manifest.json"))?;
        let regime_file = manifest
            .models
            .get("regime")
            .ok_or_else(|| ModelError::InvalidManifest("no regime model".into()))?;
        let setup_file = manifest
            .models
            .get("setup")
            .ok_or_else(|| ModelError::InvalidManifest("no setup model".into()))?;

        let env = environment(models_dir)?;

        let regime_path = models_dir.join(&regime_file.file);
        let setup_path = models_dir.join(&setup_file.file);
        let regime = Session::builder(&env)
            .and_then(|mut b| b.commit_from_file(&regime_path))
            .map_err(|source| ModelError::Load {
                name: "regime".into(),
                path: regime_path.display().to_string(),
                source,
            })?;
        let setup = Session::builder(&env)
            .and_then(|mut b| b.commit_from_file(&setup_path))
            .map_err(|source| ModelError::Load {
                name: "setup".into(),
                path: setup_path.display().to_string(),
                source,
            })?;

        Ok(Self {
            regime,
            setup,
            version: manifest.version,
        })
    }

    /// The manifest version of the loaded models.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Runs the regime classifier.
    ///
    /// # Errors
    /// Returns [`ModelError`] when inference fails or returns an unexpected
    /// shape.
    pub fn regime(&mut self, features: &[f32; FEATURE_COUNT]) -> Result<RegimeScore, ModelError> {
        let output = Self::run(&mut self.regime, "regime", features)?;
        if output.len() != 3 {
            return Err(ModelError::OutputLen {
                name: "regime".into(),
                got: output.len(),
                expected: 3,
            });
        }
        Ok(RegimeScore {
            trending_up: f64::from(output[0]),
            trending_down: f64::from(output[1]),
            ranging: f64::from(output[2]),
        })
    }

    /// Runs the setup scorer.
    ///
    /// # Errors
    /// Returns [`ModelError`] when inference fails or returns an unexpected
    /// shape.
    pub fn setup(&mut self, features: &[f32; FEATURE_COUNT]) -> Result<f64, ModelError> {
        let output = Self::run(&mut self.setup, "setup", features)?;
        let first = output.first().copied().ok_or(ModelError::OutputLen {
            name: "setup".into(),
            got: 0,
            expected: 1,
        })?;
        Ok(f64::from(first))
    }

    /// Runs one inference and returns the raw output values.
    fn run(
        session: &mut Session,
        name: &str,
        features: &[f32; FEATURE_COUNT],
    ) -> Result<Vec<f32>, ModelError> {
        let input = ort::value::Tensor::from_array(([1usize, FEATURE_COUNT], features.to_vec()))
            .map_err(|source| ModelError::Inference {
                name: name.into(),
                source,
            })?;
        let outputs = session
            .run(ort::inputs![input])
            .map_err(|source| ModelError::Inference {
                name: name.into(),
                source,
            })?;
        if outputs.len() != 1 {
            return Err(ModelError::OutputCount {
                name: name.into(),
                got: outputs.len(),
            });
        }
        let (_shape, data) =
            outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|source| ModelError::Inference {
                    name: name.into(),
                    source,
                })?;
        Ok(data.to_vec())
    }
}

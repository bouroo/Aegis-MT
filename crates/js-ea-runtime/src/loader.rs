//! Script loading and hot reload.
//!
//! A loaded EA is identified by its source file. When the file changes, the
//! loader builds a *new* runtime and swaps it in atomically: the old runtime is
//! dropped only after the swap, so an in-flight tick never sees a half-loaded EA.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use thiserror::Error;
use tracing::{info, warn};

use crate::runtime::{EaRuntime, RuntimeError, RuntimeLimits};
use crate::transpile::{TranspileError, transpile_typescript};

/// A script that was read and prepared for execution.
#[derive(Debug, Clone)]
pub struct LoadedScript {
    /// Path the script was read from.
    pub path: PathBuf,
    /// Transpiled JavaScript source.
    pub javascript: String,
    /// Fingerprint of the source file, used to detect changes.
    pub fingerprint: String,
}

/// Failure while loading a script.
///
/// The sources are boxed so the error type stays small enough to return by
/// value without a large `Err` variant.
#[derive(Debug, Error)]
pub enum LoadError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: Box<std::io::Error>,
    },
    #[error("cannot transpile {path}: {source}")]
    Transpile {
        path: PathBuf,
        #[source]
        source: Box<TranspileError>,
    },
    #[error("cannot load {path}: {source}")]
    Runtime {
        path: PathBuf,
        #[source]
        source: Box<RuntimeError>,
    },
}

/// Reads, transpiles, and fingerprints a strategy file.
pub fn load_script(path: &Path) -> Result<LoadedScript, LoadError> {
    let source = std::fs::read_to_string(path).map_err(|source| LoadError::Io {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    let javascript = transpile_typescript(&source, &path.to_string_lossy()).map_err(|source| {
        LoadError::Transpile {
            path: path.to_path_buf(),
            source: Box::new(source),
        }
    })?;
    let fingerprint = fingerprint(&source);
    Ok(LoadedScript {
        path: path.to_path_buf(),
        javascript,
        fingerprint,
    })
}

/// Content fingerprint used to detect file changes.
fn fingerprint(source: &str) -> String {
    // FNV-1a: cheap, dependency-free, and good enough to detect edits.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in source.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Registry of loaded EA runtimes, keyed by EA name.
///
/// Swapping a runtime is atomic from a reader's point of view.
#[derive(Default)]
pub struct ScriptLoader {
    entries: RwLock<HashMap<String, Arc<EaRuntime>>>,
    fingerprints: RwLock<HashMap<String, String>>,
    limits: RuntimeLimits,
}

impl ScriptLoader {
    /// Creates a loader that builds runtimes with the given limits.
    #[must_use]
    pub fn new(limits: RuntimeLimits) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            fingerprints: RwLock::new(HashMap::new()),
            limits,
        }
    }

    /// Loads a script and installs it under `name`.
    ///
    /// # Errors
    /// Returns [`LoadError`] when the file cannot be read, transpiled, or run.
    pub fn load(&self, name: &str, path: &Path) -> Result<Arc<EaRuntime>, LoadError> {
        let script = load_script(path)?;
        let runtime = EaRuntime::new(name, &script.javascript, self.limits).map_err(|source| {
            LoadError::Runtime {
                path: path.to_path_buf(),
                source: Box::new(source),
            }
        })?;
        let runtime = Arc::new(runtime);

        self.entries
            .write()
            .expect("entries poisoned")
            .insert(name.to_string(), Arc::clone(&runtime));
        self.fingerprints
            .write()
            .expect("fingerprints poisoned")
            .insert(name.to_string(), script.fingerprint);

        info!(ea = name, path = %path.display(), "loaded EA");
        Ok(runtime)
    }

    /// Reloads the script for `name` if its file changed.
    ///
    /// Returns `Ok(true)` when the runtime was swapped.
    ///
    /// # Errors
    /// Returns [`LoadError`] when the reloaded script fails to load. The
    /// previous runtime stays installed in that case.
    pub fn reload_if_changed(&self, name: &str, path: &Path) -> Result<bool, LoadError> {
        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                return Err(LoadError::Io {
                    path: path.to_path_buf(),
                    source: Box::new(e),
                });
            }
        };
        let new_fingerprint = fingerprint(&source);
        let current = self
            .fingerprints
            .read()
            .expect("fingerprints poisoned")
            .get(name)
            .cloned();
        if current.as_deref() == Some(new_fingerprint.as_str()) {
            return Ok(false);
        }

        let script = load_script(path)?;
        let runtime = EaRuntime::new(name, &script.javascript, self.limits).map_err(|source| {
            LoadError::Runtime {
                path: path.to_path_buf(),
                source: Box::new(source),
            }
        })?;

        self.entries
            .write()
            .expect("entries poisoned")
            .insert(name.to_string(), Arc::new(runtime));
        self.fingerprints
            .write()
            .expect("fingerprints poisoned")
            .insert(name.to_string(), new_fingerprint);

        info!(ea = name, path = %path.display(), "hot-reloaded EA");
        Ok(true)
    }

    /// The runtime installed under `name`, if any.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<EaRuntime>> {
        self.entries
            .read()
            .expect("entries poisoned")
            .get(name)
            .cloned()
    }

    /// Every loaded EA name.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .entries
            .read()
            .expect("entries poisoned")
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// Drops every loaded EA.
    pub fn clear(&self) {
        self.entries.write().expect("entries poisoned").clear();
        self.fingerprints
            .write()
            .expect("fingerprints poisoned")
            .clear();
        warn!("cleared all loaded EAs");
    }
}

#[cfg(test)]
mod tests {
    use super::{ScriptLoader, fingerprint, load_script};
    use crate::runtime::RuntimeLimits;
    use std::io::Write;

    fn write_temp(name: &str, contents: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("aegis-test-{name}"));
        let mut file = std::fs::File::create(&path).expect("create temp file");
        file.write_all(contents.as_bytes())
            .expect("write temp file");
        path
    }

    #[test]
    fn fingerprint_changes_with_content() {
        assert_ne!(fingerprint("a"), fingerprint("b"));
        assert_eq!(fingerprint("a"), fingerprint("a"));
    }

    #[test]
    fn loads_and_transpiles_a_script() {
        let path = write_temp(
            "loader-basic.ts",
            "const x: number = 1;\nfunction onTick(t) {}\n",
        );
        let script = load_script(&path).unwrap();
        assert!(script.javascript.contains("onTick"));
        assert!(!script.javascript.contains(": number"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn loader_swaps_runtime_on_change() {
        let path = write_temp("loader-swap.ts", "function onTick(t) {}\n");
        let loader = ScriptLoader::new(RuntimeLimits::default());
        loader.load("swap", &path).unwrap();
        assert!(loader.get("swap").is_some());

        assert!(!loader.reload_if_changed("swap", &path).unwrap());
        std::fs::write(&path, "function onTick(t) { aegis.log('info', 'x'); }\n").unwrap();
        assert!(loader.reload_if_changed("swap", &path).unwrap());
        std::fs::remove_file(&path).ok();
    }
}

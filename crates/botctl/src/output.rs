//! Output formatting for the CLI.

use clap::ValueEnum;

/// How command results are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable lines.
    Text,
    /// A single JSON object.
    Json,
}

/// Prints a result in the requested format.
///
/// `render` produces the human-readable form; the JSON form is the value
/// serialised directly, so `--json` always yields machine-readable output.
pub fn emit<T: serde::Serialize>(format: OutputFormat, value: &T, render: impl FnOnce(&T)) {
    match format {
        OutputFormat::Text => render(value),
        OutputFormat::Json => {
            let json = serde_json::to_string_pretty(value)
                .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"));
            println!("{json}");
        }
    }
}

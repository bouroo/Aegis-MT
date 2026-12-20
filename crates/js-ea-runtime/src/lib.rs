//! Sandboxed JavaScript/TypeScript EA runtime.
//!
//! Each EA instance owns one `QuickJS` runtime with hard CPU and memory quotas.
//! The only host functions exposed to EA code are the `aegis` namespace
//! (`subscribe`, `emit`, `log`) — there is no filesystem, network, process, or
//! timer access under any configuration.
//!
//! `unsafe` is confined to the rquickjs interop modules of this crate; every
//! other crate in the workspace forbids it outright.

pub mod host;
pub mod loader;
pub mod quota;
pub mod runtime;
pub mod transpile;

pub use host::{EaHost, HostEvent, LogLevel};
pub use loader::{LoadedScript, ScriptLoader};
pub use quota::{MemoryQuota, TimeQuota};
pub use runtime::{EaRuntime, RuntimeError, RuntimeLimits};
pub use transpile::{TranspileError, transpile_typescript};

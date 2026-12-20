//! The EA runtime: one `QuickJS` instance per EA, with quotas and no I/O.
//!
//! # Isolation guarantees
//!
//! - **No filesystem**: `require`, `fs`, and friends are not registered, so
//!   referencing them raises a `ReferenceError`.
//! - **No network**: no socket or HTTP host function exists.
//! - **No timers**: `setTimeout` is not registered, so EA code cannot keep a
//!   background job alive or outlive its call.
//! - **CPU quota**: the `QuickJS` interrupt handler polls a per-call deadline;
//!   exceeding it aborts the script.
//! - **Memory quota**: the `QuickJS` runtime has a hard memory limit; exceeding it
//!   aborts the script.
//!
//! `unsafe` in this crate is confined to the rquickjs interop boundary.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use domain::Tick;
use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};
use thiserror::Error;
use tracing::debug;

use crate::host::{EaHost, HostEvent, LogLevel, parse_signal};
use crate::quota::{Deadline, MemoryQuota, TimeQuota};

/// Limits applied to a runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeLimits {
    /// Wall-clock budget per host call.
    pub time: TimeQuota,
    /// Heap ceiling for the runtime.
    pub memory: MemoryQuota,
    /// Maximum stack size for the runtime, in bytes.
    pub max_stack_bytes: usize,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            time: TimeQuota::default(),
            memory: MemoryQuota::default(),
            max_stack_bytes: 1024 * 1024,
        }
    }
}

/// Failure raised by the runtime.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("script threw an exception: {0}")]
    Exception(String),
    #[error("script exceeded its time quota")]
    Timeout,
    #[error("script exceeded its memory quota")]
    OutOfMemory,
    #[error("call to {callback} failed: {detail}")]
    CallbackFailed {
        callback: String,
        detail: String,
        #[source]
        source: rquickjs::Error,
    },
    #[error("runtime setup failed: {0}")]
    Setup(String),
    #[error("quickjs error: {0}")]
    QuickJs(#[from] rquickjs::Error),
    #[error("the script did not define {0}")]
    MissingCallback(String),
}

/// A loaded EA: its host, its runtime, and its callbacks.
pub struct EaRuntime {
    host: EaHost,
    context: Arc<Mutex<Context>>,
    deadline: Deadline,
    limits: RuntimeLimits,
    timed_out: AtomicBool,
    out_of_memory: AtomicBool,
}

impl EaRuntime {
    /// Builds a runtime and evaluates the given JavaScript source.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when setup fails or the script throws.
    pub fn new(ea_name: &str, source: &str, limits: RuntimeLimits) -> Result<Self, RuntimeError> {
        let host = EaHost::new(ea_name);
        let deadline = Deadline::default();

        let runtime = Runtime::new().map_err(|e| RuntimeError::Setup(e.to_string()))?;
        runtime.set_memory_limit(limits.memory.bytes);
        runtime.set_max_stack_size(limits.max_stack_bytes);

        {
            let deadline = deadline.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || deadline.is_expired())));
        }

        let context = Context::full(&runtime).map_err(|e| RuntimeError::Setup(e.to_string()))?;
        let context = Arc::new(Mutex::new(context));

        install_host_api(&context, &host).map_err(|e| RuntimeError::Setup(e.to_string()))?;

        let rt = Self {
            host,
            context,
            deadline,
            limits,
            timed_out: AtomicBool::new(false),
            out_of_memory: AtomicBool::new(false),
        };

        rt.eval(source)?;

        Ok(rt)
    }

    /// The host collecting this EA's events.
    #[must_use]
    pub fn host(&self) -> &EaHost {
        &self.host
    }

    /// Symbols the EA subscribed to.
    #[must_use]
    pub fn subscriptions(&self) -> Vec<String> {
        self.host.subscriptions()
    }

    /// Whether the last call was aborted by the time quota.
    #[must_use]
    pub fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed)
    }

    /// Evaluates a source string in the EA's context.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] on exception or quota breach.
    pub fn eval(&self, source: &str) -> Result<(), RuntimeError> {
        self.run_quota_guarded(|ctx| {
            ctx.eval::<(), _>(source.to_string())
                .map_err(|e| RuntimeError::Exception(describe(ctx, e).0))
        })
    }

    /// Calls `onTick`, returning the events it produced.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the callback is missing, throws, or
    /// breaches a quota.
    pub fn call_on_tick(&self, tick: &Tick) -> Result<Vec<HostEvent>, RuntimeError> {
        let json = serde_json::to_string(tick)
            .map_err(|e| RuntimeError::Setup(format!("tick is not serialisable: {e}")))?;
        self.call_json("onTick", &json)
    }

    /// Calls `onBar`, returning the events it produced.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the callback is missing, throws, or
    /// breaches a quota.
    pub fn call_on_bar(&self, bar: &domain::Bar) -> Result<Vec<HostEvent>, RuntimeError> {
        let json = serde_json::to_string(bar)
            .map_err(|e| RuntimeError::Setup(format!("bar is not serialisable: {e}")))?;
        self.call_json("onBar", &json)
    }

    /// Calls a named global callback with a JSON string argument.
    ///
    /// The argument is handed to JS as a parsed object, so EA code receives a
    /// plain object rather than a string.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the callback is missing, throws, or
    /// breaches a quota.
    pub fn call_json(&self, name: &str, json: &str) -> Result<Vec<HostEvent>, RuntimeError> {
        let _ = self.host.take_events();
        let result = self.run_quota_guarded(|ctx| {
            let globals = ctx.globals();
            let callback: Option<Function> = globals.get(name)?;
            let Some(callback) = callback else {
                return Err(RuntimeError::MissingCallback(name.to_string()));
            };
            let arg: Value = ctx.json_parse(json.to_string())?;
            callback.call::<_, ()>((arg,)).map_err(|e| {
                let (detail, source) = describe(ctx, e);
                RuntimeError::CallbackFailed {
                    callback: name.to_string(),
                    detail,
                    source,
                }
            })
        });

        match result {
            Ok(()) => Ok(self.host.take_events()),
            Err(e) => Err(self.classify(e)),
        }
    }

    /// Runs `f` with the deadline armed.
    fn run_quota_guarded<F>(&self, f: F) -> Result<(), RuntimeError>
    where
        F: FnOnce(&Ctx<'_>) -> Result<(), RuntimeError>,
    {
        self.timed_out.store(false, Ordering::Relaxed);
        self.out_of_memory.store(false, Ordering::Relaxed);
        self.deadline.arm(self.limits.time.per_call);

        let context = self.context.lock().expect("context poisoned");
        let result = context.with(|ctx| f(&ctx));

        // The deadline is still live here: if it has passed, the script was
        // interrupted by the CPU quota rather than failing on its own.
        let expired = self.deadline.is_expired();
        self.deadline.disarm();
        if expired && result.is_err() {
            self.timed_out.store(true, Ordering::Relaxed);
        }
        result
    }

    /// Classifies a raw runtime error, mapping quota breaches to dedicated variants.
    fn classify(&self, err: RuntimeError) -> RuntimeError {
        if self.timed_out.load(Ordering::Relaxed) {
            return RuntimeError::Timeout;
        }
        let detail = match &err {
            RuntimeError::Exception(msg) => msg.clone(),
            RuntimeError::CallbackFailed { detail, .. } => detail.clone(),
            _ => return err,
        };
        let lowered = detail.to_ascii_lowercase();
        if lowered.contains("out of memory") || lowered.contains("alloc") {
            return RuntimeError::OutOfMemory;
        }
        if lowered.contains("interrupted") || lowered.contains("timeout") {
            return RuntimeError::Timeout;
        }
        err
    }
}

/// Installs the `aegis` namespace and the `console` alias.
fn install_host_api(context: &Arc<Mutex<Context>>, host: &EaHost) -> Result<(), rquickjs::Error> {
    let guard = context.lock().expect("context poisoned");
    guard.with(|ctx| {
        let globals = ctx.globals();

        let aegis = Object::new(ctx.clone())?;

        // aegis.subscribe(symbols)
        let subscribe_host = host.clone();
        let subscribe = Function::new(
            ctx.clone(),
            move |symbols: Vec<String>| -> rquickjs::Result<()> {
                subscribe_host.subscribe(symbols);
                Ok(())
            },
        )?;
        aegis.set("subscribe", subscribe)?;

        // aegis.emit(signal)
        let emit_host = host.clone();
        let emit = Function::new(
            ctx.clone(),
            move |value: Value<'_>| -> rquickjs::Result<()> {
                let ctx = value.ctx().clone();
                let json = ctx
                    .json_stringify(value.clone())
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        rquickjs::Error::new_into_js_message(
                            "emit",
                            "json",
                            "signal is not JSON-serialisable",
                        )
                    })?;
                let text = json.to_string_lossy().map_err(|e| {
                    rquickjs::Error::new_into_js_message("emit", "json", e.to_string())
                })?;
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    rquickjs::Error::new_into_js_message("emit", "json", e.to_string())
                })?;
                match parse_signal(emit_host.ea_name(), &parsed) {
                    Ok(signal) => emit_host.emit(signal),
                    Err(msg) => {
                        let text = rquickjs::String::from_str(ctx.clone(), &msg).map_err(|e| {
                            rquickjs::Error::new_into_js_message("emit", "string", e.to_string())
                        })?;
                        return Err(ctx.throw(text.into_value()));
                    }
                }
                Ok(())
            },
        )?;
        aegis.set("emit", emit)?;

        // aegis.log(level, message)
        let log_host = host.clone();
        let log = Function::new(
            ctx.clone(),
            move |level: String, message: String| -> rquickjs::Result<()> {
                log_host.log(LogLevel::parse(&level), message);
                Ok(())
            },
        )?;
        aegis.set("log", log)?;

        globals.set("aegis", aegis)?;

        // console.* -> aegis.log
        let console = Object::new(ctx.clone())?;
        for method in ["log", "info", "warn", "error", "debug"] {
            let level = match method {
                "warn" => "warn",
                "error" => "error",
                "debug" => "debug",
                _ => "info",
            };
            let log_host = host.clone();
            let func = Function::new(
                ctx.clone(),
                move |message: String| -> rquickjs::Result<()> {
                    log_host.log(LogLevel::parse(level), message);
                    Ok(())
                },
            )?;
            console.set(method, func)?;
        }
        globals.set("console", console)?;

        Ok(())
    })
}

/// Renders a `QuickJS` error, returning both a human-readable detail and the
/// underlying error so the caller can keep it as the error source.
fn describe(ctx: &Ctx<'_>, err: rquickjs::Error) -> (String, rquickjs::Error) {
    let caught = rquickjs::CaughtError::catch(ctx, Err(err));
    match caught {
        Ok(rquickjs::CaughtError::Exception(ex)) => (
            ex.message().unwrap_or_else(|| "exception".to_string()),
            rquickjs::Error::Exception,
        ),
        Ok(rquickjs::CaughtError::Value(value)) => {
            let detail = ctx
                .json_stringify(value)
                .ok()
                .flatten()
                .and_then(|s| s.to_string().ok())
                .unwrap_or_else(|| "exception".to_string());
            (detail, rquickjs::Error::Exception)
        }
        Ok(rquickjs::CaughtError::Error(e)) => {
            let detail = e.to_string();
            (detail, e)
        }
        Err(e) => {
            let detail = e.to_string();
            (detail, rquickjs::Error::Exception)
        }
    }
}

/// A runtime wrapper that logs quota breaches instead of propagating them.
pub struct LoggedRuntime {
    inner: EaRuntime,
}

impl LoggedRuntime {
    /// Wraps a runtime so quota breaches are logged.
    #[must_use]
    pub fn new(inner: EaRuntime) -> Self {
        Self { inner }
    }

    /// The wrapped runtime.
    #[must_use]
    pub fn inner(&self) -> &EaRuntime {
        &self.inner
    }

    /// Calls `onTick`, logging a quota breach instead of propagating it.
    pub fn call_on_tick_lossy(&self, tick: &Tick) -> Vec<HostEvent> {
        match self.inner.call_on_tick(tick) {
            Ok(events) => events,
            Err(RuntimeError::Timeout) => {
                debug!(ea = %self.inner.host.ea_name(), "EA exceeded its time quota");
                Vec::new()
            }
            Err(RuntimeError::OutOfMemory) => {
                debug!(ea = %self.inner.host.ea_name(), "EA exceeded its memory quota");
                Vec::new()
            }
            Err(e) => {
                debug!(ea = %self.inner.host.ea_name(), error = %e, "EA call failed");
                Vec::new()
            }
        }
    }
}

/// Convenience alias used by the orchestrator.
pub type SharedRuntime = Arc<EaRuntime>;

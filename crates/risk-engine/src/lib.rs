//! Deterministic, side-effect-free risk evaluation.
//!
//! The engine is a pure function of `(context, request, config)`: no async, no I/O,
//! no clock access. That is what makes it property-testable and safe to call from
//! the dispatch path.

use domain::{OrderRequest, OrderSide, RiskDecision};
use serde::{Deserialize, Serialize};

/// Account and session state the risk engine reasons about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskContext {
    /// Current account equity.
    pub equity: f64,
    /// Highest equity seen so far, for drawdown checks.
    pub equity_high_water: f64,
    /// Realized + unrealized loss accumulated today.
    pub daily_pnl: f64,
    /// Open volume per symbol, in lots.
    pub open_volume_by_symbol: Vec<(String, f64)>,
    /// Open volume across the whole account, in lots.
    pub total_open_volume: f64,
    /// Number of orders dispatched in the current risk window.
    pub orders_in_window: u32,
    /// Whether the whole pipeline is paused.
    pub paused: bool,
    /// Whether the kill-switch is engaged.
    pub locked: bool,
}

impl Default for RiskContext {
    fn default() -> Self {
        Self {
            equity: 100_000.0,
            equity_high_water: 100_000.0,
            daily_pnl: 0.0,
            open_volume_by_symbol: Vec::new(),
            total_open_volume: 0.0,
            orders_in_window: 0,
            paused: false,
            locked: false,
        }
    }
}

impl RiskContext {
    /// Open volume for one symbol.
    #[must_use]
    pub fn symbol_volume(&self, symbol: &str) -> f64 {
        self.open_volume_by_symbol
            .iter()
            .find(|(s, _)| s == symbol)
            .map_or(0.0, |(_, v)| *v)
    }
}

/// Risk limits. Every field is a hard ceiling; the engine only ever tightens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskConfig {
    /// Confidence floor an order must carry to be considered at all.
    pub min_confidence: f64,
    /// Maximum lots for a single order.
    pub max_order_lots: f64,
    /// Maximum lots open on one symbol.
    pub max_symbol_lots: f64,
    /// Maximum lots open across the account.
    pub max_total_lots: f64,
    /// Maximum drawdown from the equity high-water mark, as a fraction.
    pub max_drawdown_pct: f64,
    /// Maximum daily loss, in account currency.
    pub max_daily_loss: f64,
    /// Maximum spread per symbol, in price units. Symbols not listed are unconstrained.
    pub max_spread: Vec<(String, f64)>,
    /// Maximum orders dispatched per risk window.
    pub max_orders_per_window: u32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.5,
            max_order_lots: 1.0,
            max_symbol_lots: 5.0,
            max_total_lots: 10.0,
            max_drawdown_pct: 0.2,
            max_daily_loss: 5_000.0,
            max_spread: Vec::new(),
            max_orders_per_window: 20,
        }
    }
}

impl RiskConfig {
    /// Spread ceiling for a symbol, if one is configured.
    #[must_use]
    pub fn max_spread_for(&self, symbol: &str) -> Option<f64> {
        self.max_spread
            .iter()
            .find(|(s, _)| s == symbol)
            .map(|(_, v)| *v)
    }
}

/// A quote snapshot used for the spread guard.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quote {
    pub bid: f64,
    pub ask: f64,
}

impl Quote {
    /// Absolute spread in price units.
    #[must_use]
    pub fn spread(&self) -> f64 {
        (self.ask - self.bid).abs()
    }
}

/// Evaluates one order request against the risk limits.
///
/// Order of checks matters only for the reported `rule` name; every veto is
/// absolute — no caller can override a veto downstream.
#[must_use]
pub fn evaluate(
    ctx: &RiskContext,
    req: &OrderRequest,
    config: &RiskConfig,
    quote: Option<Quote>,
) -> RiskDecision {
    if ctx.locked {
        return RiskDecision::Veto {
            rule: "kill_switch".into(),
            detail: "kill-switch engaged; explicit resume required".into(),
        };
    }
    if ctx.paused {
        return RiskDecision::Veto {
            rule: "paused".into(),
            detail: "pipeline paused; no new positions may be opened".into(),
        };
    }

    if let Some(limit) = config.max_spread_for(&req.symbol) {
        if let Some(q) = quote {
            if q.spread() > limit {
                return RiskDecision::Veto {
                    rule: "spread".into(),
                    detail: format!(
                        "spread {} exceeds limit {} for {}",
                        q.spread(),
                        limit,
                        req.symbol
                    ),
                };
            }
        }
    }

    if ctx.orders_in_window >= config.max_orders_per_window {
        return RiskDecision::Veto {
            rule: "order_rate".into(),
            detail: format!(
                "{} orders in window, limit {}",
                ctx.orders_in_window, config.max_orders_per_window
            ),
        };
    }

    if ctx.daily_pnl <= -config.max_daily_loss {
        return RiskDecision::Veto {
            rule: "daily_loss".into(),
            detail: format!(
                "daily loss {} reached cap {}",
                ctx.daily_pnl, -config.max_daily_loss
            ),
        };
    }

    if ctx.equity_high_water > 0.0 {
        let drawdown = (ctx.equity_high_water - ctx.equity) / ctx.equity_high_water;
        if drawdown > config.max_drawdown_pct {
            return RiskDecision::Veto {
                rule: "max_drawdown".into(),
                detail: format!(
                    "drawdown {:.4} exceeds limit {:.4}",
                    drawdown, config.max_drawdown_pct
                ),
            };
        }
    }

    if !(req.lots.is_finite() && req.lots > 0.0) {
        return RiskDecision::Veto {
            rule: "invalid_lots".into(),
            detail: format!("lots {} must be finite and positive", req.lots),
        };
    }

    let symbol_volume = ctx.symbol_volume(&req.symbol);
    let total_volume = ctx.total_open_volume;
    let symbol_headroom = config.max_symbol_lots - symbol_volume;
    let total_headroom = config.max_total_lots - total_volume;

    if symbol_headroom <= 0.0 {
        return RiskDecision::Veto {
            rule: "max_symbol_lots".into(),
            detail: format!(
                "symbol {} already at limit {} lots",
                req.symbol, config.max_symbol_lots
            ),
        };
    }
    if total_headroom <= 0.0 {
        return RiskDecision::Veto {
            rule: "max_total_lots".into(),
            detail: format!("account already at limit {} lots", config.max_total_lots),
        };
    }

    let capped = req
        .lots
        .min(config.max_order_lots)
        .min(symbol_headroom)
        .min(total_headroom);

    if capped <= 0.0 {
        return RiskDecision::Veto {
            rule: "no_headroom".into(),
            detail: "no remaining risk headroom for order".into(),
        };
    }

    if (capped - req.lots).abs() > f64::EPSILON {
        RiskDecision::ReduceTo(capped)
    } else {
        RiskDecision::Allow
    }
}

/// Convenience wrapper for closing exposure, which is never blocked by lot caps.
#[must_use]
pub fn evaluate_close(
    ctx: &RiskContext,
    symbol: &str,
    side: OrderSide,
    lots: f64,
    config: &RiskConfig,
) -> RiskDecision {
    if ctx.locked {
        return RiskDecision::Veto {
            rule: "kill_switch".into(),
            detail: "kill-switch engaged; explicit resume required".into(),
        };
    }
    if !lots.is_finite() || lots <= 0.0 {
        return RiskDecision::Veto {
            rule: "invalid_lots".into(),
            detail: format!("lots {lots} must be finite and positive"),
        };
    }
    let _ = (symbol, side, config);
    RiskDecision::Allow
}

#[cfg(test)]
mod tests;

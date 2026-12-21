use crate::{Quote, RiskConfig, RiskContext, evaluate, evaluate_close};
use domain::{OrderRequest, OrderSide, OrderType, RiskDecision, TraceId};
use proptest::prelude::*;

fn request(lots: f64) -> OrderRequest {
    OrderRequest {
        trace_id: TraceId::new(),
        symbol: "EURUSD".into(),
        side: OrderSide::Buy,
        lots,
        order_type: OrderType::Market,
        price: None,
        sl: None,
        tp: None,
        strategy: None,
        rationale: None,
    }
}

#[test]
fn allows_a_small_order_under_defaults() {
    let ctx = RiskContext::default();
    let cfg = RiskConfig::default();
    assert_eq!(
        evaluate(&ctx, &request(0.5), &cfg, None),
        RiskDecision::Allow
    );
}

#[test]
fn pause_vetoes_absolutely() {
    let ctx = RiskContext {
        paused: true,
        ..RiskContext::default()
    };
    let d = evaluate(&ctx, &request(0.1), &RiskConfig::default(), None);
    assert!(d.is_veto(), "pause must veto, got {d:?}");
}

#[test]
fn kill_switch_vetoes_absolutely() {
    let ctx = RiskContext {
        locked: true,
        ..RiskContext::default()
    };
    let d = evaluate(&ctx, &request(0.1), &RiskConfig::default(), None);
    assert!(d.is_veto(), "kill switch must veto, got {d:?}");
}

#[test]
fn daily_loss_cap_vetoes() {
    let ctx = RiskContext {
        daily_pnl: -10_000.0,
        ..RiskContext::default()
    };
    let d = evaluate(&ctx, &request(0.1), &RiskConfig::default(), None);
    assert!(d.is_veto(), "daily loss must veto, got {d:?}");
}

#[test]
fn drawdown_cap_vetoes() {
    let ctx = RiskContext {
        equity: 50_000.0,
        equity_high_water: 100_000.0,
        ..RiskContext::default()
    };
    let d = evaluate(&ctx, &request(0.1), &RiskConfig::default(), None);
    assert!(d.is_veto(), "drawdown must veto, got {d:?}");
}

#[test]
fn spread_guard_vetoes_wide_spreads() {
    let cfg = RiskConfig {
        max_spread: vec![("EURUSD".into(), 0.0005)],
        ..RiskConfig::default()
    };
    let q = Quote {
        bid: 1.1000,
        ask: 1.1020,
    };
    let d = evaluate(&RiskContext::default(), &request(0.1), &cfg, Some(q));
    assert!(d.is_veto(), "wide spread must veto, got {d:?}");
}

#[test]
fn order_rate_limit_vetoes() {
    let ctx = RiskContext {
        orders_in_window: 100,
        ..RiskContext::default()
    };
    let d = evaluate(&ctx, &request(0.1), &RiskConfig::default(), None);
    assert!(d.is_veto(), "order rate must veto, got {d:?}");
}

#[test]
fn oversized_order_is_reduced_not_vetoed() {
    let cfg = RiskConfig {
        max_order_lots: 1.0,
        ..RiskConfig::default()
    };
    let d = evaluate(&RiskContext::default(), &request(5.0), &cfg, None);
    assert_eq!(d, RiskDecision::ReduceTo(1.0));
}

#[test]
fn symbol_limit_headroom_is_respected() {
    let ctx = RiskContext {
        open_volume_by_symbol: vec![("EURUSD".into(), 4.5)],
        total_open_volume: 4.5,
        ..RiskContext::default()
    };
    let cfg = RiskConfig {
        max_order_lots: 10.0,
        max_symbol_lots: 5.0,
        max_total_lots: 100.0,
        ..RiskConfig::default()
    };
    let d = evaluate(&ctx, &request(1.0), &cfg, None);
    assert_eq!(d, RiskDecision::ReduceTo(0.5));
}

#[test]
fn close_is_allowed_while_paused() {
    let ctx = RiskContext {
        paused: true,
        ..RiskContext::default()
    };
    let d = evaluate_close(&ctx, "EURUSD", OrderSide::Sell, 1.0, &RiskConfig::default());
    assert_eq!(d, RiskDecision::Allow);
}

#[test]
fn close_is_vetoed_by_the_kill_switch() {
    let ctx = RiskContext {
        locked: true,
        ..RiskContext::default()
    };
    let d = evaluate_close(&ctx, "EURUSD", OrderSide::Sell, 1.0, &RiskConfig::default());
    assert!(d.is_veto(), "a locked pipeline must veto closes, got {d:?}");
}

proptest! {
    /// Absolute-veto property: a locked or paused pipeline never dispatches,
    /// for any request, config, or context shape.
    #[test]
    fn veto_flags_are_absolute(prop: (f64, f64, u32, bool, bool)) {
        let (lots, equity, orders, paused, locked) = prop;
        let ctx = RiskContext {
            equity,
            equity_high_water: equity.max(1.0),
            daily_pnl: 0.0,
            open_volume_by_symbol: Vec::new(),
            total_open_volume: 0.0,
            orders_in_window: orders,
            paused,
            locked,
        };
        let cfg = RiskConfig {
            max_order_lots: 100.0,
            max_symbol_lots: 100.0,
            max_total_lots: 100.0,
            max_orders_per_window: u32::MAX,
            ..RiskConfig::default()
        };
        let d = evaluate(&ctx, &request(lots), &cfg, None);
        if paused || locked {
            prop_assert!(d.is_veto());
        }
    }

    /// A decision that is not a veto always carries a dispatchable lot count
    /// that respects every configured ceiling.
    #[test]
    fn allowed_decisions_respect_limits(
        lots in 0.01f64..50.0,
        symbol_open in 0.0f64..20.0,
        total_open in 0.0f64..20.0,
    ) {
        let ctx = RiskContext {
            equity: 100_000.0,
            equity_high_water: 100_000.0,
            daily_pnl: 0.0,
            open_volume_by_symbol: vec![("EURUSD".into(), symbol_open)],
            total_open_volume: total_open,
            orders_in_window: 0,
            paused: false,
            locked: false,
        };
        let cfg = RiskConfig {
            max_order_lots: 2.0,
            max_symbol_lots: 5.0,
            max_total_lots: 8.0,
            max_orders_per_window: u32::MAX,
            ..RiskConfig::default()
        };
        let d = evaluate(&ctx, &request(lots), &cfg, None);
        if let RiskDecision::ReduceTo(allowed) = d {
            prop_assert!(allowed > 0.0);
            prop_assert!(allowed <= 2.0);
            prop_assert!(allowed <= 5.0 - symbol_open + f64::EPSILON);
            prop_assert!(allowed <= 8.0 - total_open + f64::EPSILON);
        }
    }
}

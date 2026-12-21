//! Live MT5 execution backend.
//!
//! Orders leave `botd` over the authenticated MT5 bridge as [`BridgeMessage::OrderRequest`]
//! frames and are acknowledged by the EA with [`BridgeMessage::OrderResult`].
//! The transport is abstracted behind [`LiveExecutor`] so the backend can be
//! tested without a `MetaTrader` terminal; the daemon implements the trait
//! over its bridge peer session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use domain::{Fill, Order, OrderRequest, OrderStatus, Position, Tick};

use crate::backend::{Backend, BackendError, BackendKind, FillReport, HealthStatus};
use crate::bridge::{BridgeOrderRequest, BridgeOrderResult, BridgeOrderStatus};
use crate::clock::Clock;

/// Health of the live MT5 bridge link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveExecutorHealth {
    /// Whether an authenticated MT5 peer is attached and able to accept orders.
    pub connected: bool,
    /// Human-readable link description for status output.
    pub detail: String,
}

/// Transport used by [`LiveMt5Backend`] to submit orders to `MetaTrader` 5.
#[async_trait]
pub trait LiveExecutor: Send + Sync {
    /// Sends one order request to MT5 and waits for its terminal result.
    async fn execute_order(
        &self,
        request: BridgeOrderRequest,
    ) -> Result<BridgeOrderResult, BackendError>;

    /// Current bridge link health.
    async fn health(&self) -> LiveExecutorHealth;
}

/// An execution backend that sends approved orders to `MetaTrader` 5 over the
/// authenticated bridge.
pub struct LiveMt5Backend {
    executor: Option<Arc<dyn LiveExecutor>>,
    clock: Box<dyn Clock>,
    positions: Mutex<HashMap<String, Position>>,
    order_seq: Mutex<u64>,
}

impl LiveMt5Backend {
    /// Builds a live backend over an MT5 bridge executor.
    #[must_use]
    pub fn new(executor: Arc<dyn LiveExecutor>, clock: Box<dyn Clock>) -> Self {
        Self {
            executor: Some(executor),
            clock,
            positions: Mutex::new(HashMap::new()),
            order_seq: Mutex::new(0),
        }
    }

    /// Builds a live backend with no connected executor.
    ///
    /// This fails closed: health reports disconnected and every order is
    /// rejected as unavailable. It is used by the factory when a live mode is
    /// requested without a bridge transport wired in (for example in isolation
    /// tests).
    #[must_use]
    pub fn unavailable(clock: Box<dyn Clock>) -> Self {
        Self {
            executor: None,
            clock,
            positions: Mutex::new(HashMap::new()),
            order_seq: Mutex::new(0),
        }
    }

    /// The number of locally tracked fills.
    #[must_use]
    pub fn tracked_positions(&self) -> usize {
        self.positions.lock().expect("position map poisoned").len()
    }

    fn broadcast_fill(
        &self,
        request: &OrderRequest,
        fill: Fill,
    ) -> Result<FillReport, BackendError> {
        let order = Order {
            id: fill.order_id.clone(),
            request: request.clone(),
            status: OrderStatus::Filled,
            ts: fill.ts,
        };
        {
            let mut positions = self.positions.lock().expect("position map poisoned");
            let position = positions
                .entry(fill.symbol.clone())
                .or_insert_with(|| Position {
                    symbol: fill.symbol.clone(),
                    side: fill.side,
                    volume: 0.0,
                    avg_price: fill.price,
                    sl: request.sl,
                    tp: request.tp,
                    opened_at: Some(fill.ts),
                });
            if position.side == fill.side {
                let total = position.volume + fill.volume;
                position.avg_price =
                    (position.avg_price * position.volume + fill.price * fill.volume) / total;
                position.volume = total;
            } else {
                let remaining = position.volume - fill.volume;
                if remaining <= f64::EPSILON {
                    positions.remove(&fill.symbol);
                } else {
                    position.volume = remaining;
                }
            }
        }
        Ok(FillReport {
            order,
            fill: Some(fill),
        })
    }
}

#[async_trait]
impl Backend for LiveMt5Backend {
    fn kind(&self) -> BackendKind {
        BackendKind::Live
    }

    async fn health(&self) -> HealthStatus {
        match &self.executor {
            Some(executor) => {
                let health = executor.health().await;
                HealthStatus {
                    kind: BackendKind::Live,
                    connected: health.connected,
                    detail: health.detail,
                }
            }
            None => HealthStatus {
                kind: BackendKind::Live,
                connected: false,
                detail: "no MT5 bridge executor configured".to_string(),
            },
        }
    }

    async fn submit_order(&self, req: OrderRequest) -> Result<FillReport, BackendError> {
        let Some(executor) = &self.executor else {
            return Err(BackendError::Unavailable(
                "no MT5 bridge executor configured".to_string(),
            ));
        };
        let health = executor.health().await;
        if !health.connected {
            return Err(BackendError::Unavailable(health.detail));
        }

        let order_id = {
            let mut seq = self.order_seq.lock().expect("order seq poisoned");
            *seq += 1;
            format!("live-{:08}", *seq)
        };
        let request = BridgeOrderRequest::from_domain(order_id.clone(), &req);
        let result = executor.execute_order(request).await?;

        match result.status {
            BridgeOrderStatus::Filled => {
                if !result.fill_price.is_finite()
                    || result.fill_price <= 0.0
                    || !result.filled_volume.is_finite()
                    || result.filled_volume <= 0.0
                {
                    return Err(BackendError::Rejected(
                        "MT5 returned an invalid fill price or volume".to_string(),
                    ));
                }
                let ts = if result.ts > 0 {
                    result.ts
                } else {
                    self.clock.now_ms()
                };
                let fill = Fill {
                    order_id,
                    symbol: req.symbol.clone(),
                    side: req.side,
                    ts,
                    price: result.fill_price,
                    volume: result.filled_volume,
                };
                self.broadcast_fill(&req, fill)
            }
            BridgeOrderStatus::Rejected => Err(BackendError::Rejected(
                result
                    .error
                    .unwrap_or_else(|| "MT5 rejected the order".to_string()),
            )),
        }
    }

    async fn positions(&self) -> Result<Vec<Position>, BackendError> {
        let positions = self.positions.lock().expect("position map poisoned");
        let mut out: Vec<Position> = positions.values().cloned().collect();
        out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(out)
    }

    async fn next_tick(&self) -> Result<Option<Tick>, BackendError> {
        Ok(None)
    }
}

/// A no-op executor for tests and fail-closed construction.
pub struct DetachedExecutor {
    detail: String,
}

impl DetachedExecutor {
    /// Creates a detached executor with the given detail.
    #[must_use]
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

#[async_trait]
impl LiveExecutor for DetachedExecutor {
    async fn execute_order(
        &self,
        _request: BridgeOrderRequest,
    ) -> Result<BridgeOrderResult, BackendError> {
        Err(BackendError::Unavailable(self.detail.clone()))
    }

    async fn health(&self) -> LiveExecutorHealth {
        LiveExecutorHealth {
            connected: false,
            detail: self.detail.clone(),
        }
    }
}

/// A [`LiveExecutor`] implementation that returns a fixed result, used by
/// tests and as an explicit fail-closed executor.
pub struct StaticExecutor {
    health: LiveExecutorHealth,
    result: Result<BridgeOrderResult, BackendError>,
}

impl StaticExecutor {
    /// Builds a static executor.
    #[must_use]
    pub fn new(
        health: LiveExecutorHealth,
        result: Result<BridgeOrderResult, BackendError>,
    ) -> Self {
        Self { health, result }
    }

    /// A connected executor that echoes each request as filled at `price`.
    #[must_use]
    pub fn filled_at(price: f64) -> Self {
        Self {
            health: LiveExecutorHealth {
                connected: true,
                detail: "static executor".into(),
            },
            result: Ok(BridgeOrderResult::new(
                String::new(),
                BridgeOrderStatus::Filled,
                price,
                1.0,
                None,
                1_700_000_000_000,
            )),
        }
    }
}

#[async_trait]
impl LiveExecutor for StaticExecutor {
    async fn execute_order(
        &self,
        request: BridgeOrderRequest,
    ) -> Result<BridgeOrderResult, BackendError> {
        match &self.result {
            Ok(result) => Ok(BridgeOrderResult {
                order_id: request.order_id,
                ..result.clone()
            }),
            Err(BackendError::Rejected(msg)) => Err(BackendError::Rejected(msg.clone())),
            Err(BackendError::Unavailable(msg)) => Err(BackendError::Unavailable(msg.clone())),
            Err(BackendError::UnknownOrder(msg)) => Err(BackendError::UnknownOrder(msg.clone())),
            Err(BackendError::Io(error)) => Err(BackendError::Unavailable(error.to_string())),
        }
    }

    async fn health(&self) -> LiveExecutorHealth {
        self.health.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BridgeOrderResult, BridgeOrderStatus, DetachedExecutor, LiveExecutorHealth, LiveMt5Backend,
        StaticExecutor,
    };
    use std::sync::Arc;

    use crate::backend::{Backend, BackendError, BackendKind};
    use crate::clock::ManualClock;
    use domain::{OrderRequest, OrderSide, OrderType, TraceId};

    fn request(side: OrderSide) -> OrderRequest {
        OrderRequest {
            trace_id: TraceId::new(),
            symbol: "EURUSD".into(),
            side,
            lots: 1.0,
            order_type: OrderType::Market,
            price: None,
            sl: Some(1.09),
            tp: Some(1.11),
            strategy: Some("test".into()),
            rationale: None,
        }
    }

    fn connected() -> LiveExecutorHealth {
        LiveExecutorHealth {
            connected: true,
            detail: "test executor".into(),
        }
    }

    #[tokio::test]
    async fn filled_order_is_recorded_and_tracked() {
        let backend = LiveMt5Backend::new(
            Arc::new(StaticExecutor::filled_at(1.1002)),
            Box::new(ManualClock::new(1_700_000_000_000)),
        );

        let health = backend.health().await;
        assert_eq!(health.kind, BackendKind::Live);
        assert!(health.connected);

        let report = backend.submit_order(request(OrderSide::Buy)).await.unwrap();
        assert_eq!(report.order.id, "live-00000001");
        let fill = report.fill.expect("a filled report must carry a fill");
        assert!((fill.price - 1.1002).abs() < f64::EPSILON);
        assert!((fill.volume - 1.0).abs() < f64::EPSILON);

        let positions = backend.positions().await.unwrap();
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].side, OrderSide::Buy);
        assert!((positions[0].volume - 1.0).abs() < f64::EPSILON);
        assert_eq!(backend.tracked_positions(), 1);
    }

    #[tokio::test]
    async fn opposing_fill_closes_the_position() {
        let backend = LiveMt5Backend::new(
            Arc::new(StaticExecutor::filled_at(1.1002)),
            Box::new(ManualClock::new(1_700_000_000_000)),
        );
        backend.submit_order(request(OrderSide::Buy)).await.unwrap();
        backend
            .submit_order(request(OrderSide::Sell))
            .await
            .unwrap();
        assert_eq!(backend.positions().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn rejected_result_surfaces_the_broker_error() {
        let executor = StaticExecutor::new(
            connected(),
            Ok(BridgeOrderResult::new(
                String::new(),
                BridgeOrderStatus::Rejected,
                0.0,
                0.0,
                Some("not enough margin".into()),
                0,
            )),
        );
        let backend = LiveMt5Backend::new(
            Arc::new(executor),
            Box::new(ManualClock::new(1_700_000_000_000)),
        );

        let error = backend
            .submit_order(request(OrderSide::Buy))
            .await
            .unwrap_err();
        match &error {
            BackendError::Rejected(msg) => assert!(msg.contains("margin"), "got {msg}"),
            other => panic!("expected a rejected order, got {other:?}"),
        }
        assert_eq!(backend.positions().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn invalid_filled_price_is_rejected() {
        let executor = StaticExecutor::new(
            connected(),
            Ok(BridgeOrderResult::new(
                String::new(),
                BridgeOrderStatus::Filled,
                0.0,
                1.0,
                None,
                0,
            )),
        );
        let backend = LiveMt5Backend::new(
            Arc::new(executor),
            Box::new(ManualClock::new(1_700_000_000_000)),
        );

        let error = backend
            .submit_order(request(OrderSide::Buy))
            .await
            .unwrap_err();
        assert!(matches!(error, BackendError::Rejected(_)));
        assert_eq!(backend.positions().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn detached_executor_fails_closed() {
        let backend = LiveMt5Backend::new(
            Arc::new(DetachedExecutor::new("bridge offline")),
            Box::new(ManualClock::new(1_700_000_000_000)),
        );
        let health = backend.health().await;
        assert!(!health.connected);
        assert_eq!(health.detail, "bridge offline");
        let error = backend
            .submit_order(request(OrderSide::Buy))
            .await
            .unwrap_err();
        match &error {
            BackendError::Unavailable(msg) => assert_eq!(msg, "bridge offline"),
            other => panic!("expected an unavailable backend, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn unavailable_backend_fails_closed() {
        let backend = LiveMt5Backend::unavailable(Box::new(ManualClock::new(0)));
        assert!(!backend.health().await.connected);
        let error = backend
            .submit_order(request(OrderSide::Buy))
            .await
            .unwrap_err();
        assert!(matches!(error, BackendError::Unavailable(_)));
    }

    #[tokio::test]
    async fn next_tick_is_absent_for_a_live_venue() {
        let backend = LiveMt5Backend::new(
            Arc::new(StaticExecutor::filled_at(1.1002)),
            Box::new(ManualClock::new(0)),
        );
        assert!(backend.next_tick().await.unwrap().is_none());
    }
}

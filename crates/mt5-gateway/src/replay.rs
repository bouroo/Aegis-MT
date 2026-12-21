//! Replay backend: drives the pipeline from recorded ticks.
//!
//! Ticks come from an in-memory or SQLite-sourced recording. The backend
//! advances a [`ManualClock`] to each recorded tick's timestamp so every
//! downstream timestamp is reproducible.

use std::sync::Mutex;

use async_trait::async_trait;
use domain::{Fill, Order, OrderRequest, OrderStatus, Position, Tick};

use crate::backend::{Backend, BackendError, BackendKind, FillReport, HealthStatus};
use crate::clock::{Clock, ManualClock};

/// Replays a recorded tick series.
pub struct ReplayBackend {
    ticks: Mutex<Vec<Tick>>,
    cursor: Mutex<usize>,
    clock: ManualClock,
    positions: Mutex<Vec<Position>>,
    order_seq: Mutex<u64>,
}

impl ReplayBackend {
    /// Builds a replay backend over a tick series.
    #[must_use]
    pub fn new(ticks: Vec<Tick>) -> Self {
        let start = ticks.first().map_or(0, |t| t.ts);
        Self {
            ticks: Mutex::new(ticks),
            cursor: Mutex::new(0),
            clock: ManualClock::new(start),
            positions: Mutex::new(Vec::new()),
            order_seq: Mutex::new(0),
        }
    }

    /// Number of recorded ticks.
    #[must_use]
    pub fn tick_count(&self) -> usize {
        self.ticks.lock().expect("tick buffer poisoned").len()
    }

    /// Advances to the next recorded tick, if any.
    fn advance(&self) -> Option<Tick> {
        let ticks = self.ticks.lock().expect("tick buffer poisoned");
        let mut cursor = self.cursor.lock().expect("cursor poisoned");
        let tick = ticks.get(*cursor).cloned()?;
        *cursor += 1;
        self.clock.set(tick.ts);
        Some(tick)
    }

    /// Latest tick seen so far.
    #[must_use]
    pub fn current_tick(&self) -> Option<Tick> {
        let cursor = *self.cursor.lock().expect("cursor poisoned");
        let ticks = self.ticks.lock().expect("tick buffer poisoned");
        ticks.get(cursor.saturating_sub(1)).cloned()
    }
}

#[async_trait]
impl Backend for ReplayBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Replay
    }

    async fn health(&self) -> HealthStatus {
        HealthStatus {
            kind: BackendKind::Replay,
            connected: true,
            detail: format!("replaying {} recorded ticks", self.tick_count()),
        }
    }

    async fn submit_order(&self, req: OrderRequest) -> Result<FillReport, BackendError> {
        let tick = self
            .current_tick()
            .ok_or_else(|| BackendError::Rejected("no tick available to price against".into()))?;
        if tick.symbol != req.symbol {
            return Err(BackendError::Rejected(format!(
                "current tick is {} but order is for {}",
                tick.symbol, req.symbol
            )));
        }
        let price = match req.side {
            domain::OrderSide::Buy => tick.ask,
            domain::OrderSide::Sell => tick.bid,
        };
        let order_id = {
            let mut seq = self.order_seq.lock().expect("order seq poisoned");
            *seq += 1;
            format!("replay-{:08}", *seq)
        };
        let ts = self.clock.now_ms();
        let order = Order {
            id: order_id.clone(),
            request: req.clone(),
            status: OrderStatus::Filled,
            ts,
        };
        let fill = Fill {
            order_id,
            symbol: req.symbol.clone(),
            side: req.side,
            ts,
            price,
            volume: req.lots,
        };
        let mut positions = self.positions.lock().expect("positions poisoned");
        if let Some(index) = positions
            .iter()
            .position(|p| p.symbol == req.symbol && p.side == req.side)
        {
            let position = &mut positions[index];
            let total = position.volume + req.lots;
            position.avg_price = (position.avg_price * position.volume + price * req.lots) / total;
            position.volume = total;
        } else if let Some(index) = positions
            .iter()
            .position(|p| p.symbol == req.symbol && p.side == req.side.opposite())
        {
            let remaining = positions[index].volume - req.lots;
            if remaining <= f64::EPSILON {
                positions.remove(index);
            } else {
                positions[index].volume = remaining;
            }
        } else {
            positions.push(Position {
                symbol: req.symbol.clone(),
                side: req.side,
                volume: req.lots,
                avg_price: price,
                sl: req.sl,
                tp: req.tp,
                opened_at: Some(ts),
            });
        }
        Ok(FillReport {
            order,
            fill: Some(fill),
        })
    }

    async fn positions(&self) -> Result<Vec<Position>, BackendError> {
        let positions = self.positions.lock().expect("positions poisoned");
        let mut out = positions.clone();
        out.sort_by(|a, b| {
            a.symbol
                .cmp(&b.symbol)
                .then(a.side.as_str().cmp(b.side.as_str()))
        });
        Ok(out)
    }

    async fn next_tick(&self) -> Result<Option<Tick>, BackendError> {
        Ok(self.advance())
    }
}

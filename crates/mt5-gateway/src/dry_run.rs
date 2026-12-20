//! Deterministic simulated execution backend.
//!
//! Fills happen immediately at the current market price plus a deterministic
//! slippage term drawn from a seeded RNG, so the same input sequence always
//! produces byte-identical fills.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use domain::{Fill, Order, OrderRequest, OrderStatus, Position, Tick};

use crate::backend::{Backend, BackendError, BackendKind, FillReport, HealthStatus};
use crate::clock::{Clock, SystemClock};

/// Small xorshift generator. Deterministic, seeded, no external dependency.
#[derive(Debug, Clone)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    /// Creates a generator from a seed. A zero seed is remapped to a non-zero
    /// constant because xorshift cannot escape the all-zero state.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Next raw 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Uniform value in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Slippage model applied to fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlippageModel {
    /// Maximum slippage in price units.
    pub max_slippage: f64,
    /// Fraction of the spread paid by the taker.
    pub spread_factor: f64,
}

impl Default for SlippageModel {
    fn default() -> Self {
        Self {
            max_slippage: 0.00005,
            spread_factor: 0.5,
        }
    }
}

/// A simulated execution venue.
pub struct DryRunBackend {
    prices: Mutex<HashMap<String, Tick>>,
    positions: Mutex<HashMap<String, Position>>,
    order_seq: Mutex<u64>,
    rng: Mutex<SeededRng>,
    clock: Box<dyn Clock>,
    slippage: SlippageModel,
    seed: u64,
}

impl DryRunBackend {
    /// Builds a backend with the given seed and clock.
    #[must_use]
    pub fn new(seed: u64, clock: Box<dyn Clock>) -> Self {
        Self {
            prices: Mutex::new(HashMap::new()),
            positions: Mutex::new(HashMap::new()),
            order_seq: Mutex::new(0),
            rng: Mutex::new(SeededRng::new(seed)),
            clock,
            slippage: SlippageModel::default(),
            seed,
        }
    }

    /// Builds a backend with the default system clock.
    #[must_use]
    pub fn with_seed(seed: u64) -> Self {
        Self::new(seed, Box::new(SystemClock))
    }

    /// The seed this backend was built with.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Publishes the latest quote for a symbol.
    pub fn set_tick(&self, tick: Tick) {
        self.prices
            .lock()
            .expect("price map poisoned")
            .insert(tick.symbol.clone(), tick);
    }

    /// Latest quote for a symbol, if any.
    #[must_use]
    pub fn tick(&self, symbol: &str) -> Option<Tick> {
        self.prices
            .lock()
            .expect("price map poisoned")
            .get(symbol)
            .cloned()
    }

    /// Clears every position. Used by the flatten command path.
    pub fn clear_positions(&self) {
        self.positions
            .lock()
            .expect("position map poisoned")
            .clear();
    }
}

#[async_trait]
impl Backend for DryRunBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::DryRun
    }

    async fn health(&self) -> HealthStatus {
        HealthStatus {
            kind: BackendKind::DryRun,
            connected: true,
            detail: format!("dry-run simulation (seed {})", self.seed),
        }
    }

    async fn submit_order(&self, req: OrderRequest) -> Result<FillReport, BackendError> {
        let tick = self
            .tick(&req.symbol)
            .ok_or_else(|| BackendError::Rejected(format!("no price for {}", req.symbol)))?;

        let base = match req.side {
            domain::OrderSide::Buy => tick.ask,
            domain::OrderSide::Sell => tick.bid,
        };
        let slip = {
            let mut rng = self.rng.lock().expect("rng poisoned");
            rng.next_f64() * self.slippage.max_slippage
        };
        let price = match req.side {
            domain::OrderSide::Buy => base + slip,
            domain::OrderSide::Sell => base - slip,
        };

        let order_id = {
            let mut seq = self.order_seq.lock().expect("order seq poisoned");
            *seq += 1;
            format!("dry-{:08}", *seq)
        };

        let ts = self.clock.now_ms();
        let order = Order {
            id: order_id.clone(),
            request: req.clone(),
            status: OrderStatus::Filled,
            ts,
        };
        let fill = Fill {
            order_id: order_id.clone(),
            symbol: req.symbol.clone(),
            side: req.side,
            ts,
            price,
            volume: req.lots,
        };

        {
            let mut positions = self.positions.lock().expect("position map poisoned");
            let position = positions
                .entry(req.symbol.clone())
                .or_insert_with(|| Position {
                    symbol: req.symbol.clone(),
                    side: req.side,
                    volume: 0.0,
                    avg_price: price,
                    sl: req.sl,
                    tp: req.tp,
                    opened_at: Some(ts),
                });
            if position.side == req.side {
                let total = position.volume + req.lots;
                position.avg_price =
                    (position.avg_price * position.volume + price * req.lots) / total;
                position.volume = total;
            } else {
                let remaining = position.volume - req.lots;
                if remaining <= f64::EPSILON {
                    positions.remove(&req.symbol);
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

    async fn positions(&self) -> Result<Vec<Position>, BackendError> {
        let positions = self.positions.lock().expect("position map poisoned");
        let mut out: Vec<Position> = positions.values().cloned().collect();
        out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        Ok(out)
    }

    async fn next_tick(&self) -> Result<Option<Tick>, BackendError> {
        Ok(None)
    }

    fn publish_tick(&self, tick: &Tick) {
        self.set_tick(tick.clone());
    }
}

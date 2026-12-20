//! Shared feature pipeline.
//!
//! Every decision model consumes the same feature vector, derived only from a
//! symbol's tick history. The vector is deterministic and pure: given the same
//! ticks, the same eight features come out, so model inputs can be replayed and
//! audited.

use domain::Tick;
use serde::{Deserialize, Serialize};

/// Number of features in the shared vector.
pub const FEATURE_COUNT: usize = 8;

/// One tick's feature vector, in the fixed model order.
///
/// Order: `ret_5, ret_20, ema_spread, volatility, spread, volume_ratio,
/// tick_momentum, range_position`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FeatureVector {
    pub values: [f32; FEATURE_COUNT],
}

impl FeatureVector {
    /// The zero vector, used before enough history exists.
    #[must_use]
    pub fn zeros() -> Self {
        Self {
            values: [0.0; FEATURE_COUNT],
        }
    }

    /// The features as a slice in model order.
    #[must_use]
    pub fn as_slice(&self) -> &[f32; FEATURE_COUNT] {
        &self.values
    }
}

/// Extracts features from a tick history (oldest first, at most the last 40
/// ticks are needed).
///
/// The features are scale-free where possible: returns are tiny ratios scaled
/// to basis points, the EMA spread is normalized by the latest mid, volatility
/// is the mean absolute mid change in basis points, and the spread is in pips.
/// `volume_ratio` is the last volume over the mean volume, and
/// `range_position` is where the latest price sits within the window range.
#[must_use]
pub fn extract(ticks: &[Tick]) -> FeatureVector {
    if ticks.is_empty() {
        return FeatureVector::zeros();
    }
    let mids: Vec<f64> = ticks.iter().map(Tick::mid).collect();
    let last = mids[mids.len() - 1];
    let last_tick = &ticks[ticks.len() - 1];

    let ret_5 = return_bps(&mids, 5);
    let ret_20 = return_bps(&mids, 20);

    let ema_fast = ema(&mids, 5);
    let ema_slow = ema(&mids, 20);
    let ema_spread = if last.abs() > f64::EPSILON {
        (ema_fast - ema_slow) / last * 10_000.0
    } else {
        0.0
    };

    let volatility = mean_abs_change_bps(&mids);
    let spread = last_tick.spread() / 0.0001;
    let volume_ratio = {
        let mean = ticks.iter().map(|t| t.volume).sum::<f64>() / ticks.len() as f64;
        if mean.abs() > f64::EPSILON {
            last_tick.volume / mean
        } else {
            0.0
        }
    };
    let tick_momentum = if mids.len() >= 2 {
        let prev = mids[mids.len() - 2];
        if prev.abs() > f64::EPSILON {
            (last - prev) / prev * 10_000.0
        } else {
            0.0
        }
    } else {
        0.0
    };
    let range_position = {
        let hi = mids.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let lo = mids.iter().copied().fold(f64::INFINITY, f64::min);
        if (hi - lo).abs() > f64::EPSILON {
            (last - lo) / (hi - lo)
        } else {
            0.5
        }
    };

    FeatureVector {
        values: [
            clamp_feature(ret_5),
            clamp_feature(ret_20),
            clamp_feature(ema_spread),
            clamp_feature(volatility),
            clamp_feature(spread),
            clamp_feature(volume_ratio),
            clamp_feature(tick_momentum),
            clamp_feature(range_position),
        ],
    }
}

fn clamp_feature(value: f64) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    value.clamp(-1000.0, 1000.0) as f32
}

fn return_bps(mids: &[f64], lookback: usize) -> f64 {
    if mids.len() <= lookback {
        return 0.0;
    }
    let previous = mids[mids.len() - 1 - lookback];
    if previous.abs() <= f64::EPSILON {
        return 0.0;
    }
    (mids[mids.len() - 1] - previous) / previous * 10_000.0
}

fn ema(mids: &[f64], period: usize) -> f64 {
    let alpha = 2.0 / (period as f64 + 1.0);
    let mut value = mids[0];
    for &price in &mids[1..] {
        value += (price - value) * alpha;
    }
    value
}

fn mean_abs_change_bps(mids: &[f64]) -> f64 {
    if mids.len() < 2 {
        return 0.0;
    }
    let mut sum = 0.0;
    for pair in mids.windows(2) {
        let prev = pair[0];
        if prev.abs() > f64::EPSILON {
            sum += ((pair[1] - pair[0]) / prev).abs() * 10_000.0;
        }
    }
    sum / (mids.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(ts: i64, mid: f64, volume: f64) -> Tick {
        Tick {
            ts,
            symbol: "EURUSD".into(),
            bid: mid - 0.0001,
            ask: mid + 0.0001,
            volume,
        }
    }

    #[test]
    fn empty_history_is_the_zero_vector() {
        assert_eq!(extract(&[]), FeatureVector::zeros());
    }

    #[test]
    fn rising_prices_have_positive_momentum() {
        let ticks: Vec<Tick> = (0..30)
            .map(|i| tick(i, 1.1000 + i as f64 * 0.0001, 1.0))
            .collect();
        let features = extract(&ticks);
        assert!(features.values[0] > 0.0, "ret_5 must be positive");
        assert!(features.values[1] > 0.0, "ret_20 must be positive");
        assert!(features.values[2] > 0.0, "ema spread must be positive");
        assert!(
            (features.values[7] - 1.0).abs() < 1e-5,
            "price is at range top"
        );
    }

    #[test]
    fn flat_prices_are_neutral() {
        let ticks: Vec<Tick> = (0..30).map(|i| tick(i, 1.1000, 1.0)).collect();
        let features = extract(&ticks);
        assert_eq!(features.values[0], 0.0);
        assert_eq!(features.values[1], 0.0);
        assert_eq!(features.values[2], 0.0);
        assert_eq!(features.values[3], 0.0);
        assert_eq!(features.values[4], 2.0, "spread is 2 pips");
        assert!((features.values[5] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn extraction_is_deterministic() {
        let ticks: Vec<Tick> = (0..40)
            .map(|i| tick(i, 1.1 + (i as f64).sin() * 0.002, 1.0 + (i % 3) as f64))
            .collect();
        assert_eq!(extract(&ticks).values, extract(&ticks).values);
    }
}

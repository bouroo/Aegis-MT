// Sample M1 strategy: an EMA crossover.
//
// The EA sees only ticks and emits signals. It never sees orders, positions,
// or account state — the arbiter and the risk engine own that.
//
// The host API is:
//   aegis.subscribe(symbols)
//   aegis.emit({ kind, symbol, confidence, sl?, tp?, rationale? })
//   aegis.log(level, message)

interface Tick {
  ts: number;
  symbol: string;
  bid: number;
  ask: number;
  volume: number;
}

const SYMBOL = "EURUSD";
const FAST_PERIOD = 5;
const SLOW_PERIOD = 20;

let fastSum = 0;
let slowSum = 0;
let count = 0;
let fastPrev = 0;
let slowPrev = 0;
let inPosition = false;

aegis.subscribe([SYMBOL]);

function ema(previous: number, price: number, period: number): number {
  if (count === 0) {
    return price;
  }
  return previous + (price - previous) * (2 / (period + 1));
}

function onTick(tick: Tick): void {
  const mid = (tick.bid + tick.ask) / 2;

  fastSum += mid;
  slowSum += mid;
  count += 1;

  const fast = ema(fastPrev, fastSum / count, FAST_PERIOD);
  const slow = ema(slowPrev, slowSum / count, SLOW_PERIOD);

  fastPrev = fast;
  slowPrev = slow;

  if (count < SLOW_PERIOD) {
    return;
  }

  const crossedUp = fastPrev > slowPrev && fast > slow;
  const crossedDown = fastPrev < slowPrev && fast < slow;

  if (crossedUp && !inPosition) {
    inPosition = true;
    aegis.emit({
      kind: "enter_long",
      symbol: tick.symbol,
      confidence: 0.8,
      sl: tick.bid - 0.001,
      tp: tick.bid + 0.002,
      rationale: "fast EMA crossed above slow EMA",
    });
    aegis.log("info", "entered long on " + tick.symbol);
    return;
  }

  if (crossedDown && inPosition) {
    inPosition = false;
    aegis.emit({
      kind: "exit",
      symbol: tick.symbol,
      confidence: 0.75,
      rationale: "fast EMA crossed below slow EMA",
    });
    aegis.log("info", "exited long on " + tick.symbol);
  }
}

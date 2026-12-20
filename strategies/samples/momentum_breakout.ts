// Sample strategy: momentum breakout.
//
// Tracks the highest/lowest mid over a rolling window and enters when price
// breaks out with a minimum percentage move. Exits when momentum reverses.

interface Tick {
  ts: number;
  symbol: string;
  bid: number;
  ask: number;
  volume: number;
}

const SYMBOL = "GBPUSD";
const LOOKBACK = 30;
const MIN_MOVE_PCT = 0.06;

const mids: number[] = [];
let position = 0; // 1 = long, -1 = short

aegis.subscribe([SYMBOL]);

function onTick(tick: Tick): void {
  if (tick.symbol !== SYMBOL) {
    return;
  }
  const mid = (tick.bid + tick.ask) / 2;
  mids.push(mid);
  if (mids.length > LOOKBACK) {
    mids.shift();
  }
  if (mids.length < LOOKBACK) {
    return;
  }

  const high = Math.max(...mids.slice(0, -1));
  const low = Math.min(...mids.slice(0, -1));
  const baseline = mids[0];
  const movePct = Math.abs((mid - baseline) / baseline) * 100;

  if (mid > high && movePct >= MIN_MOVE_PCT && position !== 1) {
    position = 1;
    aegis.emit({
      kind: "enter_long",
      symbol: tick.symbol,
      confidence: 0.8,
      sl: low,
      tp: mid + (mid - low),
      rationale: "momentum breakout above " + high.toFixed(5),
    });
    aegis.log("info", "momentum long on " + tick.symbol);
  } else if (mid < low && movePct >= MIN_MOVE_PCT && position !== -1) {
    position = -1;
    aegis.emit({
      kind: "enter_short",
      symbol: tick.symbol,
      confidence: 0.8,
      sl: high,
      tp: mid - (high - mid),
      rationale: "momentum breakdown below " + low.toFixed(5),
    });
    aegis.log("info", "momentum short on " + tick.symbol);
  } else if (position === 1 && mid < low) {
    position = 0;
    aegis.emit({
      kind: "exit",
      symbol: tick.symbol,
      confidence: 0.7,
      rationale: "long momentum exhausted",
    });
  } else if (position === -1 && mid > high) {
    position = 0;
    aegis.emit({
      kind: "exit",
      symbol: tick.symbol,
      confidence: 0.7,
      rationale: "short momentum exhausted",
    });
  }
}

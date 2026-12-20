// Sample strategy: RSI mean reversion.
//
// Buys when the RSI falls below the oversold threshold and sells when it rises
// above the overbought threshold. It only sees ticks and emits signals; the
// arbiter and risk engine own sizing and execution.

interface Tick {
  ts: number;
  symbol: string;
  bid: number;
  ask: number;
  volume: number;
}

const SYMBOL = "EURUSD";
const PERIOD = 14;
const OVERSOLD = 30;
const OVERBOUGHT = 70;

const mids: number[] = [];
let inPosition = false;

aegis.subscribe([SYMBOL]);

function averageGainLoss(): { gain: number; loss: number } {
  let gain = 0;
  let loss = 0;
  for (let i = 1; i < mids.length; i += 1) {
    const delta = mids[i] - mids[i - 1];
    if (delta > 0) {
      gain += delta;
    } else {
      loss -= delta;
    }
  }
  const denom = Math.max(1, mids.length - 1);
  return { gain: gain / denom, loss: loss / denom };
}

function rsi(): number {
  const { gain, loss } = averageGainLoss();
  if (loss === 0) {
    return 100;
  }
  const rs = gain / loss;
  return 100 - 100 / (1 + rs);
}

function onTick(tick: Tick): void {
  if (tick.symbol !== SYMBOL) {
    return;
  }
  mids.push((tick.bid + tick.ask) / 2);
  if (mids.length > PERIOD + 1) {
    mids.shift();
  }
  if (mids.length < PERIOD + 1) {
    return;
  }

  const value = rsi();
  if (value <= OVERSOLD && !inPosition) {
    inPosition = true;
    aegis.emit({
      kind: "enter_long",
      symbol: tick.symbol,
      confidence: 0.78,
      sl: tick.bid - 0.0015,
      tp: tick.bid + 0.0025,
      rationale: "RSI below " + OVERSOLD + " (" + value.toFixed(1) + ")",
    });
    aegis.log("info", "RSI oversold on " + tick.symbol);
  } else if (value >= OVERBOUGHT && inPosition) {
    inPosition = false;
    aegis.emit({
      kind: "exit",
      symbol: tick.symbol,
      confidence: 0.72,
      rationale: "RSI above " + OVERBOUGHT + " (" + value.toFixed(1) + ")",
    });
    aegis.log("info", "RSI overbought on " + tick.symbol);
  }
}

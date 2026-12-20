// Sample strategy: Bollinger-band breakout.
//
// Enters in the direction of a close outside the band (long above the upper
// band, short below the lower band) and exits on the middle-band reversion.

interface Tick {
  ts: number;
  symbol: string;
  bid: number;
  ask: number;
  volume: number;
}

const SYMBOL = "EURUSD";
const PERIOD = 20;
const SIGMA = 2;

const mids: number[] = [];
let position = 0; // 1 = long, -1 = short, 0 = flat

aegis.subscribe([SYMBOL]);

function mean(): number {
  return mids.reduce((sum, value) => sum + value, 0) / mids.length;
}

function stddev(avg: number): number {
  const variance =
    mids.reduce((sum, value) => sum + (value - avg) * (value - avg), 0) / mids.length;
  return Math.sqrt(variance);
}

function onTick(tick: Tick): void {
  if (tick.symbol !== SYMBOL) {
    return;
  }
  const mid = (tick.bid + tick.ask) / 2;
  mids.push(mid);
  if (mids.length > PERIOD) {
    mids.shift();
  }
  if (mids.length < PERIOD) {
    return;
  }

  const avg = mean();
  const band = stddev(avg) * SIGMA;
  const upper = avg + band;
  const lower = avg - band;

  if (mid > upper && position === 0) {
    position = 1;
    aegis.emit({
      kind: "enter_long",
      symbol: tick.symbol,
      confidence: 0.76,
      sl: avg,
      tp: upper + band,
      rationale: "close above upper Bollinger band",
    });
    aegis.log("info", "breakout long on " + tick.symbol);
  } else if (mid < lower && position === 0) {
    position = -1;
    aegis.emit({
      kind: "enter_short",
      symbol: tick.symbol,
      confidence: 0.76,
      sl: avg,
      tp: lower - band,
      rationale: "close below lower Bollinger band",
    });
    aegis.log("info", "breakout short on " + tick.symbol);
  } else if (position !== 0) {
    const meanReversion =
      (position === 1 && mid <= avg) || (position === -1 && mid >= avg);
    if (meanReversion) {
      position = 0;
      aegis.emit({
        kind: "exit",
        symbol: tick.symbol,
        confidence: 0.7,
        rationale: "price reverted to the middle band",
      });
      aegis.log("info", "exited breakout on " + tick.symbol);
    }
  }
}

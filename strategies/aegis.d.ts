// Ambient type definitions for Aegis-MT sandboxed QuickJS strategies.
//
// Matches the host API registered in `crates/js-ea-runtime/src/runtime.rs`
// and `crates/js-ea-runtime/src/host.rs`:
//   - aegis.subscribe(symbols)
//   - aegis.emit(signal)
//   - aegis.log(level, message)
//
// TypeScript and JavaScript editors pick this file up automatically via
// `strategies/tsconfig.json`. For standalone strategy folders outside this
// repository, copy `aegis.d.ts` (and `tsconfig.json`) next to your scripts or
// add a triple-slash reference at the top of the file:
//   /// <reference path="./aegis.d.ts" />

export {};

declare global {
  /** Market tick passed to the strategy's `onTick(tick)` callback. */
  interface Tick {
    /** Timestamp in Unix milliseconds. */
    ts: number;
    /** Trading symbol, e.g. `"EURUSD"`. */
    symbol: string;
    /** Current bid price. */
    bid: number;
    /** Current ask price. */
    ask: number;
    /** Tick volume. */
    volume: number;
  }

  /** OHLCV bar passed to the strategy's `onBar(bar)` callback. */
  interface Bar {
    /** Bar timestamp in Unix milliseconds. */
    ts: number;
    /** Trading symbol, e.g. `"EURUSD"`. */
    symbol: string;
    /** Open price. */
    open: number;
    /** High price. */
    high: number;
    /** Low price. */
    low: number;
    /** Close price. */
    close: number;
    /** Bar volume. */
    volume: number;
  }

  /** Allowed signal directions accepted by `aegis.emit`. */
  type SignalKind = "enter_long" | "enter_short" | "exit";

  /** Log severity accepted by `aegis.log`. `"warning"` is accepted as an alias for `"warn"`. */
  type LogLevel = "debug" | "info" | "warn" | "warning" | "error";

  /** Signal candidate object passed to `aegis.emit(signal)`. */
  interface SignalInput {
    /** Signal action: `"enter_long"`, `"enter_short"`, or `"exit"`. */
    kind: SignalKind;
    /** Trading symbol, e.g. `"EURUSD"`. */
    symbol: string;
    /** Strategy confidence score in `[0, 1]`. Defaults to `0.0` if omitted. */
    confidence?: number;
    /** Optional stop-loss price. */
    sl?: number;
    /** Optional take-profit price. */
    tp?: number;
    /** Optional human-readable explanation recorded in the audit trail. */
    rationale?: string;
  }

  /** Host API exposed globally inside the Aegis-MT QuickJS sandbox. */
  interface AegisHost {
    /** Declare which symbols this strategy wants ticks for. Duplicates are ignored. */
    subscribe(symbols: string[]): void;
    /** Emit a signal candidate for arbiter scoring and deterministic risk gating. */
    emit(signal: SignalInput): void;
    /** Write a structured line to the daemon log. */
    log(level: LogLevel, message: string): void;
  }

  /** Global Aegis-MT strategy host namespace. */
  const aegis: AegisHost;
}

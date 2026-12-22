import { useState } from "react";
import { api } from "../api";
import type { BacktestReport, StrategyValidation } from "../types";

export function BacktestPage() {
  const [strategyPath, setStrategyPath] = useState("strategies/samples/ema_cross.ts");
  const [tickSource, setTickSource] = useState("");
  const [seed, setSeed] = useState("42");
  const [validation, setValidation] = useState<StrategyValidation | null>(null);
  const [report, setReport] = useState<BacktestReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<"validate" | "backtest" | null>(null);

  const run = async (action: "validate" | "backtest") => {
    setBusy(action);
    setError(null);
    try {
      if (action === "validate") {
        setValidation(await api.validate(strategyPath));
      } else {
        setReport(await api.backtest(strategyPath, tickSource, Number(seed) || 0));
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <section className="card">
        <div className="card-head">
          <h3>Strategy Validation & Replay Backtest</h3>
          <span className="badge info">isolated harness</span>
        </div>
        <div className="grid">
          <div className="field">
            <label htmlFor="strategy">Strategy path</label>
            <input id="strategy" value={strategyPath} onChange={(e) => setStrategyPath(e.target.value)} />
          </div>
          <div className="field">
            <label htmlFor="source">Symbol filter (optional)</label>
            <input
              id="source"
              value={tickSource}
              onChange={(e) => setTickSource(e.target.value)}
              placeholder="EURUSD (empty = all)"
            />
          </div>
          <div className="field">
            <label htmlFor="seed">Seed</label>
            <input id="seed" type="number" value={seed} onChange={(e) => setSeed(e.target.value)} />
          </div>
        </div>
        <div className="row" style={{ marginTop: 14 }}>
          <button disabled={busy !== null || strategyPath.trim() === ""} onClick={() => void run("validate")}>
            {busy === "validate" ? "Validating…" : "Validate strategy"}
          </button>
          <button
            className="primary"
            disabled={busy !== null || strategyPath.trim() === ""}
            onClick={() => void run("backtest")}
          >
            {busy === "backtest" ? "Replaying…" : "Run isolated backtest"}
          </button>
        </div>
        <p className="hint">
          Backtests run over recorded ticks in an isolated temporary replay store without mutating live positions or counters.
        </p>
        {error && (
          <div className="error-banner" style={{ marginTop: 10 }}>
            {error}
          </div>
        )}
      </section>

      {validation && (
        <section className="card">
          <div className="card-head">
            <h3>Validation Result</h3>
            <span className={`badge ${validation.valid ? "ok" : "bad"}`}>
              {validation.valid ? "valid" : "invalid"}
            </span>
          </div>
          {validation.subscriptions.length > 0 && (
            <div className="row">
              <span className="hint" style={{ margin: 0 }}>
                Subscriptions:
              </span>
              {validation.subscriptions.map((sym) => (
                <span key={sym} className="strategy-chip">
                  {sym}
                </span>
              ))}
            </div>
          )}
          {validation.errors.map((message) => (
            <div className="error-banner" key={message} style={{ marginTop: 8 }}>
              {message}
            </div>
          ))}
        </section>
      )}

      {report && (
        <section className="card">
          <div className="card-head">
            <h3>Backtest Report</h3>
            <span className="badge ok">deterministic replay</span>
          </div>
          <div className="kpi-grid-tight">
            <div className="kv-item metric">
              <div className="label">Signals</div>
              <div className="value">{report.signals}</div>
            </div>
            <div className="kv-item metric">
              <div className="label">Orders</div>
              <div className="value">{report.orders}</div>
            </div>
            <div className="kv-item metric ok-tint">
              <div className="label">Fills</div>
              <div className="value">{report.fills}</div>
            </div>
            <div className="kv-item metric warn-tint">
              <div className="label">Vetoes</div>
              <div className="value">{report.vetoes}</div>
            </div>
          </div>
          <p className="hint">{report.detail}</p>
        </section>
      )}
    </>
  );
}

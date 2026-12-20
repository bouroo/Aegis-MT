import { useState } from "react";
import { api } from "../api";
import type { BacktestReport, StrategyValidation } from "../types";

export function BacktestPage() {
  const [strategyPath, setStrategyPath] = useState("strategies/samples/ema_cross.ts");
  const [tickSource, setTickSource] = useState("");
  const [seed, setSeed] = useState("0");
  const [validation, setValidation] = useState<StrategyValidation | null>(null);
  const [report, setReport] = useState<BacktestReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const run = async (action: "validate" | "backtest") => {
    setBusy(true);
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
      setBusy(false);
    }
  };

  return (
    <>
      <section className="card">
        <h3>Strategy</h3>
        <div className="grid">
          <div className="field">
            <label htmlFor="strategy">Strategy path</label>
            <input id="strategy" value={strategyPath} onChange={(e) => setStrategyPath(e.target.value)} />
          </div>
          <div className="field">
            <label htmlFor="source">Tick source (symbol, optional)</label>
            <input id="source" value={tickSource} onChange={(e) => setTickSource(e.target.value)} />
          </div>
          <div className="field">
            <label htmlFor="seed">Seed</label>
            <input id="seed" type="number" value={seed} onChange={(e) => setSeed(e.target.value)} />
          </div>
        </div>
        <div className="row" style={{ marginTop: 12 }}>
          <button disabled={busy || strategyPath.trim() === ""} onClick={() => void run("validate")}>
            Validate
          </button>
          <button
            className="primary"
            disabled={busy || strategyPath.trim() === ""}
            onClick={() => void run("backtest")}
          >
            Run backtest
          </button>
        </div>
        {error && <div className="error">{error}</div>}
      </section>

      {validation && (
        <section className="card">
          <h3>Validation</h3>
          <div className="row">
            <span className={`badge ${validation.valid ? "ok" : "bad"}`}>
              {validation.valid ? "valid" : "invalid"}
            </span>
            {validation.subscriptions.length > 0 && (
              <span className="hint">Subscriptions: {validation.subscriptions.join(", ")}</span>
            )}
          </div>
          {validation.errors.map((message) => (
            <div className="error" key={message}>
              {message}
            </div>
          ))}
        </section>
      )}

      {report && (
        <section className="card">
          <h3>Backtest report</h3>
          <div className="grid">
            <div className="metric">
              <div className="label">Signals</div>
              <div className="value">{report.signals}</div>
            </div>
            <div className="metric">
              <div className="label">Orders</div>
              <div className="value">{report.orders}</div>
            </div>
            <div className="metric">
              <div className="label">Fills</div>
              <div className="value">{report.fills}</div>
            </div>
            <div className="metric">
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

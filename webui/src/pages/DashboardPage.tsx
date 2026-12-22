import { useEffect, useMemo, useRef, useState } from "react";
import { api, token } from "../api";
import { TickChart } from "../chart";
import { subscribeEvents } from "../ws";
import type { ConfigView, StatusSnapshot, StreamEvent } from "../types";

interface Props {
  status: StatusSnapshot | null;
  config: ConfigView | null;
  onRefresh: () => void;
  onError: (message: string | null) => void;
}

interface Tick {
  symbol: string;
  bid: number;
  ask: number;
  ts: number;
}

function parseTick(event: StreamEvent): Tick | null {
  if (event.stage !== "tick") return null;
  try {
    const payload = JSON.parse(event.payload_json) as Partial<Tick>;
    if (
      typeof payload.symbol === "string" &&
      typeof payload.bid === "number" &&
      typeof payload.ask === "number" &&
      typeof payload.ts === "number"
    ) {
      return payload as Tick;
    }
  } catch {
    // Ignore malformed payloads.
  }
  return null;
}

function formatUptime(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  if (totalSec < 60) return `${totalSec}s`;
  const min = Math.floor(totalSec / 60);
  const sec = totalSec % 60;
  if (min < 60) return `${min}m ${sec}s`;
  const hr = Math.floor(min / 60);
  return `${hr}h ${min % 60}m`;
}

function formatMoney(value: number): string {
  return value.toLocaleString("en-US", {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

export function DashboardPage({ status, config, onRefresh, onError }: Props) {
  const [confirmToken, setConfirmToken] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [ticks, setTicks] = useState<Tick[]>([]);
  const [selectedSymbol, setSelectedSymbol] = useState<string>("");
  const [live, setLive] = useState(false);
  const chartRef = useRef<HTMLDivElement | null>(null);
  const chartInstance = useRef<TickChart | null>(null);

  useEffect(() => {
    if (!chartRef.current) return;
    chartInstance.current = new TickChart(chartRef.current);
    const onResize = () => chartInstance.current?.resize();
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("resize", onResize);
      chartInstance.current?.destroy();
      chartInstance.current = null;
    };
  }, []);

  const symbols = useMemo(() => {
    const unique = new Set<string>();
    for (const t of ticks) unique.add(t.symbol);
    return Array.from(unique).sort();
  }, [ticks]);

  const activeSymbol = selectedSymbol && symbols.includes(selectedSymbol) ? selectedSymbol : symbols[0] ?? "";

  const visibleTicks = useMemo(
    () => (activeSymbol ? ticks.filter((t) => t.symbol === activeSymbol) : ticks),
    [ticks, activeSymbol],
  );

  const latestTick = visibleTicks.length > 0 ? visibleTicks[visibleTicks.length - 1] : null;

  useEffect(() => {
    chartInstance.current?.setData(visibleTicks.map((t) => ({ ts: t.ts, price: (t.bid + t.ask) / 2 })));
  }, [visibleTicks]);

  useEffect(() => {
    const unsubscribe = subscribeEvents(
      token(),
      (event) => {
        const tick = parseTick(event);
        if (tick) {
          setTicks((current) => [...current, tick].slice(-500));
        }
      },
      (connected) => setLive(connected),
    );
    return unsubscribe;
  }, []);

  // Load recorded ticks for chart history when the dashboard opens.
  useEffect(() => {
    let cancelled = false;
    void api
      .audit("ticks", 500)
      .then((rows) => {
        if (cancelled) return;
        const parsed: Tick[] = [];
        for (const row of rows) {
          try {
            const value = JSON.parse(row.json) as Tick;
            if (
              typeof value.symbol === "string" &&
              typeof value.bid === "number" &&
              typeof value.ask === "number" &&
              typeof value.ts === "number"
            ) {
              parsed.push(value);
            }
          } catch {
            // Skip malformed rows.
          }
        }
        parsed.sort((a, b) => a.ts - b.ts);
        setTicks(parsed);
      })
      .catch(() => {
        // Empty audit store is fine.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const run = async (label: string, action: () => Promise<unknown>) => {
    setBusy(label);
    try {
      await action();
      onError(null);
      if (label === "arm") setConfirmToken("");
      onRefresh();
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  const eaWeight = config?.decision.scoring.ea_weight ?? 0;
  const modelWeight = config?.decision.scoring.model_weight ?? 0;
  const llmWeight = config?.decision.scoring.llm_weight ?? 0;
  const totalWeight = eaWeight + modelWeight + llmWeight || 1;

  return (
    <>
      <section className="kpi-grid">
        <div className="card metric accent">
          <div className="label">
            <span>Equity</span>
            <span className="mono">{status?.backend ?? "—"}</span>
          </div>
          <div className="value">{status ? formatMoney(status.equity) : "—"}</div>
          <div className="sub">uptime {status ? formatUptime(status.uptime_ms) : "—"}</div>
        </div>
        <div className="card metric">
          <div className="label">Ticks / Signals</div>
          <div className="value">{status ? `${status.tick_count} / ${status.signal_count}` : "—"}</div>
          <div className="sub">pipeline throughput</div>
        </div>
        <div className="card metric ok-tint">
          <div className="label">Orders / Fills</div>
          <div className="value">{status ? `${status.order_count} / ${status.fill_count}` : "—"}</div>
          <div className="sub">{status?.positions.length ?? 0} open position(s)</div>
        </div>
        <div className="card metric warn-tint">
          <div className="label">Risk Vetoes</div>
          <div className="value">{status?.veto_count ?? "—"}</div>
          <div className="sub">{status?.locked ? "kill-switch active" : "guard active"}</div>
        </div>
      </section>

      <section className="card">
        <div className="card-head">
          <div className="chart-stats">
            <h3>Live Price Chart</h3>
            {activeSymbol && <span className="badge info">{activeSymbol}</span>}
            {latestTick && (
              <>
                <span className="chart-price">{((latestTick.bid + latestTick.ask) / 2).toFixed(5)}</span>
                <span className="chart-meta">
                  bid {latestTick.bid.toFixed(5)} · ask {latestTick.ask.toFixed(5)} · spread{" "}
                  {(latestTick.ask - latestTick.bid).toFixed(5)}
                </span>
              </>
            )}
          </div>
          <div className="row">
            {symbols.length > 1 && (
              <select
                value={activeSymbol}
                onChange={(e) => setSelectedSymbol(e.target.value)}
                aria-label="Chart symbol"
              >
                {symbols.map((sym) => (
                  <option key={sym} value={sym}>
                    {sym}
                  </option>
                ))}
              </select>
            )}
            <span className={`badge ${live ? "ok" : "bad"}`}>
              <span className={`dot ${live ? "ok" : "bad"}`} />
              {live ? "event stream live" : "stream offline"}
            </span>
          </div>
        </div>
        <div className="chart" ref={chartRef} />
        <p className="hint">
          {visibleTicks.length > 0
            ? `Showing ${visibleTicks.length} recorded/streamed ticks (mid price, 1-second buckets).`
            : "Waiting for ticks from the bridge or replay store."}
        </p>
      </section>

      <section className="card">
        <div className="card-head">
          <h3>Pipeline & Live-Arm Controls</h3>
          <div className="row">
            {config?.bridge && (
              <span className={`badge ${config.bridge.enabled ? "ok" : ""}`}>
                bridge {config.bridge.enabled ? "enabled" : "disabled"}
              </span>
            )}
            {config?.decision && (
              <span className={`badge ${config.decision.enabled && config.decision.model_loaded ? "ok" : ""}`}>
                ONNX {config.decision.enabled && config.decision.model_loaded ? "loaded" : "off"}
              </span>
            )}
            {config?.decision && (
              <span className={`badge ${config.decision.llm_enabled ? "info" : ""}`}>
                LLM {config.decision.llm_enabled ? config.decision.llm_provider_config ?? "on" : "off"}
              </span>
            )}
          </div>
        </div>
        <div className="row">
          <button disabled={busy !== null} onClick={() => run("pause", api.pause)}>
            Pause
          </button>
          <button className="primary" disabled={busy !== null} onClick={() => run("resume", api.resume)}>
            Resume
          </button>
          <button
            className="danger"
            disabled={busy !== null}
            onClick={() => {
              if (window.confirm("Flatten all positions and pause the pipeline?")) {
                void run("flatten", api.flatten);
              }
            }}
          >
            Flatten all
          </button>
          <span className="spacer" />
          <input
            type="password"
            placeholder="arm confirmation token"
            value={confirmToken}
            onChange={(e) => setConfirmToken(e.target.value)}
            style={{ minWidth: 210 }}
          />
          <button
            disabled={busy !== null || confirmToken.length === 0}
            onClick={() => run("arm", () => api.armLive(confirmToken))}
          >
            Arm live
          </button>
          <button disabled={busy !== null} onClick={() => run("disarm", api.disarmLive)}>
            Disarm
          </button>
        </div>
        <p className="hint">
          Pause stops new entries. Flatten closes every tracked position via opposing market orders and pauses. Live
          arming requires <span className="mono">mode = "live"</span>, an authenticated MT5 bridge peer, and the arm token.
        </p>
      </section>

      <section className="split">
        <div className="card">
          <div className="card-head">
            <h3>Open Positions</h3>
            <span className="badge">{status?.positions.length ?? 0}</span>
          </div>
          {!status || status.positions.length === 0 ? (
            <div className="empty">No open positions tracked.</div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Symbol</th>
                  <th>Side</th>
                  <th>Volume</th>
                  <th>Avg Price</th>
                  <th>SL</th>
                  <th>TP</th>
                </tr>
              </thead>
              <tbody>
                {status.positions.map((position) => (
                  <tr key={`${position.symbol}-${position.side}`}>
                    <td className="mono" style={{ fontWeight: 600 }}>
                      {position.symbol}
                    </td>
                    <td>
                      <span className={`badge ${position.side === "buy" ? "ok" : "bad"}`}>{position.side}</span>
                    </td>
                    <td className="mono">{position.volume.toFixed(2)}</td>
                    <td className="mono">{position.avg_price.toFixed(5)}</td>
                    <td className="mono">{position.sl != null ? position.sl.toFixed(5) : "—"}</td>
                    <td className="mono">{position.tp != null ? position.tp.toFixed(5) : "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>

        <div className="card">
          <div className="card-head">
            <h3>Strategies & Arbiter Scoring</h3>
          </div>
          {!status || status.loaded_eas.length === 0 ? (
            <div className="empty" style={{ marginBottom: 14 }}>
              No strategies loaded.
            </div>
          ) : (
            <ul className="strategy-list">
              {status.loaded_eas.map((name) => (
                <li key={name} className="strategy-chip">
                  {name}
                </li>
              ))}
            </ul>
          )}
          <div className="row" style={{ justifyContent: "space-between", fontSize: 12 }}>
            <span style={{ color: "var(--muted)", fontWeight: 600, textTransform: "uppercase", letterSpacing: "0.05em" }}>
              Confidence Weights
            </span>
            <span className="mono" style={{ color: "var(--muted)" }}>
              min {config?.risk.min_confidence ?? "—"}
            </span>
          </div>
          {config ? (
            <>
              <div className="weight-bar" aria-label="Scoring weight breakdown">
                <div className="weight-seg-ea" style={{ width: `${(eaWeight / totalWeight) * 100}%` }} />
                <div className="weight-seg-model" style={{ width: `${(modelWeight / totalWeight) * 100}%` }} />
                <div className="weight-seg-llm" style={{ width: `${(llmWeight / totalWeight) * 100}%` }} />
              </div>
              <div className="legend">
                <span>
                  <i style={{ background: "var(--accent)" }} />
                  EA {eaWeight}
                </span>
                <span>
                  <i style={{ background: "var(--ok)" }} />
                  Model {modelWeight}
                </span>
                <span>
                  <i style={{ background: "var(--purple)" }} />
                  LLM {llmWeight}
                </span>
              </div>
              <p className="hint">
                Renormalized per signal across active inputs. Provider:{" "}
                <span className="mono">{config.decision.llm_provider ?? "disabled"}</span>
              </p>
            </>
          ) : (
            <div className="hint">Loading scoring weights…</div>
          )}
        </div>
      </section>
    </>
  );
}

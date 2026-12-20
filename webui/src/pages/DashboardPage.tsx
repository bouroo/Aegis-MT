import { useEffect, useRef, useState } from "react";
import { api, token } from "../api";
import { TickChart } from "../chart";
import { subscribeEvents } from "../ws";
import type { ConfigView, StatusSnapshot, StreamEvent } from "../types";

interface Props {
  status: StatusSnapshot | null;
  config: ConfigView | null;
  onRefresh: () => void;
  onError: (message: string) => void;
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
    if (typeof payload.symbol === "string" && typeof payload.bid === "number" && typeof payload.ask === "number" && typeof payload.ts === "number") {
      return payload as Tick;
    }
  } catch {
    // Ignore malformed payloads.
  }
  return null;
}

export function DashboardPage({ status, config, onRefresh, onError }: Props) {
  const [confirmToken, setConfirmToken] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [ticks, setTicks] = useState<Tick[]>([]);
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

  useEffect(() => {
    chartInstance.current?.setData(ticks.map((t) => ({ ts: t.ts, price: (t.bid + t.ask) / 2 })));
  }, [ticks]);

  useEffect(() => {
    const unsubscribe = subscribeEvents(
      token(),
      (event) => {
        const tick = parseTick(event);
        if (tick) {
          setTicks((current) => {
            const next = [...current, tick].slice(-500);
            return next;
          });
          chartInstance.current?.append(tick.ts, (tick.bid + tick.ask) / 2);
        }
      },
      (connected) => setLive(connected),
    );
    return unsubscribe;
  }, []);

  // Load recorded ticks for a chart history when the dashboard opens.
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
            if (typeof value.symbol === "string" && typeof value.bid === "number") parsed.push(value);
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
      onError("");
      onRefresh();
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <section className="grid">
        <Metric label="Equity" value={status ? status.equity.toFixed(2) : "—"} />
        <Metric label="Ticks" value={status?.tick_count ?? "—"} />
        <Metric label="Signals" value={status?.signal_count ?? "—"} />
        <Metric label="Orders" value={status?.order_count ?? "—"} />
        <Metric label="Fills" value={status?.fill_count ?? "—"} />
        <Metric label="Vetoes" value={status?.veto_count ?? "—"} />
        <Metric label="Backend" value={status?.backend ?? "—"} />
        <Metric label="Uptime" value={status ? `${Math.floor(status.uptime_ms / 1000)}s` : "—"} />
      </section>

      <section className="card">
        <div className="row">
          <h3>Controls</h3>
          <span className="spacer" />
          {config?.bridge && (
            <span className={`badge ${config.bridge.enabled ? "ok" : ""}`}>
              bridge {config.bridge.enabled ? "enabled" : "disabled"}
            </span>
          )}
          {config?.decision && (
            <span className={`badge ${config.decision.enabled && config.decision.model_loaded ? "ok" : ""}`}>
              models {config.decision.enabled && config.decision.model_loaded ? "loaded" : "off"}
            </span>
          )}
        </div>
        <div className="row">
          <button
            disabled={busy !== null}
            onClick={() => run("pause", api.pause)}
          >
            Pause
          </button>
          <button
            disabled={busy !== null}
            onClick={() => run("resume", api.resume)}
          >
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
          />
          <button
            disabled={busy !== null || confirmToken.length === 0}
            onClick={() => run("arm", () => api.armLive(confirmToken))}
          >
            Arm live
          </button>
          <button
            disabled={busy !== null}
            onClick={() => run("disarm", api.disarmLive)}
          >
            Disarm
          </button>
        </div>
        <p className="hint">
          Pause stops new positions. Flatten closes every position and pauses. Live arming requires{" "}
          <span className="mono">mode = "live"</span> plus the confirmation token.
        </p>
      </section>

      <section className="grid">
        <div className="card">
          <h3>Open positions</h3>
          {!status || status.positions.length === 0 ? (
            <div className="hint">No open positions.</div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Symbol</th>
                  <th>Side</th>
                  <th>Volume</th>
                  <th>Avg price</th>
                  <th>SL</th>
                  <th>TP</th>
                </tr>
              </thead>
              <tbody>
                {status.positions.map((position) => (
                  <tr key={`${position.symbol}-${position.side}`}>
                    <td>{position.symbol}</td>
                    <td>{position.side}</td>
                    <td>{position.volume.toFixed(2)}</td>
                    <td>{position.avg_price.toFixed(5)}</td>
                    <td>{position.sl ?? "—"}</td>
                    <td>{position.tp ?? "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
        <div className="card">
          <h3>Loaded strategies</h3>
          {!status || status.loaded_eas.length === 0 ? (
            <div className="hint">No strategies loaded.</div>
          ) : (
            <ul>
              {status.loaded_eas.map((name) => (
                <li key={name} className="mono">
                  {name}
                </li>
              ))}
            </ul>
          )}
          <h3>Scoring</h3>
          {config ? (
            <div className="hint">
              EA {config.decision.scoring.ea_weight} · model {config.decision.scoring.model_weight} · LLM{" "}
              {config.decision.scoring.llm_weight}
              <br />
              LLM provider: {config.decision.llm_provider ?? "off"}
            </div>
          ) : (
            <div className="hint">Loading…</div>
          )}
        </div>
      </section>

      <section className="card">
        <div className="row">
          <h3>Live price chart</h3>
          <span className="spacer" />
          <span className={`badge ${live ? "ok" : ""}`}>{live ? "event stream live" : "event stream offline"}</span>
        </div>
        <div className="chart" ref={chartRef} />
        <p className="hint">Mid price of ticks from the audit trail and the live event WebSocket.</p>
      </section>
    </>
  );
}

function Metric({ label, value }: { label: string; value: string | number }) {
  return (
    <div className="card metric">
      <div className="label">{label}</div>
      <div className="value">{value}</div>
    </div>
  );
}

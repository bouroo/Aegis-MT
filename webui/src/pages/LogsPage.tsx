import { useEffect, useState } from "react";
import { token } from "../api";
import { subscribeEvents, subscribeLogs } from "../ws";
import type { LogLine, StreamEvent } from "../types";

const LEVELS = ["debug", "info", "warn", "error"];
const MAX_LINES = 500;

function formatTs(ts: number): string {
  if (!ts || ts <= 0) return "--:--:--";
  return new Date(ts).toISOString().slice(11, 19);
}

export function LogsPage() {
  const [level, setLevel] = useState("info");
  const [logs, setLogs] = useState<LogLine[]>([]);
  const [events, setEvents] = useState<StreamEvent[]>([]);
  const [logsConnected, setLogsConnected] = useState(false);
  const [eventsConnected, setEventsConnected] = useState(false);

  useEffect(() => {
    setLogs([]);
    return subscribeLogs(
      token(),
      level,
      (line) => setLogs((current) => [...current, line].slice(-MAX_LINES)),
      setLogsConnected,
    );
  }, [level]);

  useEffect(() => {
    return subscribeEvents(
      token(),
      (event) => setEvents((current) => [event, ...current].slice(-MAX_LINES)),
      setEventsConnected,
    );
  }, []);

  return (
    <>
      <section className="card">
        <div className="card-head">
          <h3>Daemon Logs</h3>
          <div className="row">
            <select value={level} onChange={(e) => setLevel(e.target.value)} aria-label="Minimum log level">
              {LEVELS.map((name) => (
                <option key={name} value={name}>
                  {name}+
                </option>
              ))}
            </select>
            <button className="subtle" onClick={() => setLogs([])}>
              Clear
            </button>
            <span className={`badge ${logsConnected ? "ok" : "bad"}`}>
              <span className={`dot ${logsConnected ? "ok" : "bad"}`} />
              {logsConnected ? "live" : "offline"}
            </span>
          </div>
        </div>
        {logs.length === 0 ? (
          <div className="empty">Waiting for log lines on WebSocket /api/v1/logs…</div>
        ) : (
          <div className="scroll log-console">
            {logs.map((line, index) => (
              <div className="log-line" key={`${line.ts}-${index}`}>
                <span className="log-time">{formatTs(line.ts)}</span>
                <span className={`lvl ${line.level}`}>{line.level}</span>
                <span style={{ color: "var(--muted)", overflow: "hidden", textOverflow: "ellipsis" }}>
                  {line.target}
                </span>
                <span>{line.message}</span>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-head">
          <h3>Pipeline & Control Events</h3>
          <div className="row">
            <button className="subtle" onClick={() => setEvents([])}>
              Clear
            </button>
            <span className={`badge ${eventsConnected ? "ok" : "bad"}`}>
              <span className={`dot ${eventsConnected ? "ok" : "bad"}`} />
              {eventsConnected ? "live" : "offline"}
            </span>
          </div>
        </div>
        {events.length === 0 ? (
          <div className="empty">Waiting for live events on WebSocket /api/v1/events…</div>
        ) : (
          <div className="scroll">
            <table>
              <thead>
                <tr>
                  <th style={{ width: 90 }}>Time</th>
                  <th style={{ width: 140 }}>Stage</th>
                  <th style={{ width: 220 }}>Trace ID</th>
                  <th>Payload</th>
                </tr>
              </thead>
              <tbody>
                {events.map((event, index) => (
                  <tr key={`${event.trace_id}-${index}`}>
                    <td className="mono" style={{ color: "var(--muted)" }}>
                      {formatTs(event.ts)}
                    </td>
                    <td>
                      <span className="badge info">{event.stage}</span>
                    </td>
                    <td className="mono" style={{ color: "var(--muted)" }}>
                      {event.trace_id}
                    </td>
                    <td className="mono json-cell">{event.payload_json}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}

import { useEffect, useState } from "react";
import { token } from "../api";
import { subscribeEvents, subscribeLogs } from "../ws";
import type { LogLine, StreamEvent } from "../types";

const LEVELS = ["debug", "info", "warn", "error"];
const MAX_LINES = 500;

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
        <div className="row">
          <h3>Daemon logs</h3>
          <span className="spacer" />
          <select value={level} onChange={(e) => setLevel(e.target.value)} aria-label="Minimum log level">
            {LEVELS.map((name) => (
              <option key={name} value={name}>
                {name}+
              </option>
            ))}
          </select>
          <span className={`badge ${logsConnected ? "ok" : "bad"}`}>{logsConnected ? "live" : "offline"}</span>
        </div>
        <div className="scroll">
          {logs.length === 0 ? (
            <div className="hint">No log lines yet.</div>
          ) : (
            logs.map((line, index) => (
              <div className="log-line" key={`${line.ts}-${index}`}>
                <span className={`lvl ${line.level}`}>{line.level}</span>{" "}
                <span className="hint">{line.target}</span> {line.message}
              </div>
            ))
          )}
        </div>
      </section>

      <section className="card">
        <div className="row">
          <h3>Pipeline events</h3>
          <span className="spacer" />
          <span className={`badge ${eventsConnected ? "ok" : "bad"}`}>
            {eventsConnected ? "live" : "offline"}
          </span>
        </div>
        <div className="scroll">
          {events.length === 0 ? (
            <div className="hint">No events yet.</div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Stage</th>
                  <th>Trace id</th>
                  <th>Payload</th>
                </tr>
              </thead>
              <tbody>
                {events.map((event, index) => (
                  <tr key={`${event.trace_id}-${index}`}>
                    <td>{event.stage}</td>
                    <td className="mono">{event.trace_id}</td>
                    <td className="mono">{event.payload_json}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </>
  );
}
